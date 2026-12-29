//! The installed libheif, opened when the first HEIC is decoded and kept for the process. Its C ABI
//! is stable since 1.0; the few functions used are declared here.
use crate::{Error, Frame};
use libloading::Library;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::{null, null_mut},
    sync::OnceLock,
};

const NO_LIBRARY: &str = "opening HEIC photos needs libheif, which is not installed. Install your \
                          distribution's libheif with its HEVC decoder (on Debian and Ubuntu, \
                          libheif1 and libheif-plugin-libde265) and open the photo again";
const NO_HEVC: &str = "the installed libheif has no HEVC decoder, which HEIC photos need. Install \
                       it (on Debian and Ubuntu, libheif-plugin-libde265; on Fedora, \
                       libheif-freeworld from RPM Fusion) and restart Luxforge";

const COMPRESSION_HEVC: c_int = 1;
const COLORSPACE_RGB: c_int = 1;
const CHROMA_INTERLEAVED_RGBA: c_int = 11;
const CHANNEL_INTERLEAVED: c_int = 10;

/// `struct heif_error`.
#[repr(C)]
struct Status {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

/// The first two fields of `struct heif_decoding_options`, the same in every version. Only ever
/// allocated by libheif, which knows its whole size.
#[repr(C)]
struct Options {
    version: u8,
    ignore_transformations: u8,
}

type Handle = *mut c_void;

struct Libheif {
    context_alloc: unsafe extern "C" fn() -> Handle,
    context_free: unsafe extern "C" fn(Handle),
    read: unsafe extern "C" fn(Handle, *const c_void, usize, *const c_void) -> Status,
    primary: unsafe extern "C" fn(Handle, *mut Handle) -> Status,
    handle_release: unsafe extern "C" fn(Handle),
    options_alloc: unsafe extern "C" fn() -> *mut Options,
    options_free: unsafe extern "C" fn(*mut Options),
    decode: unsafe extern "C" fn(Handle, *mut Handle, c_int, c_int, *const Options) -> Status,
    image_release: unsafe extern "C" fn(Handle),
    width: unsafe extern "C" fn(Handle, c_int) -> c_int,
    height: unsafe extern "C" fn(Handle, c_int) -> c_int,
    plane: unsafe extern "C" fn(Handle, c_int, *mut c_int) -> *const u8,
    have_decoder: unsafe extern "C" fn(c_int) -> c_int,
    /// Keeps the functions above mapped.
    _library: Library,
}

impl Libheif {
    /// The installed libheif, or `None` when there is none with the functions this uses.
    #[allow(unsafe_code)]
    fn open() -> Option<Self> {
        // SAFETY: the system's own libheif, whose load-time code is its C++ and plugin set-up.
        let library = unsafe { Library::new("libheif.so.1") }.ok()?;
        macro_rules! symbol {
            ($name:literal) => {
                // SAFETY: each field's type is the function's declaration in libheif's `heif.h`,
                // and `_library` keeps it mapped for as long as the pointer is held.
                *unsafe { library.get(concat!($name, "\0").as_bytes()) }.ok()?
            };
        }
        // Loads the decoders installed as plugins; libheif before 1.14 has them built in.
        // SAFETY: `heif_init` takes an optional parameter struct, and is called once.
        unsafe {
            if let Ok(init) =
                library.get::<unsafe extern "C" fn(*const c_void) -> Status>(b"heif_init\0")
            {
                init(null());
            }
        }
        Some(Self {
            context_alloc: symbol!("heif_context_alloc"),
            context_free: symbol!("heif_context_free"),
            read: symbol!("heif_context_read_from_memory_without_copy"),
            primary: symbol!("heif_context_get_primary_image_handle"),
            handle_release: symbol!("heif_image_handle_release"),
            options_alloc: symbol!("heif_decoding_options_alloc"),
            options_free: symbol!("heif_decoding_options_free"),
            decode: symbol!("heif_decode_image"),
            image_release: symbol!("heif_image_release"),
            width: symbol!("heif_image_get_width"),
            height: symbol!("heif_image_get_height"),
            plane: symbol!("heif_image_get_plane_readonly"),
            have_decoder: symbol!("heif_have_decoder_for_format"),
            _library: library,
        })
    }
}

/// A libheif object released when dropped.
struct Owned<T>(*mut T, unsafe extern "C" fn(*mut T));

impl<T> Drop for Owned<T> {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the object came from libheif, is released by its own function, and once.
            unsafe { (self.1)(self.0) }
        }
    }
}

#[allow(unsafe_code)]
fn checked(status: Status) -> Result<(), Error> {
    if status.code == 0 {
        return Ok(());
    }
    let message = if status.message.is_null() {
        "no reason given".into()
    } else {
        // SAFETY: libheif's message is a NUL-terminated string that outlives this copy.
        unsafe { CStr::from_ptr(status.message) }.to_string_lossy()
    };
    Err(Error::Failed(format!("libheif: {message}")))
}

#[allow(unsafe_code)]
pub(super) fn decode(bytes: &[u8], size: (u32, u32)) -> Result<Frame, Error> {
    static LIBHEIF: OnceLock<Option<Libheif>> = OnceLock::new();
    let heif = LIBHEIF
        .get_or_init(Libheif::open)
        .as_ref()
        .ok_or(Error::NoDecoder(NO_LIBRARY))?;
    // SAFETY: every call follows `heif.h`. `bytes` outlives `context`, which reads it in place;
    // `Owned` releases each object after the ones made from it; the plane is copied while its image
    // is alive, and only within the rows and stride libheif gives for it.
    unsafe {
        if (heif.have_decoder)(COMPRESSION_HEVC) == 0 {
            return Err(Error::NoDecoder(NO_HEVC));
        }
        let context = Owned((heif.context_alloc)(), heif.context_free);
        let options = Owned((heif.options_alloc)(), heif.options_free);
        if context.0.is_null() || options.0.is_null() {
            return Err(Error::Failed("libheif could not start".into()));
        }
        (*options.0).ignore_transformations = 1;
        checked((heif.read)(
            context.0,
            bytes.as_ptr().cast(),
            bytes.len(),
            null(),
        ))?;
        let mut handle = Owned(null_mut(), heif.handle_release);
        checked((heif.primary)(context.0, &mut handle.0))?;
        let mut image = Owned(null_mut(), heif.image_release);
        checked((heif.decode)(
            handle.0,
            &mut image.0,
            COLORSPACE_RGB,
            CHROMA_INTERLEAVED_RGBA,
            options.0,
        ))?;
        let side = |value: c_int| u32::try_from(value).unwrap_or(0);
        let width = side((heif.width)(image.0, CHANNEL_INTERLEAVED));
        let height = side((heif.height)(image.0, CHANNEL_INTERLEAVED));
        if width == 0 || height == 0 || width > size.0 || height > size.1 {
            return Err(crate::unexpected((width, height), size));
        }
        let mut stride = 0;
        let plane = (heif.plane)(image.0, CHANNEL_INTERLEAVED, &mut stride);
        let row = width as usize * 4;
        let stride = usize::try_from(stride).unwrap_or(0);
        if plane.is_null() || stride < row {
            return Err(Error::Failed("libheif gave no pixels".into()));
        }
        let mut rgba = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            rgba.extend_from_slice(std::slice::from_raw_parts(plane.add(y * stride), row));
        }
        Ok(Frame {
            width,
            height,
            rgba,
        })
    }
}
