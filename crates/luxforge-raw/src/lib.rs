//! Pinned, bounded RAW unpacking and float development adapter.
//!
//! The native boundary is private to this crate. Source ownership, limits, and
//! pointer lifetimes are enforced by the safe public API.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    ffi::{c_char, c_int, c_void},
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
mod cleaned;
mod clip;
mod color;
#[cfg(test)]
mod corpus_tests;
mod develop;
mod dng;
mod embedded;
mod format;
mod highlights;
mod jxl;
mod limits;
mod mat3;
mod native_status;
mod native_tiles;
mod neutral;
mod normalize;
mod opcodes;
mod optics;
mod profiles;
mod rawspeed;
mod unpacker;
mod zeroed;
pub use cleaned::MosaicKind;
pub use dng::{DngCalibrationMetadata, DngCorrectionMetadata, DngOpcodeProvenance};
pub use embedded::{
    EmbeddedImage, EmbeddedPreview, EmbeddedPreviews, PreviewFormat, PreviewListing, RandomAccess,
};
use format::{classify_mode, raf_default_crop};
pub use limits::{
    MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_READ_BUDGET, MAX_PIXELS, MAX_RGB_BYTES, MAX_SIDE,
    MAX_SOURCE_BYTES, PARALLEL_PIXELS, RETAINED_DEVELOPMENT_BYTES,
};
use native_status::NativeStatus;
pub use native_tiles::refill_each;
pub use optics::{OpticalEntry, OpticalLedger, OpticalStatus, optical_ledger};
use profiles::{Catalog, Crop, Mode};
pub use profiles::{DngOpticalRole, DngOptics};

/// The camera catalog as static data, which the build script generated from `data/cameras.json`
/// after validating it, beside the test camera table from `data/test-cameras.json`, validated the
/// same way: nothing is parsed at run time.
mod catalog {
    include!(concat!(env!("OUT_DIR"), "/camera_catalog.rs"));
}

/// The shipped camera catalog: the real bodies, without the test cameras.
fn camera_catalog() -> &'static Catalog {
    &catalog::CATALOG
}

/// Whether this process admits the test cameras: false until [`admit_test_cameras`].
static TEST_CAMERAS: AtomicBool = AtomicBool::new(false);

/// Admit the test cameras (`data/test-cameras.json`, such as the synthetic body
/// `luxforge_testkit::hdr_bracket` records) for the rest of this process: from now on every
/// catalog lookup, Rust's and the native adapter's, consults them after the shipped catalog. Until
/// it is called, a file from a test camera is refused as any camera outside the catalog is. Only
/// tests call it, and the editor when started with `LUXFORGE_TEST_CAMERAS=1`; calling it again
/// does nothing.
pub fn admit_test_cameras() {
    TEST_CAMERAS.store(true, Ordering::Release);
}

/// Whether [`admit_test_cameras`] has been called in this process.
pub fn test_cameras_admitted() -> bool {
    TEST_CAMERAS.load(Ordering::Acquire)
}

/// The catalogs a lookup consults, in order: the shipped catalog, then the test cameras once
/// admitted. The two share no camera or mode, which the build script checks.
fn admitted_catalogs() -> impl Iterator<Item = &'static Catalog> {
    std::iter::once(camera_catalog())
        .chain(test_cameras_admitted().then_some(&catalog::TEST_CATALOG))
}

/// Every camera a lookup admits: the shipped ones, then the test cameras once admitted.
fn admitted_cameras() -> impl Iterator<Item = &'static profiles::Camera> {
    admitted_catalogs().flat_map(|catalog| catalog.cameras.iter())
}

/// The admitted catalog that holds `make` `model`, else the shipped one, which then refuses it.
fn catalog_for(make: &str, model: &str) -> &'static Catalog {
    admitted_catalogs()
        .find(|catalog| {
            catalog
                .cameras
                .iter()
                .any(|camera| camera.make == make && camera.model == model)
        })
        .unwrap_or_else(camera_catalog)
}

/// What read a source, as `RawMetadata::backend` names it: LibRaw identifies the file and reads
/// its metadata, the mode's unpacker fills the mosaic, and librtprocess demosaics it.
const LIBRAW_PROVIDER: &str = "LibRaw 0.22.2 + librtprocess 9a858270";
/// The same, for a mode whose mosaic RawSpeed fills in place of LibRaw's decoder.
const RAWSPEED_PROVIDER: &str = "LibRaw 0.22.2 + RawSpeed c835b05a + librtprocess 9a858270";

/// The largest green-normalised white-balance gain a development accepts and a neutral pick
/// returns.
pub(crate) const MAX_GAIN: f32 = 32.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawError {
    InvalidInput(&'static str),
    UnsupportedMode(String),
    /// A RAW compression no decoder here reads, refused before any unpack: the text names the
    /// format and how to record a supported one instead. Also an embedded preview in a format
    /// [`EmbeddedPreviews::extract`] does not hand over: the text names the format.
    UnsupportedCompression(&'static str),
    UnsupportedRequiredOpcodes(Vec<u32>),
    UnsupportedCfa,
    MissingCalibration(&'static str),
    ResourceLimit(&'static str),
    Cancelled,
    Native(String),
    /// Reading the source failed: the file is gone, unreadable, or shorter than when it was
    /// opened, as when a card is removed mid-read. Kept apart from a corrupt file, which is
    /// [`RawError::Native`] or [`RawError::InvalidInput`], so a caller can say the source is
    /// unavailable rather than broken.
    Io {
        kind: std::io::ErrorKind,
        message: String,
    },
    /// A neutral pick whose point or sensor patch cannot give gains: outside the image, dark,
    /// clipped or otherwise unusable.
    NeutralPatch(String),
}

impl fmt::Display for RawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(v) => write!(f, "invalid RAW input: {v}"),
            Self::UnsupportedMode(v) => write!(f, "unsupported RAW recording mode: {v}"),
            Self::UnsupportedCompression(v) => write!(f, "unsupported RAW compression: {v}"),
            Self::UnsupportedRequiredOpcodes(ids) => {
                write!(f, "unsupported mandatory DNG opcodes: {ids:?}")
            }
            Self::UnsupportedCfa => write!(f, "unsupported RAW color filter array"),
            Self::MissingCalibration(v) => write!(f, "missing or invalid RAW calibration: {v}"),
            Self::ResourceLimit(v) => write!(f, "RAW resource limit: {v}"),
            Self::Cancelled => write!(f, "RAW work cancelled"),
            Self::Native(v) => write!(f, "RAW native decoder: {v}"),
            Self::Io { message, .. } => write!(f, "RAW source read: {message}"),
            Self::NeutralPatch(v) => write!(f, "{v}"),
        }
    }
}
impl std::error::Error for RawError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One recording mode of the camera catalog. It serializes as the mode's identifier, and only a
/// mode the catalog declares deserializes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RawMode(&'static Mode);

impl RawMode {
    /// The catalog's mode with identifier `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        admitted_cameras()
            .flat_map(|camera| camera.modes.iter())
            .find(|mode| mode.id == id)
            .map(Self)
    }

    /// The mode's identifier, its serialized form.
    pub fn id(self) -> &'static str {
        &self.0.id
    }

    /// The correction record is required by the mode's camera's processing capability. The
    /// catalog gives a DNG version to exactly the modes of cameras with DNG processing settings,
    /// which its validation enforces, so the mode answers for its camera.
    pub fn requires_dng_corrections(self) -> bool {
        self.0.dng_version.is_some()
    }

    /// A catalogued one-channel source without a CFA has no white-balance capability.
    pub fn is_monochrome(self) -> bool {
        admitted_cameras().any(|camera| {
            camera.cfa_size == [0, 0]
                && camera.channels == 1
                && camera.modes.iter().any(|mode| mode.id == self.0.id)
        })
    }

    /// The camera's declared DNG optical roles, derived from its static catalog record.
    pub fn dng_optics(self) -> Option<&'static DngOptics> {
        let camera = admitted_cameras()
            .find(|camera| camera.modes.iter().any(|mode| mode.id == self.0.id))?;
        self.0
            .processing
            .as_ref()
            .map_or(camera.dng.as_ref(), |processing| processing.dng.as_ref())?
            .optics
            .as_ref()
    }
}

impl fmt::Debug for RawMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl Serialize for RawMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.id())
    }
}

impl<'de> Deserialize<'de> for RawMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Id;
        impl serde::de::Visitor<'_> for Id {
            type Value = RawMode;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a recording mode of the camera catalog")
            }
            fn visit_str<E: serde::de::Error>(self, id: &str) -> Result<RawMode, E> {
                RawMode::from_id(id)
                    .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Str(id), &self))
            }
        }
        deserializer.deserialize_str(Id)
    }
}

/// Integer samples retained from the original, before development.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RawLayout {
    Mosaic,
    LinearRgb,
    Monochrome,
}

impl RawLayout {
    pub fn channels(self) -> usize {
        if self == Self::LinearRgb { 3 } else { 1 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMetadata {
    pub make: String,
    pub model: String,
    pub mode: RawMode,
    pub layout: RawLayout,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub active_area: RawRect,
    pub default_crop: RawRect,
    pub cfa_width: u8,
    pub cfa_height: u8,
    pub cfa: Vec<u8>,
    pub black_cfa: Vec<u8>,
    pub black_base: f32,
    pub black_channels: [f32; 4],
    pub black_repeat_width: u8,
    pub black_repeat_height: u8,
    pub black_repeat: Vec<f32>,
    pub sensor_white: f32,
    pub as_shot_gains: [f32; 3],
    pub libraw_flip: u8,
    pub rgb_cam: [[f32; 4]; 3],
    pub cam_xyz: [[f32; 3]; 4],
    pub backend: String,
    pub exif_orientation: u8,
    pub libraw_inset: Option<RawRect>,
    pub format_identity: String,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dng_corrections: Option<DngCorrectionMetadata>,
}

/// Sparse sensor repairs applied during development while retaining the exact
/// decoded mosaic. Sorted unique offsets; at most 65,536 entries per source.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MosaicCorrection {
    pub index: u32,
    pub value: u16,
}

#[derive(Debug, Clone)]
pub struct RawSource {
    metadata: RawMetadata,
    mosaic: Arc<Vec<u16>>,
    mosaic_corrections: Arc<Vec<MosaicCorrection>>,
    shape: develop::DemosaicShape,
    dng_correction: Option<dng::DngCorrection>,
}

#[derive(Debug)]
pub struct PlanarRgb {
    pub width: u32,
    pub height: u32,
    /// One contiguous [red plane, green plane, blue plane] allocation.
    pub data: Vec<f32>,
}

fn validate_camera_response(matrix: &[[f32; 3]; 4]) -> Result<(), RawError> {
    // LibRaw can unpack an uncalibrated camera with an identity rgb_cam and
    // zero cam_xyz. Finite development alone would then silently use wrong
    // display colors and leave temperature/tint unusable.
    if matrix
        .iter()
        .flatten()
        .any(|v| !v.is_finite() || v.abs() > 16.0)
        || matrix[3] != [0.0; 3]
    {
        return Err(RawError::MissingCalibration("XYZ-to-camera response"));
    }
    let determinant = mat3::determinant([0, 1, 2].map(|row| matrix[row].map(f64::from)));
    if !determinant.is_finite() || determinant.abs() < 1e-8 {
        return Err(RawError::MissingCalibration(
            "singular XYZ-to-camera response",
        ));
    }
    Ok(())
}

impl PlanarRgb {
    pub fn plane_len(&self) -> usize {
        self.width as usize * self.height as usize
    }
}

/// What LibRaw's identify decides, before any unpack work: everything mode classification reads
/// from the decoder. The native `LfIdentity` has the same layout.
///
/// Every field is final at identify for every catalogued decoder. In the pinned LibRaw 0.22.2,
/// make, model, `raw_count`, `dng_version`, the decoder (`load_raw`, which also gives the flags)
/// and `color.raw_bps` are written only by `open_buffer`'s identify. `unpack` rewrites
/// `raw_width`, `raw_height` and the margins only on paths a catalogued mode never takes (the
/// legacy four-colour path, and RawSpeed builds, which are not compiled). No catalogued decoder,
/// and not `crop_masked_pixels`, writes `filters`, `xtrans_abs` or the margins the CFA phase
/// reads; the decoders read `tiff_bps` but write neither it nor `raw_bps`. Unpack does change the
/// white level (`crxLoadRaw`) and black levels (`crop_masked_pixels`), which classification does
/// not read. [`NativeIdentity::unchanged_in`] still re-validates every field against the
/// unpacked metadata and fails explicitly on any difference, so a classified mode stays true
/// if a later LibRaw or decoder changes one.
#[repr(C)]
#[derive(Debug, Clone, PartialEq)]
struct NativeIdentity {
    make: [c_char; 64],
    model: [c_char; 64],
    decoder: [c_char; 80],
    width: u32,
    height: u32,
    raw_bps: u32,
    dng_version: u32,
    decoder_flags: u32,
    raw_count: u32,
    cfa_width: u32,
    cfa_height: u32,
    cfa: [u8; 36],
    black_cfa: [u8; 36],
    channels: u32,
}
const _: () = assert!(std::mem::size_of::<NativeIdentity>() == 316);

impl NativeIdentity {
    fn blank() -> Self {
        // SAFETY: this repr(C) POD contains only integers and arrays; all-zero is a valid
        // initialized value for every field.
        unsafe { std::mem::zeroed() }
    }

    /// The identify-time fields that differ in the unpacked metadata, as an explicit native
    /// failure: a mode classified before unpack must still describe what was unpacked.
    fn unchanged_in(&self, native: &NativeMetadata) -> Result<(), RawError> {
        let changed = [
            ("make", self.make[..] != native.make[..]),
            ("model", self.model[..] != native.model[..]),
            ("decoder", self.decoder[..] != native.decoder[..]),
            ("width", self.width != native.width),
            ("height", self.height != native.height),
            ("bit depth", self.raw_bps != native.raw_bps),
            ("DNG version", self.dng_version != native.dng_version),
            ("decoder flags", self.decoder_flags != native.decoder_flags),
            ("frame count", self.raw_count != native.raw_count),
            ("sample channels", self.channels != native.channels),
            (
                "CFA",
                self.cfa_width != native.cfa_width
                    || self.cfa_height != native.cfa_height
                    || self.cfa != native.cfa
                    || self.black_cfa != native.black_cfa,
            ),
        ]
        .into_iter()
        .filter(|(_, changed)| *changed)
        .map(|(field, _)| field)
        .collect::<Vec<_>>();
        if changed.is_empty() {
            Ok(())
        } else {
            Err(RawError::Native(format!(
                "LibRaw changed the identified {} during unpack",
                changed.join(", ")
            )))
        }
    }
}

/// The decoder that fills the mosaic in `lf_raw_unpack`. The native `LfUnpacker` has the same
/// values and refuses any other before unpack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum NativeUnpacker {
    /// LibRaw's own decoder.
    Libraw = 0,
    /// LibRaw's unpack with RawSpeed in place of a replaceable LibRaw decoder
    /// ([`unpacker::REPLACEABLE`]); refused before unpack for any other decoder.
    Rawspeed = 1,
    JxlOxide = 2,
}

impl NativeUnpacker {
    /// The native unpacker for a catalog mode's `unpacker`.
    fn of(unpacker: unpacker::Unpacker) -> Self {
        match unpacker {
            unpacker::Unpacker::Libraw => Self::Libraw,
            unpacker::Unpacker::Rawspeed => Self::Rawspeed,
            unpacker::Unpacker::JxlOxide => Self::JxlOxide,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone)]
struct NativeMetadata {
    make: [c_char; 64],
    model: [c_char; 64],
    decoder: [c_char; 80],
    width: u32,
    height: u32,
    raw_pitch: u32,
    raw_bps: u32,
    dng_version: u32,
    decoder_flags: u32,
    active_x: u32,
    active_y: u32,
    active_width: u32,
    active_height: u32,
    inset_x: u32,
    inset_y: u32,
    inset_width: u32,
    inset_height: u32,
    cfa_width: u32,
    cfa_height: u32,
    flip: u32,
    raw_count: u32,
    channels: u32,
    cfa: [u8; 36],
    black_cfa: [u8; 36],
    black_base: f32,
    black_channels: [f32; 4],
    black_repeat_width: u32,
    black_repeat_height: u32,
    black_repeat: [f32; 4096],
    white: f32,
    as_shot: [f32; 3],
    rgb_cam: [f32; 12],
    cam_xyz: [f32; 12],
}

type CancelCallback = extern "C" fn(*mut c_void) -> c_int;
unsafe extern "C" {
    fn lf_raw_open(
        bytes: *const u8,
        length: usize,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
        test_cameras: c_int,
        handle_out: *mut *mut c_void,
        identity: *mut NativeIdentity,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn lf_raw_unpack(
        handle: *mut c_void,
        unpacker: u32,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
        executor: Option<native_tiles::TileExecutor>,
        executor_context: *mut c_void,
        meta: *mut NativeMetadata,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn lf_raw_copy(
        handle: *mut c_void,
        dest: *mut u16,
        length: usize,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
    fn lf_raw_close(handle: *mut c_void);
    #[cfg(test)]
    fn lf_raw_open_uncatalogued(
        bytes: *const u8,
        length: usize,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
        test_cameras: c_int,
        handle_out: *mut *mut c_void,
        identity: *mut NativeIdentity,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

extern "C" fn cancelled(context: *mut c_void) -> c_int {
    // SAFETY: every native call receives a pointer to the caller's live
    // AtomicBool, invokes this synchronously, and never stores the pointer.
    let token = unsafe { &*(context.cast::<AtomicBool>()) };
    c_int::from(token.load(Ordering::Relaxed))
}

/// The native decoder handle, which borrows the encoded bytes it was opened on until it drops.
/// Dropping it closes the handle, so every return path releases it.
struct NativeHandle<'a> {
    handle: *mut c_void,
    _bytes: std::marker::PhantomData<&'a [u8]>,
}
impl Drop for NativeHandle<'_> {
    fn drop(&mut self) {
        // SAFETY: the pointer is null or the unique handle returned by lf_raw_open; close
        // accepts null and is called exactly once, by this guard.
        unsafe { lf_raw_close(self.handle) };
    }
}

/// `lf_raw_open`'s signature, which the test-only uncatalogued open shares.
type NativeOpen = unsafe extern "C" fn(
    *const u8,
    usize,
    CancelCallback,
    *mut c_void,
    c_int,
    *mut *mut c_void,
    *mut NativeIdentity,
    *mut c_char,
    usize,
) -> c_int;

impl<'a> NativeHandle<'a> {
    /// Identify `bytes` without unpacking them, with the caller's cancel callback.
    fn open_with(
        bytes: &'a [u8],
        cancel: CancelCallback,
        context: *mut c_void,
    ) -> Result<(Self, NativeIdentity), RawError> {
        Self::open_through(lf_raw_open, bytes, cancel, context)
    }

    /// Identify `bytes` without the catalog check, so crate tests can compare the unpackers on
    /// authentic files the catalog does not yet hold. Classification never sees such a handle.
    #[cfg(test)]
    fn open_uncatalogued(
        bytes: &'a [u8],
        cancel: &AtomicBool,
    ) -> Result<(Self, NativeIdentity), RawError> {
        Self::open_through(lf_raw_open_uncatalogued, bytes, cancelled, token(cancel))
    }

    fn open_through(
        open: NativeOpen,
        bytes: &'a [u8],
        cancel: CancelCallback,
        context: *mut c_void,
    ) -> Result<(Self, NativeIdentity), RawError> {
        let mut identity = NativeIdentity::blank();
        let mut handle = std::ptr::null_mut();
        let mut error = [0 as c_char; 256];
        // The native table of test cameras is consulted only once this process admits them, as
        // the Rust catalog lookups are.
        let test_cameras = c_int::from(test_cameras_admitted());
        // SAFETY: bytes outlive the returned guard through its lifetime, and the native handle
        // keeps borrowing them until the guard closes it; identity, handle and error are
        // writable for the synchronous call, and the context lives for the call.
        let code = unsafe {
            open(
                bytes.as_ptr(),
                bytes.len(),
                cancel,
                context,
                test_cameras,
                &mut handle,
                &mut identity,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        // Owned before the status is read, so a handle is closed whatever the code.
        let guard = Self {
            handle,
            _bytes: std::marker::PhantomData,
        };
        native_result(code, &error)?;
        Ok((guard, identity))
    }

    fn open(bytes: &'a [u8], cancel: &AtomicBool) -> Result<(Self, NativeIdentity), RawError> {
        Self::open_with(bytes, cancelled, token(cancel))
    }

    /// Unpack once with `unpacker`, returning the complete metadata. Independent jobs
    /// (RawSpeed's compressed Fujifilm strips, LibRaw's CR3 planes) run on the shared pool.
    fn unpack(
        &mut self,
        unpacker: NativeUnpacker,
        cancel: &AtomicBool,
    ) -> Result<Box<NativeMetadata>, RawError> {
        let mut executor = native_tiles::ExecutorContext {
            cancel,
            worker_limit: 0,
            most_lanes: native_tiles::UNPACK_LANES,
        };
        let mut native = Box::new(RawSource::blank_native());
        let mut error = [0 as c_char; 256];
        // SAFETY: the guard owns the live handle and its borrowed bytes; metadata and error are
        // writable for the synchronous call, and both contexts live for the call, which joins
        // every executor job before it returns.
        let code = unsafe {
            lf_raw_unpack(
                self.handle,
                unpacker as u32,
                cancelled,
                token(cancel),
                Some(native_tiles::execute),
                (&mut executor as *mut native_tiles::ExecutorContext<'_>).cast(),
                &mut *native,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        native_result(code, &error)?;
        Ok(native)
    }

    /// Copy the unpacked mosaic, `samples.len()` values, without row padding.
    fn copy(&self, samples: &mut [u16]) -> Result<(), RawError> {
        let mut error = [0 as c_char; 256];
        // SAFETY: the guard owns the live handle; samples has exactly len initialized u16 slots
        // and the native copy validates the length against the unpacked dimensions.
        let code = unsafe {
            lf_raw_copy(
                self.handle,
                samples.as_mut_ptr(),
                samples.len(),
                error.as_mut_ptr(),
                error.len(),
            )
        };
        native_result(code, &error)
    }
}

/// The context pointer the `cancelled` callback reads.
fn token(cancel: &AtomicBool) -> *mut c_void {
    (cancel as *const AtomicBool).cast_mut().cast()
}

fn c_text(chars: &[c_char]) -> String {
    let end = chars.iter().position(|&v| v == 0).unwrap_or(chars.len());
    // c_char's signedness is platform-dependent (e.g. unsigned on aarch64 Linux,
    // signed on Apple targets), so this cast is not a no-op everywhere clippy checks it.
    #[allow(clippy::unnecessary_cast)]
    let bytes: Vec<u8> = chars[..end].iter().map(|&v| v as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The outcome of a native call that returned `code`, with its error text in `buffer`. An unknown
/// code is a native failure.
fn native_result(code: c_int, buffer: &[c_char]) -> Result<(), RawError> {
    let status = NativeStatus::ALL
        .into_iter()
        .find(|status| *status as c_int == code);
    match status {
        Some(NativeStatus::Ok) => Ok(()),
        Some(NativeStatus::Cancelled) => Err(RawError::Cancelled),
        Some(NativeStatus::Geometry | NativeStatus::Allocation) => Err(RawError::ResourceLimit(
            "native decoder allocation or geometry",
        )),
        Some(NativeStatus::UnsupportedCfa) => Err(RawError::UnsupportedCfa),
        Some(NativeStatus::UnsupportedMode) => Err(RawError::UnsupportedMode(c_text(buffer))),
        Some(NativeStatus::NikonHighEfficiency) => Err(RawError::UnsupportedCompression(
            format::NIKON_HIGH_EFFICIENCY,
        )),
        Some(NativeStatus::InvalidInput | NativeStatus::Failed) | None => {
            Err(RawError::Native(c_text(buffer)))
        }
    }
}

fn reject_unhandled_required_opcodes(
    handles_dng_corrections: bool,
    opcodes: &[format::DngOpcode],
) -> Result<(), RawError> {
    if !handles_dng_corrections {
        let ids = format::required_ids(opcodes);
        if !ids.is_empty() {
            return Err(RawError::UnsupportedRequiredOpcodes(ids));
        }
    }
    Ok(())
}

fn checked_rect(rect: RawRect, width: u32, height: u32) -> Result<RawRect, RawError> {
    if rect.width == 0
        || rect.height == 0
        || rect.x.checked_add(rect.width).is_none_or(|v| v > width)
        || rect.y.checked_add(rect.height).is_none_or(|v| v > height)
    {
        return Err(RawError::InvalidInput("crop outside sensor"));
    }
    Ok(rect)
}

fn libraw_inset(
    native: &NativeMetadata,
    width: u32,
    height: u32,
) -> Result<Option<RawRect>, RawError> {
    let rect = RawRect {
        x: native.inset_x,
        y: native.inset_y,
        width: native.inset_width,
        height: native.inset_height,
    };
    // LibRaw uses an empty size, or a 65535,65535 origin sentinel (while
    // retaining the reported size), when no inset was supplied. Any other
    // malformed/non-empty rectangle must fail explicitly.
    if (rect.width == 0 && rect.height == 0) || (rect.x == 65_535 && rect.y == 65_535) {
        return Ok(None);
    }
    checked_rect(rect, width, height).map(Some)
}

fn exif_orientation(libraw_flip: u32) -> Result<u8, RawError> {
    const EXIF: [u8; 8] = [1, 2, 4, 3, 5, 8, 6, 7];
    EXIF.get(libraw_flip as usize)
        .copied()
        .ok_or(RawError::InvalidInput("orientation"))
}

impl RawSource {
    pub fn metadata(&self) -> &RawMetadata {
        &self.metadata
    }
    /// Canonical decoded integers: one value per CFA/monochrome site, or interleaved RGB.
    pub fn source_samples(&self) -> &[u16] {
        &self.mosaic
    }

    /// Decode once on a bounded worker. The encoded bytes are read in place,
    /// never copied: the caller's buffer, a `Vec` read from the file or any
    /// other owner, is dropped as soon as an owned u16 sensor mosaic is copied
    /// out and the native handle closes. The classified mode's catalog `unpacker` fills the
    /// mosaic.
    pub fn decode<B: AsRef<[u8]>>(encoded: B, cancel: &AtomicBool) -> Result<Self, RawError> {
        Self::decode_with(encoded, cancel, None)
    }

    /// `decode` with `unpacker` in place of the classified mode's, so tests can compare a
    /// RawSpeed-routed decode with LibRaw's whichever unpacker the catalog gives the mode.
    #[cfg(test)]
    pub(crate) fn decode_forcing<B: AsRef<[u8]>>(
        encoded: B,
        cancel: &AtomicBool,
        unpacker: NativeUnpacker,
    ) -> Result<Self, RawError> {
        Self::decode_with(encoded, cancel, Some(unpacker))
    }

    fn decode_with<B: AsRef<[u8]>>(
        encoded: B,
        cancel: &AtomicBool,
        forced: Option<NativeUnpacker>,
    ) -> Result<Self, RawError> {
        let bytes = encoded.as_ref();
        if bytes.is_empty() {
            return Err(RawError::InvalidInput("empty source"));
        }
        if bytes.len() > MAX_SOURCE_BYTES {
            return Err(RawError::ResourceLimit("source exceeds 512 MiB"));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(RawError::Cancelled);
        }
        // No decoder here reads Nikon High Efficiency, and LibRaw misreads it on some bodies as
        // lossless: refuse it from the container before the native open and unpack.
        format::reject_nikon_high_efficiency(bytes)?;
        // Identify, then classify from what identify decided and the container, so an
        // unsupported mode or DNG opcode is refused before any unpack work.
        let (mut handle, identity) = NativeHandle::open(bytes, cancel)?;
        let pixels = Self::checked_len(identity.width, identity.height)?;
        let n = pixels
            .checked_mul(identity.channels as usize)
            .ok_or(RawError::ResourceLimit("sensor sample count"))?;
        if n.checked_mul(2)
            .is_none_or(|bytes| bytes > MAX_SOURCE_BYTES)
        {
            return Err(RawError::ResourceLimit(
                "integer sensor samples exceed 512 MiB",
            ));
        }
        // Only a DNG carries opcode lists; LibRaw reports its version. Every required operation
        // must be one the corrections implement, whatever the camera.
        let opcodes = if identity.dng_version != 0 {
            let found = format::dng_opcodes(bytes)?;
            let unknown = format::required_ids(
                found
                    .iter()
                    .filter(|op| opcodes::Opcode::implemented(op.list, op.id).is_none()),
            );
            if !unknown.is_empty() {
                return Err(RawError::UnsupportedRequiredOpcodes(unknown));
            }
            found
        } else {
            Vec::new()
        };
        let (make, model) = (c_text(&identity.make), c_text(&identity.model));
        let (profile, recording) = classify_mode(
            catalog_for(&make, &model),
            &identity,
            &make,
            &model,
            &c_text(&identity.decoder),
            bytes,
        )?;
        let profile = recording.processing(profile);
        reject_unhandled_required_opcodes(profile.dng.is_some(), &opcodes)?;
        let unpacker = forced.unwrap_or(NativeUnpacker::of(recording.unpacker));
        let native = handle.unpack(unpacker, cancel)?;
        identity.unchanged_in(&native)?;
        let (mut metadata, dng_correction) = Self::interpret(
            &native,
            &profile,
            RawMode(recording),
            unpacker,
            bytes,
            &opcodes,
        )?;
        let mut samples = zeroed::zeroed_vec::<u16>(n, "sensor mosaic allocation")?;
        if unpacker == NativeUnpacker::JxlOxide {
            jxl::decode_into(bytes, &native, &mut samples, cancel)?;
        } else {
            handle.copy(&mut samples)?;
        }
        drop(handle);
        drop(encoded);
        if cancel.load(Ordering::Relaxed) {
            return Err(RawError::Cancelled);
        }
        let (mosaic_corrections, unresolved) = match &dng_correction {
            Some(correction) if native.cfa_width != 0 => correction.mosaic_corrections(
                &samples,
                native.width as usize,
                native.height as usize,
                &metadata.cfa,
            )?,
            _ => (Vec::new(), 0),
        };
        if unresolved > 0 {
            metadata.warnings.push(format!("DNG bad-pixel interpolation left {unresolved} markers unchanged because no usable same-color neighbors were available"));
        }
        let mut shape = develop::DemosaicShape::of(&native);
        shape.rgb_cam = std::array::from_fn(|i| metadata.rgb_cam[i / 4][i % 4]);
        Ok(Self {
            metadata,
            mosaic_corrections: Arc::new(mosaic_corrections),
            mosaic: Arc::new(samples),
            shape,
            dng_correction,
        })
    }

    /// Demosaic with green-normalized camera-channel gains. These gains are
    /// applied to black-subtracted, sensor-white-normalized samples *before*
    /// the pinned demosaicer; changing WB reruns this stage from the mosaic.
    ///
    /// The planes are not scanned for finiteness, here or in the DNG
    /// corrections: a caller that needs finite values checks them once after
    /// its last arithmetic, as the core's camera conversion does.
    pub fn develop(&self, gains: [f32; 3], cancel: &AtomicBool) -> Result<PlanarRgb, RawError> {
        let mut image = develop::develop_with(self, gains, cancel, Default::default())?;
        if let Some(correction) = &self.dng_correction {
            correction.apply(&mut image, cancel)?;
        }
        Ok(image)
    }

    /// The share of the default crop's sensor sites at `fraction` of sensor white or above, before
    /// white balance: how much of a scene is highlight-clipped, for evidence. `None` for a
    /// monochrome or already demosaiced source. It develops nothing.
    pub fn highlight_clip_share(
        &self,
        fraction: f32,
        cancel: &AtomicBool,
    ) -> Result<Option<f64>, RawError> {
        if self.metadata.layout != RawLayout::Mosaic {
            return Ok(None);
        }
        if !fraction.is_finite() || fraction <= 0.0 {
            return Err(RawError::InvalidInput(
                "clip share fraction must be finite and positive",
            ));
        }
        let crop = self.metadata.default_crop;
        let lanes = develop::development_lanes(self.mosaic.len(), 0, true);
        self.normalization([1.0; 3])
            .share_at_or_above(
                fraction,
                [crop.x, crop.y, crop.width, crop.height].map(|value| value as usize),
                lanes,
                cancel,
            )
            .map(Some)
    }

    /// The normalization of this source's retained mosaic with `gains`.
    fn normalization(&self, gains: [f32; 3]) -> normalize::Normalization<'_> {
        normalize::Normalization {
            samples: &self.mosaic,
            corrections: &self.mosaic_corrections,
            width: self.metadata.sensor_width as usize,
            cfa: &self.metadata.cfa,
            black: normalize::BlackLevels::of(&self.metadata),
            white: self.metadata.sensor_white,
            gains,
        }
    }

    /// Map an absolute corrected-plane pixel to the uncorrected sensor
    /// coordinate used by the selected camera-color channel. Bounded point
    /// math only; this never develops or renders an image.
    pub(crate) fn corrected_sensor_sample_location(
        &self,
        x: u32,
        y: u32,
        channel: usize,
    ) -> Result<(f64, f64), RawError> {
        if channel >= 3 || x >= self.metadata.sensor_width || y >= self.metadata.sensor_height {
            return Err(RawError::InvalidInput("RAW corrected point outside sensor"));
        }
        match &self.dng_correction {
            Some(correction) => correction.source_location(x, y, channel),
            None => Ok((x as f64, y as f64)),
        }
    }

    /// Combined opcode gain at an absolute corrected output coordinate.
    /// Gain placement before or after a warp follows the source opcode order.
    pub(crate) fn gain_at_corrected_sensor(
        &self,
        x: f64,
        y: f64,
        channel: usize,
    ) -> Result<f64, RawError> {
        if channel >= 3
            || !x.is_finite()
            || !y.is_finite()
            || x < 0.0
            || y < 0.0
            || x >= self.metadata.sensor_width as f64
            || y >= self.metadata.sensor_height as f64
        {
            return Err(RawError::InvalidInput("RAW gain point outside sensor"));
        }
        match &self.dng_correction {
            Some(correction) => correction.gain_at(x, y, channel),
            None => Ok(1.0),
        }
    }

    fn blank_native() -> NativeMetadata {
        // SAFETY: this repr(C) POD contains only integers, floats, and arrays;
        // all-zero is a valid initialized value for every field.
        unsafe { std::mem::zeroed() }
    }

    fn checked_len(width: u32, height: u32) -> Result<usize, RawError> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(RawError::ResourceLimit("sensor dimension"));
        }
        let n = (width as usize)
            .checked_mul(height as usize)
            .ok_or(RawError::ResourceLimit("sensor area overflow"))?;
        if n > MAX_PIXELS {
            return Err(RawError::ResourceLimit("sensor exceeds 128 MP"));
        }
        Ok(n)
    }

    /// The published metadata of an unpacked `native` frame in the classified `mode` of
    /// `profile`, whose mosaic `unpacker` filled.
    fn interpret(
        native: &NativeMetadata,
        profile: &profiles::Camera,
        mode: RawMode,
        unpacker: NativeUnpacker,
        bytes: &[u8],
        opcodes: &[format::DngOpcode],
    ) -> Result<(RawMetadata, Option<dng::DngCorrection>), RawError> {
        let calibrated;
        let source_calibration = profile
            .dng
            .as_ref()
            .filter(|settings| settings.calibration != profiles::DngCalibration::RootFixedMatrix)
            .map(|settings| format::source_reference_calibration(bytes, native, settings))
            .transpose()?;
        let native = if let Some((matrix, gains, rgb, _)) = &source_calibration {
            let mut value = native.clone();
            value.cam_xyz = std::array::from_fn(|i| matrix[i / 3][i % 3]);
            value.rgb_cam = std::array::from_fn(|i| rgb[i / 4][i % 4]);
            value.as_shot = *gains;
            calibrated = value;
            &calibrated
        } else {
            native
        };
        let layout = match (native.cfa_width, native.cfa_height, native.channels) {
            (0, 0, 1) => RawLayout::Monochrome,
            (0, 0, 3) => RawLayout::LinearRgb,
            (_, _, 1) => RawLayout::Mosaic,
            _ => return Err(RawError::UnsupportedCfa),
        };
        let make = c_text(&native.make);
        let model = c_text(&native.model);
        let decoder = c_text(&native.decoder);
        let rect = |x, y, width, height| RawRect {
            x,
            y,
            width,
            height,
        };
        let active = checked_rect(
            rect(
                native.active_x,
                native.active_y,
                native.active_width,
                native.active_height,
            ),
            native.width,
            native.height,
        )?;
        let inset = libraw_inset(native, native.width, native.height)?;
        let (cfa_w, cfa_h) = (native.cfa_width as usize, native.cfa_height as usize);
        if !matches!((cfa_w, cfa_h), (2, 2) | (6, 6) | (0, 0)) {
            return Err(RawError::UnsupportedCfa);
        }
        let cfa = native.cfa[..cfa_w * cfa_h].to_vec();
        let black_cfa = native.black_cfa[..cfa_w * cfa_h].to_vec();
        if cfa.iter().any(|&c| c > 2) {
            return Err(RawError::UnsupportedCfa);
        }
        if black_cfa
            .iter()
            .zip(&cfa)
            .any(|(&site, &channel)| site > 3 || (if site == 3 { 1 } else { site }) != channel)
        {
            return Err(RawError::UnsupportedCfa);
        }
        let counts = [0_u8, 1, 2].map(|color| cfa.iter().filter(|&&v| v == color).count());
        if (cfa_w == 2 && counts != [1, 2, 1]) || (cfa_w == 6 && counts != [8, 20, 8]) {
            return Err(RawError::UnsupportedCfa);
        }
        let repeat_len = (native.black_repeat_width as usize)
            .checked_mul(native.black_repeat_height as usize)
            .ok_or(RawError::ResourceLimit("black pattern overflow"))?;
        if (native.black_repeat_width == 0) != (native.black_repeat_height == 0) {
            return Err(RawError::MissingCalibration(
                "incomplete black repeat dimensions",
            ));
        }
        if repeat_len > 4096
            || native.black_repeat_width > u8::MAX as u32
            || native.black_repeat_height > u8::MAX as u32
        {
            return Err(RawError::ResourceLimit("black pattern size"));
        }
        let black_repeat = native.black_repeat[..repeat_len].to_vec();
        if !native.white.is_finite() || native.white <= 0.0 {
            return Err(RawError::MissingCalibration("sensor white"));
        }
        if !native.black_base.is_finite()
            || native.black_base < 0.0
            || !native
                .black_channels
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0)
            || !black_repeat.iter().all(|v| v.is_finite() && *v >= 0.0)
        {
            return Err(RawError::MissingCalibration("black levels"));
        }
        let max_black = native.black_base
            + native
                .black_channels
                .iter()
                .copied()
                .fold(0.0_f32, f32::max)
            + black_repeat.iter().copied().fold(0.0_f32, f32::max);
        if !max_black.is_finite() || max_black >= native.white {
            return Err(RawError::MissingCalibration("black >= white"));
        }
        let mut as_shot = native.as_shot;
        if !as_shot.iter().all(|v| v.is_finite() && *v > 0.0) {
            return Err(RawError::MissingCalibration("as-shot WB"));
        }
        let green = as_shot[1];
        for gain in &mut as_shot {
            *gain /= green;
        }
        if !as_shot
            .iter()
            .all(|v| v.is_finite() && *v > 0.0 && *v <= 16.0)
        {
            return Err(RawError::MissingCalibration("normalized as-shot WB"));
        }
        if !native.rgb_cam.iter().all(|v| v.is_finite())
            || !native.cam_xyz.iter().all(|v| v.is_finite())
        {
            return Err(RawError::MissingCalibration("camera color matrix"));
        }
        let row_norms = (0..3)
            .map(|row| {
                native.rgb_cam[row * 4..row * 4 + 3]
                    .iter()
                    .map(|v| v.abs())
                    .sum::<f32>()
            })
            .collect::<Vec<_>>();
        if row_norms.iter().any(|v| !v.is_finite() || *v < 1e-8) {
            return Err(RawError::MissingCalibration("camera color matrix"));
        }
        let det = mat3::determinant(std::array::from_fn(|row| {
            std::array::from_fn(|column| native.rgb_cam[row * 4 + column])
        }));
        if !det.is_finite() || det.abs() < 1e-8 {
            return Err(RawError::MissingCalibration("singular camera color matrix"));
        }
        let rgb_cam = std::array::from_fn(|y| std::array::from_fn(|x| native.rgb_cam[y * 4 + x]));
        if rgb_cam.iter().any(|row| row[3] != 0.0) {
            return Err(RawError::MissingCalibration(
                "fourth camera color component unsupported",
            ));
        }
        let cam_xyz = std::array::from_fn(|y| std::array::from_fn(|x| native.cam_xyz[y * 3 + x]));
        let mut warnings = Vec::new();
        let dng_container = profile
            .dng
            .as_ref()
            .map(|settings| {
                format::dng_container(
                    bytes,
                    native,
                    &settings.container,
                    settings.decoder_active_bottom_trim,
                )
            })
            .transpose()?;
        let default_crop = match profile.crop {
            Crop::RafTags => {
                // The format's own crop tags are authoritative for this capability.
                let raf = raf_default_crop(bytes)
                    .ok_or(RawError::InvalidInput("missing RAF crop tags"))?;
                let parsed = checked_rect(raf, native.width, native.height)?;
                if inset.is_some_and(|inset| parsed != inset) {
                    warnings.push("LibRaw inset differs from RAF camera crop".to_string());
                }
                parsed
            }
            Crop::DngTags => {
                let container = dng_container
                    .as_ref()
                    .expect("validated DNG crop capability");
                if inset.is_some_and(|inset| container.default_crop != inset) {
                    warnings.push("LibRaw inset differs from DNG DefaultCrop tags".to_string());
                }
                container.default_crop
            }
            Crop::LibrawInset => inset.ok_or(RawError::InvalidInput("missing LibRaw inset"))?,
            Crop::ActiveArea => active,
        };
        let (cam_xyz, dng_correction) = if let Some(settings) = &profile.dng {
            let (matrix, calibration) = format::dng_color_calibration(bytes, native, settings)?;
            let correction = dng::DngCorrection::parse(
                opcodes,
                dng_container
                    .as_ref()
                    .expect("validated DNG crop capability")
                    .active_area,
                dng_container
                    .expect("validated DNG processing capability")
                    .raw_ifd,
                calibration,
                settings,
            )?;
            (matrix, Some(correction))
        } else {
            (cam_xyz, None)
        };
        if layout != RawLayout::Monochrome {
            validate_camera_response(&cam_xyz)?;
        } else {
            warnings.push("Monochrome original: grayscale development; white balance and neutral picker are unavailable".into());
        }
        if source_calibration.is_some() && layout != RawLayout::Monochrome {
            warnings.push("DNG colour uses the recorded fixed ColorMatrix/CameraCalibration response; dual-illuminant and ForwardMatrix DCP rendering is not applied".into());
        }
        let dng_corrections = dng_correction.as_ref().map(|v| v.metadata.clone());
        Ok((
            RawMetadata {
                make,
                model,
                mode,
                layout,
                sensor_width: native.width,
                sensor_height: native.height,
                active_area: dng_container
                    .as_ref()
                    .map_or(active, |container| container.active_area),
                default_crop,
                cfa_width: cfa_w as u8,
                cfa_height: cfa_h as u8,
                cfa,
                black_cfa,
                black_base: native.black_base,
                black_channels: native.black_channels,
                black_repeat_width: native.black_repeat_width as u8,
                black_repeat_height: native.black_repeat_height as u8,
                black_repeat,
                sensor_white: native.white,
                as_shot_gains: as_shot,
                libraw_flip: native.flip as u8,
                exif_orientation: exif_orientation(native.flip)?,
                rgb_cam,
                cam_xyz,
                backend: match unpacker {
                    NativeUnpacker::Libraw if decoder == "sony_arw6_load_raw()" => {
                        "LibRaw 0.22.2 + ARW6 f6b3a500/e419de08 + librtprocess"
                    }
                    NativeUnpacker::Libraw => LIBRAW_PROVIDER,
                    NativeUnpacker::Rawspeed => RAWSPEED_PROVIDER,
                    NativeUnpacker::JxlOxide => "LibRaw 0.22.2 identify + jxl-oxide 0.12.6",
                }
                .to_string(),
                libraw_inset: inset,
                format_identity: decoder,
                warnings,
                dng_corrections,
            },
            dng_correction,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use develop::{
        DemosaicInput, DemosaicShape, DevelopDiagnostics, DevelopOptions, develop_with,
        development_lanes, native_demosaic, native_demosaic_sites,
    };
    use luxforge_test_macros::slow;

    /// The development executor with `worker_limit` ([`DevelopOptions::worker_limit`]).
    fn on_executor(worker_limit: usize) -> DevelopOptions<'static> {
        DevelopOptions {
            worker_limit,
            ..Default::default()
        }
    }

    /// Every pass in order on the caller, without the development executor.
    fn in_order() -> DevelopOptions<'static> {
        DevelopOptions {
            executor: false,
            ..Default::default()
        }
    }

    /// The Rust normalization of a synthetic mosaic described by native metadata, at `lanes`.
    fn rust_normalize(
        samples: &[u16],
        meta: &NativeMetadata,
        patches: &[MosaicCorrection],
        gains: [f32; 3],
        lanes: usize,
    ) -> Vec<f32> {
        synthetic_normalization(samples, meta, patches, gains)
            .run(lanes, &AtomicBool::new(false))
            .unwrap()
    }

    /// The normalization of a synthetic mosaic described by native metadata.
    fn synthetic_normalization<'a>(
        samples: &'a [u16],
        meta: &'a NativeMetadata,
        patches: &'a [MosaicCorrection],
        gains: [f32; 3],
    ) -> normalize::Normalization<'a> {
        let (cfa_width, cfa_height) = (meta.cfa_width as usize, meta.cfa_height as usize);
        let (repeat_width, repeat_height) = (
            meta.black_repeat_width as usize,
            meta.black_repeat_height as usize,
        );
        normalize::Normalization {
            samples,
            corrections: patches,
            width: meta.width as usize,
            cfa: &meta.cfa[..cfa_width * cfa_height],
            black: normalize::BlackLevels {
                cfa_width,
                cfa_height,
                black_cfa: &meta.black_cfa[..cfa_width * cfa_height],
                base: meta.black_base,
                channels: meta.black_channels,
                repeat_width,
                repeat_height,
                repeat: &meta.black_repeat[..repeat_width * repeat_height],
            },
            white: meta.white,
            gains,
        }
    }

    /// A synthetic mosaic, its native metadata, its sparse repairs and its gains.
    type NormalizationCase = (Vec<u16>, NativeMetadata, Vec<MosaicCorrection>, [f32; 3]);

    /// Bayer and X-Trans normalization cases: black repeat patterns that do and do not divide the
    /// CFA, sparse repairs, and an X-Trans frame above one megapixel.
    fn normalization_cases() -> Vec<NormalizationCase> {
        let repairs = |samples: &[u16], step: usize, white: u16| {
            (1000..samples.len())
                .step_by(step)
                .map(|index| MosaicCorrection {
                    index: index as u32,
                    value: white - samples[index] % white,
                })
                .collect::<Vec<_>>()
        };
        let mut cases = Vec::new();
        for (width, height) in [(1040_usize, 1030_usize), (317, 221)] {
            let mut meta = RawSource::blank_native();
            meta.channels = 1;
            meta.width = width as u32;
            meta.height = height as u32;
            meta.cfa_width = 2;
            meta.cfa_height = 2;
            meta.cfa[..4].copy_from_slice(&[0, 1, 1, 2]);
            meta.black_cfa[..4].copy_from_slice(&[0, 1, 3, 2]);
            meta.black_base = 17.0;
            meta.black_channels = [2.0, 4.0, 6.0, 8.0];
            meta.black_repeat_width = 3;
            meta.black_repeat_height = 2;
            meta.black_repeat[..6].copy_from_slice(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
            meta.white = 4095.0;
            let samples: Vec<u16> = (0..width * height)
                .map(|i| ((i * 7919 + i / width * 113) % 4096) as u16)
                .collect();
            let patches = repairs(&samples, 7777, 4095);
            cases.push((samples, meta, patches, [1.2, 1.0, 1.4]));
        }
        let (samples, meta) = synthetic_bayer(1057, 883, [1, 2, 0, 1]);
        let patches = repairs(&samples, 4099, 4095);
        cases.push((samples, meta, patches, [1.7, 1.0, 1.3]));
        let (samples, meta) = synthetic_xtrans(245, 251);
        let patches = repairs(&samples, 997, 16383);
        cases.push((samples, meta, patches, [1.7, 1.0, 1.3]));
        let (samples, mut meta) = synthetic_xtrans(1203, 877);
        meta.black_repeat_width = 4;
        meta.black_repeat_height = 5;
        for (index, value) in meta.black_repeat[..20].iter_mut().enumerate() {
            *value = (index * 3 % 7) as f32;
        }
        let patches = repairs(&samples, 5003, 16383);
        cases.push((samples, meta, patches, [2.1, 1.0, 0.8]));
        cases
    }

    /// The normalized mosaics of [`normalization_cases`] at every lane count keep their recorded
    /// digests. Normalization is IEEE `f32` subtraction, division and multiplication alone, so the
    /// digests hold on every architecture.
    #[test]
    #[slow]
    fn normalized_mosaics_keep_their_pinned_bits() {
        let expected = [
            "176f4073ce6f9c7be0762983ddefb466faf64dfa15b55daa867b0f8ab2bf59aa",
            "c79700cd6b8589be63cb0e089bc6c3c70fb7dacb91e21fec763dc24283036fed",
            "b072af77905305f946bfa4906c6427f3fd0a7577a2ca5fe322430fb88e2ae6cc",
            "651509714f68a8aacdf9483efb6a1a8590267ad9641bcfa8739406763166850c",
            "cfe6a1319ae35f1922edfca0d4b33ab5546cb3ee716a2235bbba072641840d1a",
        ];
        let cases = normalization_cases();
        assert_eq!(cases.len(), expected.len());
        for ((samples, meta, patches, gains), expected) in cases.iter().zip(expected) {
            for lanes in [1, 2, 4, rayon::current_num_threads()] {
                let mosaic = rust_normalize(samples, meta, patches, *gains, lanes);
                assert_eq!(
                    bits_digest(&mosaic),
                    expected,
                    "{}x{} at {lanes} lanes",
                    meta.width,
                    meta.height
                );
            }
        }
    }

    /// A Bayer mosaic with edges, ramps and noise, so RCD's directional
    /// estimates and colour ratios vary within and across its tiles.
    fn synthetic_bayer(width: usize, height: usize, cfa: [u8; 4]) -> (Vec<u16>, NativeMetadata) {
        let mut meta = RawSource::blank_native();
        meta.channels = 1;
        meta.width = width as u32;
        meta.height = height as u32;
        meta.cfa_width = 2;
        meta.cfa_height = 2;
        meta.cfa[..4].copy_from_slice(&cfa);
        // LibRaw calibrates the second green site as channel 3.
        let mut black_cfa = cfa;
        let second_green = black_cfa.iter().rposition(|&channel| channel == 1).unwrap();
        black_cfa[second_green] = 3;
        meta.black_cfa[..4].copy_from_slice(&black_cfa);
        meta.black_base = 64.0;
        meta.black_channels = [1.0, 2.0, 3.0, 4.0];
        meta.white = 4095.0;
        let mut state = 0x9e37_79b9_u32 ^ (width * 31 + height) as u32;
        let samples = (0..width * height)
            .map(|index| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (x, y) = (index % width, index / width);
                let edge = if (x / 7 + y / 11) % 3 == 0 { 2600 } else { 300 };
                let ramp = (x * 3 + y * 2) % 900;
                ((edge + ramp + (state >> 22) as usize) % 4096) as u16
            })
            .collect();
        (samples, meta)
    }

    /// The demosaic's own planes put back as a cleaned frame develop to what the mosaic does, and
    /// another frame takes its gains, its share and the highlight rebuild.
    #[test]
    fn a_cleaned_frame_develops_in_place_of_the_demosaic() {
        let live = AtomicBool::new(false);
        let near = |a: &PlanarRgb, b: &PlanarRgb| {
            for (a, b) in a.data.iter().zip(&b.data) {
                assert!((a - b).abs() <= 2e-5 * b.abs().max(1.0), "{a} {b}");
            }
        };
        for (samples, meta) in [
            synthetic_bayer(97, 80, [1, 2, 0, 1]),
            synthetic_xtrans(126, 126),
        ] {
            let raw = layout_tests::mosaic_source(samples, &meta);
            assert_eq!(
                raw.mosaic_kind(),
                Some(if meta.cfa_width == 6 {
                    MosaicKind::XTrans
                } else {
                    MosaicKind::Bayer { red: (0, 1) }
                })
            );
            let unit = [1.0; 3];
            let plain = raw.develop(unit, &live).unwrap();
            for amount in [0.4, 1.0] {
                let same = raw.demosaiced(unit, &live).unwrap();
                near(
                    &raw.develop_cleaned(unit, same, amount, &live).unwrap(),
                    &plain,
                );
            }
            let grey = |level: f32| PlanarRgb {
                width: meta.width,
                height: meta.height,
                data: vec![level; plain.data.len()],
            };
            let gains = [2.0, 1.0, 1.5];
            let cleaned = raw.develop_cleaned(gains, grey(0.25), 1.0, &live).unwrap();
            for (plane, gain) in cleaned.data.chunks(cleaned.plane_len()).zip(gains) {
                assert!(plane.iter().all(|value| (value - 0.25 * gain).abs() < 1e-6));
            }
            let white = raw.develop_cleaned(gains, grey(1.0), 1.0, &live).unwrap();
            assert!(white.data.iter().all(|value| (value - 2.0).abs() < 1e-5));
            for (frame, amount) in [(grey(0.2), 0.0), (grey(0.2), 1.5)] {
                assert!(raw.develop_cleaned(gains, frame, amount, &live).is_err());
            }
            let mut short = grey(0.2);
            short.width -= 1;
            assert!(raw.develop_cleaned(gains, short, 1.0, &live).is_err());
        }
        let linear = layout_tests::source(RawLayout::LinearRgb, vec![200; 27], 3, 3);
        assert_eq!(linear.mosaic_kind(), None);
        assert!(linear.normalized_mosaic(&live).is_err());
    }

    /// Wraps the production executor to record, for its latest call, how
    /// often each job ran, where, and how many ran at once. With a `fault_job`,
    /// that job's callback fails instead of running its native job, and the
    /// executor reports the failure once every job has joined, as it reports a
    /// job whose Rust callback panicked: the native fault cases' route, with no
    /// fault parameter in the production ABI.
    struct TracedExecutor<'a> {
        inner: native_tiles::ExecutorContext<'a>,
        caller: std::thread::ThreadId,
        last_jobs: std::sync::Mutex<Vec<usize>>,
        active: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
        off_pool: AtomicBool,
        fault_job: Option<usize>,
    }

    struct TracedCall<'a> {
        trace: &'a TracedExecutor<'a>,
        worker: native_tiles::TileWorker,
        worker_context: *mut c_void,
        seen: Vec<std::sync::atomic::AtomicUsize>,
        faulted: AtomicBool,
    }

    extern "C" fn traced_worker(context: *mut c_void, job: usize) {
        // SAFETY: traced_execute passes its stack call, which outlives the
        // synchronous executor that invokes this.
        let call = unsafe { &*context.cast::<TracedCall<'_>>() };
        call.seen[job].fetch_add(1, Ordering::Relaxed);
        if call.trace.fault_job == Some(job) {
            call.faulted.store(true, Ordering::Relaxed);
            return;
        }
        if std::thread::current().id() != call.trace.caller
            && rayon::current_thread_index().is_none()
        {
            call.trace.off_pool.store(true, Ordering::Relaxed);
        }
        let active = call.trace.active.fetch_add(1, Ordering::Relaxed) + 1;
        call.trace.peak.fetch_max(active, Ordering::Relaxed);
        (call.worker)(call.worker_context, job);
        call.trace.active.fetch_sub(1, Ordering::Relaxed);
    }

    extern "C" fn traced_execute(
        context: *mut c_void,
        job_count: usize,
        worker: native_tiles::TileWorker,
        worker_context: *mut c_void,
    ) -> c_int {
        // SAFETY: run_bayer passes a live TracedExecutor for the synchronous
        // native call; the inner executor joins every callback.
        let trace = unsafe { &*context.cast::<TracedExecutor<'_>>() };
        let call = TracedCall {
            trace,
            worker,
            worker_context,
            seen: (0..job_count)
                .map(|_| std::sync::atomic::AtomicUsize::new(0))
                .collect(),
            faulted: AtomicBool::new(false),
        };
        let status = native_tiles::execute(
            (&trace.inner as *const native_tiles::ExecutorContext<'_>)
                .cast_mut()
                .cast(),
            job_count,
            traced_worker,
            (&call as *const TracedCall<'_>).cast_mut().cast(),
        );
        *trace.last_jobs.lock().unwrap() = call
            .seen
            .iter()
            .map(|seen| seen.load(Ordering::Relaxed))
            .collect();
        match status {
            // The production executor's status for a job whose callback panicked.
            0 if call.faulted.load(Ordering::Relaxed) => 3,
            status => status,
        }
    }

    fn traced(cancel: &AtomicBool, worker_limit: usize) -> TracedExecutor<'_> {
        TracedExecutor {
            inner: native_tiles::ExecutorContext {
                cancel,
                worker_limit,
                most_lanes: native_tiles::MAX_LANES,
            },
            caller: std::thread::current().id(),
            last_jobs: std::sync::Mutex::new(Vec::new()),
            active: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
            off_pool: AtomicBool::new(false),
            fault_job: None,
        }
    }

    /// One development of a synthetic mosaic into NaN-initialized planes: the production
    /// normalization and output scale around the native demosaic. `trace` selects the traced
    /// production executor, whose worker limit the Rust passes also take; `None` runs every pass
    /// in order on the caller. The planes are scaled only after a successful demosaic.
    #[allow(clippy::too_many_arguments)]
    fn develop_synthetic(
        samples: &[u16],
        meta: &NativeMetadata,
        patches: &[MosaicCorrection],
        gains: [f32; 3],
        trace: Option<&TracedExecutor<'_>>,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
    ) -> (Result<(), RawError>, Vec<f32>) {
        let n = samples.len();
        let mut output = vec![f32::NAN; n * 3];
        let lanes = trace.map_or(1, |trace| {
            development_lanes(n, trace.inner.worker_limit, true)
        });
        let mosaic = rust_normalize(samples, meta, patches, gains, lanes);
        let result = native_demosaic(
            &mosaic,
            &DemosaicShape::of(meta),
            &mut output,
            trace.map(|trace| {
                (
                    traced_execute as native_tiles::TileExecutor,
                    (trace as *const TracedExecutor<'_>).cast_mut().cast(),
                )
            }),
            cancel,
            cancel_context,
        )
        .and_then(|()| {
            highlights::finish_planes(
                &mut output,
                meta.width as usize,
                normalize::SENSOR_SCALE,
                &highlights::Rebuild::uniform(gains),
                lanes,
                &AtomicBool::new(false),
            )
        });
        (result, output)
    }

    /// [`develop_synthetic`] without sparse repairs.
    fn run_bayer(
        samples: &[u16],
        meta: &NativeMetadata,
        gains: [f32; 3],
        trace: Option<&TracedExecutor<'_>>,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
    ) -> (Result<(), RawError>, Vec<f32>) {
        develop_synthetic(samples, meta, &[], gains, trace, cancel, cancel_context)
    }

    /// [`run_bayer`] through the sensor-site input: the native demosaic reads each site from
    /// `samples` through the normalization's per-site tables, and no float mosaic exists.
    fn run_sites(
        samples: &[u16],
        meta: &NativeMetadata,
        gains: [f32; 3],
        trace: Option<&TracedExecutor<'_>>,
        cancel: CancelCallback,
        cancel_context: *mut c_void,
    ) -> (Result<(), RawError>, Vec<f32>) {
        let n = samples.len();
        let mut output = vec![f32::NAN; n * 3];
        let lanes = trace.map_or(1, |trace| {
            development_lanes(n, trace.inner.worker_limit, true)
        });
        let sites = synthetic_normalization(samples, meta, &[], gains)
            .sensor_sites(&AtomicBool::new(false))
            .unwrap();
        let result = native_demosaic_sites(
            samples,
            &sites,
            &DemosaicShape::of(meta),
            &mut output,
            trace.map(|trace| {
                (
                    traced_execute as native_tiles::TileExecutor,
                    (trace as *const TracedExecutor<'_>).cast_mut().cast(),
                )
            }),
            cancel,
            cancel_context,
        )
        .and_then(|()| {
            highlights::finish_planes(
                &mut output,
                meta.width as usize,
                normalize::SENSOR_SCALE,
                &highlights::Rebuild::uniform(gains),
                lanes,
                &AtomicBool::new(false),
            )
        });
        (result, output)
    }

    /// An X-Trans mosaic with the same edges, ramps and noise as
    /// [`synthetic_bayer`], and a per-site black pattern.
    fn synthetic_xtrans(width: usize, height: usize) -> (Vec<u16>, NativeMetadata) {
        const XTRANS: [u8; 36] = [
            1, 1, 0, 1, 1, 2, 1, 1, 2, 1, 1, 0, 2, 0, 1, 0, 2, 1, 1, 1, 2, 1, 1, 0, 1, 1, 0, 1, 1,
            2, 0, 2, 1, 2, 0, 1,
        ];
        let mut meta = RawSource::blank_native();
        meta.channels = 1;
        meta.width = width as u32;
        meta.height = height as u32;
        meta.cfa_width = 6;
        meta.cfa_height = 6;
        meta.cfa[..36].copy_from_slice(&XTRANS);
        meta.black_cfa[..36].copy_from_slice(&XTRANS);
        meta.black_base = 64.0;
        meta.black_channels = [1.0, 2.0, 3.0, 0.0];
        meta.black_repeat_width = 2;
        meta.black_repeat_height = 2;
        meta.black_repeat[..4].copy_from_slice(&[0.0, 1.0, 2.0, 3.0]);
        meta.white = 16383.0;
        meta.rgb_cam = [
            1.6, -0.5, -0.1, 0.0, -0.2, 1.4, -0.2, 0.0, 0.0, -0.4, 1.4, 0.0,
        ];
        let mut state = 0x85eb_ca6b_u32 ^ (width * 17 + height) as u32;
        let samples = (0..width * height)
            .map(|index| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (x, y) = (index % width, index / width);
                let edge = if (x / 9 + y / 5) % 4 == 0 { 11000 } else { 900 };
                let ramp = (x * 5 + y * 3) % 3000;
                ((edge + ramp + (state >> 20) as usize) % 16384) as u16
            })
            .collect();
        (samples, meta)
    }

    fn bits_digest(values: &[f32]) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for value in values {
            hash.update(value.to_bits().to_le_bytes());
        }
        format!("{:x}", hash.finalize())
    }

    /// The complete developed planes of synthetic Bayer and X-Trans mosaics,
    /// serial and on the pool, keep their pinned bits. The digests were
    /// captured on Apple silicon; other architectures still compare serial
    /// against pooled.
    #[test]
    fn synthetic_developments_keep_their_pinned_bits() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        let cases = [
            synthetic_bayer(317, 221, [0, 1, 1, 2]),
            synthetic_bayer(1057, 883, [1, 2, 0, 1]),
            synthetic_xtrans(245, 251),
        ];
        let mut digests = Vec::new();
        for (samples, meta) in &cases {
            let (code, serial) = run_bayer(
                samples,
                meta,
                [1.7, 1.0, 1.3],
                None,
                cancelled,
                never_context,
            );
            assert_eq!(code, Ok(()));
            let trace = traced(&never, 0);
            let (code, pooled) = run_bayer(
                samples,
                meta,
                [1.7, 1.0, 1.3],
                Some(&trace),
                cancelled,
                never_context,
            );
            assert_eq!(code, Ok(()));
            assert_eq!(first_difference(&serial, &pooled), None);
            digests.push(bits_digest(&serial));
        }
        println!("{digests:?}");
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(
            digests,
            [
                "70f9f95e2b8133fa784c90f52a32126c3ad551bfb63050fb50e64b22e7505321",
                "037f92b7ab0d347e7616f73fc3538afbc86721f49b6fd2f7cc0f4f28b5892792",
                "b16c5ff2dff1ff3ab5d33b0849d5ca458ad7f19f1d3bfae64a33f573da694cbb",
            ]
        );
    }

    /// Neither demosaic limits a gained site above sensor white, so a red or blue channel keeps
    /// its sensor's whole range: a flat field below every ceiling develops to its gains exactly,
    /// and one at sensor white, where every channel is clipped, is rebuilt to a neutral at the
    /// largest ceiling. RCD reads an under-black site as zero outside its 9 px border band;
    /// Markesteijn keeps it.
    #[test]
    fn demosaics_keep_values_above_sensor_white() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        let gains = [2.0, 1.0, 1.5];
        let (width, height) = (64, 48);
        let n = width * height;
        let (_, mut bayer) = synthetic_bayer(width, height, [0, 1, 1, 2]);
        bayer.black_base = 64.0;
        bayer.black_channels = [0.0; 4];
        let (_, mut xtrans) = synthetic_xtrans(126, 126);
        xtrans.black_base = 64.0;
        xtrans.black_channels = [0.0; 4];
        xtrans.black_repeat_width = 0;
        xtrans.black_repeat_height = 0;
        let interior = |width: usize, height: usize, border: usize| {
            (border..height - border)
                .flat_map(move |y| (border..width - border).map(move |x| y * width + x))
        };

        for (meta, border) in [(&bayer, 9), (&xtrans, 12)] {
            let (width, height) = (meta.width as usize, meta.height as usize);
            let n = width * height;
            let sample = (64.0 + 0.9 * (meta.white - 64.0)).round();
            let level = (sample - 64.0) / (meta.white - 64.0);
            for (sample, expected) in [
                (sample, gains.map(|gain| gain * level)),
                (meta.white, [2.0; 3]),
            ] {
                let flat = vec![sample as u16; n];
                let (code, planes) = run_bayer(&flat, meta, gains, None, cancelled, never_context);
                assert_eq!(code, Ok(()));
                for index in interior(width, height, border) {
                    for (channel, expected) in expected.iter().enumerate() {
                        let value = planes[channel * n + index];
                        assert!(
                            (value - expected).abs() < 1e-3,
                            "{} px CFA {channel} at {index}: {value}, not {expected}",
                            meta.cfa_width
                        );
                    }
                }
            }
        }

        // Every site 64 codes under black clips to zero inside, stays negative
        // in the border band.
        let under = vec![0_u16; n];
        let (code, planes) = run_bayer(&under, &bayer, gains, None, cancelled, never_context);
        assert_eq!(code, Ok(()));
        for index in interior(width, height, 9) {
            for channel in 0..3 {
                assert_eq!(
                    planes[channel * n + index],
                    0.0,
                    "Bayer under black at {index}"
                );
            }
        }
        assert!(planes[0] < 0.0);

        let n = 126 * 126;
        let under = vec![0_u16; n];
        let (code, planes) = run_bayer(&under, &xtrans, gains, None, cancelled, never_context);
        assert_eq!(code, Ok(()));
        for index in interior(126, 126, 12) {
            for (channel, gain) in gains.iter().enumerate() {
                let expected = -64.0 / (xtrans.white - 64.0) * gain;
                let value = planes[channel * n + index];
                assert!(
                    (value - expected).abs() < 1e-4,
                    "X-Trans {channel} at {index}: {value}"
                );
            }
        }
    }

    fn first_difference(left: &[f32], right: &[f32]) -> Option<usize> {
        assert_eq!(left.len(), right.len());
        left.iter()
            .zip(right)
            .position(|(a, b)| a.to_bits() != b.to_bits())
    }

    #[test]
    #[slow]
    fn rcd_tile_jobs_match_the_serial_raster_bits() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        let cfas = [[0, 1, 1, 2], [1, 0, 2, 1], [2, 1, 1, 0], [1, 2, 0, 1]];
        // RCD tiles are 194 px with a 176 px stride. The sizes cover frames
        // below one tile, exactly one tile, a skipped 18 px final tile, a
        // 5 px final tile after a partial predecessor (357 = 2 x 176 + 5),
        // partial rows and columns, and rows of several chunks.
        for (index, &(width, height)) in [
            (10, 10),
            (17, 23),
            (18, 18),
            (40, 30),
            (193, 194),
            (194, 194),
            (195, 371),
            (370, 370),
            (357, 369),
            (371, 546),
            (547, 353),
            (1411, 353),
            (1057, 883),
            (2000, 1500),
        ]
        .iter()
        .enumerate()
        {
            let (samples, meta) = synthetic_bayer(width, height, cfas[index % 4]);
            for gains in [[1.7, 1.0, 1.3], [0.6, 1.0, 2.9]] {
                let (code, serial) =
                    run_bayer(&samples, &meta, gains, None, cancelled, never_context);
                assert_eq!(code, Ok(()), "serial {width}x{height}");
                for worker_limit in [1, 2, 4, 0] {
                    let trace = traced(&never, worker_limit);
                    let (code, pooled) = run_bayer(
                        &samples,
                        &meta,
                        gains,
                        Some(&trace),
                        cancelled,
                        never_context,
                    );
                    assert_eq!(code, Ok(()), "pooled {width}x{height}");
                    if let Some(at) = first_difference(&serial, &pooled) {
                        panic!(
                            "{width}x{height} at {worker_limit} workers differs at {at}: {:?} vs {:?}",
                            serial[at], pooled[at]
                        );
                    }
                    // RCD is the adapter's last executor call.
                    let jobs = trace.last_jobs.lock().unwrap().clone();
                    assert!(jobs.iter().all(|&runs| runs == 1), "{width}x{height}");
                    if width < 194 || height < 194 {
                        assert_eq!(jobs.len(), 1, "{width}x{height} has no full tile");
                    }
                    if (width, height) == (2000, 1500) {
                        // Eight full-height tile rows of two chunks; the
                        // final job also carries the partial bottom row.
                        assert_eq!(jobs.len(), 16);
                    }
                    // One development runs at most eight callbacks at once.
                    assert!(trace.peak.load(Ordering::Relaxed) <= 8);
                    assert!(!trace.off_pool.load(Ordering::Relaxed));
                }
            }
        }
    }

    #[test]
    #[slow]
    fn rcd_checks_cancellation_before_every_tile_and_stops_mid_frame() {
        struct CancelAt {
            calls: std::sync::atomic::AtomicUsize,
            first_cancel_call: usize,
        }
        extern "C" fn cancel_at(context: *mut c_void) -> c_int {
            // SAFETY: each native call is synchronous and receives this live state.
            let state = unsafe { &*context.cast::<CancelAt>() };
            c_int::from(state.calls.fetch_add(1, Ordering::Relaxed) >= state.first_cancel_call)
        }
        let (width, height) = (2400_usize, 1800_usize);
        let n = width * height;
        let tiles = width.div_ceil(176) * height.div_ceil(176);
        let (samples, meta) = synthetic_bayer(width, height, [0, 1, 1, 2]);
        let never = AtomicBool::new(false);
        let executor = traced(&never, 0);
        for pooled in [false, true] {
            let trace = pooled.then_some(&executor);
            // The adapter checks once before the demosaic. RCD checks before
            // each tile and once after its jobs join; the adapter once after it.
            let before_demosaic = 1;
            let full = CancelAt {
                calls: std::sync::atomic::AtomicUsize::new(0),
                first_cancel_call: usize::MAX,
            };
            let (code, _) = run_bayer(
                &samples,
                &meta,
                [1.2, 1.0, 1.4],
                trace,
                cancel_at,
                (&full as *const CancelAt).cast_mut().cast(),
            );
            assert_eq!(code, Ok(()));
            assert_eq!(
                full.calls.load(Ordering::Relaxed),
                before_demosaic + tiles + 2
            );

            let state = CancelAt {
                calls: std::sync::atomic::AtomicUsize::new(0),
                first_cancel_call: before_demosaic + 12,
            };
            let (code, output) = run_bayer(
                &samples,
                &meta,
                [1.2, 1.0, 1.4],
                trace,
                cancel_at,
                (&state as *const CancelAt).cast_mut().cast(),
            );
            assert_eq!(code, Err(RawError::Cancelled), "pooled {pooled}");
            // Only demosaic tiles write the planes before the border pass,
            // so samples no tile reached keep their NaN.
            let written = output[..n].iter().filter(|value| !value.is_nan()).count();
            assert!(written > 0, "cancelled before the demosaic started");
            assert!(
                written * 4 < n,
                "cancelled demosaic still wrote {written} of {n} red samples"
            );
            assert!(state.calls.load(Ordering::Relaxed) < before_demosaic + tiles);
        }
    }

    #[test]
    fn bayer_frames_below_the_border_minimum_fail_explicitly() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        for (width, height) in [(1, 1), (8, 8), (9, 40), (40, 9)] {
            let (samples, meta) = synthetic_bayer(width, height, [0, 1, 1, 2]);
            let executor = traced(&never, 0);
            for trace in [None, Some(&executor)] {
                let (code, output) =
                    run_bayer(&samples, &meta, [1.0; 3], trace, cancelled, never_context);
                assert!(
                    matches!(code.unwrap_err(), RawError::ResourceLimit(_)),
                    "{width}x{height}"
                );
                assert!(output.iter().all(|value| value.is_nan()));
            }
        }
    }

    #[test]
    fn rcd_job_faults_join_and_release_scratch() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        let (samples, meta) = synthetic_bayer(1057, 883, [1, 2, 0, 1]);
        let gains = [1.1, 1.0, 1.9];
        let (code, serial) = run_bayer(&samples, &meta, gains, None, cancelled, never_context);
        assert_eq!(code, Ok(()));
        for worker_limit in [1, 4] {
            // This frame is four RCD jobs: fault the first, and the final one, which the caller
            // runs before any other on the executor.
            for fault_job in [0, 3] {
                let faulting = TracedExecutor {
                    fault_job: Some(fault_job),
                    ..traced(&never, worker_limit)
                };
                let (code, _) = run_bayer(
                    &samples,
                    &meta,
                    gains,
                    Some(&faulting),
                    cancelled,
                    never_context,
                );
                assert!(matches!(code.unwrap_err(), RawError::Native(_)));
                assert_eq!(faulting.active.load(Ordering::Relaxed), 0);
            }
            // A complete run after the faults proves every job joined and
            // the next development starts clean.
            let executor = traced(&never, worker_limit);
            let (code, recovered) = run_bayer(
                &samples,
                &meta,
                gains,
                Some(&executor),
                cancelled,
                never_context,
            );
            assert_eq!(code, Ok(()));
            assert_eq!(first_difference(&serial, &recovered), None);
        }
    }

    /// Where two plane sets first differ, for a failure message: the channel, the site and both
    /// values' bits.
    fn difference_at(left: &[f32], right: &[f32], width: usize) -> Option<String> {
        let at = first_difference(left, right)?;
        let n = left.len() / 3;
        let (channel, site) = (at / n, at % n);
        Some(format!(
            "channel {channel} at ({}, {}): {:#010x} vs {:#010x}",
            site % width,
            site / width,
            left[at].to_bits(),
            right[at].to_bits()
        ))
    }

    /// [`synthetic_xtrans`] with its CFA, and the black calibration sites that follow it, shifted
    /// by `dy` rows and `dx` columns: one of the pattern's 36 phases.
    fn synthetic_xtrans_phase(
        width: usize,
        height: usize,
        dy: usize,
        dx: usize,
    ) -> (Vec<u16>, NativeMetadata) {
        let (samples, mut meta) = synthetic_xtrans(width, height);
        let base = meta.cfa;
        for y in 0..6 {
            for x in 0..6 {
                meta.cfa[y * 6 + x] = base[(y + dy) % 6 * 6 + (x + dx) % 6];
            }
        }
        meta.black_cfa = meta.cfa;
        (samples, meta)
    }

    /// A labelled synthetic mosaic, its native metadata and the gains to develop it at.
    type SensorSiteCase = (String, Vec<u16>, NativeMetadata, Vec<[f32; 3]>);

    /// The synthetic mosaics, each with its gains, that the sensor-site input is held to the float
    /// mosaic on: every Bayer CFA phase at the RCD tile edges of
    /// `rcd_tile_jobs_match_the_serial_raster_bits`, black repeat patterns that do and do not
    /// divide the CFA, X-Trans frames from the native minimum up and in all 36 phases of its
    /// pattern, gains that push red and blue far past sensor white or keep them under it, and mosaics entirely at sensor white and
    /// entirely under black.
    fn sensor_site_cases() -> Vec<SensorSiteCase> {
        let mut cases = Vec::new();
        let bayer_gains = vec![[1.7, 1.0, 1.3], [0.6, 1.0, 2.9], [4.0, 1.0, 3.5]];
        let cfas = [[0, 1, 1, 2], [1, 0, 2, 1], [2, 1, 1, 0], [1, 2, 0, 1]];
        for (index, (width, height)) in [
            (10, 10),
            (17, 23),
            (18, 18),
            (40, 30),
            (193, 194),
            (194, 194),
            (195, 371),
            (370, 370),
            (357, 369),
            (371, 546),
            (547, 353),
            (1411, 353),
            (1057, 883),
            (2000, 1500),
        ]
        .into_iter()
        .enumerate()
        {
            let cfa = cfas[index % 4];
            let (samples, meta) = synthetic_bayer(width, height, cfa);
            cases.push((
                format!("Bayer {width}x{height} {cfa:?}"),
                samples,
                meta,
                bayer_gains.clone(),
            ));
        }
        for (samples, meta, _, gains) in normalization_cases() {
            let label = format!(
                "{} {}x{} repeat {}x{}",
                if meta.cfa_width == 2 {
                    "Bayer"
                } else {
                    "X-Trans"
                },
                meta.width,
                meta.height,
                meta.black_repeat_width,
                meta.black_repeat_height
            );
            cases.push((label, samples, meta, vec![gains, [3.0, 1.0, 0.4]]));
        }
        let xtrans_gains = vec![
            [1.7, 1.0, 1.3],
            [2.1, 1.0, 0.8],
            [8.0, 1.0, 6.0],
            [0.3, 1.0, 0.4],
        ];
        for (width, height) in [
            (120, 120),
            (121, 221),
            (126, 126),
            (219, 219),
            (239, 347),
            (317, 315),
            (1003, 413),
            (1005, 413),
        ] {
            let (samples, meta) = synthetic_xtrans(width, height);
            cases.push((
                format!("X-Trans {width}x{height}"),
                samples,
                meta,
                xtrans_gains.clone(),
            ));
        }
        for dy in 0..6 {
            for dx in 0..6 {
                let (samples, meta) = synthetic_xtrans_phase(239, 347, dy, dx);
                cases.push((
                    format!("X-Trans 239x347 phase ({dy}, {dx})"),
                    samples,
                    meta,
                    vec![[1.7, 1.0, 1.3], [8.0, 1.0, 6.0]],
                ));
            }
        }
        // The mosaics of `demosaics_keep_values_above_sensor_white`: every site at sensor white, and every site 64 codes under
        // black.
        let (_, mut bayer) = synthetic_bayer(64, 48, [0, 1, 1, 2]);
        bayer.black_channels = [0.0; 4];
        let (_, mut xtrans) = synthetic_xtrans(126, 126);
        xtrans.black_channels = [0.0; 4];
        xtrans.black_repeat_width = 0;
        xtrans.black_repeat_height = 0;
        for meta in [bayer, xtrans] {
            let n = (meta.width * meta.height) as usize;
            for (level, value) in [("white", meta.white as u16), ("under black", 0)] {
                cases.push((
                    format!("{}x{} at {level}", meta.width, meta.height),
                    vec![value; n],
                    meta.clone(),
                    vec![[2.0, 1.0, 1.5], [32.0, 1.0, 32.0]],
                ));
            }
        }
        cases
    }

    /// The sensor-site input develops every synthetic case to the float mosaic's planes bit for
    /// bit, border band included, serial and on the pool at one worker and at the pool's width,
    /// each tile job once and never more than eight at once.
    #[test]
    #[slow]
    fn sensor_sites_develop_the_float_mosaic_bits() {
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        for (label, samples, meta, gains) in sensor_site_cases() {
            let width = meta.width as usize;
            for gains in gains {
                let (code, float) =
                    run_bayer(&samples, &meta, gains, None, cancelled, never_context);
                assert_eq!(code, Ok(()), "{label} float mosaic at {gains:?}");
                let (code, sites) =
                    run_sites(&samples, &meta, gains, None, cancelled, never_context);
                assert_eq!(code, Ok(()), "{label} sensor sites at {gains:?}");
                if let Some(at) = difference_at(&float, &sites, width) {
                    panic!("{label} at {gains:?}: sensor sites differ, {at}");
                }
                for worker_limit in [1, 0] {
                    let trace = traced(&never, worker_limit);
                    let (code, pooled) = run_sites(
                        &samples,
                        &meta,
                        gains,
                        Some(&trace),
                        cancelled,
                        never_context,
                    );
                    assert_eq!(code, Ok(()), "{label} pooled sensor sites");
                    if let Some(at) = difference_at(&float, &pooled, width) {
                        panic!("{label} at {gains:?}, {worker_limit} workers: {at}");
                    }
                    let jobs = trace.last_jobs.lock().unwrap().clone();
                    assert!(jobs.iter().all(|&runs| runs == 1), "{label}");
                    assert!(trace.peak.load(Ordering::Relaxed) <= 8);
                    assert!(!trace.off_pool.load(Ordering::Relaxed));
                }
            }
        }
    }

    /// One synthetic development through either input: [`run_bayer`] or [`run_sites`].
    type SyntheticRun = fn(
        &[u16],
        &NativeMetadata,
        [f32; 3],
        Option<&TracedExecutor<'_>>,
        CancelCallback,
        *mut c_void,
    ) -> (Result<(), RawError>, Vec<f32>);

    /// The sensor-site input checks cancellation exactly where the float mosaic's does (before
    /// the demosaic, before every tile and after it) and stops a frame part way; it fails below
    /// the native geometry minimums and when a tile job fails as the float mosaic does, and a
    /// development after a failure gives the same bits.
    #[test]
    #[slow]
    fn sensor_sites_cancel_and_fail_as_the_float_mosaic_does() {
        struct CancelAt {
            calls: std::sync::atomic::AtomicUsize,
            first_cancel_call: usize,
        }
        extern "C" fn cancel_at(context: *mut c_void) -> c_int {
            // SAFETY: each native call is synchronous and receives this live state.
            let state = unsafe { &*context.cast::<CancelAt>() };
            c_int::from(state.calls.fetch_add(1, Ordering::Relaxed) >= state.first_cancel_call)
        }
        let never = AtomicBool::new(false);
        let never_context = (&never as *const AtomicBool).cast_mut().cast();
        let inputs: [(&str, SyntheticRun); 2] =
            [("float mosaic", run_bayer), ("sensor sites", run_sites)];
        let gains = [1.2, 1.0, 1.4];
        for (samples, meta) in [
            synthetic_bayer(2400, 1800, [0, 1, 1, 2]),
            synthetic_xtrans(1203, 877),
        ] {
            let n = samples.len();
            let executor = traced(&never, 0);
            for trace in [None, Some(&executor)] {
                let calls = inputs.map(|(name, run)| {
                    let full = CancelAt {
                        calls: std::sync::atomic::AtomicUsize::new(0),
                        first_cancel_call: usize::MAX,
                    };
                    let (code, _) = run(
                        &samples,
                        &meta,
                        gains,
                        trace,
                        cancel_at,
                        (&full as *const CancelAt).cast_mut().cast(),
                    );
                    assert_eq!(code, Ok(()), "{name}");
                    full.calls.load(Ordering::Relaxed)
                });
                assert_eq!(calls[0], calls[1], "cancellation checks differ");
                if meta.cfa_width == 2 {
                    // Once before the demosaic, before each tile, after the jobs join and after
                    // the demosaic.
                    assert_eq!(
                        calls[1],
                        1 + 2400_usize.div_ceil(176) * 1800_usize.div_ceil(176) + 2
                    );
                }
                let state = CancelAt {
                    calls: std::sync::atomic::AtomicUsize::new(0),
                    first_cancel_call: 13,
                };
                let (code, output) = run_sites(
                    &samples,
                    &meta,
                    gains,
                    trace,
                    cancel_at,
                    (&state as *const CancelAt).cast_mut().cast(),
                );
                assert_eq!(code, Err(RawError::Cancelled));
                let written = output[..n].iter().filter(|value| !value.is_nan()).count();
                assert!(
                    written > 0 && written * 2 < n,
                    "{written} of {n} red samples"
                );
                assert!(state.calls.load(Ordering::Relaxed) < calls[1]);
            }
        }
        for (samples, meta) in [
            synthetic_bayer(9, 40, [0, 1, 1, 2]),
            synthetic_bayer(40, 9, [1, 0, 2, 1]),
            synthetic_xtrans(119, 413),
            synthetic_xtrans(413, 119),
        ] {
            let executor = traced(&never, 0);
            for trace in [None, Some(&executor)] {
                for (name, run) in inputs {
                    let (code, output) =
                        run(&samples, &meta, [1.0; 3], trace, cancelled, never_context);
                    assert!(
                        matches!(code.unwrap_err(), RawError::ResourceLimit(_)),
                        "{name} {}x{}",
                        meta.width,
                        meta.height
                    );
                    assert!(output.iter().all(|value| value.is_nan()));
                }
            }
        }
        for (samples, meta) in [
            synthetic_bayer(1057, 883, [1, 2, 0, 1]),
            synthetic_xtrans(1203, 877),
        ] {
            let (code, serial) = run_bayer(&samples, &meta, gains, None, cancelled, never_context);
            assert_eq!(code, Ok(()));
            let counted = traced(&never, 0);
            let (code, _) = run_sites(
                &samples,
                &meta,
                gains,
                Some(&counted),
                cancelled,
                never_context,
            );
            assert_eq!(code, Ok(()));
            let jobs = counted.last_jobs.lock().unwrap().len();
            assert!(jobs > 1);
            for worker_limit in [1, 4] {
                for fault_job in [0, jobs - 1] {
                    let faulting = TracedExecutor {
                        fault_job: Some(fault_job),
                        ..traced(&never, worker_limit)
                    };
                    let (code, _) = run_sites(
                        &samples,
                        &meta,
                        gains,
                        Some(&faulting),
                        cancelled,
                        never_context,
                    );
                    assert!(matches!(code.unwrap_err(), RawError::Native(_)));
                    assert_eq!(faulting.active.load(Ordering::Relaxed), 0);
                }
                let executor = traced(&never, worker_limit);
                let (code, recovered) = run_sites(
                    &samples,
                    &meta,
                    gains,
                    Some(&executor),
                    cancelled,
                    never_context,
                );
                assert_eq!(code, Ok(()));
                assert_eq!(first_difference(&serial, &recovered), None);
            }
        }
    }

    /// A development reads the sensor sites, with no float mosaic, unless its sensor stage
    /// rewrites the normalized values, here with sparse repairs. Its diagnostics show the float
    /// mosaic's 4 bytes a site gone from what it holds through the demosaic, less the per-site
    /// tables it holds instead, and its planes are the float mosaic's, bit for bit.
    #[test]
    #[slow]
    fn developments_drop_the_float_mosaic_unless_the_sensor_stage_rewrites_it() {
        let cancel = AtomicBool::new(false);
        let gains = [1.7, 1.0, 1.3];
        let develop = |raw: &RawSource, float_mosaic: bool, executor: bool| {
            let mut diagnostics = DevelopDiagnostics::default();
            let image = develop_with(
                raw,
                gains,
                &cancel,
                DevelopOptions {
                    executor,
                    diagnostics: Some(&mut diagnostics),
                    float_mosaic,
                    ..Default::default()
                },
            )
            .unwrap();
            (image.data, diagnostics)
        };
        for (samples, meta) in [
            synthetic_bayer(1057, 883, [1, 2, 0, 1]),
            synthetic_xtrans(1203, 877),
        ] {
            let n = samples.len();
            let width = meta.width as usize;
            let mut raw = layout_tests::mosaic_source(samples, &meta);
            assert_eq!(DemosaicInput::of(&raw), DemosaicInput::SensorSites);
            let mut unrepaired = Vec::new();
            for executor in [false, true] {
                let (sites, read_sites) = develop(&raw, false, executor);
                let (float, read_float) = develop(&raw, true, executor);
                if let Some(at) = difference_at(&float, &sites, width) {
                    panic!("{width}-wide development differs: {at}");
                }
                assert_eq!(read_sites.input, Some(DemosaicInput::SensorSites));
                assert_eq!(read_float.input, Some(DemosaicInput::FloatMosaic));
                assert_eq!(read_sites.float_mosaic_bytes, 0);
                assert_eq!(read_float.float_mosaic_bytes, 4 * n);
                assert_eq!(read_float.demosaic_bytes, (4 + 12) * n);
                let tables = read_sites.demosaic_bytes - 12 * n;
                assert!(tables > 0 && tables < 16 * 1024, "{tables} table bytes");
                assert_eq!(
                    read_float.demosaic_bytes - read_sites.demosaic_bytes,
                    4 * n - tables
                );
                unrepaired = sites;
            }
            // The public development takes the same input.
            let public = raw.develop(gains, &cancel).unwrap();
            assert_eq!(first_difference(&public.data, &unrepaired), None);
            for float_mosaic in [false, true] {
                let options = DevelopOptions {
                    float_mosaic,
                    ..Default::default()
                };
                assert!(matches!(
                    develop_with(&raw, gains, &AtomicBool::new(true), options),
                    Err(RawError::Cancelled)
                ));
            }
            // Sparse repairs keep the float mosaic, which carries them.
            raw.mosaic_corrections = Arc::new(
                [1000, n / 2, n - 7]
                    .map(|index| MosaicCorrection {
                        index: index as u32,
                        value: 0,
                    })
                    .to_vec(),
            );
            assert_eq!(DemosaicInput::of(&raw), DemosaicInput::FloatMosaic);
            let (repaired, read) = develop(&raw, false, true);
            assert_eq!(read.input, Some(DemosaicInput::FloatMosaic));
            assert_eq!(read.float_mosaic_bytes, 4 * n);
            assert_eq!(
                first_difference(&repaired, &develop(&raw, true, true).0),
                None
            );
            assert!(first_difference(&repaired, &unrepaired).is_some());
        }
    }

    /// Every file in the directories `LUXFORGE_RAW_SAMPLE_DIRS` lists (a path list; each file
    /// once, whatever its name; dot files and JSON, text and image side files skipped) that the
    /// catalog decodes is developed at its as-shot gains and at the qualifier's perturbed white
    /// balance through the input its development takes and through a forced float mosaic, and
    /// the planes must be identical bit for bit. A row per file gives its path, layout, input
    /// and outcome; a file the catalog refuses is listed as refused, not failed. Where the
    /// [evidence manifest](../../fixtures/modern-camera-evidence.json) records the source, the
    /// complete development's hash (DNG corrections after the demosaic included) is compared
    /// with it too, and reported. Run in release:
    ///
    /// ```text
    /// LUXFORGE_RAW_SAMPLE_DIRS=/path/to/selection:/path/to/popular:/path/to/owner/raw \
    ///   cargo test --release -p luxforge-raw --locked --lib sensor_sites_match_the_float_mosaic \
    ///   -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "authentic sensor-site exactness over local sample directories"]
    fn sensor_sites_match_the_float_mosaic_on_every_local_sample() {
        use sha2::{Digest, Sha256};
        let dirs = std::env::var_os("LUXFORGE_RAW_SAMPLE_DIRS").expect("LUXFORGE_RAW_SAMPLE_DIRS");
        let evidence: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/modern-camera-evidence.json"
            ))
            .expect("evidence manifest"),
        )
        .expect("evidence JSON");
        let entries = evidence["entries"].as_array().expect("evidence entries");
        let mut files = Vec::new();
        for dir in std::env::split_paths(&dirs) {
            let mut listed: Vec<_> = std::fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
                .map(|entry| entry.expect("directory entry").path())
                .filter(|path| {
                    let skipped = path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                        || path.extension().is_some_and(|ext| {
                            ["json", "txt", "md", "xmp", "jpg", "jpeg", "csv"]
                                .contains(&ext.to_string_lossy().to_ascii_lowercase().as_str())
                        });
                    !skipped && std::fs::metadata(path).is_ok_and(|m| m.is_file())
                })
                .collect();
            listed.sort();
            files.extend(listed);
        }
        let cancel = AtomicBool::new(false);
        let mut seen = std::collections::HashSet::new();
        let mut counts: std::collections::BTreeMap<(String, String), usize> =
            std::collections::BTreeMap::new();
        let (mut refused, mut differing, mut evidence_rows) = (Vec::new(), Vec::new(), Vec::new());
        println!("path\tlayout\tinput\tas-shot\tperturbed\tevidence");
        for path in files {
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let source = format!("{:x}", Sha256::digest(&bytes));
            if !seen.insert(source.clone()) {
                continue;
            }
            let name = path.display().to_string();
            let raw = match RawSource::decode(&bytes[..], &cancel) {
                Ok(raw) => raw,
                Err(error) => {
                    println!("{name}\t-\t-\trefused: {error}\t-\t-");
                    refused.push(name);
                    continue;
                }
            };
            drop(bytes);
            let m = &raw.metadata;
            let layout = match (m.layout, m.cfa_width) {
                (RawLayout::Mosaic, 2) => "Bayer",
                (RawLayout::Mosaic, 6) => "X-Trans",
                (RawLayout::Mosaic, _) => "other CFA",
                (RawLayout::LinearRgb, _) => "linear RGB",
                (RawLayout::Monochrome, _) => "monochrome",
            };
            let input = if m.layout == RawLayout::Mosaic {
                match DemosaicInput::of(&raw) {
                    DemosaicInput::SensorSites => "sensor sites",
                    DemosaicInput::FloatMosaic => "float mosaic",
                }
            } else {
                "direct"
            };
            *counts
                .entry((layout.to_owned(), input.to_owned()))
                .or_default() += 1;
            let gains = m.as_shot_gains;
            let perturbed = if m.layout == RawLayout::Monochrome {
                [1.0; 3]
            } else {
                [
                    (gains[0] * 1.05).min(32.0),
                    1.0,
                    (gains[2] * 0.95).max(f32::MIN_POSITIVE),
                ]
            };
            let recorded = entries
                .iter()
                .find(|entry| entry["source_sha256"] == source.as_str());
            let mut outcomes = Vec::new();
            let mut hashes = Vec::new();
            for gains in [gains, perturbed] {
                let mut read = DevelopDiagnostics::default();
                let chosen = develop_with(
                    &raw,
                    gains,
                    &cancel,
                    DevelopOptions {
                        diagnostics: Some(&mut read),
                        ..Default::default()
                    },
                );
                let mut read_float = DevelopDiagnostics::default();
                let float = develop_with(
                    &raw,
                    gains,
                    &cancel,
                    DevelopOptions {
                        diagnostics: Some(&mut read_float),
                        float_mosaic: true,
                        ..Default::default()
                    },
                );
                let outcome = match (chosen, float) {
                    (Ok(mut chosen), Ok(float)) => {
                        match difference_at(&chosen.data, &float.data, m.sensor_width as usize) {
                            Some(at) => format!("DIFFERS: {at}"),
                            None => {
                                drop(float);
                                if let Some(correction) = &raw.dng_correction {
                                    correction.apply(&mut chosen, &cancel).unwrap();
                                }
                                hashes.push(bits_digest(&chosen.data));
                                let peak = if read.input.is_some() {
                                    format!(
                                        "; held through the demosaic {} B, {} B with a float \
                                         mosaic of {} B",
                                        read.demosaic_bytes,
                                        read_float.demosaic_bytes,
                                        read_float.float_mosaic_bytes
                                    )
                                } else {
                                    String::new()
                                };
                                format!("identical{peak}")
                            }
                        }
                    }
                    (Err(chosen), Err(float)) if chosen == float => {
                        format!("both refused: {chosen}")
                    }
                    (chosen, float) => format!(
                        "DIFFERS: {:?} vs {:?}",
                        chosen.map(|_| ()),
                        float.map(|_| ())
                    ),
                };
                outcomes.push(outcome);
            }
            let evidence = match recorded {
                None => "not recorded".to_owned(),
                Some(entry) if hashes.len() == 2 => {
                    let frozen = [
                        &entry["as_shot"]["sha256"],
                        &entry["perturbed_wb"]["sha256"],
                    ];
                    if frozen
                        .iter()
                        .zip(&hashes)
                        .all(|(frozen, hash)| *frozen == hash.as_str())
                    {
                        "matches".to_owned()
                    } else {
                        evidence_rows.push(name.clone());
                        format!("MISMATCH (recorded {frozen:?}, developed {hashes:?})")
                    }
                }
                Some(_) => "not compared".to_owned(),
            };
            if outcomes
                .iter()
                .any(|outcome| outcome.starts_with("DIFFERS"))
            {
                differing.push(name.clone());
            }
            println!(
                "{name}\t{layout}\t{input}\t{}\t{}\t{evidence}",
                outcomes[0], outcomes[1]
            );
        }
        println!(
            "summary: {counts:?}; refused {}: {refused:?}",
            refused.len()
        );
        println!("evidence mismatches: {evidence_rows:?}");
        assert!(
            differing.is_empty(),
            "sensor sites differ from the float mosaic on {differing:?}"
        );
    }

    #[test]
    #[ignore = "authentic owner mosaic qualification; run separately from timing for each source"]
    fn bayer_owner_mosaic_and_rgb_oracle() {
        use sha2::{Digest, Sha256};
        let owner = std::env::var("LUXFORGE_RAW_OWNER_DIR").expect("owner RAW fixture directory");
        let name =
            std::env::var("LUXFORGE_RAW_PROFILE_SOURCE").expect("one source name per process");
        let (expected_hash, expected_mode, expected_dimensions) = match name.as_str() {
            "nikon_z6.NEF" => (
                "e4db4e1f152110da0a3feb77a4b666c9de4e005509c4c443d15a2d8071bd49fb",
                RawMode::from_id("NikonZ6Lossless14").unwrap(),
                (6064, 4040),
            ),
            "mavic_air_2s.DNG" => (
                "aab79ce1795a7dd5f1c2e52ec7bd07345cb9bda0262d1d5aa3701db212b09e1d",
                RawMode::from_id("DjiAir2sDng16").unwrap(),
                (5568, 3648),
            ),
            _ => panic!("unsupported owner Bayer source: {name}"),
        };
        let bytes = std::fs::read(format!("{owner}/{name}")).expect("read authentic owner source");
        let source_hash = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(
            source_hash, expected_hash,
            "owner fixture manifest hash changed"
        );
        let cancel = AtomicBool::new(false);
        let raw = RawSource::decode(Arc::from(bytes), &cancel).expect("decode owner Bayer source");
        assert_eq!(raw.metadata.mode, expected_mode);
        assert_eq!(
            (raw.metadata.sensor_width, raw.metadata.sensor_height),
            expected_dimensions
        );
        assert_eq!(raw.metadata.cfa_width, 2);
        let gains = raw.metadata.as_shot_gains;
        let serial_mosaic = raw.normalization(gains).run(1, &cancel).unwrap();
        let pooled_mosaic = raw
            .normalization(gains)
            .run(rayon::current_num_threads(), &cancel)
            .unwrap();
        assert_eq!(
            first_difference(&serial_mosaic, &pooled_mosaic),
            None,
            "complete normalized mosaic differs for {name}"
        );
        drop((serial_mosaic, pooled_mosaic));
        // Every pass in order on the caller, without the executor.
        let serial_output = develop_with(&raw, gains, &cancel, in_order()).unwrap().data;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let mut hash = Sha256::new();
            for value in &serial_output {
                hash.update(value.to_bits().to_le_bytes());
            }
            // The serial in-order development's pinned digest, captured on the
            // owner's M4 Mac. Other architectures still run the complete
            // serial/pooled comparisons without claiming bit parity.
            let expected = if name == "nikon_z6.NEF" {
                "4de12f86889bada90d30728c4eb3d4f7ed0b0b4a2b553c8a0116a82e800fb2de"
            } else {
                "b3f997233b48ec6763e4d3d34ba506c81a41db7dbb791f778961b6b187b09389"
            };
            assert_eq!(format!("{:x}", hash.finalize()), expected);
        }
        for workers in [1, 2, 4, 0] {
            let pooled = develop_with(&raw, gains, &cancel, on_executor(workers)).unwrap();
            if let Some(at) = first_difference(&serial_output, &pooled.data) {
                panic!("{name} RGB differs at {workers} workers, index {at}");
            }
        }
        drop(serial_output);
        let adjusted = [gains[0] * 1.15, 1.0, gains[2] * 0.85];
        let adjusted_serial = develop_with(&raw, adjusted, &cancel, in_order())
            .unwrap()
            .data;
        let pooled = develop_with(&raw, adjusted, &cancel, on_executor(0)).unwrap();
        assert_eq!(
            first_difference(&adjusted_serial, &pooled.data),
            None,
            "{name} changed-WB RGB differs"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "opt-in owner Mac release profile; coordinate an idle build/test window first"]
    fn bayer_normalization_release_abba_profile() {
        use sha2::{Digest, Sha256};
        use std::{fs, io::Write, process::Command, time::Instant};

        #[derive(Clone, Copy)]
        struct Observation {
            wall_ns: u128,
            cpu_ns: u128,
            normalization_ns: u64,
            demosaic_ns: u64,
        }

        fn usage() -> libc::rusage {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
            // SAFETY: getrusage initializes the rusage record on success.
            assert_eq!(
                unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
                0
            );
            unsafe { usage.assume_init() }
        }

        fn cpu_ns(usage: &libc::rusage) -> u128 {
            let user = usage.ru_utime.tv_sec as u128 * 1_000_000_000
                + usage.ru_utime.tv_usec as u128 * 1_000;
            let system = usage.ru_stime.tv_sec as u128 * 1_000_000_000
                + usage.ru_stime.tv_usec as u128 * 1_000;
            user + system
        }

        fn peak_rss_bytes(usage: &libc::rusage) -> u64 {
            let rss = usage.ru_maxrss.max(0) as u64;
            if cfg!(target_os = "macos") {
                rss
            } else {
                rss * 1024
            }
        }

        fn host_output(command: &str, args: &[&str]) -> String {
            Command::new(command)
                .args(args)
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| {
                    String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .replace(',', ";")
                })
                .unwrap_or_else(|| "unavailable".into())
        }

        fn run_once(
            raw: &RawSource,
            gains: [f32; 3],
            cancel: &AtomicBool,
            use_executor: bool,
            oracle: &[f32],
        ) -> Observation {
            let mut diagnostics = DevelopDiagnostics::default();
            let before_cpu = usage();
            let start = Instant::now();
            let image = develop_with(
                raw,
                gains,
                cancel,
                DevelopOptions {
                    executor: use_executor,
                    diagnostics: Some(&mut diagnostics),
                    ..Default::default()
                },
            )
            .unwrap();
            let wall_ns = start.elapsed().as_nanos();
            let after_cpu = usage();
            let observed_cpu = cpu_ns(&after_cpu).saturating_sub(cpu_ns(&before_cpu));
            assert_eq!(image.data.len(), oracle.len());
            if let Some(index) = image
                .data
                .iter()
                .zip(oracle)
                .position(|(actual, expected)| actual.to_bits() != expected.to_bits())
            {
                panic!(
                    "full RGB differs at {index}: {:?} vs {:?}",
                    image.data[index].to_bits(),
                    oracle[index].to_bits()
                );
            }
            Observation {
                wall_ns,
                cpu_ns: observed_cpu,
                normalization_ns: diagnostics.normalization_ns,
                demosaic_ns: diagnostics.demosaic_ns,
            }
        }

        let owner = std::env::var("LUXFORGE_RAW_OWNER_DIR").expect("owner RAW fixture directory");
        let output_path =
            std::env::var("LUXFORGE_RAW_TIMING_OUTPUT").expect("explicit profile CSV path");
        let name = std::env::var("LUXFORGE_RAW_PROFILE_SOURCE")
            .expect("run one owner source per fresh profile process");
        let expected = match name.as_str() {
            "nikon_z6.NEF" => "e4db4e1f152110da0a3feb77a4b666c9de4e005509c4c443d15a2d8071bd49fb",
            "mavic_air_2s.DNG" => {
                "aab79ce1795a7dd5f1c2e52ec7bd07345cb9bda0262d1d5aa3701db212b09e1d"
            }
            _ => panic!("unsupported owner Bayer source: {name}"),
        };
        let mut file = fs::File::create(output_path).expect("create profile CSV");
        writeln!(file, "source,variant,iteration,wall_ns,process_cpu_ns,normalization_ns,demosaic_ns,max_admitted_callbacks,worker_limit,normalizer_extra_scratch_bytes,shared_admission_slot_limit,load_start,arch").unwrap();
        let max_admitted_callbacks = rayon::current_num_threads().min(8);
        let cpu_model = host_output("uname", &["-m"]);
        for (name, expected_hash) in [(name.as_str(), expected)] {
            let path = format!("{owner}/{name}");
            let bytes = fs::read(&path).expect("read authentic RAW original");
            assert_eq!(
                format!("{:x}", Sha256::digest(&bytes)),
                expected_hash,
                "fixture changed"
            );
            let cancel = AtomicBool::new(false);
            let raw =
                RawSource::decode(Arc::from(bytes), &cancel).expect("decode authentic Bayer RAW");
            let gains = raw.metadata.as_shot_gains;
            assert_eq!(raw.metadata.cfa_width, 2, "profile input must be Bayer");
            assert_eq!(
                raw.metadata.mode,
                if name == "nikon_z6.NEF" {
                    RawMode::from_id("NikonZ6Lossless14").unwrap()
                } else {
                    RawMode::from_id("DjiAir2sDng16").unwrap()
                }
            );
            assert_eq!(
                (raw.metadata.sensor_width, raw.metadata.sensor_height),
                if name == "nikon_z6.NEF" {
                    (6064, 4040)
                } else {
                    (5568, 3648)
                }
            );
            let rows = raw.mosaic.len() / raw.metadata.sensor_width as usize;
            let callback_cap = max_admitted_callbacks.min(rows.div_ceil(16));
            let oracle = develop_with(&raw, gains, &cancel, in_order())
                .expect("serial RGB oracle")
                .data;
            // Warm both paths before starting the ABBA observations.
            let _ = run_once(&raw, gains, &cancel, false, &oracle);
            let _ = run_once(&raw, gains, &cancel, true, &oracle);
            let load_start = host_output("uptime", &[]);
            let mut serial = Vec::with_capacity(30);
            let mut parallel = Vec::with_capacity(30);
            for pair in 0..15 {
                for (order, use_executor) in [false, true, true, false].into_iter().enumerate() {
                    let observation = run_once(&raw, gains, &cancel, use_executor, &oracle);
                    if use_executor {
                        parallel.push(observation);
                    } else {
                        serial.push(observation);
                    }
                    writeln!(
                        file,
                        "{name},{},{},{},{},{},{},{callback_cap},0,0,8,\"{load_start}\",\"{cpu_model}\"",
                        if use_executor { "parallel" } else { "serial" },
                        pair * 4 + order,
                        observation.wall_ns,
                        observation.cpu_ns,
                        observation.normalization_ns,
                        observation.demosaic_ns,
                    )
                    .unwrap();
                }
                file.flush().unwrap();
            }
            let load_end = host_output("uptime", &[]);
            for (variant, observations) in [("serial", &serial), ("parallel", &parallel)] {
                // Nanosecond counts well below 2^53, so each is exact as an f64.
                let ns = |field: fn(&Observation) -> u128| {
                    luxforge_testbase::Distribution::of(
                        observations.iter().map(|v| field(v) as f64),
                    )
                    .expect("thirty observations")
                };
                let wall = ns(|v| v.wall_ns);
                let cpu = ns(|v| v.cpu_ns);
                let norm = ns(|v| v.normalization_ns as u128);
                let demosaic = ns(|v| v.demosaic_ns as u128);
                writeln!(file, "# summary source={name}; variant={variant}; n=30; wall_p50_p95_ns={:.0}/{:.0}; process_cpu_p50_p95_ns={:.0}/{:.0}; normalization_p50_p95_ns={:.0}/{:.0}; demosaic_p50_p95_ns={:.0}/{:.0}", wall.p50, wall.p95, cpu.p50, cpu.p95, norm.p50, norm.p95, demosaic.p50, demosaic.p95).unwrap();
            }
            let final_usage = usage();
            writeln!(file, "# scope source={name}; mode={:?}; dimensions={}x{}; source_sha256={expected_hash}; host_cpu=Apple M4 Pro 14-core (owner host); arch={cpu_model}; load_start={load_start}; load_end={load_end}; max_admitted_callbacks={callback_cap}; shared_admission_slot_limit=8; normalizer_extra_scratch_bytes=0; process_high_water_rss_bytes_with_serial_oracle_held={}; retained mosaic development includes normalization, demosaic, output plane allocation and final divide; excludes file read/decode, correction warp, GPU and presentation; exact RGB bit comparison is outside each call timer; no build/test is scheduled alongside the profile; other process CPU is not separately sampled", raw.metadata.mode, raw.metadata.sensor_width, raw.metadata.sensor_height, peak_rss_bytes(&final_usage)).unwrap();
            file.flush().unwrap();
        }
    }

    /// One owner RAW's production development, timed in two parts per observation: the
    /// retained-mosaic development, then its DNG stage-3 corrections, if its profile has any. File
    /// read and decode, the digest of the corrected planes (which must not change between
    /// observations) and drop are outside both clocks. One warm-up observation is discarded. A
    /// measurement, not a gate:
    ///
    /// ```text
    /// LUXFORGE_RAW_OWNER_DIR=/path/to/owner/raw LUXFORGE_RAW_PROFILE_SOURCE=mavic_air_2s.DNG \
    ///   [LUXFORGE_RAW_SAMPLES=30] cargo test --release -p luxforge-raw --locked --lib -- \
    ///   --ignored --exact tests::owner_development_timing --nocapture
    /// ```
    #[test]
    #[ignore = "a measurement, not a gate; run alone in release"]
    fn owner_development_timing() {
        use sha2::{Digest, Sha256};
        use std::time::Instant;
        let owner = std::env::var("LUXFORGE_RAW_OWNER_DIR").expect("owner RAW fixture directory");
        let name = std::env::var("LUXFORGE_RAW_PROFILE_SOURCE").expect("one owner source name");
        let samples: usize = std::env::var("LUXFORGE_RAW_SAMPLES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(30);
        let cancel = AtomicBool::new(false);
        let bytes = std::fs::read(format!("{owner}/{name}")).expect("read owner RAW");
        let raw = RawSource::decode(Arc::from(bytes), &cancel).expect("decode owner RAW");
        let gains = raw.metadata.as_shot_gains;
        let (mut develop, mut correct, mut digest) = (Vec::new(), Vec::new(), None);
        for trial in 0..=samples {
            let start = Instant::now();
            let mut image = develop_with(&raw, gains, &cancel, Default::default()).unwrap();
            let develop_ms = start.elapsed().as_secs_f64() * 1000.0;
            let start = Instant::now();
            if let Some(correction) = &raw.dng_correction {
                correction.apply(&mut image, &cancel).unwrap();
            }
            let correct_ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut hash = Sha256::new();
            for value in &image.data {
                hash.update(value.to_bits().to_le_bytes());
            }
            let hash = format!("{:x}", hash.finalize());
            assert_eq!(digest.get_or_insert_with(|| hash.clone()), &hash);
            if trial > 0 {
                develop.push(develop_ms);
                correct.push(correct_ms);
            }
        }
        let summary = |values: Vec<f64>| {
            let distribution = luxforge_testbase::Distribution::of(values).expect("samples >= 1");
            [distribution.p50, distribution.p95]
        };
        println!(
            "{}",
            serde_json::json!({
                "source": name,
                "samples": samples,
                "workers": rayon::current_num_threads(),
                "develop_p50_p95_ms": summary(develop),
                "correction_p50_p95_ms": raw.dng_correction.is_some().then(|| summary(correct)),
                "corrected_planes_sha256": digest,
            })
        );
    }

    #[test]
    fn absent_or_singular_camera_response_is_not_render_support() {
        assert!(matches!(
            validate_camera_response(&[[0.0; 3]; 4]),
            Err(RawError::MissingCalibration(_))
        ));
        assert!(validate_camera_response(&[[1.0; 3], [1.0; 3], [1.0; 3], [0.0; 3]]).is_err());
        let mut matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0; 3]];
        assert!(validate_camera_response(&matrix).is_ok());
        matrix[0][0] = f32::NAN;
        assert!(validate_camera_response(&matrix).is_err());
    }

    #[test]
    fn libraw_inset_absence_is_distinct_from_malformed_rectangles() {
        let mut native = RawSource::blank_native();
        native.channels = 1;
        native.inset_width = 0;
        native.inset_height = 0;
        assert_eq!(libraw_inset(&native, 100, 80).unwrap(), None);

        native.inset_x = 65_535;
        native.inset_y = 65_535;
        native.inset_width = 6000;
        native.inset_height = 4000;
        assert_eq!(libraw_inset(&native, 100, 80).unwrap(), None);

        native.inset_x = 0;
        native.inset_y = 0;
        native.inset_width = 99;
        native.inset_height = 0;
        assert!(matches!(
            libraw_inset(&native, 100, 80),
            Err(RawError::InvalidInput("crop outside sensor"))
        ));
    }

    #[test]
    fn active_area_crop_is_available_when_libraw_inset_is_absent() {
        let mut native = RawSource::blank_native();
        native.channels = 1;
        native.width = 100;
        native.height = 80;
        native.active_x = 2;
        native.active_y = 3;
        native.active_width = 96;
        native.active_height = 74;
        native.inset_width = 0;
        native.inset_height = 0;
        let inset = libraw_inset(&native, native.width, native.height).unwrap();
        assert_eq!(inset, None);
        let active = checked_rect(
            RawRect {
                x: native.active_x,
                y: native.active_y,
                width: native.active_width,
                height: native.active_height,
            },
            native.width,
            native.height,
        )
        .unwrap();
        assert_eq!(
            active,
            RawRect {
                x: 2,
                y: 3,
                width: 96,
                height: 74
            }
        );
    }

    #[test]
    fn native_calibration_uses_both_bayer_green_sites() {
        let mut native = RawSource::blank_native();
        native.channels = 1;
        native.width = 16;
        native.height = 16;
        native.cfa_width = 2;
        native.cfa_height = 2;
        native.cfa = [
            0, 1, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0,
        ];
        native.black_cfa = [
            0, 1, 3, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0,
        ];
        native.black_base = 100.0;
        native.black_channels = [10.0, 20.0, 30.0, 40.0];
        native.white = 1000.0;
        let samples: Vec<u16> = (0..256)
            .map(|i| match ((i / 16) % 2) * 2 + (i % 16) % 2 {
                0 => 110,
                1 => 120,
                2 => 140,
                _ => 130,
            })
            .collect();
        let gains = [1.0_f32; 3];
        let cancel = AtomicBool::new(false);
        let context = (&cancel as *const AtomicBool).cast_mut().cast();
        let develop = |samples: &[u16], native: &NativeMetadata, patches: &[MosaicCorrection]| {
            let (result, planes) =
                develop_synthetic(samples, native, patches, gains, None, cancelled, context);
            assert_eq!(result, Ok(()));
            planes
        };
        let planes = develop(&samples, &native, &[]);
        for plane in planes.chunks_exact(samples.len()) {
            assert!(
                plane
                    .chunks_exact(16)
                    .skip(3)
                    .take(10)
                    .flat_map(|row| row[3..13].iter())
                    .all(|value| value.abs() < 1e-6),
                "{plane:?}"
            );
        }

        // A declared repair substitutes the bad site only in this develop
        // pass. The retained decoded mosaic remains exactly unchanged.
        let mut damaged = samples.clone();
        let repair = MosaicCorrection {
            index: 8 * 16 + 8,
            value: damaged[8 * 16 + 8],
        };
        damaged[repair.index as usize] = 0;
        let damaged_before = damaged.clone();
        assert_eq!(
            first_difference(&develop(&damaged, &native, &[repair]), &planes),
            None
        );
        assert_eq!(damaged, damaged_before);

        // A merged green map would incorrectly use site 1's black for site 3.
        native.black_cfa[2] = 1;
        let merged = develop(&samples, &native, &[]);
        assert!(merged[samples.len() + 3 * 16 + 3] > 1e-4);
    }

    #[test]
    #[ignore = "requires local DJI original and an explicit temporary output path"]
    fn dump_dji_sparse_uncorrected_reference() {
        use std::fmt::Write;
        let source = std::env::var("LUXFORGE_DNG_SOURCE").expect("DNG source path");
        let output = std::env::var("LUXFORGE_DNG_REFERENCE_DUMP").expect("temporary output path");
        let bytes = Arc::from(std::fs::read(source).expect("read original"));
        let cancel = AtomicBool::new(false);
        let raw = RawSource::decode(bytes, &cancel).expect("decode DNG");
        let before = develop_with(
            &raw,
            raw.metadata.as_shot_gains,
            &cancel,
            Default::default(),
        )
        .expect("develop uncorrected camera planes");
        let after = raw
            .develop(raw.metadata.as_shot_gains, &cancel)
            .expect("develop corrected camera planes");
        let n = before.plane_len();
        let width = before.width as usize;
        let active = raw.metadata.active_area;
        let mut csv = String::from("kind,out_x,out_y,channel,sensor_x,sensor_y,value\n");
        for (x, y) in [
            (100, 4),
            (320, 240),
            (1400, 850),
            (2840, 1824),
            (4670, 2900),
            (5563, 3643),
        ] {
            for channel in 0..3 {
                let idx = channel * n + y as usize * width + x as usize;
                writeln!(csv, "result,{x},{y},{channel},,,{}", after.data[idx]).unwrap();
                let (sx, sy) = raw.corrected_sensor_sample_location(x, y, channel).unwrap();
                writeln!(csv, "mapped,{x},{y},{channel},{sx},{sy},").unwrap();
                for yy in -3..=4 {
                    for xx in -3..=4 {
                        let px = ((sx.floor() as i64 + xx)
                            .clamp(active.x as i64, (active.x + active.width - 1) as i64))
                            as usize;
                        let py = ((sy.floor() as i64 + yy)
                            .clamp(active.y as i64, (active.y + active.height - 1) as i64))
                            as usize;
                        let v = before.data[channel * n + py * width + px];
                        writeln!(csv, "input,{x},{y},{channel},{px},{py},{v}").unwrap();
                    }
                }
            }
        }
        std::fs::write(output, csv).expect("write temporary sparse reference");
    }
    #[test]
    #[ignore = "requires explicit local authentic Fuji RAW fixture"]
    fn markesteijn_parallel_complete_float_oracle() {
        use sha2::{Digest, Sha256};
        /// Every pass in order on the caller, without the executor.
        fn without_executor(raw: &RawSource, gains: [f32; 3], cancel: &AtomicBool) -> Vec<f32> {
            develop_with(raw, gains, cancel, in_order()).unwrap().data
        }
        let owner = std::env::var("LUXFORGE_RAW_OWNER_DIR").expect("RAW fixture directory");
        let path = format!("{owner}/fujifilm_x100vi.RAF");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "187e3403bdb93617a906e059209e91037e56efbaf5b6824700e96e0d4abd7246"
        );
        let cancel = AtomicBool::new(false);
        let raw = RawSource::decode(Arc::from(bytes), &cancel).unwrap();
        let gains = raw.metadata.as_shot_gains;
        let serial = develop_with(&raw, gains, &cancel, on_executor(1)).unwrap();
        let default_serial = without_executor(&raw, gains, &cancel);
        assert!(
            default_serial
                .iter()
                .zip(&serial.data)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        drop(default_serial);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            let mut hash = Sha256::new();
            for value in &serial.data {
                hash.update(value.to_bits().to_le_bytes());
            }
            // Captured on the owner's M4 Mac.
            // Other architectures still run the complete serial/pooled
            // comparison below without claiming cross-platform bit parity.
            assert_eq!(
                format!("{:x}", hash.finalize()),
                "4174b34b43a8d4b684668a4cb9eebfc8d71ed88d5dc1e8057412f4bf5931f209"
            );
        }
        for workers in [2, 4, 0, 4] {
            let other = develop_with(&raw, gains, &cancel, on_executor(workers)).unwrap();
            assert_eq!(other.data.len(), serial.data.len());
            if let Some(index) = other
                .data
                .iter()
                .zip(&serial.data)
                .position(|(a, b)| a.to_bits() != b.to_bits())
            {
                panic!(
                    "complete Fuji float planes differ at worker count {workers}, index {index}, serial {:?}, parallel {:?}",
                    serial.data[index].to_bits(),
                    other.data[index].to_bits()
                );
            }
        }
        let adjusted = [gains[0] * 1.15, 1.0, gains[2] * 0.85];
        let custom_serial = develop_with(&raw, adjusted, &cancel, on_executor(1)).unwrap();
        for workers in [2, 4, 0] {
            let other = develop_with(&raw, adjusted, &cancel, on_executor(workers)).unwrap();
            assert!(
                other
                    .data
                    .iter()
                    .zip(&custom_serial.data)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "complete changed-WB Fuji planes differ at worker count {workers}"
            );
        }
        drop(custom_serial);
        drop(serial);

        // Odd final tiles exercise the retained interior and border join.
        let width = 239_usize;
        let height = 347_usize;
        let source_width = raw.shape.width as usize;
        let mut odd = raw.clone();
        odd.shape.width = width as u32;
        odd.shape.height = height as u32;
        odd.metadata.sensor_width = width as u32;
        odd.metadata.sensor_height = height as u32;
        odd.mosaic = Arc::new(
            raw.mosaic
                .chunks_exact(source_width)
                .take(height)
                .flat_map(|row| row[..width].iter().copied())
                .collect(),
        );
        odd.mosaic_corrections = Arc::new(Vec::new());
        odd.dng_correction = None;
        let reference = develop_with(&odd, adjusted, &cancel, on_executor(1)).unwrap();
        let odd_default_serial = without_executor(&odd, adjusted, &cancel);
        assert!(
            odd_default_serial
                .iter()
                .zip(&reference.data)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        for workers in [2, 4, 0] {
            let other = develop_with(&odd, adjusted, &cancel, on_executor(workers)).unwrap();
            assert!(
                other
                    .data
                    .iter()
                    .zip(&reference.data)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
        std::thread::scope(|scope| {
            let first = scope.spawn(|| develop_with(&odd, adjusted, &cancel, on_executor(0)));
            let second = scope.spawn(|| develop_with(&odd, adjusted, &cancel, on_executor(0)));
            for result in [first.join().unwrap(), second.join().unwrap()] {
                let other = result.unwrap();
                assert!(
                    other
                        .data
                        .iter()
                        .zip(&reference.data)
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                );
            }
        });
        for (width, height) in [
            (119, 413),
            (413, 119),
            (120, 413),
            (121, 221),
            (219, 219),
            (219, 121),
            (317, 315),
            (317, 120),
            (1003, 413),
            (1004, 511),
            (1005, 413),
        ] {
            let mut edge = raw.clone();
            edge.shape.width = width as u32;
            edge.shape.height = height as u32;
            edge.metadata.sensor_width = width as u32;
            edge.metadata.sensor_height = height as u32;
            edge.mosaic = Arc::new(
                raw.mosaic
                    .chunks_exact(source_width)
                    .take(height)
                    .flat_map(|row| row[..width].iter().copied())
                    .collect(),
            );
            edge.mosaic_corrections = Arc::new(Vec::new());
            edge.dng_correction = None;
            if width < 120 || height < 120 {
                assert!(matches!(
                    develop_with(&edge, adjusted, &cancel, on_executor(1)),
                    Err(RawError::ResourceLimit(_))
                ));
                assert!(matches!(
                    develop_with(&edge, adjusted, &cancel, on_executor(0)),
                    Err(RawError::ResourceLimit(_))
                ));
                continue;
            }
            let serial = develop_with(&edge, adjusted, &cancel, on_executor(1)).unwrap();
            let default_serial = without_executor(&edge, adjusted, &cancel);
            assert!(
                default_serial
                    .iter()
                    .zip(&serial.data)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "default serial differs at edge geometry {width}x{height}"
            );
            let pooled = develop_with(&edge, adjusted, &cancel, on_executor(0)).unwrap();
            assert!(
                serial
                    .data
                    .iter()
                    .zip(&pooled.data)
                    .all(|(a, b)| a.to_bits() == b.to_bits()),
                "edge geometry {width}x{height}"
            );
        }
        let token = AtomicBool::new(true);
        assert!(matches!(
            develop_with(&odd, adjusted, &token, on_executor(4)),
            Err(RawError::Cancelled)
        ));

        struct CancelAfter {
            calls: std::sync::atomic::AtomicUsize,
            first_cancel_call: usize,
        }
        extern "C" fn cancel_after(context: *mut c_void) -> c_int {
            // SAFETY: the native call joins all tile callbacks before the
            // stack-backed counter leaves this test.
            let state = unsafe { &*context.cast::<CancelAfter>() };
            c_int::from(state.calls.fetch_add(1, Ordering::Relaxed) >= state.first_cancel_call)
        }
        let mosaic = odd.normalization(adjusted).run(1, &cancel).unwrap();
        let run_private_fault =
            |fault_job: Option<usize>, first_cancel_call: usize, worker_limit: usize| {
                let mut data = vec![f32::NAN; mosaic.len() * 3];
                let state = CancelAfter {
                    calls: std::sync::atomic::AtomicUsize::new(0),
                    first_cancel_call,
                };
                let executor = TracedExecutor {
                    fault_job,
                    ..traced(&cancel, worker_limit)
                };
                let result = native_demosaic(
                    &mosaic,
                    &odd.shape,
                    &mut data,
                    Some((
                        traced_execute as native_tiles::TileExecutor,
                        (&executor as *const TracedExecutor<'_>).cast_mut().cast(),
                    )),
                    cancel_after,
                    (&state as *const CancelAfter).cast_mut().cast(),
                );
                assert_eq!(executor.active.load(Ordering::Relaxed), 0);
                (result, state.calls.load(Ordering::Relaxed))
            };
        // The adapter checks once before the demosaic. Native tile checks
        // then allow work before cancellation.
        let (result, calls) = run_private_fault(None, 3, 1);
        assert_eq!(result, Err(RawError::Cancelled));
        assert!(calls >= 4);
        for worker_limit in [1, 4] {
            let (result, _) = run_private_fault(Some(0), usize::MAX, worker_limit);
            assert!(matches!(result, Err(RawError::Native(_))));
        }
        // A successful call after the failures proves all workers joined
        // and the next development starts clean.
        let recovered = develop_with(&odd, adjusted, &cancel, on_executor(4)).unwrap();
        assert!(
            recovered
                .data
                .iter()
                .zip(&reference.data)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(std::fs::read(path).unwrap())),
            "187e3403bdb93617a906e059209e91037e56efbaf5b6824700e96e0d4abd7246"
        );
    }

    /// Each status the build script writes into the adapter's header maps to one error, and a
    /// code outside the table is a native failure.
    #[test]
    fn native_statuses_map_to_their_errors() {
        assert_eq!(
            NativeStatus::ALL.map(|status| status as c_int),
            [0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
        let text = [b'x' as c_char, 0];
        let native = || Err(RawError::Native("x".into()));
        let limit = || {
            Err(RawError::ResourceLimit(
                "native decoder allocation or geometry",
            ))
        };
        let expected = [
            Ok(()),
            native(),
            Err(RawError::Cancelled),
            native(),
            limit(),
            Err(RawError::UnsupportedCfa),
            limit(),
            Err(RawError::UnsupportedMode("x".into())),
            Err(RawError::UnsupportedCompression(
                format::NIKON_HIGH_EFFICIENCY,
            )),
        ];
        for (status, expected) in NativeStatus::ALL.into_iter().zip(expected) {
            assert_eq!(
                native_result(status as c_int, &text),
                expected,
                "{status:?}"
            );
        }
        for unknown in [-1, 9, c_int::MAX] {
            assert_eq!(native_result(unknown, &text), native());
        }
    }

    /// The adapter's own High Efficiency check, behind the container check that `decode` runs
    /// first: opened directly, the bodies whose files LibRaw routes to its High Efficiency decoder
    /// are refused before unpack. LibRaw routes the Z50II and Z5II files to its lossless decoder,
    /// so the native open identifies them; past the container check, their catalog modes, which
    /// require maker-note compression 3, still refuse them at classification, before unpack. Set
    /// LUXFORGE_RAW_POPULAR_DIR to the directory of raw.pixls.us samples named `<id>.<EXT>`.
    #[test]
    #[ignore = "requires explicit local authentic popular-camera RAW samples"]
    fn native_open_refuses_libraw_high_efficiency_decoder() {
        let dir = std::env::var("LUXFORGE_RAW_POPULAR_DIR").expect("popular sample directory");
        let cancel = AtomicBool::new(false);
        for (id, expected) in [
            ("5147", NativeStatus::NikonHighEfficiency),
            ("6618", NativeStatus::NikonHighEfficiency),
            ("6886", NativeStatus::NikonHighEfficiency),
            ("7815", NativeStatus::NikonHighEfficiency),
            ("7763", NativeStatus::Ok),
            ("7743", NativeStatus::Ok),
        ] {
            let bytes = std::fs::read(format!("{dir}/{id}.NEF")).expect("read sample");
            let unpacks = native_counters::unpack_calls();
            let refused = match NativeHandle::open(&bytes, &cancel) {
                Err(error) => error,
                Ok((_handle, identity)) => format::classify_mode(
                    camera_catalog(),
                    &identity,
                    &c_text(&identity.make),
                    &c_text(&identity.model),
                    &c_text(&identity.decoder),
                    &bytes,
                )
                .map(|_| ())
                .unwrap_err(),
            };
            println!("{id}: {refused}");
            match expected {
                NativeStatus::NikonHighEfficiency => assert_eq!(
                    refused,
                    RawError::UnsupportedCompression(format::NIKON_HIGH_EFFICIENCY),
                    "{id}"
                ),
                _ => assert!(matches!(refused, RawError::UnsupportedMode(_)), "{id}"),
            }
            assert_eq!(native_counters::unpack_calls(), unpacks, "{id}");
            assert_eq!(native_counters::live_handles(), 0, "{id}");
        }
        // No other sample, of any brand or Nikon mode, is refused by the container check.
        let mut others = 0;
        for entry in std::fs::read_dir(&dir).expect("list samples") {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let he = ["5147", "6618", "6886", "7815", "7763", "7743"]
                .iter()
                .any(|id| name == format!("{id}.NEF"));
            if he || name.ends_with(".tsv") {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read sample");
            assert_eq!(
                format::reject_nikon_high_efficiency(&bytes),
                Ok(()),
                "{name}"
            );
            others += 1;
        }
        println!("{others} other samples pass the High Efficiency check");
    }

    /// The adapter's per-thread test counters: each decode runs synchronously on its caller's
    /// thread, so a test observes only its own handles and unpacks.
    mod native_counters {
        use std::ffi::{c_long, c_ulonglong};
        unsafe extern "C" {
            fn lf_raw_live_handles() -> c_long;
            fn lf_raw_unpack_calls() -> c_ulonglong;
        }
        pub(super) fn live_handles() -> i64 {
            // c_long is 32 bits on Windows, so this conversion is not a no-op everywhere.
            #[allow(clippy::useless_conversion)]
            // SAFETY: reads this thread's counter; no arguments.
            i64::from(unsafe { lf_raw_live_handles() })
        }
        pub(super) fn unpack_calls() -> u64 {
            // SAFETY: reads this thread's counter; no arguments.
            unsafe { lf_raw_unpack_calls() }
        }
    }

    /// A minimal uncompressed 16-bit RGGB DNG that LibRaw identifies as `make` `model` with its
    /// packed DNG decoder, and its samples in raster order.
    fn synthetic_dng(make: &str, model: &str, width: u32, height: u32) -> (Vec<u8>, Vec<u16>) {
        synthetic_dng_edited(make, model, width, height, |_| {})
    }

    /// One IFD entry of a synthetic DNG: tag, type, count, and the inline value or payload.
    type DngEntry = (u16, u16, u32, Vec<u8>);

    /// [`synthetic_dng`] with its IFD entries changed by `edit` (then sorted by tag).
    fn synthetic_dng_edited(
        make: &str,
        model: &str,
        width: u32,
        height: u32,
        edit: impl FnOnce(&mut Vec<DngEntry>),
    ) -> (Vec<u8>, Vec<u16>) {
        let samples: Vec<u16> = (0..width * height)
            .map(|i| (i * 37 % 60_000) as u16)
            .collect();
        let text = |value: &str| {
            let mut bytes = value.as_bytes().to_vec();
            bytes.push(0);
            bytes
        };
        let (make, model) = (text(make), text(model));
        // Tag, type, count, inline value or payload.
        let mut entries: Vec<DngEntry> = vec![
            (254, 4, 1, 0_u32.to_le_bytes().to_vec()),
            (256, 4, 1, width.to_le_bytes().to_vec()),
            (257, 4, 1, height.to_le_bytes().to_vec()),
            (258, 3, 1, 16_u32.to_le_bytes().to_vec()),
            (259, 3, 1, 1_u32.to_le_bytes().to_vec()),
            (262, 3, 1, 32_803_u32.to_le_bytes().to_vec()),
            (271, 2, make.len() as u32, make),
            (272, 2, model.len() as u32, model),
            (273, 4, 1, Vec::new()),
            (277, 3, 1, 1_u32.to_le_bytes().to_vec()),
            (278, 4, 1, height.to_le_bytes().to_vec()),
            (279, 4, 1, (width * height * 2).to_le_bytes().to_vec()),
            (284, 3, 1, 1_u32.to_le_bytes().to_vec()),
            (33_421, 3, 2, vec![2, 0, 2, 0]),
            (33_422, 1, 4, vec![0, 1, 1, 2]),
            (50_706, 1, 4, vec![1, 4, 0, 0]),
            (50_717, 4, 1, 65_535_u32.to_le_bytes().to_vec()),
        ];
        edit(&mut entries);
        entries.sort_by_key(|entry| entry.0);
        let ifd = 8_usize;
        let mut payload = ifd + 2 + entries.len() * 12 + 4;
        let mut out = b"II*\0\x08\0\0\0".to_vec();
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut tail = Vec::new();
        let data_offset = {
            let strings: usize = entries
                .iter()
                .filter(|entry| entry.3.len() > 4)
                .map(|entry| entry.3.len())
                .sum();
            (payload + strings).next_multiple_of(2) as u32
        };
        for (tag, kind, count, value) in &entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            if *tag == 273 {
                out.extend_from_slice(&data_offset.to_le_bytes());
            } else if value.len() > 4 {
                out.extend_from_slice(&(payload as u32).to_le_bytes());
                payload += value.len();
                tail.extend_from_slice(value);
            } else {
                let mut inline = [0_u8; 4];
                inline[..value.len()].copy_from_slice(value);
                out.extend_from_slice(&inline);
            }
        }
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&tail);
        out.resize(data_offset as usize, 0);
        for sample in &samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        (out, samples)
    }

    /// A cancel callback that asks to stop from its `at`-th call on, counting every call.
    struct CancelAt {
        calls: std::sync::atomic::AtomicU32,
        at: u32,
    }
    extern "C" fn cancel_at(context: *mut c_void) -> c_int {
        // SAFETY: the tests pass a pointer to a live CancelAt for each synchronous call.
        let state = unsafe { &*(context.cast::<CancelAt>()) };
        c_int::from(state.calls.fetch_add(1, Ordering::Relaxed) + 1 >= state.at)
    }
    fn cancel_context(state: &CancelAt) -> *mut c_void {
        (state as *const CancelAt).cast_mut().cast()
    }

    /// Unpack through the raw ABI into metadata prefilled with non-zero values, so a test sees
    /// exactly what a call publishes.
    fn raw_unpack(
        handle: &mut NativeHandle<'_>,
        unpacker: u32,
        cancel: CancelCallback,
        context: *mut c_void,
    ) -> (Result<(), RawError>, Box<NativeMetadata>) {
        let mut native = Box::new(RawSource::blank_native());
        native.width = 7;
        native.white = 7.0;
        native.black_repeat[4095] = 7.0;
        let mut error = [0 as c_char; 256];
        // SAFETY: the guard owns the live handle; metadata and error are writable and the
        // context lives for this synchronous call.
        let code = unsafe {
            lf_raw_unpack(
                handle.handle,
                unpacker,
                cancel,
                context,
                None,
                std::ptr::null_mut(),
                &mut *native,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        (native_result(code, &error), native)
    }

    fn is_blank(native: &NativeMetadata) -> bool {
        // SAFETY: NativeMetadata is a repr(C) POD with no padding-sensitive invariants; reading
        // its bytes is sound.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (native as *const NativeMetadata).cast::<u8>(),
                std::mem::size_of::<NativeMetadata>(),
            )
        };
        bytes.iter().all(|&byte| byte == 0)
    }

    /// The split native open identifies a file without unpacking it, and the one unpack on its
    /// handle fills the metadata and mosaic identify described.
    #[test]
    fn native_open_identifies_and_unpack_fills_the_same_frame() {
        let (bytes, samples) = synthetic_dng("DJI", "FC3411", 64, 48);
        let cancel = AtomicBool::new(false);
        let unpacks = native_counters::unpack_calls();
        let (mut handle, identity) = NativeHandle::open(&bytes, &cancel).unwrap();
        assert_eq!(native_counters::live_handles(), 1);
        assert_eq!(native_counters::unpack_calls(), unpacks);
        assert_eq!(c_text(&identity.make), "DJI");
        assert_eq!(c_text(&identity.model), "FC3411");
        assert_eq!(c_text(&identity.decoder), "packed_dng_load_raw()");
        assert_eq!((identity.width, identity.height), (64, 48));
        assert_eq!(
            (identity.raw_bps, identity.raw_count, identity.dng_version),
            (16, 1, 0x0104_0000)
        );
        assert_eq!((identity.cfa_width, identity.cfa_height), (2, 2));
        assert_eq!(identity.cfa[..4], [0, 1, 1, 2]);
        assert_eq!(identity.black_cfa[..4], [0, 1, 3, 2]);
        let native = handle.unpack(NativeUnpacker::Libraw, &cancel).unwrap();
        assert_eq!(native_counters::unpack_calls(), unpacks + 1);
        identity.unchanged_in(&native).unwrap();
        assert_eq!(native.raw_pitch, 128);
        let mut copied = vec![0_u16; samples.len()];
        handle.copy(&mut copied).unwrap();
        assert_eq!(copied, samples);
        // One unpack per handle.
        assert!(matches!(
            handle.unpack(NativeUnpacker::Libraw, &cancel),
            Err(RawError::Native(text)) if text.contains("already unpacked")
        ));
        assert_eq!(native_counters::unpack_calls(), unpacks + 1);
        drop(handle);
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// A camera outside the catalog stops at the native open and a catalogued camera in an
    /// unknown mode stops at classification: neither starts an unpack, and both release the
    /// handle.
    #[test]
    fn unsupported_modes_are_refused_before_unpack() {
        let cancel = AtomicBool::new(false);
        let unpacks = native_counters::unpack_calls();
        // The Air 2S's catalogued camera, at a sensor size none of its modes has.
        let (catalogued, _) = synthetic_dng("DJI", "FC3411", 64, 48);
        assert!(matches!(
            RawSource::decode(&catalogued[..], &cancel),
            Err(RawError::UnsupportedMode(text)) if text.contains("DJI FC3411")
        ));
        let (unknown, _) = synthetic_dng("Example", "Sensor", 64, 48);
        assert!(matches!(
            RawSource::decode(&unknown[..], &cancel),
            Err(RawError::UnsupportedMode(text)) if text.contains("outside the RAW catalog")
        ));
        assert!(matches!(
            RawSource::decode(&b"not a raw file at all"[..], &cancel),
            Err(RawError::Native(_))
        ));
        assert_eq!(native_counters::unpack_calls(), unpacks);
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// Selectors beyond LibRaw, RawSpeed and external JPEG XL are refused before unpack
    /// work and leave the handle usable.
    #[test]
    fn unpack_selector_rejects_unknown_values() {
        assert_eq!(NativeUnpacker::Libraw as u32, 0);
        assert_eq!(NativeUnpacker::Rawspeed as u32, 1);
        assert_eq!(
            NativeUnpacker::of(unpacker::Unpacker::Libraw),
            NativeUnpacker::Libraw
        );
        assert_eq!(
            NativeUnpacker::of(unpacker::Unpacker::Rawspeed),
            NativeUnpacker::Rawspeed
        );
        let (bytes, _) = synthetic_dng("DJI", "FC3411", 64, 48);
        let cancel = AtomicBool::new(false);
        let unpacks = native_counters::unpack_calls();
        let (mut handle, _) = NativeHandle::open(&bytes, &cancel).unwrap();
        for unknown in [3, 4, u32::MAX] {
            let (result, native) = raw_unpack(&mut handle, unknown, cancelled, token(&cancel));
            assert!(
                matches!(&result, Err(RawError::Native(text)) if text == "unknown RAW unpacker"),
                "{unknown}: {result:?}"
            );
            assert!(is_blank(&native));
        }
        assert_eq!(native_counters::unpack_calls(), unpacks);
        let (result, native) = raw_unpack(
            &mut handle,
            NativeUnpacker::Libraw as u32,
            cancelled,
            token(&cancel),
        );
        result.unwrap();
        assert_eq!(native.width, 64);
        assert_eq!(native_counters::unpack_calls(), unpacks + 1);
        drop(handle);
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// Every byte of a native metadata record: each field the adapter reads, compared whole.
    pub(crate) fn metadata_bytes(native: &NativeMetadata) -> &[u8] {
        // SAFETY: NativeMetadata is a repr(C) POD of 4-byte scalars and byte arrays whose
        // lengths are multiples of four, so it has no padding and every byte is initialized.
        unsafe {
            std::slice::from_raw_parts(
                (native as *const NativeMetadata).cast::<u8>(),
                std::mem::size_of::<NativeMetadata>(),
            )
        }
    }

    /// Open `bytes`, unpack them once with `unpacker`, check the identity is unchanged, and copy
    /// the mosaic. Without `catalogued` the open skips the native catalog check (tests only).
    pub(crate) fn native_unpack(
        bytes: &[u8],
        catalogued: bool,
        unpacker: NativeUnpacker,
        cancel: &AtomicBool,
    ) -> Result<(Box<NativeMetadata>, Vec<u16>), RawError> {
        let (mut handle, identity) = if catalogued {
            NativeHandle::open(bytes, cancel)?
        } else {
            NativeHandle::open_uncatalogued(bytes, cancel)?
        };
        let native = handle.unpack(unpacker, cancel)?;
        identity.unchanged_in(&native)?;
        let mut mosaic = vec![0; native.width as usize * native.height as usize];
        handle.copy(&mut mosaic)?;
        Ok((native, mosaic))
    }

    /// A LinearizationTable of 65,536 entries that moves every value.
    fn linearization_table() -> Vec<u16> {
        (0..=u16::MAX)
            .map(|value| (u32::from(value) * 3 / 4 + 11) as u16)
            .collect()
    }

    /// RawSpeed in place of LibRaw's packed DNG decoder fills the same mosaic and the same
    /// metadata, with and without a LinearizationTable. LibRaw's decoder writes `curve[stored]`,
    /// so the substitute writes RawSpeed's uncorrected values through that curve.
    #[test]
    fn rawspeed_unpack_equals_libraw_through_the_replaced_decoders_curve() {
        let cancel = AtomicBool::new(false);
        let table = linearization_table();
        let (plain, plain_samples) = synthetic_dng("DJI", "FC3411", 64, 48);
        let (linearized, stored) = synthetic_dng_edited("DJI", "FC3411", 64, 48, |entries| {
            let bytes: Vec<u8> = table.iter().flat_map(|value| value.to_le_bytes()).collect();
            entries.push((50_712, 3, table.len() as u32, bytes));
        });
        let linearized_samples: Vec<u16> = stored
            .iter()
            .map(|&value| table[usize::from(value)])
            .collect();
        assert_ne!(linearized_samples, stored);
        for (bytes, expected) in [(&plain, &plain_samples), (&linearized, &linearized_samples)] {
            let (decodes, unpacks) = (
                rawspeed::test_hooks::decode_calls(),
                native_counters::unpack_calls(),
            );
            let (libraw, libraw_mosaic) =
                native_unpack(bytes, true, NativeUnpacker::Libraw, &cancel).unwrap();
            assert_eq!(rawspeed::test_hooks::decode_calls(), decodes);
            let (routed, routed_mosaic) =
                native_unpack(bytes, true, NativeUnpacker::Rawspeed, &cancel).unwrap();
            assert_eq!(rawspeed::test_hooks::decode_calls(), decodes + 1);
            assert_eq!(native_counters::unpack_calls(), unpacks + 2);
            assert_eq!(&libraw_mosaic, expected);
            assert_eq!(&routed_mosaic, expected);
            assert_eq!(metadata_bytes(&routed), metadata_bytes(&libraw));
            assert_eq!(c_text(&routed.decoder), "packed_dng_load_raw()");
        }
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// The RawSpeed selector is refused before unpack, leaving the handle's one unpack available,
    /// for a LibRaw decoder outside the replaceable table and for a file on which a table row's
    /// guard fails. A mosaic that is not a colour filter array never reaches the selector.
    #[test]
    fn rawspeed_selector_refuses_what_it_cannot_replace_exactly() {
        let cancel = AtomicBool::new(false);
        // A 32-bit floating-point DNG: LibRaw reads it with a decoder the table does not hold.
        let (float, _) = synthetic_dng_edited("DJI", "FC3411", 64, 48, |entries| {
            for entry in entries.iter_mut().filter(|entry| entry.0 == 258) {
                entry.3 = 32_u32.to_le_bytes().to_vec();
            }
            entries.push((339, 3, 1, 3_u32.to_le_bytes().to_vec()));
        });
        // Two samples per pixel: LibRaw's packed DNG decoder selects one (dng.cpp:38), which the
        // DNG rows' guard refuses.
        let (two_samples, _) = synthetic_dng_edited("DJI", "FC3411", 64, 48, |entries| {
            for entry in entries.iter_mut().filter(|entry| entry.0 == 277) {
                entry.3 = 2_u32.to_le_bytes().to_vec();
            }
        });
        let cases = [
            (
                &float,
                "uncompressed_fp_dng_load_raw()",
                RawError::Native(
                    "RawSpeed does not replace LibRaw's uncompressed_fp_dng_load_raw()".into(),
                ),
            ),
            (
                &two_samples,
                "packed_dng_load_raw()",
                RawError::UnsupportedMode(
                    "LibRaw's DNG decoder selects one of several frames or samples".into(),
                ),
            ),
        ];
        for (bytes, decoder, refusal) in cases {
            let (mut handle, identity) = NativeHandle::open(bytes, &cancel).unwrap();
            assert_eq!(c_text(&identity.decoder), decoder);
            let (unpacks, decodes) = (
                native_counters::unpack_calls(),
                rawspeed::test_hooks::decode_calls(),
            );
            let (result, native) = raw_unpack(
                &mut handle,
                NativeUnpacker::Rawspeed as u32,
                cancelled,
                token(&cancel),
            );
            assert_eq!(result, Err(refusal), "{decoder}");
            assert!(is_blank(&native), "{decoder}");
            assert_eq!(native_counters::unpack_calls(), unpacks, "{decoder}");
            assert_eq!(rawspeed::test_hooks::decode_calls(), decodes, "{decoder}");
            let (again, _) = raw_unpack(
                &mut handle,
                NativeUnpacker::Libraw as u32,
                cancelled,
                token(&cancel),
            );
            assert!(
                !matches!(&again, Err(RawError::Native(text)) if text.contains("already unpacked")),
                "{decoder}: {again:?}"
            );
            assert_eq!(native_counters::unpack_calls(), unpacks + 1, "{decoder}");
        }
        // This camera's catalog only admits CFA storage: changing its layout is refused before unpack.
        let (linear, _) = synthetic_dng_edited("DJI", "FC3411", 64, 48, |entries| {
            entries.retain(|entry| !matches!(entry.0, 33_421 | 33_422));
            for entry in entries.iter_mut() {
                match entry.0 {
                    262 => entry.3 = 34_892_u32.to_le_bytes().to_vec(),
                    277 => entry.3 = 3_u32.to_le_bytes().to_vec(),
                    _ => {}
                }
            }
        });
        let unpacks = native_counters::unpack_calls();
        let error = RawSource::decode(&linear, &cancel).unwrap_err();
        assert!(matches!(error, RawError::UnsupportedMode(_)), "{error:?}");
        assert_eq!(native_counters::unpack_calls(), unpacks);
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// A RawSpeed failure is an explicit error naming RawSpeed: LibRaw's own decoder is never
    /// run instead, the handle's one unpack is spent, nothing is published and the handle is
    /// released.
    #[test]
    fn rawspeed_failure_is_explicit_and_never_falls_back() {
        let cancel = AtomicBool::new(false);
        let (bytes, _) = synthetic_dng("DJI", "FC3411", 64, 48);
        let unpacks = native_counters::unpack_calls();
        let decodes = rawspeed::test_hooks::decode_calls();
        let (mut handle, _) = NativeHandle::open(&bytes, &cancel).unwrap();
        rawspeed::test_hooks::fail_next_decode();
        let (result, native) = raw_unpack(
            &mut handle,
            NativeUnpacker::Rawspeed as u32,
            cancelled,
            token(&cancel),
        );
        assert!(
            matches!(&result, Err(RawError::Native(text))
                if text.starts_with("RawSpeed: ")
                    && text.contains("injected test failure in place of decodeRaw")
                    && text.ends_with("(nothing decoded; expected 64x48 u16)")),
            "{result:?}"
        );
        assert!(is_blank(&native));
        assert_eq!(native_counters::unpack_calls(), unpacks + 1);
        assert_eq!(rawspeed::test_hooks::decode_calls(), decodes + 1);
        assert!(matches!(
            handle.unpack(NativeUnpacker::Libraw, &cancel),
            Err(RawError::Native(text)) if text.contains("already unpacked")
        ));
        assert!(matches!(
            handle.copy(&mut vec![0; 64 * 48]),
            Err(RawError::Native(text)) if text.contains("not unpacked")
        ));
        drop(handle);
        assert_eq!(native_counters::live_handles(), 0);
        // Bytes LibRaw decodes and RawSpeed refuses: a DNG declaring version 2.
        let (version_2, samples) = synthetic_dng_edited("DJI", "FC3411", 64, 48, |entries| {
            for entry in entries.iter_mut().filter(|entry| entry.0 == 50_706) {
                entry.3 = vec![2, 0, 0, 0];
            }
        });
        let (_, mosaic) = native_unpack(&version_2, true, NativeUnpacker::Libraw, &cancel).unwrap();
        assert_eq!(mosaic, samples);
        let refused =
            native_unpack(&version_2, true, NativeUnpacker::Rawspeed, &cancel).unwrap_err();
        println!("{refused}");
        assert!(
            matches!(&refused, RawError::Native(text)
                if text.starts_with("RawSpeed: ") && text.contains("DNG")),
            "{refused:?}"
        );
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// Cancellation at every callback call of a RawSpeed-routed unpack fails as cancelled,
    /// publishes nothing and releases the handle; two consecutive calls are the checks
    /// immediately before and after RawSpeed's uninterruptible `decodeRaw`.
    #[test]
    fn rawspeed_cancellation_before_and_after_the_decode_publishes_nothing() {
        let (bytes, _) = synthetic_dng("DJI", "FC3411", 64, 48);
        let count = CancelAt {
            calls: 0.into(),
            at: u32::MAX,
        };
        let (mut handle, _) =
            NativeHandle::open_with(&bytes, cancel_at, cancel_context(&count)).unwrap();
        let opened = count.calls.load(Ordering::Relaxed);
        let (result, _) = raw_unpack(
            &mut handle,
            NativeUnpacker::Rawspeed as u32,
            cancel_at,
            cancel_context(&count),
        );
        result.unwrap();
        drop(handle);
        let total = count.calls.load(Ordering::Relaxed);
        let (mut before_decode, mut after_decode) = (None, None);
        for at in opened + 1..=total {
            let state = CancelAt {
                calls: 0.into(),
                at,
            };
            let (mut handle, _) =
                NativeHandle::open_with(&bytes, cancel_at, cancel_context(&state)).unwrap();
            let decodes = rawspeed::test_hooks::decode_calls();
            let (result, native) = raw_unpack(
                &mut handle,
                NativeUnpacker::Rawspeed as u32,
                cancel_at,
                cancel_context(&state),
            );
            assert_eq!(result, Err(RawError::Cancelled), "{at}");
            assert!(is_blank(&native), "{at}");
            assert!(
                matches!(handle.copy(&mut vec![0; 64 * 48]), Err(RawError::Native(_))),
                "{at}"
            );
            if rawspeed::test_hooks::decode_calls() == decodes {
                before_decode = Some(at);
            } else if after_decode.is_none() {
                after_decode = Some(at);
            }
            drop(handle);
            assert_eq!(native_counters::live_handles(), 0, "{at}");
        }
        println!(
            "unpack calls {opened}..={total}, around decodeRaw {before_decode:?} {after_decode:?}"
        );
        let (before, after) = (before_decode.unwrap(), after_decode.unwrap());
        assert_eq!(after, before + 1);
    }

    /// Cancellation before identify, during identify, before unpack, during LibRaw's unpack and
    /// after it returns: each fails as cancelled, publishes no metadata and releases the handle.
    #[test]
    fn cancellation_around_unpack_publishes_nothing() {
        let (bytes, _) = synthetic_dng("DJI", "FC3411", 64, 48);
        let unpacks = native_counters::unpack_calls();
        // The calls one open and one unpack make, uncancelled.
        let count = CancelAt {
            calls: 0.into(),
            at: u32::MAX,
        };
        let (mut handle, _) =
            NativeHandle::open_with(&bytes, cancel_at, cancel_context(&count)).unwrap();
        let opened = count.calls.load(Ordering::Relaxed);
        let (result, _) = raw_unpack(
            &mut handle,
            NativeUnpacker::Libraw as u32,
            cancel_at,
            cancel_context(&count),
        );
        result.unwrap();
        drop(handle);
        let total = count.calls.load(Ordering::Relaxed);
        // The adapter's own check before identify, LibRaw's identify progress, then the check
        // before unpack, LibRaw's unpack progress and the check after it.
        println!("open calls {opened}, open and unpack calls {total}");
        assert!(opened >= 2, "{opened}");
        assert!(total >= opened + 3, "{opened} {total}");
        assert_eq!(native_counters::unpack_calls(), unpacks + 1);
        for at in 1..=opened {
            let state = CancelAt {
                calls: 0.into(),
                at,
            };
            assert!(matches!(
                NativeHandle::open_with(&bytes, cancel_at, cancel_context(&state)),
                Err(RawError::Cancelled)
            ));
            assert_eq!(native_counters::live_handles(), 0, "{at}");
        }
        for at in opened + 1..=total {
            let state = CancelAt {
                calls: 0.into(),
                at,
            };
            let (mut handle, _) =
                NativeHandle::open_with(&bytes, cancel_at, cancel_context(&state)).unwrap();
            let before = native_counters::unpack_calls();
            let (result, native) = raw_unpack(
                &mut handle,
                NativeUnpacker::Libraw as u32,
                cancel_at,
                cancel_context(&state),
            );
            assert_eq!(result, Err(RawError::Cancelled), "{at}");
            assert!(is_blank(&native), "{at}");
            // Only the check before unpack stops it from starting.
            let started = u64::from(at != opened + 1);
            assert_eq!(native_counters::unpack_calls(), before + started, "{at}");
            drop(handle);
            assert_eq!(native_counters::live_handles(), 0, "{at}");
        }
        let cancelled_token = AtomicBool::new(true);
        let active = AtomicBool::new(false);
        let (mut handle, _) = NativeHandle::open(&bytes, &active).unwrap();
        let before = native_counters::unpack_calls();
        assert!(matches!(
            handle.unpack(NativeUnpacker::Libraw, &cancelled_token),
            Err(RawError::Cancelled)
        ));
        assert_eq!(native_counters::unpack_calls(), before);
        drop(handle);
        assert_eq!(native_counters::live_handles(), 0);
    }

    /// Every field classification read at identify is compared with the unpacked metadata, and
    /// any difference fails explicitly, naming the field.
    #[test]
    fn identity_changes_during_unpack_fail_explicitly() {
        let mut native = RawSource::blank_native();
        native.channels = 1;
        native.make[..3].copy_from_slice(&[b'D' as c_char, b'J' as c_char, b'I' as c_char]);
        native.width = 64;
        native.height = 48;
        native.raw_bps = 16;
        native.raw_count = 1;
        native.cfa_width = 2;
        native.cfa_height = 2;
        native.cfa[..4].copy_from_slice(&[0, 1, 1, 2]);
        let mut identity = NativeIdentity::blank();
        identity.make = native.make;
        identity.channels = native.channels;
        identity.width = 64;
        identity.height = 48;
        identity.raw_bps = 16;
        identity.raw_count = 1;
        identity.cfa_width = 2;
        identity.cfa_height = 2;
        identity.cfa = native.cfa;
        identity.unchanged_in(&native).unwrap();
        type Change = (&'static str, fn(&mut NativeMetadata));
        let changes: [Change; 11] = [
            ("make", |n| n.make[0] = b'X' as c_char),
            ("model", |n| n.model[0] = b'X' as c_char),
            ("decoder", |n| n.decoder[0] = b'X' as c_char),
            ("width", |n| n.width += 1),
            ("height", |n| n.height += 1),
            ("bit depth", |n| n.raw_bps = 14),
            ("DNG version", |n| n.dng_version = 1),
            ("decoder flags", |n| n.decoder_flags = 1),
            ("frame count", |n| n.raw_count = 2),
            ("sample channels", |n| n.channels = 3),
            ("CFA", |n| n.black_cfa[2] = 3),
        ];
        for (field, change) in changes {
            let mut changed = native.clone();
            change(&mut changed);
            assert_eq!(
                identity.unchanged_in(&changed),
                Err(RawError::Native(format!(
                    "LibRaw changed the identified {field} during unpack"
                ))),
                "{field}"
            );
        }
    }

    #[test]
    fn early_cancellation_and_empty_source() {
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            RawSource::decode(Arc::from(&b"anything"[..]), &cancelled),
            Err(RawError::Cancelled)
        ));
        let active = AtomicBool::new(false);
        assert!(matches!(
            RawSource::decode(Arc::from(&b""[..]), &active),
            Err(RawError::InvalidInput(_))
        ));
    }
    #[test]
    fn dng_opcode_allowance_requires_processing_capability() {
        let required = format::DngOpcode {
            ifd: 0,
            list: 51022,
            id: 9,
            version: 0x0103_0000,
            flags: 0,
            data: vec![],
        };
        assert!(matches!(
            reject_unhandled_required_opcodes(false, std::slice::from_ref(&required)),
            Err(RawError::UnsupportedRequiredOpcodes(ids)) if ids == vec![9]
        ));
        assert!(reject_unhandled_required_opcodes(true, &[required]).is_ok());
    }
    #[test]
    fn geometry_and_orientation_are_bounded() {
        let mut n = RawSource::blank_native();
        n.channels = 1;
        n.width = 16_385;
        n.height = 1;
        assert!(matches!(
            RawSource::checked_len(n.width, n.height),
            Err(RawError::ResourceLimit(_))
        ));
        n.width = 16_384;
        n.height = 16_384;
        assert!(matches!(
            RawSource::checked_len(n.width, n.height),
            Err(RawError::ResourceLimit(_))
        ));
        n.width = 16_000;
        n.height = 8_000;
        let admitted = RawSource::checked_len(n.width, n.height).unwrap();
        assert_eq!(admitted, MAX_PIXELS);
        assert!(admitted * 3 * std::mem::size_of::<f32>() <= MAX_RGB_BYTES);
        n.height += 1;
        assert!(matches!(
            RawSource::checked_len(n.width, n.height),
            Err(RawError::ResourceLimit(_))
        ));
        assert_eq!(exif_orientation(5), Ok(8));
        assert!(exif_orientation(8).is_err());
        assert!(
            checked_rect(
                RawRect {
                    x: 99,
                    y: 0,
                    width: 2,
                    height: 1
                },
                100,
                1
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod layout_tests;
