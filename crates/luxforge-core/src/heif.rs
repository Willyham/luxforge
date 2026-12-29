//! What a HEIC's container says of its photo (`docs/design/heic.md`): the size, turn, colour and
//! EXIF of the primary item, read from the `meta` box without decoding a pixel.
//!
//! The walk is over one `meta` box held in memory, so both the whole-file read and the bounded
//! header read use it. Every offset is checked, and the lists are bounded by the box.
use crate::Error;

/// The longest `meta` box read: a 48-megapixel iPhone photo's is under 16 KiB.
pub(crate) const MAX_META_BYTES: u64 = 128 * 1024;

/// The brands of a file whose image is HEVC-coded.
const HEVC_BRANDS: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];

/// The colour an item declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Colour {
    /// An embedded ICC profile.
    Icc(Vec<u8>),
    /// The numbers of ITU-T H.273: colour primaries and transfer characteristics.
    Coded { primaries: u16, transfer: u16 },
}

/// The part of the coded picture that is the photo, in stored pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The primary item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Photo {
    /// The coded size, before `crop` and `orientation`.
    pub coded: (u32, u32),
    pub crop: Option<Crop>,
    /// The turn and flip of `irot` and `imir` as an EXIF orientation, 1 to 8. The EXIF block's own
    /// orientation repeats it and is not applied, as the format requires.
    pub orientation: u8,
    pub colour: Option<Colour>,
    /// Where the EXIF block's TIFF structure is in the file.
    pub exif: Option<(u64, u64)>,
    /// Where the coded pictures' data ends in the file.
    pub end: u64,
}

impl Photo {
    /// The size as stored, before `orientation`.
    pub(crate) fn size(&self) -> (u32, u32) {
        self.crop
            .map_or(self.coded, |crop| (crop.width, crop.height))
    }
}

/// Whether a file starting with `head` is a HEIC: an `ftyp` box naming an HEVC image brand, or
/// only the general image brand. An AVIF names its own brand and is none.
pub(crate) fn is_heic(head: &[u8]) -> bool {
    let Some((kind, body, _)) = next_box(head, true) else {
        return false;
    };
    if &kind != b"ftyp" {
        return false;
    }
    let mut brands = body
        .chunks_exact(4)
        .enumerate()
        // The second word is the major brand's version.
        .filter(|(index, _)| *index != 1)
        .map(|(_, brand)| brand);
    let names = |wanted: &[u8; 4]| brands.clone().any(|brand| brand == wanted);
    if names(b"avif") || names(b"avis") {
        return false;
    }
    names(b"mif1") || brands.any(|brand| HEVC_BRANDS.iter().any(|hevc| brand == *hevc))
}

/// The box at the start of `bytes`: its type, its body and what follows it. A box that runs past
/// `bytes` is cut there when `cut` is set, and otherwise none.
fn next_box(bytes: &[u8], cut: bool) -> Option<([u8; 4], &[u8], &[u8])> {
    let mut at = Reader(bytes);
    let size = at.uint(4)?;
    let kind = at.array()?;
    let (size, header) = match size {
        0 => (bytes.len() as u64, 8),
        1 => (at.uint(8)?, 16),
        size => (size, 8),
    };
    let mut end = usize::try_from(size).ok()?;
    if cut {
        end = end.min(bytes.len());
    }
    Some((kind, bytes.get(header..end)?, bytes.get(end..)?))
}

/// The body of `file`'s top-level `meta` box.
fn meta_box(mut file: &[u8]) -> Option<&[u8]> {
    while let Some((kind, body, rest)) = next_box(file, false) {
        if &kind == b"meta" {
            return Some(body);
        }
        file = rest;
    }
    None
}

/// The photo of a whole HEIC file.
pub(crate) fn photo(file: &[u8]) -> Result<Photo, Error> {
    let body = meta_box(file).ok_or_else(|| Error::decode("the HEIC holds no photo"))?;
    let start = body.as_ptr() as u64 - file.as_ptr() as u64;
    let mut photo = parse(body, start)?;
    // macOS draws what is missing as black and says nothing.
    if photo.end > file.len() as u64 {
        return Err(Error::decode("the HEIC is cut short"));
    }
    photo.exif = photo
        .exif
        .and_then(|(at, length)| tiff_in_exif(at, length, |at| byte_word(file, at)));
    Ok(photo)
}

fn byte_word(file: &[u8], at: u64) -> Option<[u8; 4]> {
    let at = usize::try_from(at).ok()?;
    file.get(at..at.checked_add(4)?)?.try_into().ok()
}

/// The TIFF structure inside the EXIF item at `at`, whose first four bytes are the offset from
/// their end to it.
pub(crate) fn tiff_in_exif(
    at: u64,
    length: u64,
    mut word: impl FnMut(u64) -> Option<[u8; 4]>,
) -> Option<(u64, u64)> {
    let skip = 4 + u64::from(u32::from_be_bytes(word(at)?));
    (skip < length).then_some((at.checked_add(skip)?, length - skip))
}

#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    /// A big-endian number of `bytes` bytes, 0 to 8.
    fn uint(&mut self, bytes: usize) -> Option<u64> {
        Some(
            self.take(bytes)?
                .iter()
                .fold(0, |value, byte| value << 8 | u64::from(*byte)),
        )
    }

    /// A full box's version and flags.
    fn version(&mut self) -> Option<(u8, u32)> {
        let word = self.uint(4)? as u32;
        Some(((word >> 24) as u8, word & 0x00ff_ffff))
    }
}

/// A turn followed by a flip, the form every order of `irot` and `imir` comes down to.
#[derive(Clone, Copy, Default)]
struct Turn {
    /// Quarter turns anticlockwise.
    quarters: u8,
    /// Then mirrored left to right.
    mirrored: bool,
}

impl Turn {
    fn rotate(&mut self, quarters: u8) {
        // A turn after a mirror is the opposite turn before it.
        let quarters = if self.mirrored {
            4 - quarters % 4
        } else {
            quarters
        };
        self.quarters = (self.quarters + quarters) % 4;
    }

    fn mirror(&mut self, left_to_right: bool) {
        // Top to bottom is left to right after a half turn.
        if !left_to_right {
            self.rotate(2);
        }
        self.mirrored = !self.mirrored;
    }

    fn exif(self) -> u8 {
        match (self.quarters, self.mirrored) {
            (0, false) => 1,
            (1, false) => 8,
            (2, false) => 3,
            (_, false) => 6,
            (0, true) => 2,
            (1, true) => 7,
            (2, true) => 4,
            (_, true) => 5,
        }
    }
}

/// The primary item of the `meta` box `body`, which starts at `start` in its file. `exif` is the
/// whole EXIF item, for [`tiff_in_exif`].
pub(crate) fn parse(body: &[u8], start: u64) -> Result<Photo, Error> {
    let damaged = || Error::decode("the HEIC's header is damaged");
    let mut children = body.get(4..).ok_or_else(damaged)?;
    let (mut pitm, mut iinf, mut iloc, mut iprp, mut idat) = (None, None, None, None, None);
    while let Some((kind, child, rest)) = next_box(children, false) {
        match &kind {
            b"pitm" => pitm = Some(child),
            b"iinf" => iinf = Some(child),
            b"iloc" => iloc = Some(child),
            b"iprp" => iprp = Some(child),
            b"idat" => idat = Some(child),
            _ => {}
        }
        children = rest;
    }
    let primary = pitm.and_then(primary_item).ok_or_else(damaged)?;
    let items = iinf.and_then(items).ok_or_else(damaged)?;
    let kind = items.iter().find(|item| item.0 == primary);
    match kind.map(|(_, kind)| kind) {
        Some(b"hvc1" | b"grid" | b"iden" | b"iovl") => {}
        Some(kind) => {
            return Err(Error::unsupported_input(format!(
                "a HEIF photo coded as {}; Luxforge opens HEVC ones (HEIC)",
                String::from_utf8_lossy(kind)
            )));
        }
        None => return Err(damaged()),
    }
    let mut photo = iprp
        .and_then(|iprp| properties(iprp, primary))
        .ok_or_else(damaged)?;
    let idat = idat.map(|idat| start + (idat.as_ptr() as u64 - body.as_ptr() as u64));
    photo.exif = items
        .iter()
        .find(|(_, kind)| kind == b"Exif")
        .and_then(|(id, _)| location(iloc?, *id, idat));
    if let Some(iloc) = iloc {
        each_run(iloc, |run| {
            let coded = || items.contains(&(run.item, *b"hvc1"));
            let end = run.offset.saturating_add(run.length);
            if run.method == 0 && end > photo.end && coded() {
                photo.end = end;
            }
        })
        .ok_or_else(damaged)?;
    }
    Ok(photo)
}

fn primary_item(body: &[u8]) -> Option<u64> {
    let mut at = Reader(body);
    let (version, _) = at.version()?;
    at.uint(if version == 0 { 2 } else { 4 })
}

/// Every item's number and type.
fn items(body: &[u8]) -> Option<Vec<(u64, [u8; 4])>> {
    let mut at = Reader(body);
    let (version, _) = at.version()?;
    at.uint(if version == 0 { 2 } else { 4 })?;
    let mut items = Vec::new();
    let mut rest = at.0;
    while let Some((kind, entry, after)) = next_box(rest, false) {
        rest = after;
        let mut at = Reader(entry);
        let (version, _) = at.version()?;
        if &kind != b"infe" || version < 2 {
            continue;
        }
        let id = at.uint(if version == 2 { 2 } else { 4 })?;
        at.uint(2)?;
        items.push((id, at.array()?));
    }
    Some(items)
}

/// Where item `wanted` is in the file, when it is one run of the file or of `idat`, the inner data
/// box starting there.
fn location(body: &[u8], wanted: u64, idat: Option<u64>) -> Option<(u64, u64)> {
    let mut found = None;
    each_run(body, |run| {
        if run.item == wanted && run.of == 1 {
            found = Some(run);
        }
    })?;
    let run = found?;
    let from = match run.method {
        0 => 0,
        1 => idat?,
        _ => return None,
    };
    Some((from.checked_add(run.offset)?, run.length))
}

/// One run of an item's data.
struct Run {
    item: u64,
    /// What `offset` counts from: 0 the file, 1 the `idat` box, 2 another item.
    method: u64,
    /// How many runs the item has.
    of: u64,
    offset: u64,
    length: u64,
}

/// Every run of every item in the `iloc` box `body`.
fn each_run(body: &[u8], mut visit: impl FnMut(Run)) -> Option<()> {
    let mut at = Reader(body);
    let (version, _) = at.version()?;
    let sizes = at.uint(2)? as usize;
    let (offset, length) = (sizes >> 12, sizes >> 8 & 15);
    let (base, index) = (sizes >> 4 & 15, if version == 0 { 0 } else { sizes & 15 });
    // A run of no bytes would let a short box declare endless ones.
    if [offset, length, base, index].iter().any(|size| *size > 8) || length == 0 {
        return None;
    }
    let wide = if version < 2 { 2 } else { 4 };
    let count = at.uint(wide)?;
    for _ in 0..count {
        let item = at.uint(wide)?;
        let method = if version == 0 { 0 } else { at.uint(2)? & 15 };
        at.uint(2)?;
        let base = at.uint(base)?;
        let of = at.uint(2)?;
        for _ in 0..of {
            at.uint(index)?;
            let offset = base.checked_add(at.uint(offset)?)?;
            visit(Run {
                item,
                method,
                of,
                offset,
                length: at.uint(length)?,
            });
        }
    }
    Some(())
}

/// The properties of item `primary`, applied in the order it lists them.
fn properties(iprp: &[u8], primary: u64) -> Option<Photo> {
    let (mut held, mut wanted) = (Vec::new(), Vec::new());
    let mut rest = iprp;
    while let Some((kind, body, after)) = next_box(rest, false) {
        rest = after;
        match &kind {
            b"ipco" => {
                let mut rest = body;
                while let Some((kind, body, after)) = next_box(rest, false) {
                    held.push((kind, body));
                    rest = after;
                }
            }
            b"ipma" => wanted.extend(associations(body, primary)?),
            _ => {}
        }
    }
    let mut coded = None;
    let mut crop = None;
    let mut turn = Turn::default();
    let mut colour = None;
    for index in wanted {
        // Counted from 1; 0 names none.
        let Some((kind, body)) = index.checked_sub(1).and_then(|index| held.get(index)) else {
            continue;
        };
        let mut at = Reader(body);
        match kind {
            b"ispe" => {
                at.version()?;
                coded = Some((at.uint(4)? as u32, at.uint(4)? as u32));
            }
            b"clap" => crop = Some(at),
            b"irot" => turn.rotate(at.uint(1)? as u8 & 3),
            b"imir" => turn.mirror(at.uint(1)? & 1 == 1),
            b"colr" => match &at.array()? {
                b"prof" | b"rICC" => colour = Some(Colour::Icc(at.0.to_vec())),
                // An ICC profile beside it is the more exact.
                b"nclx" if colour.is_none() => {
                    colour = Some(Colour::Coded {
                        primaries: at.uint(2)? as u16,
                        transfer: at.uint(2)? as u16,
                    });
                }
                _ => {}
            },
            _ => {}
        }
    }
    let coded = coded?;
    Some(Photo {
        coded,
        crop: match crop {
            Some(crop) => clean_aperture(crop, coded)?,
            None => None,
        },
        orientation: turn.exif(),
        colour,
        exif: None,
        end: 0,
    })
}

/// The places in the property list, counted from 1, that `ipma` gives item `primary`.
fn associations(body: &[u8], primary: u64) -> Option<Vec<usize>> {
    let mut at = Reader(body);
    let (version, flags) = at.version()?;
    let count = at.uint(4)?;
    for _ in 0..count {
        let id = at.uint(if version == 0 { 2 } else { 4 })?;
        let places = at.uint(1)?;
        let mut found = Vec::new();
        for _ in 0..places {
            // The top bit marks a property a reader must understand.
            found.push(if flags & 1 == 1 {
                at.uint(2)? as usize & 0x7fff
            } else {
                at.uint(1)? as usize & 0x7f
            });
        }
        if id == primary {
            return Some(found);
        }
    }
    Some(Vec::new())
}

/// The crop a `clap` box declares: a size, and the offset of its centre from the picture's, each a
/// fraction. `Some(None)` when it keeps the whole picture, and `None` when it reaches outside it.
fn clean_aperture(mut at: Reader, coded: (u32, u32)) -> Option<Option<Crop>> {
    let mut fraction = || {
        let (value, over) = (at.uint(4)? as u32, at.uint(4)? as u32);
        (over != 0).then(|| f64::from(value as i32) / f64::from(over))
    };
    let (width, height) = (fraction()?, fraction()?);
    let (across, down) = (fraction()?, fraction()?);
    let side = |size: f64, offset: f64, coded: u32| {
        let from = (offset + (f64::from(coded) - size) / 2.0).round();
        let size = size.round();
        (size >= 1.0 && from >= 0.0 && from + size <= f64::from(coded))
            .then_some((from as u32, size as u32))
    };
    let (x, width) = side(width, across, coded.0)?;
    let (y, height) = side(height, down, coded.1)?;
    let crop = Crop {
        x,
        y,
        width,
        height,
    };
    Some(((width, height) != coded).then_some(crop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorKind, picture};
    use std::io::Cursor;

    // Made by `fixtures/heic/make.sh`: four flat quarters, red, green, blue and yellow, 96×64.
    const TURNED: &[u8] = include_bytes!("../../../fixtures/heic/turned.heic");
    const ODD: &[u8] = include_bytes!("../../../fixtures/heic/odd.heic");
    const P3: &[u8] = include_bytes!("../../../fixtures/heic/p3.heic");
    const PQ: &[u8] = include_bytes!("../../../fixtures/heic/pq.heic");

    /// The decoded original, or `None` where this system has no HEVC decoder. CI, which installs
    /// one, sets `LUXFORGE_REQUIRE_HEIC=1` so that a missing one fails there.
    fn opened(bytes: &[u8]) -> Option<crate::SourceImage> {
        match crate::source::open_source_bytes(bytes.to_vec()) {
            Ok(image) => Some(image),
            Err(error)
                if error.kind == ErrorKind::UnsupportedInput
                    && std::env::var_os("LUXFORGE_REQUIRE_HEIC")
                        .is_none_or(|set| set.is_empty()) =>
            {
                eprintln!("SKIPPED: {}", error.detail);
                None
            }
            Err(error) => panic!("{error:?}"),
        }
    }

    fn near(image: &crate::SourceImage, x: u32, y: u32, code: [u8; 3]) {
        let at = (y * image.width + x) as usize * 4;
        let pixel = &image.rgba[at..at + 4];
        assert!(
            pixel.iter().zip(code).all(|(a, b)| a.abs_diff(b) <= 6) && pixel[3] == 255,
            "{pixel:?} at {x},{y}, expected {code:?}"
        );
    }

    #[test]
    fn a_heic_says_its_size_turn_and_date_without_a_decoder() {
        assert_eq!(picture::format(TURNED), Some(picture::Format::Heic));
        let photo = photo(TURNED).unwrap();
        assert_eq!((photo.coded, photo.orientation), ((96, 64), 6));
        let read = crate::export::metadata::header::read_header(
            &mut Cursor::new(TURNED),
            TURNED.len() as u64,
        )
        .unwrap()
        .header;
        let size = read.dimensions.unwrap();
        assert_eq!((size.width, size.height), (96, 64));
        assert_eq!(read.orientation, Some(6));
        assert_eq!(read.model.as_deref(), Some("iPhone 15"));
        assert_eq!(read.capture_time.unwrap().local.hour, 10);
    }

    #[test]
    fn a_heic_opens_upright_with_its_capture_details() {
        let Some(image) = opened(TURNED) else { return };
        assert_eq!((image.width, image.height), (64, 96));
        // Turned a quarter clockwise: the stored bottom left is at the top left.
        near(&image, 5, 5, [50, 70, 200]);
        near(&image, 58, 5, [200, 40, 40]);
        near(&image, 5, 90, [220, 200, 60]);
        near(&image, 58, 90, [40, 180, 60]);
    }

    /// An encoder pads an odd side and crops it off again.
    #[test]
    fn a_heics_crop_is_applied() {
        assert_eq!(photo(ODD).unwrap().size(), (95, 63));
        let Some(image) = opened(ODD) else { return };
        assert_eq!((image.width, image.height), (95, 63));
        near(&image, 90, 58, [220, 200, 60]);
    }

    #[test]
    fn a_display_p3_heic_becomes_srgb_and_an_hdr_one_is_refused() {
        assert!(
            picture::header(P3, picture::Format::Heic)
                .unwrap()
                .icc
                .is_some()
        );
        let refused = picture::header(PQ, picture::Format::Heic).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::UnsupportedInput);
        assert!(refused.detail.contains("HDR"), "{}", refused.detail);
        let Some(image) = opened(P3) else { return };
        // P3's red is outside sRGB: more red than its code, and less green and blue.
        let pixel = &image.rgba[..3];
        assert!(pixel[0] > 206 && pixel[1] < 34, "{pixel:?}");
    }

    /// Every order of a turn and a flip is the EXIF orientation that places the corners alike.
    #[test]
    fn turns_and_flips_compose_to_an_exif_orientation() {
        let turn = |quarters: Option<u8>, flip: Option<bool>, flip_first: bool| {
            let mut turn = Turn::default();
            if flip_first && let Some(flip) = flip {
                turn.mirror(flip);
            }
            turn.rotate(quarters.unwrap_or(0));
            if !flip_first && let Some(flip) = flip {
                turn.mirror(flip);
            }
            turn.exif()
        };
        assert_eq!(
            [0, 1, 2, 3].map(|quarters| turn(Some(quarters), None, false)),
            [1, 8, 3, 6]
        );
        assert_eq!([true, false].map(|f| turn(None, Some(f), false)), [2, 4]);
        // Anticlockwise then top to bottom is the transpose; the other way round, the transverse.
        assert_eq!(turn(Some(1), Some(false), false), 5);
        assert_eq!(turn(Some(1), Some(false), true), 7);
        assert_eq!(turn(Some(3), Some(false), false), 7);
    }

    #[test]
    fn a_damaged_heic_and_an_avif_are_refused() {
        for cut in 0..TURNED.len() {
            // Never a panic, whatever is missing.
            let _ = photo(&TURNED[..cut]);
        }
        // A decoder may fill in what is missing, so the cut is found before it.
        let refused = picture::header(&TURNED[..500], picture::Format::Heic).unwrap_err();
        assert!(refused.detail.contains("cut short"), "{}", refused.detail);
        let mut avif = TURNED.to_vec();
        avif[8..12].copy_from_slice(b"avif");
        assert!(!is_heic(&avif));
        let mut coded = TURNED.to_vec();
        let at = coded.windows(4).position(|four| four == b"hvc1").unwrap();
        coded[at..at + 4].copy_from_slice(b"av01");
        let refused = photo(&coded).unwrap_err();
        assert!(refused.detail.contains("av01"), "{}", refused.detail);
    }
}
