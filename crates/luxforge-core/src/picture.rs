//! PNG, TIFF and HEIC originals beside JPEG (`docs/design/png-and-tiff.md`, `docs/design/heic.md`):
//! telling a plain picture from a RAW, and decoding one to the same 8-bit sRGB frame a JPEG decodes to.
//!
//! A TIFF's magic is also that of NEF, ARW, CR2, PEF and DNG files, so a TIFF is a picture only
//! when its first image is a full-size rendered one in a compression a picture is written in.
use crate::{
    Error,
    heif::{self, Colour, Photo},
    source::JPEG_LIMITS,
};
use image::{DynamicImage, ImageDecoder, ImageError, codecs::png::PngDecoder};
use std::io::Cursor;
use tiff::{
    ColorType, TiffError,
    decoder::{Decoder, DecodingResult},
    tags::Tag,
};

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Memory one decode may take beside its input: the largest frame at four 16-bit channels, and as
/// much again for the decoder.
const MAX_ALLOCATION: u64 = 2 * 8 * JPEG_LIMITS.max_pixels;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Tiff,
    Heic,
}

/// Whether `bytes` are a picture the byte path decodes, a JPEG, PNG, HEIC or plain TIFF, rather
/// than a RAW.
pub(crate) fn is_picture(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8]) || format(bytes).is_some()
}

/// The PNG, HEIC or plain TIFF `bytes` are, if any.
pub(crate) fn format(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(PNG_MAGIC) {
        Some(Format::Png)
    } else if heif::is_heic(bytes) {
        Some(Format::Heic)
    } else {
        plain_tiff(bytes).then_some(Format::Tiff)
    }
}

/// Whether `bytes` are a TIFF whose first image is a rendered picture at full size: grey, palette
/// or RGB (a palette is then refused by name), uncompressed or in LZW, Deflate or PackBits, and no
/// DNG. A NEF's or an ARW's first image is marked reduced or JPEG-compressed, a CR2's is
/// JPEG-compressed, and a PEF's or a DNG's is sensor data or carries a DNG version.
fn plain_tiff(bytes: &[u8]) -> bool {
    let little = match bytes.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return false,
    };
    let short = |at: usize| {
        let pair: [u8; 2] = bytes.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let long = |at: usize| {
        let word: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(word)
        } else {
            u32::from_be_bytes(word)
        })
    };
    let read = || {
        let first = long(4)? as usize;
        let count = usize::from(short(first)?);
        let (mut reduced, mut compression, mut photometric, mut dng) = (0, 1, None, false);
        for entry in 0..count {
            let at = first.checked_add(2 + 12 * entry)?;
            let value = match short(at + 2)? {
                3 => u32::from(short(at + 8)?),
                _ => long(at + 8)?,
            };
            match short(at)? {
                254 => reduced = value,
                259 => compression = value,
                262 => photometric = Some(value),
                50706 => dng = true,
                _ => {}
            }
        }
        // Bit 0 marks a reduced copy of another image.
        Some(
            !dng && reduced & 1 == 0
                && matches!(photometric, Some(0..=3))
                && matches!(compression, 1 | 5 | 8 | 32773 | 32946),
        )
    };
    read().unwrap_or(false)
}

fn png_failed(error: ImageError) -> Error {
    match error {
        ImageError::Limits(_) => too_large(),
        ImageError::Unsupported(reason) => Error::unsupported_input(reason.to_string()),
        other => Error::decode(other.to_string()),
    }
}

fn tiff_failed(error: TiffError) -> Error {
    match error {
        TiffError::LimitsExceeded => too_large(),
        TiffError::UnsupportedError(reason) => Error::unsupported_input(reason.to_string()),
        other => Error::decode(other.to_string()),
    }
}

fn too_large() -> Error {
    Error::resource_limit("the picture is too large")
}

/// What a PNG, TIFF or HEIC says of itself before a pixel is decoded.
#[derive(Debug, Default)]
pub(crate) struct Header {
    /// The size as stored, before `orientation`.
    pub width: u32,
    pub height: u32,
    /// EXIF orientation, 1 to 8.
    pub orientation: u8,
    pub icc: Option<Vec<u8>>,
    /// The components a JPEG of the same colour would hold: 1 for grey, 3 for colour.
    pub components: u8,
    /// A PNG's or HEIC's EXIF block, as a TIFF structure.
    pub exif: Option<Vec<u8>>,
}

fn check_size(width: u32, height: u32) -> Result<(), Error> {
    if width == 0 || height == 0 {
        return Err(Error::decode("the picture has no pixels"));
    }
    if width > JPEG_LIMITS.max_side
        || height > JPEG_LIMITS.max_side
        || u64::from(width) * u64::from(height) > JPEG_LIMITS.max_pixels
    {
        return Err(too_large());
    }
    Ok(())
}

type OpenPng<'a> = (PngDecoder<Cursor<&'a [u8]>>, Header);
type OpenTiff<'a> = (Decoder<Cursor<&'a [u8]>>, Header, ColorType);

fn open_png(bytes: &[u8]) -> Result<OpenPng<'_>, Error> {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_ALLOCATION);
    let mut decoder = PngDecoder::with_limits(Cursor::new(bytes), limits).map_err(png_failed)?;
    let (width, height) = decoder.dimensions();
    check_size(width, height)?;
    let header = Header {
        width,
        height,
        orientation: decoder
            .orientation()
            .map_or(1, |orientation| orientation.to_exif()),
        icc: decoder.icc_profile().map_err(png_failed)?,
        components: if decoder.color_type().has_color() {
            3
        } else {
            1
        },
        exif: decoder.exif_metadata().ok().flatten(),
    };
    Ok((decoder, header))
}

fn open_tiff(bytes: &[u8]) -> Result<OpenTiff<'_>, Error> {
    let mut limits = tiff::decoder::Limits::default();
    limits.decoding_buffer_size = MAX_ALLOCATION as usize;
    limits.intermediate_buffer_size = MAX_ALLOCATION as usize;
    let mut decoder = Decoder::new(Cursor::new(bytes))
        .map_err(tiff_failed)?
        .with_limits(limits);
    let (width, height) = decoder.dimensions().map_err(tiff_failed)?;
    check_size(width, height)?;
    let colour = decoder.colortype().map_err(tiff_failed)?;
    let components = match colour {
        ColorType::Gray(8 | 16) | ColorType::GrayA(8 | 16) => 1,
        ColorType::RGB(8 | 16) | ColorType::RGBA(8 | 16) => 3,
        other => {
            return Err(Error::unsupported_input(format!(
                "a TIFF in {other:?}; Luxforge opens grey and RGB with 8 or 16 bits"
            )));
        }
    };
    let planar = decoder
        .find_tag_unsigned::<u16>(Tag::PlanarConfiguration)
        .map_err(tiff_failed)?;
    if components == 3 && planar.is_some_and(|planar| planar != 1) {
        return Err(Error::unsupported_input(
            "a TIFF whose channels are stored apart; save it interleaved",
        ));
    }
    let orientation = decoder
        .find_tag_unsigned::<u8>(Tag::Orientation)
        .ok()
        .flatten()
        .filter(|orientation| (1..=8).contains(orientation))
        .unwrap_or(1);
    let icc = match decoder.find_tag(Tag::IccProfile).map_err(tiff_failed)? {
        Some(_) => Some(
            decoder
                .get_tag_u8_vec(Tag::IccProfile)
                .map_err(tiff_failed)?,
        ),
        None => None,
    };
    let header = Header {
        width,
        height,
        orientation,
        icc,
        components,
        exif: None,
    };
    Ok((decoder, header, colour))
}

fn heif_failed(error: luxforge_heif::Error) -> Error {
    match error {
        luxforge_heif::Error::NoDecoder(reason) => Error::unsupported_input(reason),
        luxforge_heif::Error::Failed(reason) => Error::decode(reason),
    }
}

fn open_heic(bytes: &[u8]) -> Result<(Photo, Header), Error> {
    let photo = heif::photo(bytes)?;
    check_size(photo.coded.0, photo.coded.1)?;
    let (width, height) = photo.size();
    let icc = match &photo.colour {
        None => None,
        Some(Colour::Icc(profile)) => Some(profile.clone()),
        Some(Colour::Coded {
            primaries,
            transfer,
        }) => coded_profile(*primaries, *transfer)?,
    };
    let exif = photo.exif.and_then(|(at, length)| {
        let at = usize::try_from(at).ok()?;
        let end = at.checked_add(usize::try_from(length).ok()?)?;
        bytes.get(at..end).map(<[u8]>::to_vec)
    });
    let header = Header {
        width,
        height,
        orientation: photo.orientation,
        icc,
        components: 3,
        exif,
    };
    Ok((photo, header))
}

/// The profile of a colour named by its H.273 numbers: none for sRGB, which a video-style or
/// unspecified transfer is also read as, and Display P3's for its primaries. The high-dynamic-range
/// transfers and other primaries are refused.
fn coded_profile(primaries: u16, transfer: u16) -> Result<Option<Vec<u8>>, Error> {
    match (primaries, transfer) {
        (_, 16 | 18) => Err(Error::unsupported_input(
            "an HDR HEIC (PQ or HLG); Luxforge opens standard-range ones",
        )),
        (1 | 2, 1 | 2 | 6 | 13) => Ok(None),
        (12, 1 | 2 | 6 | 13) => {
            let mut profile = moxcms::ColorProfile::new_display_p3();
            // Its coded numbers name DCI-P3, which its matrix and curves are not.
            profile.cicp = None;
            profile
                .encode()
                .map(Some)
                .map_err(|error| Error::internal(error.to_string()))
        }
        _ => Err(Error::unsupported_profile(format!(
            "a HEIC in colour primaries {primaries} with transfer {transfer}; Luxforge opens sRGB, \
             Display P3 and embedded profiles"
        ))),
    }
}

/// The photo's stored pixels, cut to its crop unless the system's decoder already did.
fn decode_heic(bytes: &[u8]) -> Result<(Header, Vec<u8>), Error> {
    let (photo, header) = open_heic(bytes)?;
    let frame = luxforge_heif::decode(bytes, photo.coded).map_err(heif_failed)?;
    let size = (frame.width, frame.height);
    if size == (header.width, header.height) {
        return Ok((header, frame.rgba));
    }
    let Some(crop) = photo.crop.filter(|_| size == photo.coded) else {
        return Err(Error::decode(format!(
            "the HEIC decoded to {}×{} pixels but declares {}×{}",
            size.0, size.1, photo.coded.0, photo.coded.1
        )));
    };
    let row = crop.width as usize * 4;
    let mut rgba = Vec::with_capacity(row * crop.height as usize);
    for y in crop.y..crop.y + crop.height {
        let from = (y as usize * size.0 as usize + crop.x as usize) * 4;
        rgba.extend_from_slice(&frame.rgba[from..from + row]);
    }
    Ok((header, rgba))
}

/// The header of a PNG, TIFF or HEIC of `format`, checked as [`decode`] checks it.
pub(crate) fn header(bytes: &[u8], format: Format) -> Result<Header, Error> {
    match format {
        Format::Png => open_png(bytes).map(|(_, header)| header),
        Format::Tiff => open_tiff(bytes).map(|(_, header, _)| header),
        Format::Heic => open_heic(bytes).map(|(_, header)| header),
    }
}

/// Decode a PNG, TIFF or HEIC of `format` to 8-bit RGBA as stored, not yet turned upright and in its own
/// profile's colour. 16-bit samples are rounded to 8, and a transparent pixel is laid over white.
pub(crate) fn decode(bytes: &[u8], format: Format) -> Result<(Header, Vec<u8>), Error> {
    let (header, mut rgba) = match format {
        Format::Png => {
            let (decoder, header) = open_png(bytes)?;
            let image = DynamicImage::from_decoder(decoder).map_err(png_failed)?;
            (header, image.into_rgba8().into_raw())
        }
        Format::Tiff => {
            let (mut decoder, header, colour) = open_tiff(bytes)?;
            let samples = match decoder.read_image().map_err(tiff_failed)? {
                DecodingResult::U8(samples) => samples,
                DecodingResult::U16(samples) => samples
                    .iter()
                    .map(|&sample| ((u32::from(sample) * 255 + 32767) / 65535) as u8)
                    .collect(),
                _ => {
                    return Err(Error::unsupported_input(
                        "a TIFF of other than whole numbers",
                    ));
                }
            };
            let count = header.width as usize * header.height as usize;
            let channels = usize::from(colour.num_samples());
            if samples.len() != count * channels {
                return Err(Error::decode(
                    "the TIFF holds fewer pixels than it declares",
                ));
            }
            let mut rgba = Vec::with_capacity(4 * count);
            for pixel in samples.chunks_exact(channels) {
                rgba.extend_from_slice(&match *pixel {
                    [grey] => [grey, grey, grey, 255],
                    [grey, alpha] => [grey, grey, grey, alpha],
                    [red, green, blue] => [red, green, blue, 255],
                    [red, green, blue, alpha, ..] => [red, green, blue, alpha],
                    [] => unreachable!("a TIFF pixel holds a sample"),
                });
            }
            (header, rgba)
        }
        Format::Heic => decode_heic(bytes)?,
    };
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 255 {
            for channel in &mut pixel[..3] {
                let over = u32::from(*channel) * alpha + 255 * (255 - alpha);
                *channel = ((over + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
    Ok((header, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    const SIZE: (u32, u32) = (3, 2);

    fn rgb() -> Vec<u8> {
        (0..18).map(|value| value * 14).collect()
    }

    fn png(pixels: &[u8], colour: ExtendedColorType) -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(pixels, SIZE.0, SIZE.1, colour)
            .unwrap();
        bytes
    }

    /// A TIFF of one uncompressed RGB strip with 8- or 16-bit samples and the extra short tags.
    fn tiff(pixels: &[u8], bits: u16, extra: &[(u16, u16)]) -> Vec<u8> {
        let mut tags: Vec<(u16, u16, u32, u32)> = vec![
            (256, 3, 1, SIZE.0),
            (257, 3, 1, SIZE.1),
            (259, 3, 1, 1),
            (262, 3, 1, 2),
            (277, 3, 1, 3),
            (278, 3, 1, SIZE.1),
            (279, 4, 1, pixels.len() as u32),
        ];
        for &(tag, value) in extra {
            tags.retain(|held| held.0 != tag);
            tags.push((tag, 3, 1, u32::from(value)));
        }
        let count = tags.len() + 2;
        let after = 8 + 2 + 12 * count + 4;
        tags.push((258, 3, 3, after as u32));
        tags.push((273, 4, 1, after as u32 + 6));
        tags.sort_unstable();
        let mut bytes = b"II*\0\x08\0\0\0".to_vec();
        bytes.extend((count as u16).to_le_bytes());
        for (tag, kind, number, value) in tags {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(kind.to_le_bytes());
            bytes.extend(number.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend([0; 4]);
        for _ in 0..3 {
            bytes.extend(bits.to_le_bytes());
        }
        bytes.extend(pixels);
        bytes
    }

    fn opaque(rgb: &[u8]) -> Vec<u8> {
        rgb.chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect()
    }

    #[test]
    fn a_png_and_a_tiff_decode_to_their_own_codes() {
        for bytes in [png(&rgb(), ExtendedColorType::Rgb8), tiff(&rgb(), 8, &[])] {
            assert!(is_picture(&bytes));
            let (header, pixels) = decode(&bytes, format(&bytes).unwrap()).unwrap();
            assert_eq!((header.width, header.height), SIZE);
            assert_eq!((header.orientation, header.components), (1, 3));
            assert_eq!(pixels, opaque(&rgb()));
        }
    }

    #[test]
    fn sixteen_bit_samples_round_to_eight() {
        let wide: Vec<u8> = rgb()
            .iter()
            .flat_map(|&code| (u16::from(code) * 257 + 100).to_le_bytes())
            .collect();
        let bytes = tiff(&wide, 16, &[]);
        let (_, pixels) = decode(&bytes, Format::Tiff).unwrap();
        assert_eq!(pixels, opaque(&rgb()));
    }

    #[test]
    fn transparency_is_laid_over_white() {
        let mut pixels: Vec<u8> = opaque(&rgb());
        pixels[..4].copy_from_slice(&[10, 20, 30, 0]);
        pixels[4..8].copy_from_slice(&[0, 0, 0, 128]);
        let bytes = png(&pixels, ExtendedColorType::Rgba8);
        let (_, decoded) = decode(&bytes, Format::Png).unwrap();
        assert_eq!(decoded[..8], [255, 255, 255, 255, 127, 127, 127, 255]);
        assert_eq!(decoded[8..], pixels[8..]);
    }

    #[test]
    fn a_tiffs_orientation_is_read_and_a_raws_first_image_is_no_picture() {
        let turned = tiff(&rgb(), 8, &[(274, 6)]);
        assert_eq!(header(&turned, Format::Tiff).unwrap().orientation, 6);
        // A NEF's reduced first image, a CR2's JPEG-compressed one, sensor data, a DNG.
        for extra in [(254, 1), (259, 6), (262, 32803), (50706, 1)] {
            assert_eq!(format(&tiff(&rgb(), 8, &[extra])), None, "{extra:?}");
        }
        assert_eq!(format(b"II*\0\xff\xff\xff\xff"), None);
        assert_eq!(format(b"IIRO\x08\0\0\0"), None);
    }

    #[test]
    fn a_cut_file_is_refused() {
        for (bytes, kind) in [
            (png(&rgb(), ExtendedColorType::Rgb8), Format::Png),
            (tiff(&rgb(), 8, &[]), Format::Tiff),
        ] {
            assert!(decode(&bytes[..bytes.len() - 9], kind).is_err());
        }
    }

    /// The whole byte path takes them: turned upright, with the size the index reads.
    #[test]
    fn a_picture_opens_upright_and_the_index_reads_its_stored_size() {
        let turned = tiff(&rgb(), 8, &[(274, 6)]);
        let image = crate::source::open_source_bytes(turned.clone()).unwrap();
        assert_eq!((image.width, image.height), (SIZE.1, SIZE.0));
        let codes = opaque(&rgb());
        assert_eq!(image.rgba[..4], codes[12..16], "the stored row 1 starts it");
        assert_eq!(image.rgba[4..8], codes[..4]);
        for bytes in [turned, png(&rgb(), ExtendedColorType::Rgb8)] {
            let read = crate::export::metadata::header::read_header(
                &mut Cursor::new(&bytes),
                bytes.len() as u64,
            )
            .unwrap();
            let size = read.header.dimensions.unwrap();
            assert_eq!((size.width, size.height), SIZE);
        }
    }
}
