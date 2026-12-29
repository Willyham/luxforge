//! ImageIO, part of macOS. It answers the image as stored, with the container's turn beside it as
//! a property, so no turn is applied here.
use crate::{Error, Frame};
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGColorSpaceModel, CGContext, CGImage, CGImageAlphaInfo,
};
use std::ptr::NonNull;

/// `CGImageSourceRef`, a CoreFoundation object.
type Source = CFType;

#[allow(unsafe_code)]
#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C-unwind" {
    fn CGImageSourceCreateWithData(
        data: &CFData,
        options: Option<&CFDictionary>,
    ) -> Option<NonNull<Source>>;
    fn CGImageSourceGetPrimaryImageIndex(source: &Source) -> usize;
    fn CGImageSourceCreateImageAtIndex(
        source: &Source,
        index: usize,
        options: Option<&CFDictionary>,
    ) -> Option<NonNull<CGImage>>;
}

#[allow(unsafe_code)]
fn open(bytes: &[u8]) -> Option<CFRetained<CGImage>> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: the declarations above are ImageIO's; each `Create` answers an object this owns, and
    // the source retains the data it reads.
    unsafe {
        let source = CFRetained::from_raw(CGImageSourceCreateWithData(&data, None)?);
        let index = CGImageSourceGetPrimaryImageIndex(&source);
        CGImageSourceCreateImageAtIndex(&source, index, None)
            .map(|image| CFRetained::from_raw(image))
    }
}

#[allow(unsafe_code)]
pub(super) fn decode(bytes: &[u8], size: (u32, u32)) -> Result<Frame, Error> {
    let failed = |reason: &str| Error::Failed(format!("macOS could not read the HEIC: {reason}"));
    let image = open(bytes).ok_or_else(|| failed("it does not decode"))?;
    let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
    let side = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let decoded = (side(width), side(height));
    if width == 0 || height == 0 || decoded.0 > size.0 || decoded.1 > size.1 {
        return Err(crate::unexpected(decoded, size));
    }
    // Drawn in the image's own colour space, so its codes are not converted.
    let space = CGImage::color_space(Some(&image))
        .filter(|space| CGColorSpace::model(Some(space)) == CGColorSpaceModel::RGB)
        .ok_or_else(|| failed("its colour is not RGB"))?;
    // White, which a transparent pixel is laid over.
    let mut rgba = vec![255; width * height * 4];
    // SAFETY: the context draws into `rgba`, which is `height` rows of `width × 4` bytes, outlives
    // it and is not touched until the context is dropped.
    let context = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or_else(|| failed("its colour space cannot be drawn in"))?;
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: width as f64,
            height: height as f64,
        },
    };
    CGContext::draw_image(Some(&context), frame, Some(&image));
    drop(context);
    for pixel in rgba.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    Ok(Frame {
        width: decoded.0,
        height: decoded.1,
        rgba,
    })
}
