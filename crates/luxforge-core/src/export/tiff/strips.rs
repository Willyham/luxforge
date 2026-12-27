//! A TIFF export's strips: RGB rows taken from opaque RGBA bands as they arrive, each strip written
//! as soon as its last row is, uncompressed or as one zlib (Deflate) stream of horizontally
//! differenced rows.
//!
//! The strips that lie whole in one band are independent streams, so they are compressed side by
//! side on the shared Rayon pool and written in order; the rows of a strip that crosses two bands
//! go through the one held stream as they arrive. The bytes are the same either way, each stream
//! being fed the same rows one at a time.
//!
//! It holds one RGB row, the Deflate state and its 64 KiB output buffer, and the strip tables
//! (8 bytes a strip), whatever the bands' sizes, never a band; and while it compresses strips side
//! by side, at most [`STRIPS_IN_FLIGHT`] compressed strips and one more row and Deflate state for
//! each pool task.
//!
//! This file names only the crate root's `Error` and `tiles` and its own dependencies, so a test
//! binary of its own compiles it with a counting allocator (`tests/tiff_strips`).

use crate::{
    Error,
    tiles::{Depth, PixelRows},
};
use flate2::{Compress, Compression, FlushCompress, Status};
use rayon::prelude::*;
use std::io::Write;

/// The uncompressed bytes a strip aims at: large enough that Deflate's 32 KiB window and a strip's
/// zlib header and checksum cost nothing measurable, small enough for a reader to decode a region
/// without much more than it asked for.
pub(crate) const STRIP_BYTES: usize = 256 * 1024;

/// zlib's default level: most of level 9's gain at a fraction of its time.
const DEFLATE_LEVEL: u32 = 6;

/// The compressed bytes written at a time.
const DEFLATE_CHUNK: usize = 64 * 1024;

/// The most strips compressed before the first of them is written: 16 MiB of compressed strips at
/// [`STRIP_BYTES`] each.
pub(crate) const STRIPS_IN_FLIGHT: usize = 64;

/// The strips compressed side by side for each pool thread, so that a slow core's strip holds up
/// the write of the group by a fraction of it; bounded by [`STRIPS_IN_FLIGHT`].
const STRIPS_PER_THREAD: usize = 4;

/// Bytes a pixel of a TIFF export: three samples of `depth`.
pub(crate) const fn pixel_bytes(depth: Depth) -> usize {
    3 * depth.bytes()
}

/// The rows a strip holds for a `width` × `depth` image: [`STRIP_BYTES`] of them, at least one.
pub(crate) fn rows_per_strip(width: u32, depth: Depth) -> u32 {
    let row = width as usize * pixel_bytes(depth);
    u32::try_from((STRIP_BYTES / row.max(1)).max(1)).unwrap_or(u32::MAX)
}

struct Deflate {
    stream: Compress,
    chunk: Box<[u8]>,
}

pub(crate) struct Strips {
    width: u32,
    height: u32,
    depth: Depth,
    rows_per_strip: u32,
    deflate: Option<Deflate>,
    /// One row as written: RGB, differenced when compressing, 16-bit samples little-endian.
    row: Vec<u8>,
    rows: u32,
    /// Where the next byte goes, from the TIFF's start.
    at: u64,
    strip_start: u64,
    offsets: Vec<u32>,
    byte_counts: Vec<u32>,
}

impl Strips {
    /// Strips of a `width` × `height` image of `depth` samples, the first written at `at`. The
    /// caller keeps the file within 4 GiB, so every offset and count fits a LONG.
    pub(crate) fn new(width: u32, height: u32, depth: Depth, compress: bool, at: u64) -> Self {
        let rows_per_strip = rows_per_strip(width, depth).min(height.max(1));
        Self {
            width,
            height,
            depth,
            rows_per_strip,
            deflate: compress.then(Deflate::new),
            row: Vec::with_capacity(width as usize * pixel_bytes(depth)),
            rows: 0,
            at,
            strip_start: at,
            offsets: Vec::with_capacity(height.div_ceil(rows_per_strip) as usize),
            byte_counts: Vec::with_capacity(height.div_ceil(rows_per_strip) as usize),
        }
    }

    pub(crate) fn rows_per_strip(&self) -> u32 {
        self.rows_per_strip
    }

    /// Rows written so far.
    pub(crate) fn rows(&self) -> u32 {
        self.rows
    }

    /// Where the next byte goes, from the TIFF's start.
    pub(crate) fn at(&self) -> u64 {
        self.at
    }

    /// Each written strip's offset and byte count.
    pub(crate) fn tables(&self) -> (&[u32], &[u32]) {
        (&self.offsets, &self.byte_counts)
    }

    /// Write `rows` rows of `pixels` (RGBA, alpha dropped) to `out`, the next of the image, ending
    /// each strip as its last row is written. `before_strip` runs once a strip, before any of it is
    /// written, with the rows written so far; of strips compressed side by side, the first's runs
    /// before the group is compressed. Its error stops the writing and is returned as it is.
    /// Pixels that are not `rows` whole rows of the image's depth, or rows past its last, are
    /// refused as `internal` before anything is written; a failure to write is `file-access`.
    pub(crate) fn write_rows<W: Write>(
        &mut self,
        out: &mut W,
        rows: u32,
        pixels: PixelRows<'_>,
        before_strip: &mut dyn FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let stride = self.width as usize * 4;
        if pixels.depth() != self.depth {
            return Err(Error::internal(
                "a band's bit depth is not the TIFF export's",
            ));
        }
        if pixels.len() != rows as usize * stride {
            return Err(Error::internal(
                "a band's pixels are not the rows it declares",
            ));
        }
        if rows > self.height - self.rows {
            return Err(Error::internal(
                "a band runs past the TIFF export's last row",
            ));
        }
        let mut index = 0;
        while index < rows as usize {
            let at = index * stride;
            let strips = self.strips_side_by_side(rows - index as u32);
            if strips > 1 {
                let from = self.rows;
                self.write_strips(out, strips, pixels, at, before_strip)?;
                index += (self.rows - from) as usize;
                continue;
            }
            if self.rows.is_multiple_of(self.rows_per_strip) {
                before_strip(self.rows)?;
                self.strip_start = self.at;
                if let Some(deflate) = &mut self.deflate {
                    deflate.stream.reset();
                }
            }
            rgb_row(&mut self.row, pixels, at, stride, self.deflate.is_some());
            match &mut self.deflate {
                Some(deflate) => {
                    self.at += deflate.feed(out, &self.row, FlushCompress::None)?;
                }
                None => {
                    out.write_all(&self.row).map_err(written)?;
                    self.at += self.row.len() as u64;
                }
            }
            self.rows += 1;
            if self.rows.is_multiple_of(self.rows_per_strip) || self.rows == self.height {
                if let Some(deflate) = &mut self.deflate {
                    self.at += deflate.feed(out, &[], FlushCompress::Finish)?;
                }
                self.end_strip();
            }
            index += 1;
        }
        Ok(())
    }

    /// Record the strip that ends at `at`.
    fn end_strip(&mut self) {
        self.offsets.push(self.strip_start as u32);
        self.byte_counts.push((self.at - self.strip_start) as u32);
    }

    /// How many strips [`Self::write_strips`] takes of a band's `rows` remaining rows: those that
    /// begin and end in them, up to a group; none unless the next row begins a strip, compression
    /// is on and the pool has a thread to share it with.
    fn strips_side_by_side(&self, rows: u32) -> usize {
        let threads = rayon::current_num_threads();
        if self.deflate.is_none() || threads < 2 || !self.rows.is_multiple_of(self.rows_per_strip) {
            return 0;
        }
        let whole = if rows == self.height - self.rows {
            // The image's last strip may hold fewer rows.
            rows.div_ceil(self.rows_per_strip)
        } else {
            rows / self.rows_per_strip
        };
        (whole as usize).min((threads * STRIPS_PER_THREAD).min(STRIPS_IN_FLIGHT))
    }

    /// Compress the next `strips` strips on the shared Rayon pool, their rows from sample `from` of
    /// `pixels` on, and write them in order.
    fn write_strips<W: Write>(
        &mut self,
        out: &mut W,
        strips: usize,
        pixels: PixelRows<'_>,
        from: usize,
        before_strip: &mut dyn FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        before_strip(self.rows)?;
        let stride = self.width as usize * 4;
        let (first, height, rows_per_strip) = (self.rows, self.height, self.rows_per_strip);
        let rows_of = |strip: usize| {
            let start = first + strip as u32 * rows_per_strip;
            start..(start + rows_per_strip).min(height)
        };
        let row_bytes = self.width as usize * pixel_bytes(self.depth);
        let compressed: Vec<Result<Vec<u8>, Error>> = (0..strips)
            .into_par_iter()
            .map_init(
                || (Deflate::new(), Vec::with_capacity(row_bytes)),
                |(deflate, row), strip| {
                    let rows = rows_of(strip);
                    // Deflate's worst case, a stored strip, so the buffer never grows past it.
                    let raw = rows.len() * row_bytes;
                    let mut bytes = Vec::with_capacity(raw + raw / 1024 + 64);
                    deflate.stream.reset();
                    for y in rows {
                        let at = from + (y - first) as usize * stride;
                        rgb_row(row, pixels, at, stride, true);
                        deflate.feed(&mut bytes, row, FlushCompress::None)?;
                    }
                    deflate.feed(&mut bytes, &[], FlushCompress::Finish)?;
                    Ok(bytes)
                },
            )
            .collect();
        for (strip, bytes) in compressed.into_iter().enumerate() {
            let rows = rows_of(strip);
            if strip > 0 {
                before_strip(rows.start)?;
            }
            let bytes = bytes?;
            self.strip_start = self.at;
            out.write_all(&bytes).map_err(written)?;
            self.at += bytes.len() as u64;
            self.rows = rows.end;
            self.end_strip();
        }
        Ok(())
    }
}

impl Deflate {
    fn new() -> Self {
        Self {
            stream: Compress::new(Compression::new(DEFLATE_LEVEL), true),
            chunk: vec![0; DEFLATE_CHUNK].into_boxed_slice(),
        }
    }

    /// Compress `input` into the strip's stream, writing what Deflate produces to `out`; with
    /// `Finish`, end the stream. Returns the bytes written.
    fn feed<W: Write>(
        &mut self,
        out: &mut W,
        mut input: &[u8],
        flush: FlushCompress,
    ) -> Result<u64, Error> {
        let finishing = matches!(flush, FlushCompress::Finish);
        let mut written_bytes = 0;
        loop {
            let (read_before, made_before) = (self.stream.total_in(), self.stream.total_out());
            let status = self
                .stream
                .compress(input, &mut self.chunk, flush)
                .map_err(|error| Error::internal(format!("Deflate failed: {error}")))?;
            let read = (self.stream.total_in() - read_before) as usize;
            let made = (self.stream.total_out() - made_before) as usize;
            input = &input[read..];
            out.write_all(&self.chunk[..made]).map_err(written)?;
            written_bytes += made as u64;
            let ended = if finishing {
                status == Status::StreamEnd
            } else {
                // Everything taken and nothing more waiting to come out.
                input.is_empty() && made < self.chunk.len()
            };
            if ended {
                return Ok(written_bytes);
            }
            if read == 0 && made == 0 {
                if !finishing && input.is_empty() {
                    // The last chunk was exactly full and nothing more was waiting.
                    return Ok(written_bytes);
                }
                return Err(Error::internal("Deflate made no progress"));
            }
        }
    }
}

/// The `stride` RGBA samples of `pixels` from sample `at` on as one row to write.
fn rgb_row(row: &mut Vec<u8>, pixels: PixelRows<'_>, at: usize, stride: usize, predict: bool) {
    match pixels {
        PixelRows::Eight(rgba) => rgb8(row, &rgba[at..at + stride], predict),
        PixelRows::Sixteen(rgba) => rgb16(row, &rgba[at..at + stride], predict),
    }
}

fn written(error: std::io::Error) -> Error {
    Error::file_access(format!("writing the TIFF failed: {error}"))
}

/// One row of 8-bit RGBA as RGB, each sample less the one a pixel to its left when `predict`.
fn rgb8(row: &mut Vec<u8>, rgba: &[u8], predict: bool) {
    row.resize(rgba.len() / 4 * 3, 0);
    let mut left = [0u8; 3];
    for (rgb, pixel) in row.chunks_exact_mut(3).zip(rgba.chunks_exact(4)) {
        let samples = [pixel[0], pixel[1], pixel[2]];
        if predict {
            for channel in 0..3 {
                rgb[channel] = samples[channel].wrapping_sub(left[channel]);
            }
            left = samples;
        } else {
            rgb.copy_from_slice(&samples);
        }
    }
}

/// [`rgb8`] for 16-bit samples, written little-endian as the file's byte order says.
fn rgb16(row: &mut Vec<u8>, rgba: &[u16], predict: bool) {
    row.resize(rgba.len() / 4 * 6, 0);
    let mut left = [0u16; 3];
    for (rgb, pixel) in row.chunks_exact_mut(6).zip(rgba.chunks_exact(4)) {
        for channel in 0..3 {
            let sample = if predict {
                pixel[channel].wrapping_sub(left[channel])
            } else {
                pixel[channel]
            };
            rgb[channel * 2..channel * 2 + 2].copy_from_slice(&sample.to_le_bytes());
        }
        left = [pixel[0], pixel[1], pixel[2]];
    }
}
