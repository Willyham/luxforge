//! A cleaned frame as a photo keeps it (`docs/design/ai-denoise.md`, "The cleaned frame"): three
//! planes of camera RGB before white balance, coded in 14 bits on a square-root scale, predicted
//! from their neighbours and deflated in independent blocks, so every core reads its own.
use crate::{Error, artifacts::MAX_ARTIFACT_BYTES};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use luxforge_raw::PlanarRgb;
use std::{
    io::{Read, Write},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub(super) const FRAME_KIND: &str = "cleaned-frame";
const MAGIC: &[u8; 8] = b"LFCLEAN1";
const HEADER: usize = 24;
/// Rows of one plane in a block.
const BLOCK_ROWS: usize = 64;
/// The largest side and photograph a frame has.
const MAX_SIDE: u32 = 65_535;
const MAX_PIXELS: u64 = 256_000_000;
/// What is added before the square root, so values a little under black are kept.
const OFFSET: f32 = 0.01;
const TOP: f32 = 16_383.0;

/// `count` jobs over every core, each answering in its place; the first error ends the rest.
pub(super) fn each<T: Send>(
    count: usize,
    cancel: &AtomicBool,
    job: impl Fn(usize) -> Result<T, Error> + Sync,
) -> Result<Vec<T>, Error> {
    let lanes = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .min(count.max(1));
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(None);
    let mut slots: Vec<Option<T>> = std::iter::repeat_with(|| None).take(count).collect();
    let done = Mutex::new(&mut slots);
    let lock_failed = || failed.lock().unwrap_or_else(PoisonError::into_inner);
    std::thread::scope(|scope| {
        for _ in 0..lanes {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    if at >= count || lock_failed().is_some() {
                        return;
                    }
                    let answer = if cancel.load(Ordering::Relaxed) {
                        Err(Error::cancelled("noise reduction was cancelled"))
                    } else {
                        job(at)
                    };
                    match answer {
                        Ok(value) => {
                            done.lock().unwrap_or_else(PoisonError::into_inner)[at] = Some(value);
                        }
                        Err(error) => {
                            lock_failed().get_or_insert(error);
                        }
                    }
                }
            });
        }
    });
    drop(done);
    if let Some(error) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    Ok(slots.into_iter().flatten().collect())
}

/// The median of the left, the upper and the gradient's own prediction.
fn predict(left: u16, up: u16, corner: u16) -> u16 {
    let (left, up, corner) = (i32::from(left), i32::from(up), i32::from(corner));
    (left + up - corner).clamp(left.min(up), left.max(up)) as u16
}

/// What a code of a block is predicted from: nothing outside the block.
fn prediction(codes: &[u16], width: usize, at: usize) -> u16 {
    match (at >= width, !at.is_multiple_of(width)) {
        (false, false) => 0,
        (false, true) => codes[at - 1],
        (true, false) => codes[at - width],
        (true, true) => predict(codes[at - 1], codes[at - width], codes[at - width - 1]),
    }
}

/// The bytes of `frame`. A value that is not a number is refused.
pub(super) fn encode(frame: &PlanarRgb, cancel: &AtomicBool) -> Result<Vec<u8>, Error> {
    let width = frame.width as usize;
    let plane = frame.plane_len();
    let blocks: Vec<&[f32]> = frame
        .data
        .chunks(plane)
        .flat_map(|plane| plane.chunks(width * BLOCK_ROWS))
        .collect();
    let tops = each(blocks.len(), cancel, |i| {
        let mut top = 1.0_f32;
        for &value in blocks[i] {
            if !value.is_finite() {
                return Err(Error::incompatible(
                    "the noise reduction model answered a value that is not a number",
                ));
            }
            top = top.max(value);
        }
        Ok(top)
    })?;
    let top = tops.into_iter().fold(1.0, f32::max);
    let scale = TOP / (top + OFFSET).sqrt();
    let coded = each(blocks.len(), cancel, |i| {
        let codes: Vec<u16> = blocks[i]
            .iter()
            .map(|&value| ((value + OFFSET).max(0.0).sqrt() * scale).round() as u16)
            .collect();
        let mut bytes = vec![0; codes.len() * 2];
        let (high, low) = bytes.split_at_mut(codes.len());
        for (at, &code) in codes.iter().enumerate() {
            let step = code.wrapping_sub(prediction(&codes, width, at)) as i16;
            let folded = ((step << 1) ^ (step >> 15)) as u16;
            [high[at], low[at]] = folded.to_be_bytes();
        }
        let mut deflated = DeflateEncoder::new(Vec::new(), Compression::new(3));
        deflated
            .write_all(&bytes)
            .and_then(|()| deflated.finish())
            .map_err(|error| Error::internal(format!("a cleaned frame was not coded: {error}")))
    })?;
    let total: usize = coded.iter().map(Vec::len).sum();
    let mut bytes = Vec::with_capacity(HEADER + 4 * coded.len() + total);
    bytes.extend(MAGIC);
    bytes.extend(frame.width.to_le_bytes());
    bytes.extend(frame.height.to_le_bytes());
    bytes.extend(top.to_le_bytes());
    bytes.extend((coded.len() as u32).to_le_bytes());
    for block in &coded {
        bytes.extend((block.len() as u32).to_le_bytes());
    }
    for block in coded {
        bytes.extend(block);
    }
    if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
        return Err(Error::resource_limit(
            "this photo is too large to keep its cleaned copy",
        ));
    }
    Ok(bytes)
}

/// The frame `bytes` hold: what the RAW development reads.
pub(crate) fn decode_cleaned_frame(bytes: &[u8], cancel: &AtomicBool) -> Result<PlanarRgb, Error> {
    let corrupt = || Error::incompatible("the photo's cleaned copy cannot be read");
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|word| <[u8; 4]>::try_from(word).expect("four bytes"))
            .ok_or_else(corrupt)
    };
    if bytes.get(..8) != Some(MAGIC) {
        return Err(corrupt());
    }
    let (width, height) = (u32::from_le_bytes(word(8)?), u32::from_le_bytes(word(12)?));
    let top = f32::from_le_bytes(word(16)?);
    let count = u32::from_le_bytes(word(20)?) as usize;
    let sides = 1..=MAX_SIDE;
    if !sides.contains(&width)
        || !sides.contains(&height)
        || u64::from(width) * u64::from(height) > MAX_PIXELS
        || !(1.0..1e6).contains(&top)
        || count != 3 * (height as usize).div_ceil(BLOCK_ROWS)
    {
        return Err(corrupt());
    }
    let mut at = HEADER + 4 * count;
    let mut blocks = Vec::with_capacity(count);
    for i in 0..count {
        let length = u32::from_le_bytes(word(HEADER + 4 * i)?) as usize;
        let end = at.checked_add(length).ok_or_else(corrupt)?;
        blocks.push(bytes.get(at..end).ok_or_else(corrupt)?);
        at = end;
    }
    if at != bytes.len() {
        return Err(corrupt());
    }
    let (width_, plane) = (width as usize, width as usize * height as usize);
    let scale = (top + OFFSET).sqrt() / TOP;
    let mut data = vec![0.0_f32; 3 * plane];
    {
        let targets: Vec<Mutex<&mut [f32]>> = data
            .chunks_mut(plane)
            .flat_map(|plane| plane.chunks_mut(width_ * BLOCK_ROWS))
            .map(Mutex::new)
            .collect();
        each(count, cancel, |i| {
            let mut target = targets[i].lock().unwrap_or_else(PoisonError::into_inner);
            let n = target.len();
            let mut folded = Vec::with_capacity(2 * n);
            DeflateDecoder::new(blocks[i])
                .take(2 * n as u64 + 1)
                .read_to_end(&mut folded)
                .map_err(|_| corrupt())?;
            if folded.len() != 2 * n {
                return Err(corrupt());
            }
            let (high, low) = folded.split_at(n);
            let mut codes = vec![0_u16; n];
            for at in 0..n {
                let word = u16::from_be_bytes([high[at], low[at]]);
                let step = (word >> 1) ^ (word & 1).wrapping_neg();
                codes[at] = prediction(&codes, width_, at).wrapping_add(step);
                let root = f32::from(codes[at]) * scale;
                target[at] = root * root - OFFSET;
            }
            Ok(())
        })?;
    }
    Ok(PlanarRgb {
        width,
        height,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32) -> PlanarRgb {
        let n = width as usize * height as usize;
        let data = (0..3 * n)
            .map(|i| {
                let (x, y) = ((i % n) % width as usize, (i % n) / width as usize);
                let wave = ((x as f32 * 0.21).sin() + (y as f32 * 0.13).cos()) * 0.3;
                (wave + 0.55) * (1.0 + (i / n) as f32) - 0.005
            })
            .collect();
        PlanarRgb {
            width,
            height,
            data,
        }
    }

    #[test]
    fn a_frame_comes_back_within_a_code_and_a_damaged_one_is_refused() {
        let live = AtomicBool::new(false);
        let held = frame(97, 130);
        let bytes = encode(&held, &live).unwrap();
        assert!(bytes.len() < held.data.len() * 2, "it is compressed");
        let back = decode_cleaned_frame(&bytes, &live).unwrap();
        assert_eq!((back.width, back.height), (97, 130));
        for (a, b) in held.data.iter().zip(&back.data) {
            assert!((a - b).abs() < 3e-4, "{a} {b}");
        }
        assert!(decode_cleaned_frame(&bytes[..bytes.len() - 1], &live).is_err());
        assert!(decode_cleaned_frame(&bytes[1..], &live).is_err());
        let mut lengths = bytes.clone();
        lengths[HEADER] ^= 1;
        assert!(decode_cleaned_frame(&lengths, &live).is_err());
        let mut broken = held;
        broken.data[7] = f32::NAN;
        assert!(encode(&broken, &live).is_err());
        assert!(decode_cleaned_frame(&bytes, &AtomicBool::new(true)).is_err());
    }
}
