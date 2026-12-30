//! The byte domain: a JPEG's decoded 8-bit sRGB, its rows and its driver.

use super::{
    ColorRun, Compiled, MaskedInput, PixelDomain, Raster, RenderContext, RowScratch, Segment,
    SegmentRows, SpatialEntry, apply_units, color_runs, frame_mut,
    parallel::{RenderPass, pooled},
    sampled, segment_pass, spatial,
    spatial::fill_planes,
    spatial_entry, zeroed_frame,
};
use crate::{
    Cancel, Error, SnapshotId, SourceImage,
    colour::srgb::{
        Quantizer, Quantizer16, decode_table, decode16_table, quantize_pixel, quantizer,
        quantizer16,
    },
    modules::{ExactGeometry, Parallelism, Region, Stage},
};
use rayon::prelude::*;
use std::sync::Arc;

pub(crate) fn check_source(source: &SourceImage) -> Result<(), Error> {
    if source.rgba.len() != Raster::expected_len(source.width, source.height)? {
        return Err(Error::validation(
            "source pixel buffer has the wrong length",
        ));
    }
    Ok(())
}

#[inline]
pub(crate) fn source_pixel(source: &SourceImage, x: u32, y: u32) -> [u8; 4] {
    let offset = ((u64::from(y) * u64::from(source.width) + u64::from(x)) * 4) as usize;
    let pixel = &source.rgba[offset..offset + 4];
    [pixel[0], pixel[1], pixel[2], pixel[3]]
}

/// The byte domain: a JPEG's decoded 8-bit sRGB, opaque. Each colour run decodes through the
/// sRGB table, runs its units in `f32` and quantizes at its end, so a resample,
/// a spatial operation's output and the end of the recipe are all quantization boundaries, and a
/// frame between two segments is exactly the bytes the next boundary reads.
#[derive(Clone, Copy)]
pub(crate) struct Byte<'a>(pub(crate) &'a SourceImage);

/// The encoded width of a segment's input and output frames.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameWidths {
    pub(crate) input: bool,
    pub(crate) output: bool,
}

/// Backwards demand propagation keeps unbroken spatial chains wide until a real narrow boundary.
pub(crate) fn byte_frame_widths(compiled: &Compiled) -> Vec<FrameWidths> {
    let mut widths = vec![FrameWidths::default(); compiled.segments.len()];
    for index in (0..widths.len()).rev() {
        let segment = &compiled.segments[index];
        let next_spatial = compiled
            .segments
            .get(index + 1)
            .and_then(|next| next.entry.as_ref())
            .is_some_and(super::Entry::materializes);
        let spatial = segment
            .entry
            .as_ref()
            .is_some_and(super::Entry::materializes);
        let pass_through = !segment.has_color;
        let input = spatial && (segment.has_color || (pass_through && next_spatial));
        widths[index] = FrameWidths {
            input,
            output: next_spatial && (segment.has_color || input),
        };
    }
    widths
}

#[derive(Clone)]
pub(crate) enum ByteFrame {
    Narrow(Arc<Vec<u8>>),
    Wide(Arc<Vec<u16>>),
}

impl ByteFrame {
    pub(crate) fn wide(&self) -> bool {
        matches!(self, Self::Wide(_))
    }
    pub(crate) fn new(stage: Stage, wide: bool) -> Result<Self, Error> {
        if !wide {
            return Ok(Self::Narrow(zeroed_frame(Raster::expected_len(
                stage.width,
                stage.height,
            )?)));
        }
        let bytes = u64::from(stage.width)
            .checked_mul(u64::from(stage.height))
            .and_then(|n| n.checked_mul(6))
            .ok_or_else(|| Error::resource_limit("wide image dimensions overflow"))?;
        if bytes > crate::render::limits::MAX_FRAME_BYTES {
            return Err(Error::resource_limit(
                "wide evaluated image exceeds 512 MiB",
            ));
        }
        let len = usize::try_from(bytes / 2)
            .map_err(|_| Error::resource_limit("wide image allocation is not addressable"))?;
        Ok(Self::Wide(Arc::new(vec![0; len])))
    }
    pub(crate) fn pixel(&self, stage: Stage, x: u32, y: u32) -> [u16; 3] {
        let offset = (u64::from(y) * u64::from(stage.width) + u64::from(x)) as usize;
        match self {
            Self::Narrow(v) => {
                [v[offset * 4], v[offset * 4 + 1], v[offset * 4 + 2]].map(|v| u16::from(v) * 257)
            }
            Self::Wide(v) => [v[offset * 3], v[offset * 3 + 1], v[offset * 3 + 2]],
        }
    }
}

fn encoded(rgb: [f32; 3], wide: bool) -> [u16; 3] {
    if wide {
        quantizer16().pixel(rgb)
    } else {
        quantize_pixel(rgb).map(|v| u16::from(v) * 257)
    }
}

/// [`encoded`] through the quantizers a pass took once, rather than once a pixel: every
/// dereference of a lazy static is an atomic load the compiler cannot merge.
#[inline]
fn encoded_in(quantizers: (&Quantizer, &Quantizer16), rgb: [f32; 3], wide: bool) -> [u16; 3] {
    if wide {
        quantizers.1.pixel(rgb)
    } else {
        quantizers.0.pixel(rgb).map(|v| u16::from(v) * 257)
    }
}

fn decoded(rgb: [u16; 3]) -> [f32; 3] {
    decoded_in(decode16_table(), rgb)
}

/// [`decoded`] through the 16-bit table a pass took once.
#[inline]
fn decoded_in(table: &[f32; 65536], rgb: [u16; 3]) -> [f32; 3] {
    rgb.map(|code| table[usize::from(code)])
}

/// [`decoded_in`] with a table for each channel ([`Decode::channels`]).
#[inline]
fn decoded_through([r, g, b]: [&[f32; 65536]; 3], rgb: [u16; 3]) -> [f32; 3] {
    [
        r[usize::from(rgb[0])],
        g[usize::from(rgb[1])],
        b[usize::from(rgb[2])],
    ]
}

impl PixelDomain for Byte<'_> {
    type Pixel = [u16; 3];
    type SpatialFrame = ByteFrame;
    type TileOutput = ByteFrame;

    fn source_pixel(&self, x: u32, y: u32) -> Result<Self::Pixel, Error> {
        let p = source_pixel(self.0, x, y);
        Ok([p[0], p[1], p[2]].map(|v| u16::from(v) * 257))
    }
    fn colour<'r>(
        mut pixel: Self::Pixel,
        runs: impl Iterator<Item = ColorRun<'r>>,
        x: u32,
        y: u32,
        wide: bool,
    ) -> Result<Self::Pixel, Error> {
        let mut snapshot = [MaskedInput::default(); 1];
        for run in runs {
            let mut rgb = [decoded(pixel)];
            apply_units(&run, y, x, &mut rgb, &mut snapshot)?;
            pixel = encoded(rgb[0], wide);
        }
        Ok(pixel)
    }
    fn colour_row<'r>(
        pixels: &mut [Self::Pixel],
        runs: impl Iterator<Item = ColorRun<'r>>,
        y: u32,
        x0: u32,
        scratch: &mut RowScratch,
        wide: bool,
    ) -> Result<(), Error> {
        let RowScratch { linear, snapshot } = scratch;
        snapshot.resize(pixels.len().max(1), MaskedInput::default());
        let (table, quantizers) = (decode16_table(), (quantizer(), quantizer16()));
        for run in runs {
            linear.clear();
            linear.extend(pixels.iter().map(|pixel| decoded_in(table, *pixel)));
            apply_units(&run, y, x0, linear, snapshot)?;
            for (pixel, rgb) in pixels.iter_mut().zip(linear.iter()) {
                *pixel = encoded_in(quantizers, *rgb, wide);
            }
        }
        Ok(())
    }
    fn blend(
        u: f64,
        v: f64,
        width: u32,
        height: u32,
        mut fetch: impl FnMut(u32, u32) -> Result<Self::Pixel, Error>,
    ) -> Result<Self::Pixel, Error> {
        let result = sampled(decode_table(), quantizer(), u, v, width, height, |x, y| {
            let p = fetch(x, y)?;
            Ok([
                (p[0] / 257) as u8,
                (p[1] / 257) as u8,
                (p[2] / 257) as u8,
                255,
            ])
        })?;
        Ok([result[0], result[1], result[2]].map(|v| u16::from(v) * 257))
    }
    fn spatial_input(pixel: Self::Pixel) -> [f32; 3] {
        decoded(pixel)
    }
    fn linear(pixel: Self::Pixel) -> [f64; 3] {
        decoded(pixel).map(f64::from)
    }
    fn spatial_output(rgb: [f32; 3], wide: bool) -> Result<Self::Pixel, Error> {
        Ok(encoded(rgb, wide))
    }
    fn narrow(pixel: Self::Pixel) -> Self::Pixel {
        encoded(decoded(pixel), false)
    }
    fn finish_width(pixel: Self::Pixel, wide: bool) -> Result<Self::Pixel, Error> {
        if wide {
            Ok(pixel)
        } else {
            Ok(encoded(decoded(pixel), false))
        }
    }
    fn terminal(pixel: Self::Pixel) -> Result<[u8; 4], Error> {
        Ok([
            (pixel[0] / 257) as u8,
            (pixel[1] / 257) as u8,
            (pixel[2] / 257) as u8,
            255,
        ])
    }
    /// A wide pixel is already its 16-bit code, and a narrow one its byte's multiple of 257.
    fn terminal16(pixel: Self::Pixel) -> Result<[u16; 3], Error> {
        Ok(pixel)
    }
    const NARROW_BOUNDARIES: bool = true;
    fn spatial_frame(stage: Stage, wide: bool) -> Result<ByteFrame, Error> {
        ByteFrame::new(stage, wide)
    }
    fn tile_output(
        region: Region,
        values: &[f32],
        tile: Region,
        parallelism: Parallelism,
        wide: bool,
    ) -> ByteFrame {
        let plane = region.pixels() as usize;
        let width = tile.width as usize;
        let fill = |row: usize, column: usize| {
            let from = (tile.y0 + row as u32 - region.y0) as usize * region.width as usize
                + (tile.x0 - region.x0) as usize
                + column;
            [values[from], values[plane + from], values[2 * plane + from]]
        };
        if wide {
            let mut pixels = vec![0u16; tile.pixels() as usize * 3];
            let quantizer = quantizer16();
            let row = |(r, pixels): (usize, &mut [u16])| {
                for (column, p) in pixels.chunks_exact_mut(3).enumerate() {
                    p.copy_from_slice(&quantizer.pixel(fill(r, column)));
                }
            };
            match parallelism {
                Parallelism::Pool => pixels.par_chunks_mut(width * 3).enumerate().for_each(row),
                Parallelism::Serial => pixels.chunks_mut(width * 3).enumerate().for_each(row),
            }
            ByteFrame::Wide(Arc::new(pixels))
        } else {
            let mut pixels = vec![0u8; tile.pixels() as usize * 4];
            let quantizer = quantizer();
            let row = |(r, pixels): (usize, &mut [u8])| {
                for (column, p) in pixels.chunks_exact_mut(4).enumerate() {
                    p[..3].copy_from_slice(&quantizer.pixel(fill(r, column)));
                    p[3] = 255;
                }
            };
            match parallelism {
                Parallelism::Pool => pixels.par_chunks_mut(width * 4).enumerate().for_each(row),
                Parallelism::Serial => pixels.chunks_mut(width * 4).enumerate().for_each(row),
            }
            ByteFrame::Narrow(Arc::new(pixels))
        }
    }
    fn write_tile(frame: &mut ByteFrame, stage: Stage, tile: Region, output: ByteFrame) {
        match (frame, output) {
            (ByteFrame::Narrow(frame), ByteFrame::Narrow(output)) => {
                write_rows(frame_mut(frame), &output, stage, tile, 4)
            }
            (ByteFrame::Wide(frame), ByteFrame::Wide(output)) => {
                write_rows(super::raster::frame_mut16(frame), &output, stage, tile, 3)
            }
            _ => unreachable!("tile and frame widths agree"),
        }
    }
    fn frame_pixel(frame: &ByteFrame, stage: Stage, x: u32, y: u32) -> Self::Pixel {
        frame.pixel(stage, x, y)
    }
}
fn write_rows<T: Copy>(
    frame: &mut [T],
    tile_pixels: &[T],
    stage: Stage,
    tile: Region,
    samples: usize,
) {
    let row_samples = tile.width as usize * samples;
    for (row, y) in (tile.y0..tile.y1()).enumerate() {
        let to = (u64::from(y) * u64::from(stage.width) + u64::from(tile.x0)) as usize * samples;
        frame[to..to + row_samples]
            .copy_from_slice(&tile_pixels[row * row_samples..(row + 1) * row_samples]);
    }
}

/// The tables one segment's pass decodes its codes through, one for each channel: the sRGB decode
/// itself, or the decode followed by the first unit of the segment's colour run where that unit
/// maps each channel alone ([`PointwiseColor::channelwise`](crate::PointwiseColor::channelwise)).
/// The unit then runs once for each code instead of once for each pixel, on the value the pass
/// would have handed it, so the decoded pixel is the unit's own output bit for bit.
///
/// The unit is folded only when the frame holds [`FOLD_PIXELS_PER_CODE`] pixels for each code, and
/// only when every entry is finite: a unit that overflows at some code runs over the pixels, where
/// it fails the render only if a pixel holds that code. A fold's own bound is its three tables,
/// 3 KiB for a pass of bytes and 768 KiB for one of 16-bit codes, held for the pass.
struct Decode<const CODES: usize> {
    plain: &'static [f32; CODES],
    folded: Option<[Box<[f32; CODES]>; 3]>,
}

/// The pixels a frame holds for each code before its pass folds a unit into the decode table, so
/// that running the unit over the table costs at most a quarter of what it saves.
const FOLD_PIXELS_PER_CODE: usize = 4;

/// The codes a pooled fold hands one task.
const FOLD_CHUNK: usize = 4096;

impl<const CODES: usize> Decode<CODES> {
    /// The tables of `segment`'s pass over frames whose codes are the multiples of `step`: 1, or
    /// 257 for bytes read as 16-bit codes, whose tables hold no other entry.
    fn new(segment: &Segment, plain: &'static [f32; CODES], step: usize) -> Self {
        // The iterator gives a segment one run, so the tables' unit is the whole pass's first.
        debug_assert!(color_runs(segment).count() <= 1);
        let codes = CODES.div_ceil(step);
        let pixels = segment.width as usize * segment.height as usize;
        let unit = color_runs(segment)
            .next()
            .filter(|_| pixels >= FOLD_PIXELS_PER_CODE * codes)
            .and_then(ColorRun::channelwise_first_unit);
        let folded = unit.and_then(|unit| {
            let mut values: Vec<[f32; 3]> = plain
                .iter()
                .step_by(step)
                .map(|&value| [value; 3])
                .collect();
            // A unit over the 65,536 codes is a colour pass of its own, past the heavy threshold.
            if pooled(RenderPass::HeavyColour, codes as u64) {
                values
                    .par_chunks_mut(FOLD_CHUNK)
                    .for_each(|chunk| unit.apply_row(0, 0, chunk));
            } else {
                unit.apply_row(0, 0, &mut values);
            }
            let finite = values.as_flattened().iter().all(|value| value.is_finite());
            finite.then(|| {
                std::array::from_fn(|channel| {
                    let mut table = vec![0.0; CODES].into_boxed_slice();
                    for (slot, value) in table.iter_mut().step_by(step).zip(&values) {
                        *slot = value[channel];
                    }
                    table.try_into().expect("one entry for every code")
                })
            })
        });
        Self { plain, folded }
    }

    /// Each channel's table, for a pass to take once for its rows rather than once a pixel.
    fn channels(&self) -> [&[f32; CODES]; 3] {
        match &self.folded {
            Some([r, g, b]) => [r, g, b],
            None => [self.plain; 3],
        }
    }

    /// What of the segment's run is left for the pixels these tables decoded.
    fn rest<'r>(&self, run: &ColorRun<'r>) -> ColorRun<'r> {
        match self.folded {
            Some(_) => run.after_first_unit(),
            None => *run,
        }
    }
}

/// One byte segment's rows, held in the frame the pass writes: loaded through the segment's exact
/// geometry from its input frame, or left where they are when that geometry is the identity and the
/// pass writes over a frame this render already wrote. Each colour run decodes the rows it reaches,
/// evaluates them and quantizes them back.
struct ByteRows<'f> {
    /// The frame the geometry reads and its width, or `None` for a pass in place.
    input: Option<(&'f [u8], u32)>,
    geometry: ExactGeometry,
    width: usize,
    colours: bool,
    decode: Decode<256>,
    /// When the folded channel-wise unit is the entire run, the three output codes
    /// depend only on their corresponding input codes. Include the terminal quantizer
    /// in the tables too, so the chunk never needs a float buffer.
    codes: Option<Box<[[u8; 256]; 3]>>,
}

impl<'f> ByteRows<'f> {
    fn new(segment: &Segment, input: Option<(&'f [u8], u32)>) -> Self {
        let decode = Decode::new(segment, decode_table(), 1);
        let codes = decode.folded.as_ref().and_then(|tables| {
            // Decode already checked that the unit is unmasked, independent of
            // position and channels, and finite at every possible input code.
            let mut operations = color_runs(segment).next()?.colour_operations();
            if operations.next()?.1.units().len() != 1 || operations.next().is_some() {
                return None;
            }
            let quantizer = quantizer();
            Some(Box::new(std::array::from_fn(|channel| {
                tables[channel].map(|value| quantizer.channel(f64::from(value)))
            })))
        });
        Self {
            input,
            geometry: segment.geometry,
            width: segment.width as usize,
            colours: segment.has_color,
            decode,
            codes,
        }
    }
}

impl SegmentRows for ByteRows<'_> {
    /// A chunk's rows decoded to linear light while a run evaluates them: at most
    /// [`super::colour_runs::COLOR_CHUNK_SCRATCH_BYTES`], allocated by the first chunk of a Rayon split and reused by
    /// the rest of that split's chunks.
    type Sample = u8;
    type Scratch = Vec<[f32; 3]>;

    fn scratch_bytes(&self, width: usize, _: usize, coloured: usize) -> usize {
        if self.colours && self.codes.is_none() {
            coloured * width * std::mem::size_of::<[f32; 3]>()
        } else {
            0
        }
    }

    /// Every output pixel copies exactly one input pixel. A geometry that at most translates copies
    /// each output row as one run of its input row.
    fn load(&self, _: &mut Self::Scratch, y0: u32, chunk: &mut [u8]) -> Result<(), Error> {
        let Some((input, input_width)) = self.input else {
            return Ok(());
        };
        let row_bytes = self.width * 4;
        if self.geometry.keeps_rows() {
            for (row, bytes) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                let (input_x, input_y) = self.geometry.unmap(0, y0 + row as u32);
                let from = ((u64::from(input_y) * u64::from(input_width) + u64::from(input_x)) * 4)
                    as usize;
                bytes.copy_from_slice(&input[from..from + row_bytes]);
            }
            return Ok(());
        }
        for (row, bytes) in chunk.chunks_exact_mut(row_bytes).enumerate() {
            let out_y = y0 + row as u32;
            for out_x in 0..self.width as u32 {
                let (input_x, input_y) = self.geometry.unmap(out_x, out_y);
                let from = ((u64::from(input_y) * u64::from(input_width) + u64::from(input_x)) * 4)
                    as usize;
                let to = out_x as usize * 4;
                bytes[to..to + 4].copy_from_slice(&input[from..from + 4]);
            }
        }
        Ok(())
    }

    fn run(
        &self,
        linear: &mut Self::Scratch,
        chunk: &mut [u8],
        run: &ColorRun<'_>,
        y0: u32,
        rows: std::ops::Range<usize>,
        snapshot: &mut [MaskedInput],
    ) -> Result<(), Error> {
        let row_bytes = self.width * 4;
        let bytes = &mut chunk[rows.start * row_bytes..rows.end * row_bytes];
        if let Some([r, g, b]) = self.codes.as_deref() {
            for pixel in bytes.chunks_exact_mut(4) {
                pixel[0] = r[usize::from(pixel[0])];
                pixel[1] = g[usize::from(pixel[1])];
                pixel[2] = b[usize::from(pixel[2])];
            }
            return Ok(());
        }
        let run = self.decode.rest(run);
        let y0 = y0 + rows.start as u32;
        // The tables are taken once for the rows, not once per pixel.
        let ([r, g, b], quantizer) = (self.decode.channels(), quantizer());
        linear.clear();
        linear.extend(bytes.chunks_exact(4).map(|pixel| {
            [
                r[usize::from(pixel[0])],
                g[usize::from(pixel[1])],
                b[usize::from(pixel[2])],
            ]
        }));
        // Whole rows, so every unit is handed one row at a time.
        for (offset, row) in linear.chunks_mut(self.width).enumerate() {
            apply_units(&run, y0 + offset as u32, 0, row, snapshot)?;
        }
        for (pixel, value) in bytes.chunks_exact_mut(4).zip(linear.iter()) {
            pixel[..3].copy_from_slice(&quantizer.pixel(*value));
        }
        Ok(())
    }

    fn store(&self, _: &mut Self::Scratch, _: &mut [u8]) -> Result<(), Error> {
        Ok(())
    }
}

/// The whole frame of a stack compiled against a byte source: the byte path's half of
/// [`super::Render::frame`]. The exact phase and the proxy phase differ only in how their masks were
/// compiled, so this one pass serves both. A cancelled token answers `Cancelled`, and every
/// reservation held is released on the way out.
///
/// This driver materializes every segment's output as a byte frame, which is exactly what the next
/// boundary reads: a segment's input frame is the source, or the frame its boundary writes from the
/// frame before it ([`super::Entry::byte_frame`]), and one [`segment_pass`] writes the segment's
/// frame from it through its exact geometry and colour runs. A segment whose geometry
/// is the identity writes in place over a frame this render wrote, loads the shared source's rows
/// into its new frame inside the pass, and shares its input when it writes nothing, so an identity
/// stack returns the source allocation itself. At most two frames exist at once.
pub(super) fn rasterize(
    source: &SourceImage,
    compiled: &Compiled,
    snapshot_id: SnapshotId,
    cancel: &Cancel,
    tiling: spatial::Tiling,
    context: &RenderContext,
) -> Result<Raster, Error> {
    rasterize_suffix(source, compiled, snapshot_id, cancel, tiling, context, None)
}

pub(super) fn rasterize_suffix(
    source: &SourceImage,
    compiled: &Compiled,
    snapshot_id: SnapshotId,
    cancel: &Cancel,
    tiling: spatial::Tiling,
    context: &RenderContext,
    held: Option<(usize, ByteFrame, Stage)>,
) -> Result<Raster, Error> {
    let (frame, stage) = frames(source, compiled, cancel, tiling, context, None, held)?;
    let ByteFrame::Narrow(rgba) = frame else {
        unreachable!("terminal frame is narrow")
    };
    Ok(Raster {
        width: stage.width,
        height: stage.height,
        rgba,
        source_fingerprint: source.fingerprint.clone(),
        snapshot_id,
    })
}

/// The whole frame of a stack compiled against a byte source with its terminal encoded once at 16
/// bits instead of 8: [`rasterize`]'s frames with the last segment's output wide, and its input wide
/// too where its boundary materializes a frame, so the last colour run's values, or the last
/// spatial operation's, are quantized once through [`Quantizer16`] rather than to 8 bits. Every
/// boundary before the last is the 8-bit render's, so an 8-bit code the stack hands on unchanged
/// (a resample's, the source's) is that code's multiple of 257. Answers the stage's red, green and
/// blue codes, row by row, inside the evaluated-frame limit.
pub(super) fn rasterize_wide(
    source: &SourceImage,
    compiled: &Compiled,
    cancel: &Cancel,
    tiling: spatial::Tiling,
    context: &RenderContext,
) -> Result<(Vec<u16>, Stage), Error> {
    let (frame, stage) = frames_with(source, compiled, cancel, tiling, context, None, None, true)?;
    let rgb = match frame {
        ByteFrame::Wide(rgb) => Arc::try_unwrap(rgb).unwrap_or_else(|shared| (*shared).clone()),
        // A stack that computes nothing hands on the source's codes.
        ByteFrame::Narrow(rgba) => {
            cancel.check()?;
            super::wide_terminal_len(stage.width, stage.height)?;
            rgba.chunks_exact(4)
                .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]].map(|code| u16::from(code) * 257))
                .collect()
        }
    };
    Ok((rgb, stage))
}

pub(super) fn frames(
    source: &SourceImage,
    compiled: &Compiled,
    cancel: &Cancel,
    tiling: spatial::Tiling,
    context: &RenderContext,
    stop: Option<usize>,
    held: Option<(usize, ByteFrame, Stage)>,
) -> Result<(ByteFrame, Stage), Error> {
    frames_with(source, compiled, cancel, tiling, context, stop, held, false)
}

#[allow(clippy::too_many_arguments)]
fn frames_with(
    source: &SourceImage,
    compiled: &Compiled,
    cancel: &Cancel,
    tiling: spatial::Tiling,
    context: &RenderContext,
    stop: Option<usize>,
    held: Option<(usize, ByteFrame, Stage)>,
    wide_terminal: bool,
) -> Result<(ByteFrame, Stage), Error> {
    cancel.check()?;
    let domain = Byte(source);
    let mut widths = byte_frame_widths(compiled);
    if wide_terminal
        && let (Some(last), Some(segment)) = (widths.last_mut(), compiled.segments.last())
    {
        last.output = true;
        last.input |= segment
            .entry
            .as_ref()
            .is_some_and(super::Entry::materializes);
    }
    let start = held.as_ref().map_or(0, |(index, _, _)| *index);
    let reused = held.is_some();
    let (mut frame, mut stage) = held.map_or_else(
        || {
            (
                ByteFrame::Narrow(source.rgba.clone()),
                Stage {
                    width: source.width,
                    height: source.height,
                },
            )
        },
        |(_, pixels, stage)| (pixels, stage),
    );
    // A held frame is the output of the entry at `start`, so that entry runs no tiles.
    let first = if reused { start + 1 } else { start };
    let last = stop.map_or(compiled.segments.len(), |stop| stop + 1);
    compiled.plan_progress(cancel, Some(stage), first..last, tiling);
    let mut shared = true;
    for (index, segment) in compiled.segments.iter().enumerate().skip(start) {
        if let Some(entry) = &segment.entry
            && !(reused && index == start)
        {
            frame = entry.byte_frame(
                &domain,
                &frame,
                stage,
                tiling,
                cancel,
                context,
                widths[index].input,
            )?;
            let held = entry.held(stage);
            stage = Stage {
                width: held.width,
                height: held.height,
            };
            shared = false;
        }
        if stop == Some(index) {
            return Ok((frame, stage));
        }
        let output_wide = widths[index].output;
        let identity = segment.geometry.is_identity(stage.width, stage.height);
        if identity && !segment.has_color && frame.wide() == output_wide {
            continue;
        }
        let band = band(compiled, index);
        if identity && frame.wide() == output_wide && !shared {
            match &mut frame {
                ByteFrame::Narrow(pixels) => segment_pass(
                    &ByteRows::new(segment, None),
                    segment,
                    frame_mut(pixels),
                    Region::whole(segment.stage()),
                    band,
                    cancel,
                    context.scratch(),
                )?,
                ByteFrame::Wide(pixels) => segment_pass(
                    &FloatRows::<Wide>::new(segment, None),
                    segment,
                    super::raster::frame_mut16(pixels),
                    Region::whole(segment.stage()),
                    band,
                    cancel,
                    context.scratch(),
                )?,
            }
        } else {
            cancel.check()?;
            let mut next = ByteFrame::new(segment.stage(), output_wide)?;
            match (&frame, &mut next) {
                (ByteFrame::Narrow(input), ByteFrame::Narrow(output)) => segment_pass(
                    &ByteRows::new(segment, Some((input, stage.width))),
                    segment,
                    frame_mut(output),
                    Region::whole(segment.stage()),
                    band,
                    cancel,
                    context.scratch(),
                )?,
                (_, ByteFrame::Narrow(output)) => segment_pass(
                    &FloatRows::<Narrow>::new(segment, Some((&frame, stage))),
                    segment,
                    frame_mut(output),
                    Region::whole(segment.stage()),
                    band,
                    cancel,
                    context.scratch(),
                )?,
                (_, ByteFrame::Wide(output)) => segment_pass(
                    &FloatRows::<Wide>::new(segment, Some((&frame, stage))),
                    segment,
                    super::raster::frame_mut16(output),
                    Region::whole(segment.stage()),
                    band,
                    cancel,
                    context.scratch(),
                )?,
            }
            frame = next;
        }
        shared = false;
        stage = segment.stage();
    }
    Ok((frame, stage))
}

/// How a float row pass stores its pixels: the narrow 8-bit frame, the wide RGB16 frame a spatial
/// chain reads, or the half floats a GPU preview's boundary holds. Each converts a whole chunk, so
/// it takes its table once for the chunk.
trait SampleStore: Send + Sync {
    type Sample: Copy + Send + Sync;
    const SAMPLES: usize;
    /// Every pixel of `samples`, a frame a pass writes over in place, decoded through `decode`'s
    /// tables and appended to `rgb`. Only a wide frame is written over in floats.
    fn load(_: &[Self::Sample], _: [&[f32; 65536]; 3], _: &mut Vec<[f32; 3]>) {
        unreachable!("only a wide frame is coloured in place as floats")
    }
    /// Every pixel of `rgb`, written over `samples`.
    fn store(samples: &mut [Self::Sample], rgb: &[[f32; 3]]);
}
/// Opaque 8-bit sRGB, four bytes a pixel.
struct Narrow;
impl SampleStore for Narrow {
    type Sample = u8;
    const SAMPLES: usize = 4;
    fn store(samples: &mut [u8], rgb: &[[f32; 3]]) {
        let quantizer = quantizer();
        for (p, rgb) in samples.chunks_exact_mut(4).zip(rgb) {
            p[..3].copy_from_slice(&quantizer.pixel(*rgb));
            p[3] = 255;
        }
    }
}
/// Encoded RGB16, three samples a pixel.
struct Wide;
impl SampleStore for Wide {
    type Sample = u16;
    const SAMPLES: usize = 3;
    fn load(samples: &[u16], decode: [&[f32; 65536]; 3], rgb: &mut Vec<[f32; 3]>) {
        rgb.extend(
            samples
                .chunks_exact(3)
                .map(|p| decoded_through(decode, [p[0], p[1], p[2]])),
        );
    }
    fn store(samples: &mut [u16], rgb: &[[f32; 3]]) {
        let quantizer = quantizer16();
        for (p, rgb) in samples.chunks_exact_mut(3).zip(rgb) {
            p.copy_from_slice(&quantizer.pixel(*rgb));
        }
    }
}
/// Linear light as a JPEG's GPU preview boundary holds it ([`super::boundary`]): four
/// little-endian half floats a pixel, eight bytes, with the value unclamped and opaque alpha.
#[cfg(any(test, feature = "qualification"))]
pub(super) struct Half;
#[cfg(any(test, feature = "qualification"))]
impl SampleStore for Half {
    type Sample = u8;
    const SAMPLES: usize = super::boundary::BoundaryFormat::Half.texel_bytes();
    fn store(samples: &mut [u8], rgb: &[[f32; 3]]) {
        for (p, rgb) in samples.chunks_exact_mut(Self::SAMPLES).zip(rgb) {
            super::boundary::write_texel(super::boundary::BoundaryFormat::Half, p, *rgb);
        }
    }
}
struct FloatRows<'a, S> {
    segment: &'a Segment,
    /// The frame the geometry reads, or `None` for a pass in place over a wide frame.
    input: Option<(&'a ByteFrame, Stage)>,
    decode: Decode<65536>,
    sample: std::marker::PhantomData<S>,
}
impl<'a, S> FloatRows<'a, S> {
    fn new(segment: &'a Segment, input: Option<(&'a ByteFrame, Stage)>) -> Self {
        Self {
            segment,
            input,
            decode: Decode::new(
                segment,
                decode16_table(),
                match input {
                    Some((ByteFrame::Narrow(_), _)) => 257,
                    _ => 1,
                },
            ),
            sample: std::marker::PhantomData,
        }
    }
}
impl<S: SampleStore> SegmentRows for FloatRows<'_, S> {
    type Sample = S::Sample;
    type Scratch = Vec<[f32; 3]>;
    fn samples_per_pixel(&self) -> usize {
        S::SAMPLES
    }
    fn scratch_bytes(&self, width: usize, rows: usize, _: usize) -> usize {
        width * rows * 12
    }
    fn load(
        &self,
        scratch: &mut Self::Scratch,
        y0: u32,
        chunk: &mut [S::Sample],
    ) -> Result<(), Error> {
        scratch.clear();
        let decode = self.decode.channels();
        match self.input {
            Some((input, stage)) => {
                let width = self.segment.width as usize;
                scratch.extend((0..chunk.len() / S::SAMPLES).map(|offset| {
                    let (x, y) = self
                        .segment
                        .geometry
                        .unmap((offset % width) as u32, y0 + (offset / width) as u32);
                    decoded_through(decode, input.pixel(stage, x, y))
                }));
            }
            None => S::load(chunk, decode, scratch),
        }
        Ok(())
    }
    fn run(
        &self,
        scratch: &mut Self::Scratch,
        _: &mut [S::Sample],
        run: &ColorRun<'_>,
        y0: u32,
        rows: std::ops::Range<usize>,
        snapshot: &mut [MaskedInput],
    ) -> Result<(), Error> {
        let width = self.segment.width as usize;
        let run = self.decode.rest(run);
        for row in rows {
            let pixels = &mut scratch[row * width..(row + 1) * width];
            apply_units(&run, y0 + row as u32, 0, pixels, snapshot)?;
        }
        Ok(())
    }
    fn store(&self, scratch: &mut Self::Scratch, chunk: &mut [S::Sample]) -> Result<(), Error> {
        S::store(chunk, scratch);
        Ok(())
    }
}

/// One segment's pass into the GPU preview's boundary ([`super::boundary`]): `segment`'s rows read
/// from `input`, the `stage` frame entering it, through its exact geometry and colour runs, and
/// stored as half floats without quantizing, so a boundary inside a colour run holds the value
/// the run hands the next layer.
#[cfg(any(test, feature = "qualification"))]
pub(super) fn boundary_pass(
    segment: &Segment,
    input: &ByteFrame,
    stage: Stage,
    cancel: &Cancel,
    context: &RenderContext,
) -> Result<Vec<u8>, Error> {
    let len = super::boundary::frame_len(
        segment.width,
        segment.height,
        super::boundary::BoundaryFormat::Half,
    )?;
    let mut texels = vec![0u8; len];
    segment_pass(
        &FloatRows::<Half>::new(segment, Some((input, stage))),
        segment,
        &mut texels,
        Region::whole(segment.stage()),
        0..segment.height as usize,
        cancel,
        context.scratch(),
    )?;
    Ok(texels)
}

/// The rows of segment `index`'s frame its colour runs reach: those the boundary after it reads
/// ([`super::Entry::reads`] over the rectangle its frame holds): a resample's taps
/// ([`crate::modules::Resample::reads`]), or every row under a spatial boundary, which reads every
/// row plus a halo; every row when nothing follows it. Everything outside the band is discarded by
/// the boundary, so leaving it uncoloured changes no output byte.
pub(super) fn band(compiled: &Compiled, index: usize) -> std::ops::Range<usize> {
    let segment = &compiled.segments[index];
    let every = 0..segment.height as usize;
    let Some(entry) = compiled
        .segments
        .get(index + 1)
        .and_then(|next| next.entry.as_ref())
    else {
        return every;
    };
    let stage = segment.stage();
    entry
        .reads(entry.held(stage), stage)
        .map_or(every, |read| read.y0 as usize..read.y1() as usize)
}

/// The byte driver's frame of the spatial boundary `entry` over `input`, the finished byte frame
/// of the `stage` it receives: its tiles read the frame through the sRGB decode table.
// Match the shared spatial_entry contract; this adapter adds the materialized input frame.
#[allow(clippy::too_many_arguments)]
pub(super) fn spatial_frame(
    domain: &Byte<'_>,
    entry: &SpatialEntry,
    input: &ByteFrame,
    stage: Stage,
    tiling: spatial::Tiling,
    cancel: &Cancel,
    context: &RenderContext,
    wide: bool,
) -> Result<ByteFrame, Error> {
    let table = decode16_table();
    let read = |x: u32, y: u32| -> Result<[f32; 3], Error> {
        Ok(decoded_in(table, input.pixel(stage, x, y)))
    };
    spatial_entry(
        domain,
        entry,
        stage,
        Region::whole(stage),
        tiling,
        cancel,
        context,
        wide,
        |region, planes, parallelism| fill_planes(region, planes, parallelism, read),
    )
}

/// The byte driver's frame of the repair boundary `entry` over `input`, the finished byte frame of
/// the `stage` it receives, read through the sRGB decode table.
pub(super) fn repair_frame(
    domain: &Byte<'_>,
    entry: &super::repair_entry::RepairEntry,
    input: &ByteFrame,
    stage: Stage,
    cancel: &Cancel,
    context: &RenderContext,
    wide: bool,
) -> Result<ByteFrame, Error> {
    let table = decode16_table();
    let read = |x: u32, y: u32| -> Result<[f32; 3], Error> {
        Ok(decoded_in(table, input.pixel(stage, x, y)))
    };
    super::repair_entry::repair_frame(
        domain,
        entry,
        stage,
        Region::whole(stage),
        cancel,
        context,
        wide,
        |region, planes, parallelism| fill_planes(region, planes, parallelism, read),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Entry, RenderOptions, tests::gradient};
    use super::*;
    use crate::{BASIC_EFFECT, Layer, ModuleRegistry, PRESENCE_EFFECT, Recipe};
    use luxforge_test_macros::slow;
    use serde_json::json;
    fn segment(spatial: bool, colour: bool) -> Segment {
        let mut segment = Segment::new(
            spatial.then(|| Entry::spatial(crate::SpatialOperation::neutral())),
            10,
            10,
        );
        segment.has_color = colour;
        segment
    }
    #[test]
    fn byte_frame_widths_follow_the_hand_off_rules() {
        let cases = [
            (
                vec![segment(false, false), segment(true, true)],
                vec![(false, false), (true, false)],
            ),
            (
                vec![segment(false, true), segment(true, false)],
                vec![(false, true), (false, false)],
            ),
            (
                vec![segment(false, false), segment(true, false)],
                vec![(false, false), (false, false)],
            ),
            (
                vec![
                    segment(false, false),
                    segment(true, false),
                    segment(true, false),
                ],
                vec![(false, false), (true, true), (false, false)],
            ),
            (
                vec![
                    segment(false, false),
                    segment(true, false),
                    segment(true, true),
                ],
                vec![(false, false), (true, true), (true, false)],
            ),
        ];
        for (segments, expected) in cases {
            let compiled = Compiled {
                segments,
                layers: Box::new([]),
            };
            let actual: Vec<_> = byte_frame_widths(&compiled)
                .into_iter()
                .map(|w| (w.input, w.output))
                .collect();
            assert_eq!(actual, expected);
        }
        let mut segments = vec![segment(false, true), segment(false, true)];
        segments[1].entry = Some(Entry::resample(crate::Resample {
            map: crate::modules::Mapping::Affine([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            output_width: 10,
            output_height: 10,
        }));
        assert!(
            byte_frame_widths(&Compiled {
                segments,
                layers: Box::new([])
            })
            .iter()
            .all(|w| !w.input && !w.output)
        );
    }
    #[test]
    fn channelwise_byte_pass_preserves_every_code_alpha_and_unreached_rows() {
        let registry = ModuleRegistry::builtin();
        let payload = json!({"exposure":0.73, "temperature":-32.0, "tint":14.0});
        let compiled = registry
            .compile(
                257,
                19,
                &Recipe {
                    layers: vec![Layer::new(BASIC_EFFECT, payload)],
                    ..Recipe::default()
                },
            )
            .unwrap();
        let segment = &compiled.segments[0];
        let mut rows = ByteRows::new(segment, None);
        let original: Vec<u8> = (0..257 * 19 * 4)
            .map(|n| ((n / 4) * 71 + n % 4 * 37) as u8)
            .collect();
        let draw = |rows: &ByteRows<'_>| {
            let mut bytes = original.clone();
            segment_pass(
                rows,
                segment,
                &mut bytes,
                Region::whole(segment.stage()),
                1..18,
                &Cancel::never(),
                RenderContext::new().scratch(),
            )
            .unwrap();
            bytes
        };
        assert!(rows.codes.is_some());
        assert_eq!(rows.scratch_bytes(257, 16, 16), 0);
        let got = draw(&rows);
        rows.codes = None;
        rows.decode.folded = None;
        assert_eq!(got, draw(&rows));
        assert_eq!(&got[..257 * 4], &original[..257 * 4]);
        assert_eq!(&got[18 * 257 * 4..], &original[18 * 257 * 4..]);
    }

    /// Every way a byte segment decodes its codes gives the frame it gives without folding the
    /// run's first unit into its tables, over every code of either width: Exposure and white
    /// balance, whose channels shift by different stops, before a unit that mixes the channels.
    #[test]
    #[slow]
    fn a_first_unit_folded_into_the_decode_tables_renders_the_same_frame() {
        let stage = Stage {
            width: 512,
            height: 512,
        };
        let compiled = ModuleRegistry::builtin()
            .compile(
                stage.width,
                stage.height,
                &Recipe {
                    layers: vec![Layer::new(
                        BASIC_EFFECT,
                        json!({"exposure":0.7,"temperature":30.0,"tint":-20.0,"vibrance":25.0}),
                    )],
                    ..Recipe::default()
                },
            )
            .unwrap();
        let [segment] = &compiled.segments[..] else {
            panic!("one colour segment")
        };
        // A stride odd and coprime with 256 and 65,536 takes each channel through every code.
        let code = |at: usize| (at * 40_503) as u16;
        let samples = (stage.width * stage.height) as usize * 3;
        let wide = ByteFrame::Wide(Arc::new((0..samples).map(code).collect()));
        let bytes: Vec<u8> = (0..samples / 3)
            .flat_map(|at| {
                let [r, g, b] = [0, 1, 2].map(|channel| (code(at * 3 + channel) >> 8) as u8);
                [r, g, b, 255]
            })
            .collect();
        let narrow = ByteFrame::Narrow(Arc::new(bytes.clone()));
        fn drawn<R: SegmentRows>(
            rows: &R,
            segment: &Segment,
            mut frame: Vec<R::Sample>,
        ) -> Vec<R::Sample> {
            segment_pass(
                rows,
                segment,
                &mut frame,
                Region::whole(segment.stage()),
                0..segment.height as usize,
                &Cancel::never(),
                RenderContext::new().scratch(),
            )
            .unwrap();
            frame
        }

        let mut rows = ByteRows::new(segment, None);
        assert!(rows.decode.folded.is_some());
        assert!(rows.codes.is_none(), "a later unit mixes the channels");
        let folded = drawn(&rows, segment, bytes.clone());
        rows.decode.folded = None;
        assert!(folded == drawn(&rows, segment, bytes), "bytes");
        let ByteFrame::Wide(codes) = &wide else {
            unreachable!()
        };
        for (what, input, start) in [
            ("bytes to a wide frame", Some(&narrow), vec![0; samples]),
            ("a wide frame", Some(&wide), vec![0; samples]),
            ("a wide frame in place", None, codes.to_vec()),
        ] {
            let mut rows = FloatRows::<Wide>::new(segment, input.map(|frame| (frame, stage)));
            assert!(rows.decode.folded.is_some(), "{what}");
            let folded = drawn(&rows, segment, start.clone());
            rows.decode.folded = None;
            assert!(folded == drawn(&rows, segment, start), "{what}");
        }
    }
    #[test]
    fn byte_wide_frame_len_is_checked_against_the_frame_limit() {
        assert!(
            matches!(ByteFrame::new(Stage{width:8,height:7},true).unwrap(),ByteFrame::Wide(values) if values.len()==8*7*3)
        );
        assert!(
            ByteFrame::new(
                Stage {
                    width: 16384,
                    height: 6000
                },
                true
            )
            .is_err()
        );
        assert!(
            ByteFrame::new(
                Stage {
                    width: u32::MAX,
                    height: u32::MAX
                },
                true
            )
            .is_err()
        );
    }
    fn wide_stack() -> Recipe {
        Recipe {
            layers: vec![
                Layer::new(BASIC_EFFECT, json!({"exposure":0.7,"shadows":40.0})),
                Layer::new(PRESENCE_EFFECT, json!({"texture":50.0,"clarity":30.0})),
                Layer::new(crate::MIXER_EFFECT, json!({"red-luminance":12.0})),
            ],
            ..Recipe::default()
        }
    }
    #[test]
    fn byte_point_sample_equals_rendered_byte_through_a_wide_hand_off() {
        let registry = ModuleRegistry::builtin();
        let source = gradient(67, 49);
        let context = RenderContext::new();
        let recipe = wide_stack();
        let render = super::super::render(
            &registry,
            &source,
            &recipe,
            RenderOptions::default(),
            &context,
        )
        .unwrap();
        let frame = render.frame(SnapshotId::new()).unwrap();
        for (x, y) in [(0, 0), (13, 8), (34, 24), (66, 48), (0, 48), (66, 0)] {
            assert_eq!(
                render.sample(x, y).unwrap().rgba,
                frame.pixel(x, y),
                "({x},{y})"
            );
        }
        super::super::parallel::force(Some(true));
        let pooled = render.frame(SnapshotId::new()).unwrap();
        super::super::parallel::force(Some(false));
        let serial = render.frame(SnapshotId::new()).unwrap();
        super::super::parallel::force(None);
        assert_eq!(pooled.rgba, serial.rgba);
    }
}
