//! The one pipeline, generic over its pixel domain.
//!
//! A recipe compiles into segments separated by stage boundaries (a resample or a spatial
//! operation), and every segment is its exact geometry and colour runs. What a
//! pixel *is* between those steps is the only thing that differs between a JPEG and a developed
//! RAW, and [`PixelDomain`] is where that difference lives:
//!
//! - **Byte** ([`super::Byte`]): opaque 8-bit sRGB. Each colour run decodes through the sRGB
//!   table, runs its units and quantizes at the run's end, so a resample and the end of the
//!   recipe are quantization boundaries, as is a spatial operation's output.
//! - **Linear** ([`super::linear::Linear`]): signed unbounded `f64` linear sRGB, with the RAW
//!   exposure and approximate white balance applied to each source pixel. A colour segment is `f32`
//!   from its entry to its end, nothing is quantized before the terminal boundary, and there is no
//!   alpha.
//!
//! Everything else exists once, here: walking a point back through the segments ([`Evaluation`],
//! which asks each segment's boundary through [`super::Entry`]), the resample recursion, a spatial
//! entry answered from the query's tiles or from a materialized frame, the global estimates a
//! spatial entry reads and its output built tile by tile ([`SpatialEntry`], [`spatial_entry`],
//! which both drivers materialize a spatial operation through), the colour runs
//! applied to rows of a segment's output ([`segment_pass`]) and the terminal conversion a sample
//! and a grid share. The rectangle a resample reads is [`crate::modules::Resample::reads`], beside
//! the resample's own mapping.
//!
//! What stays with each domain's rasterizer is which frames it materializes. The byte driver
//! ([`super::rasterize`]) writes every segment's output as a byte frame, because a byte frame is
//! exactly what the next boundary reads. The linear driver ([`super::linear::rasterize`]) writes
//! only the last segment's rows and pulls everything before them through [`Evaluation`], because a
//! linear value between two boundaries is an `f64` the next resample blends: materializing it as
//! `f32` would change bytes and as `f64` would double the RAW planar bound. It pulls a bounded
//! rectangle at a time ([`Evaluation::region_in`]) — a spatial operation's input one row at a
//! time, a resample's taps one block at a time — so the colour before a boundary still runs over
//! rows. A spatial operation's output is `f32` on both paths, so the linear driver materializes
//! those, as a render always has.

use super::{
    ColorRun, Compiled, MaskedInput, RenderContext, ResampleEntry, ScratchBudget, Segment,
    color_chunk_rows, color_runs,
    spatial::{
        SpatialPlan, Tiling, build_reduction_cancellable, fill_planes, resolve_globals, run_tile,
        run_tiles,
    },
};

/// The input received by a colour operation inside its final float run, which retains its
/// unclamped working values.
pub(super) fn colour_input<'r, D: PixelDomain>(
    pixel: D::Pixel,
    runs: impl Iterator<Item = ColorRun<'r>>,
    x: u32,
    y: u32,
) -> Result<[f64; 3], Error> {
    let mut linear = [D::spatial_input(pixel)];
    let mut snapshot = [MaskedInput::default(); 1];
    for run in runs {
        super::apply_units(&run, y, x, &mut linear, &mut snapshot)?;
    }
    Ok(linear[0].map(f64::from))
}
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Reduction, Region, SpatialOperation, Stage},
};
use rayon::prelude::*;
#[cfg(test)]
use std::sync::Weak;
use std::{borrow::Cow, ops::Range, sync::Arc};

/// What separates one pixel domain from the other. Every method is the one place a difference
/// between the byte and the linear evaluation is written; see the [module](self) documentation.
pub(crate) trait PixelDomain: Sync {
    /// One pixel between two steps of a segment.
    type Pixel: Copy + Send + Sync;
    /// One spatial operation's output over its whole stage.
    type SpatialFrame: Send + Sync;
    /// One evaluated tile, as the parallel half of [`spatial_entry`] hands it to the serial write:
    /// rows already in the frame's own layout, so the write copies whole rows.
    type TileOutput: Send;

    /// Refuse an output stage this domain cannot produce, before a point is answered in it.
    /// Nothing is refused unless a domain says so; the linear path has its own output limit.
    fn check_output(&self, _width: u32, _height: u32) -> Result<(), Error> {
        Ok(())
    }

    /// One pixel of the source, which is the first segment's input.
    fn source_pixel(&self, x: u32, y: u32) -> Result<Self::Pixel, Error>;

    /// Every colour run of `runs`, in order, over one pixel at `(x, y)` of its segment's output
    /// stage: the per-pixel form of [`SegmentRows::run`], with the same arithmetic.
    fn colour<'r>(
        pixel: Self::Pixel,
        runs: impl Iterator<Item = ColorRun<'r>>,
        x: u32,
        y: u32,
        wide: bool,
    ) -> Result<Self::Pixel, Error>;

    /// The pixel a segment answers, once its colour is applied: the pixel itself
    /// unless a domain checks it; the linear path refuses a non-finite value here.
    fn finish(pixel: Self::Pixel) -> Result<Self::Pixel, Error> {
        Ok(pixel)
    }

    fn narrow(pixel: Self::Pixel) -> Self::Pixel {
        pixel
    }

    fn finish_width(pixel: Self::Pixel, _: bool) -> Result<Self::Pixel, Error> {
        Self::finish(pixel)
    }

    /// [`Self::colour`] and [`Self::finish`] over one contiguous run of row `y` starting at column
    /// `x0`, with the same arithmetic. Units are pointwise and are handed a row with its
    /// coordinates, so each domain runs them over the whole row at once, as the rows of a rendered
    /// segment do; `scratch` is the worker's reused float row.
    fn colour_row<'r>(
        pixels: &mut [Self::Pixel],
        runs: impl Iterator<Item = ColorRun<'r>>,
        y: u32,
        x0: u32,
        scratch: &mut RowScratch,
        wide: bool,
    ) -> Result<(), Error>;

    /// One resample tap set: the blend at the continuous input coordinate `(u, v)` of a
    /// `width` × `height` stage, whose pixels `fetch` reads.
    fn blend(
        u: f64,
        v: f64,
        width: u32,
        height: u32,
        fetch: impl FnMut(u32, u32) -> Result<Self::Pixel, Error>,
    ) -> Result<Self::Pixel, Error>;

    /// A pixel as a spatial operation reads it, in linear `f32`.
    fn spatial_input(pixel: Self::Pixel) -> [f32; 3];

    /// A pixel in linear light, as a mask's value-based component reads the input of the layer it
    /// modulates.
    fn linear(pixel: Self::Pixel) -> [f64; 3];

    /// A spatial operation's output value as a pixel.
    fn spatial_output(rgb: [f32; 3], wide: bool) -> Result<Self::Pixel, Error>;

    /// The terminal byte of one output pixel.
    fn terminal(pixel: Self::Pixel) -> Result<[u8; 4], Error>;

    /// A study's 16-bit sRGB code of one output pixel ([`Evaluation::study`]), never the editor's:
    /// the same encoding as [`Self::terminal`] at 16 bits rather than 8.
    fn terminal16(pixel: Self::Pixel) -> Result<[u16; 3], Error>;

    /// Whether a boundary between two segments may be quantized to the domain's narrow width.
    const NARROW_BOUNDARIES: bool = false;

    /// An empty spatial frame of `stage`, inside the domain's frame limit.
    fn spatial_frame(stage: Stage, wide: bool) -> Result<Self::SpatialFrame, Error>;

    /// An empty spatial frame of `area` of a stage, the whole stage or the window of it the
    /// reference's banded mode materializes ([`Evaluation::windowed`]): laid out as a frame of a
    /// stage of the area's size, inside the domain's window limit. A domain without a banded mode
    /// holds it to its frame limit.
    fn area_frame(area: Region, wide: bool) -> Result<Self::SpatialFrame, Error> {
        Self::spatial_frame(
            Stage {
                width: area.width,
                height: area.height,
            },
            wide,
        )
    }

    /// One tile's output, from the rectangle `region` its last unit wrote, with each of the tile's
    /// rows in the layout the frame holds it in, computed in the parallel phase. `values` is
    /// borrowed from the slot the tile ran in, whose next tile writes over it, so the output
    /// owns a copy of the tile and of nothing else.
    fn tile_output(
        region: Region,
        values: &[f32],
        tile: Region,
        parallelism: Parallelism,
        wide: bool,
    ) -> Self::TileOutput;

    /// Place one tile's output into the frame of `stage`, one `copy_from_slice` per row and plane.
    fn write_tile(
        frame: &mut Self::SpatialFrame,
        stage: Stage,
        tile: Region,
        output: Self::TileOutput,
    );

    /// One pixel of a spatial frame of `stage`.
    fn frame_pixel(frame: &Self::SpatialFrame, stage: Stage, x: u32, y: u32) -> Self::Pixel;

    /// [`Evaluation::region_in`] read by the domain itself, for a segment whose rows it reads
    /// without pulling each pixel through [`Evaluation::pixel_in`]: exactly the values the pull
    /// answers, appended to `out`, which the caller has cleared. `None` when it does not read
    /// segment `index` that way, and the region is pulled; the default.
    fn region_rows(
        _evaluation: &Evaluation<'_, Self>,
        _index: usize,
        _region: Region,
        _out: &mut Vec<Self::Pixel>,
        _scratch: &mut RowScratch,
    ) -> Option<Result<(), Error>>
    where
        Self: Sized,
    {
        None
    }

    /// [`Evaluation::fill_rows`] read by the domain itself, as [`Self::region_rows`] is: exactly
    /// the planes the pull fills, or `None` when it does not read segment `index` that way, and
    /// the region is pulled; the default.
    fn fill_rows(
        _evaluation: &Evaluation<'_, Self>,
        _index: usize,
        _region: Region,
        _planes: &mut [f32],
        _parallelism: Parallelism,
    ) -> Option<Result<(), Error>>
    where
        Self: Sized,
    {
        None
    }
}

/// How an [`Evaluation`] answers the pixels of its spatial segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpatialMode {
    /// Materialize every spatial operation's output once over its whole stage, for a pass that
    /// reads every pixel and for a read of any pixel through a spatial segment: the reference
    /// renderer's whole frames.
    Frames,
    /// Materialize nothing, for a point query of a stack without a spatial segment, `O(layers)`
    /// per pixel, or one that reads only the estimates the store holds. A pixel through a spatial
    /// segment it has no frame of is an error ([`Evaluation::framed`] builds them).
    Point,
}

/// The output of the latest spatial segment an evaluation has materialized, with the index of the
/// segment it enters.
pub(super) struct SpatialFrame<F> {
    pub(super) index: usize,
    pub(super) planes: Arc<F>,
    /// The rectangle of the segment's input stage the frame holds: the whole stage, or the window
    /// a banded evaluation materializes ([`Evaluation::windowed`]).
    pub(super) area: Region,
}

/// One compiled recipe bound to its source in one domain: the stage it produces and point queries
/// that never allocate a frame. Compiling once serves any number of sampled pixels.
pub(crate) struct Evaluation<'a, D: PixelDomain> {
    pub(super) domain: D,
    pub(super) compiled: Cow<'a, Compiled>,
    widths: Vec<super::byte::FrameWidths>,
    /// The latest spatial frame, in [`SpatialMode::Frames`]. A pull stops at the first spatial
    /// entry it meets walking back — a spatial entry reads its own frame and only a resample reads
    /// the segment before it — so once a spatial segment's frame exists nothing reads an earlier
    /// one. Building a frame therefore holds at most two, and the evaluation keeps one.
    pub(super) frame: Option<SpatialFrame<D::SpatialFrame>>,
    /// Every frame this evaluation built, in order, with how many of them were alive when it was
    /// finished and before the one it replaces was released, which is the peak.
    #[cfg(test)]
    pub(super) built: Vec<(Weak<D::SpatialFrame>, usize)>,
    /// How each spatial segment is cut into tiles: [`Tiling::Halo`] everywhere but in the tests
    /// that prove the result does not depend on it.
    tiling: Tiling,
    /// Per segment, the window of its input stage a banded evaluation materializes for a spatial
    /// or repair entry ([`Self::windowed`]); empty, every frame whole, everywhere else.
    areas: Vec<Option<Region>>,
    cancel: Cancel,
    context: &'a RenderContext,
}

impl<'a, D: PixelDomain> Evaluation<'a, D> {
    pub(super) fn checkpoint(&self) -> Result<(), Error> {
        self.cancel.check()
    }

    /// An evaluation of a stack compiled against the domain's source dimensions. In
    /// [`SpatialMode::Frames`] every spatial operation's output is materialized here, in stage
    /// order, under `cancel`, and planned on its progress meter; in [`SpatialMode::Point`] nothing
    /// is.
    pub(crate) fn new(
        domain: D,
        compiled: Cow<'a, Compiled>,
        tiling: Tiling,
        mode: SpatialMode,
        cancel: &Cancel,
        context: &'a RenderContext,
    ) -> Result<Self, Error> {
        let evaluation = Self {
            domain,
            widths: super::byte::byte_frame_widths(&compiled),
            compiled,
            frame: None,
            #[cfg(test)]
            built: Vec::new(),
            tiling,
            areas: Vec::new(),
            cancel: cancel.clone(),
            context,
        };
        if mode == SpatialMode::Point {
            return Ok(evaluation);
        }
        // A spatial entry here reads the segment before it, so segment 0 never has one.
        let segments = evaluation.compiled.segments.len();
        evaluation
            .compiled
            .plan_progress(cancel, None, 0..segments, tiling);
        evaluation.materialized(segments)
    }

    /// `compiled` evaluated in `domain` with the frames of its spatial segments before segment
    /// `through` materialized, each as the whole stack's render builds it, so a pixel of any
    /// segment before `through` and of `through`'s own input stage is read in `O(layers)` from
    /// them: the stack's output stage with `through` its segment count, the stage a later spatial
    /// operation reduces its estimates from, or a restoration prefix's output an input grid reads
    /// (`super::input_grid`). With `wide`, the boundary widths are the ones the whole
    /// recipe chooses for this prefix ([`Self::with_input_width`]), set before any frame exists.
    pub(crate) fn framed(
        domain: D,
        compiled: Cow<'a, Compiled>,
        tiling: Tiling,
        wide: Option<bool>,
        through: usize,
        cancel: &Cancel,
        context: &'a RenderContext,
    ) -> Result<Self, Error> {
        let evaluation = Self::new(
            domain,
            compiled,
            tiling,
            SpatialMode::Point,
            cancel,
            context,
        )?;
        let evaluation = match wide {
            Some(wide) => evaluation.with_input_width(wide),
            None => evaluation,
        };
        evaluation.materialized(through)
    }

    /// `compiled` evaluated in `domain` over a window of its stages, for the reference's banded mode
    /// (`super::bands`): the frame of each spatial or repair segment before `through` materialized
    /// over the window `areas` names for it alone, in order, each reading the window of the stage
    /// before it its own reads need. `domain` holds the window of the source the first segment
    /// reads. Every pixel inside those windows is the whole frame's: a spatial tile's value does
    /// not depend on the rectangle it is cut to, the estimates a spatial operation reads are handed
    /// to it ([`SpatialEntry::globals`]) and a repair reads the working set its first pass held
    /// (`RepairEntry::held`). A read outside a window is an error, never another pixel.
    pub(crate) fn windowed(
        domain: D,
        compiled: Cow<'a, Compiled>,
        areas: Vec<Option<Region>>,
        through: usize,
        cancel: &Cancel,
        context: &'a RenderContext,
    ) -> Result<Self, Error> {
        let mut evaluation = Self::new(
            domain,
            compiled,
            Tiling::Halo,
            SpatialMode::Point,
            cancel,
            context,
        )?;
        evaluation.areas = areas;
        evaluation.materialized(through)
    }

    /// The window of segment `index`'s input stage its frame holds: the whole stage, unless a
    /// banded evaluation names a window for it.
    fn frame_area(&self, index: usize) -> Region {
        self.areas
            .get(index)
            .copied()
            .flatten()
            .unwrap_or_else(|| Region::whole(self.spatial_stage(index)))
    }

    /// This evaluation with the frames of its spatial segments before segment `through`
    /// materialized, in order, because a later spatial operation pulls its input through the
    /// earlier one, and each frame replacing the one before it once it exists.
    fn materialized(mut self, through: usize) -> Result<Self, Error> {
        let cancel = self.cancel.clone();
        for index in 0..through.min(self.compiled.segments.len()) {
            let Some(entry) = &self.compiled.segments[index].entry else {
                continue;
            };
            let Some(frame) = entry.frame(&self, index, &cancel)? else {
                continue;
            };
            let planes = Arc::new(frame);
            let area = self.frame_area(index);
            #[cfg(test)]
            {
                // This frame and every earlier one still alive.
                let alive = 1 + self
                    .built
                    .iter()
                    .filter(|(frame, _)| frame.strong_count() > 0)
                    .count();
                self.built.push((Arc::downgrade(&planes), alive));
            }
            // Releases the frame before it: every later pull stops at this one.
            self.frame = Some(SpatialFrame {
                index,
                planes,
                area,
            });
        }
        Ok(self)
    }

    /// `compiled` evaluated in frame mode for a study's 16-bit output (`super::study`): every
    /// boundary as [`Self::new`] chooses it but the terminal one, which is held wide, so the last
    /// colour run, or the last spatial or repair frame when no colour follows it, writes 16-bit codes
    /// rather than 8-bit ones. No earlier boundary changes, so every intermediate quantization of
    /// the ordinary render is kept and is reported by [`Self::narrow_boundaries`].
    pub(crate) fn study(
        domain: D,
        compiled: Cow<'a, Compiled>,
        tiling: Tiling,
        cancel: &Cancel,
        context: &'a RenderContext,
    ) -> Result<Self, Error> {
        let mut evaluation = Self::new(
            domain,
            compiled,
            tiling,
            SpatialMode::Point,
            cancel,
            context,
        )?;
        let last = evaluation.widths.len() - 1;
        let materializes = evaluation.compiled.segments[last]
            .entry
            .as_ref()
            .is_some_and(super::Entry::materializes);
        evaluation.widths[last].output = true;
        if materializes {
            evaluation.widths[last].input = true;
        }
        let segments = evaluation.compiled.segments.len();
        evaluation
            .compiled
            .plan_progress(cancel, None, 0..segments, tiling);
        evaluation.materialized(segments)
    }

    /// The segments before the last that compute something, a colour run or an entry, and whose
    /// output the next one reads at the domain's narrow width, with whether that reader is a
    /// resample: the intermediate quantizations a study's output keeps. A segment that only passes
    /// the source on rounds nothing. Empty for a domain without narrow boundaries.
    pub(crate) fn narrow_boundaries(&self) -> Vec<(usize, bool)> {
        if !D::NARROW_BOUNDARIES {
            return Vec::new();
        }
        let last = self.widths.len() - 1;
        (0..last)
            .filter(|&index| {
                let segment = &self.compiled.segments[index];
                !self.widths[index].output && (segment.has_color || segment.entry.is_some())
            })
            .map(|index| {
                let resample = self.compiled.segments[index + 1]
                    .entry
                    .as_ref()
                    .is_some_and(super::Entry::blends);
                (index, resample)
            })
            .collect()
    }

    /// The frames a stack's prefix through segment `boundary` builds, each as the whole stack
    /// builds it: what the CPU's render of a layer's input boundary reads
    /// ([`super::boundary`]), for tests and the qualification harness alone.
    #[cfg(any(test, feature = "qualification"))]
    pub(super) fn frames_prefix(
        domain: D,
        compiled: Cow<'a, Compiled>,
        tiling: Tiling,
        cancel: &Cancel,
        context: &'a RenderContext,
        boundary: usize,
    ) -> Result<Self, Error> {
        Self::framed(
            domain,
            compiled,
            tiling,
            None,
            boundary + 1,
            cancel,
            context,
        )
    }

    /// Read an operation's prefix with the spatial boundary width selected by the whole recipe.
    /// A truncated prefix can otherwise choose a different width from a later colour run. Set before any frame is materialized ([`Self::framed`]).
    pub(crate) fn with_input_width(mut self, wide: bool) -> Self {
        debug_assert!(self.frame.is_none());
        let last = self.widths.len() - 1;
        let Some(target) = self.compiled.segments.iter().rposition(|segment| {
            segment
                .entry
                .as_ref()
                .is_some_and(super::Entry::materializes)
        }) else {
            return self;
        };
        for index in (0..=last).rev() {
            let segment = &self.compiled.segments[index];
            let spatial = segment
                .entry
                .as_ref()
                .is_some_and(super::Entry::materializes);
            let next_spatial = self
                .compiled
                .segments
                .get(index + 1)
                .and_then(|s| s.entry.as_ref())
                .is_some_and(super::Entry::materializes);
            let output = (index == last && target == last && wide)
                || (next_spatial && (segment.has_color || self.widths[index + 1].input));
            let input = spatial
                && (if index == target {
                    wide
                } else {
                    segment.has_color || next_spatial
                });
            self.widths[index] = super::byte::FrameWidths { input, output };
        }
        self
    }

    /// The output stage.
    pub(crate) fn stage(&self) -> Stage {
        self.compiled.stage()
    }

    /// The global estimates the boundary entering segment `index` reads
    /// ([`super::Entry::globals`]): the ones it was handed, or one reduction of its input stage,
    /// exactly as a frame of this compilation resolves them. Empty when segment `index` enters
    /// through no boundary that reads one.
    #[cfg(any(test, feature = "qualification"))]
    pub(crate) fn globals_of(&self, index: usize) -> Result<Vec<Option<Global>>, Error> {
        match &self.compiled.segments[index].entry {
            Some(entry) => entry.globals(self, index),
            None => Ok(Vec::new()),
        }
    }

    /// One output pixel, `None` when the coordinate lies outside the output stage.
    pub(crate) fn pixel(&self, x: u32, y: u32) -> Result<Option<D::Pixel>, Error> {
        self.pixel_in(self.compiled.segments.len() - 1, x, y)
    }

    /// One output pixel's terminal byte, `None` outside the output stage.
    pub(crate) fn terminal(&self, x: u32, y: u32) -> Result<Option<[u8; 4]>, Error> {
        self.pixel(x, y)?.map(D::terminal).transpose()
    }

    pub(super) fn colour_input(&self, x: u32, y: u32) -> Result<Option<[f64; 3]>, Error> {
        let index = self.compiled.segments.len() - 1;
        let segment = &self.compiled.segments[index];
        let Some((input_x, input_y)) = segment.resolve(x, y) else {
            return Ok(None);
        };
        let pixel = self.entry_pixel(index, input_x, input_y)?;
        colour_input::<D>(pixel, color_runs(segment), x, y).map(Some)
    }

    /// One pixel of one segment's output stage. A resample is evaluated recursively as the
    /// blend of four pixels of the previous segment, so a point query costs `O(layers · 4^resamples)`
    /// and never allocates a frame; a stack holds at most one crop layer. A spatial entry is read
    /// from its materialized frame ([`Self::spatial_entry_pixel`]).
    ///
    /// The colour runs are the rasterizing pass's, applied to this one pixel in turn, so the
    /// sampled byte is the byte the frame holds.
    pub(super) fn pixel_in(&self, index: usize, x: u32, y: u32) -> Result<Option<D::Pixel>, Error> {
        let segment = &self.compiled.segments[index];
        let Some((input_x, input_y)) = segment.resolve(x, y) else {
            return Ok(None);
        };
        let mut pixel = self.entry_pixel(index, input_x, input_y)?;
        if segment.has_color {
            pixel = D::colour(pixel, color_runs(segment), x, y, self.widths[index].output)?;
        }
        D::finish_width(pixel, self.widths[index].output).map(Some)
    }

    /// One pixel of segment `index`'s input frame, which its exact geometry reads: the source, or
    /// what the boundary entering it answers there ([`super::Entry::pixel`]).
    #[inline(always)]
    pub(super) fn entry_pixel(&self, index: usize, x: u32, y: u32) -> Result<D::Pixel, Error> {
        match &self.compiled.segments[index].entry {
            None => self.domain.source_pixel(x, y),
            Some(entry) => entry.pixel(self, index, x, y),
        }
    }

    /// One pixel of the input frame of segment `index`, which enters through the resample
    /// `entry`: the Catmull-Rom blend of 4 × 4 pixels of the segment before it.
    #[inline(always)]
    pub(super) fn resample_pixel(
        &self,
        index: usize,
        entry: &ResampleEntry,
        x: u32,
        y: u32,
    ) -> Result<D::Pixel, Error> {
        let previous = &self.compiled.segments[index - 1];
        let (u, v) = entry.input_at(x, y);
        D::blend(u, v, previous.width, previous.height, |x, y| {
            self.pixel_in(index - 1, x, y)?
                .ok_or_else(|| Error::render("a resample tap was outside its stage"))
        })
    }

    /// One pixel of the input frame of segment `index`, which enters through a spatial entry: from
    /// this evaluation's frame of it. One it has not materialized is an error: a pixel through a
    /// spatial segment is read from that segment's whole frame ([`Self::framed`]), never a tile of
    /// its own.
    #[inline(always)]
    pub(super) fn spatial_entry_pixel(
        &self,
        index: usize,
        x: u32,
        y: u32,
    ) -> Result<D::Pixel, Error> {
        match &self.frame {
            Some(frame) if frame.index == index && frame.area.contains(x, y) => {
                let area = frame.area;
                Ok(D::frame_pixel(
                    &frame.planes,
                    Stage {
                        width: area.width,
                        height: area.height,
                    },
                    x - area.x0,
                    y - area.y0,
                ))
            }
            Some(frame) if frame.index == index => Err(Error::internal(format!(
                "pixel ({x}, {y}) of segment {index} lies outside the window of its stage the \
                 evaluation materialized"
            ))),
            _ => Err(Error::internal(format!(
                "segment {index} is entered through a spatial operation whose frame this \
                 evaluation did not materialize"
            ))),
        }
    }

    /// The output of the spatial `entry` of segment `index` over its whole stage, its stage read
    /// by rows ([`Self::fill_rows`]): the frame [`SpatialMode::Frames`] materializes.
    pub(super) fn spatial_frame(
        &self,
        index: usize,
        entry: &SpatialEntry,
        cancel: &Cancel,
    ) -> Result<D::SpatialFrame, Error> {
        spatial_entry(
            &self.domain,
            entry,
            self.spatial_stage(index),
            self.frame_area(index),
            self.tiling,
            cancel,
            self.context,
            self.widths[index].input,
            |region, planes, parallelism| self.fill_rows(index - 1, region, planes, parallelism),
        )
    }

    /// The output of the repair `entry` of segment `index` over its whole stage, its stage read by
    /// rows ([`Self::fill_rows`]): the frame [`SpatialMode::Frames`] materializes.
    pub(super) fn repair_frame(
        &self,
        index: usize,
        entry: &super::repair_entry::RepairEntry,
        cancel: &Cancel,
    ) -> Result<D::SpatialFrame, Error> {
        super::repair_entry::repair_frame(
            &self.domain,
            entry,
            self.spatial_stage(index),
            self.frame_area(index),
            cancel,
            self.context,
            self.widths[index].input,
            |region, planes, parallelism| self.fill_rows(index - 1, region, planes, parallelism),
        )
    }

    /// The stage spatial segment `index` reads, which is the stage it writes.
    pub(super) fn spatial_stage(&self, index: usize) -> Stage {
        self.compiled.segments[index - 1].stage()
    }

    /// Segment `index`'s output over `region`, row-major, into `out`: exactly the values
    /// [`Self::pixel_in`] answers there, for a caller that reads a neighbourhood of them. A domain
    /// that reads the segment's rows itself does ([`PixelDomain::region_rows`]: the linear
    /// source or spatial frame); otherwise the region is
    /// pulled ([`Self::region_pulled`]). `region` must lie inside the segment's output stage.
    pub(super) fn region_in(
        &self,
        index: usize,
        region: Region,
        out: &mut Vec<D::Pixel>,
        scratch: &mut RowScratch,
    ) -> Result<(), Error> {
        out.clear();
        match D::region_rows(self, index, region, out, scratch) {
            Some(read) => read,
            None => self.region_pulled(index, region, out, scratch),
        }
    }

    /// [`Self::region_in`] pulled through the evaluation: a segment with colour
    /// pulls each row's entry through its geometry and runs its colour over the row
    /// at once ([`PixelDomain::colour_row`]), which is the same arithmetic as one pixel at a time;
    /// any other segment is pulled pixel by pixel.
    pub(super) fn region_pulled(
        &self,
        index: usize,
        region: Region,
        out: &mut Vec<D::Pixel>,
        scratch: &mut RowScratch,
    ) -> Result<(), Error> {
        out.clear();
        let segment = &self.compiled.segments[index];
        let batched = segment.has_color;
        let outside = || Error::render("a region read was outside its stage");
        for y in region.y0..region.y1() {
            let start = out.len();
            for x in region.x0..region.x1() {
                if batched {
                    let (input_x, input_y) = segment.geometry.unmap(x, y);
                    out.push(self.entry_pixel(index, input_x, input_y)?);
                } else {
                    out.push(self.pixel_in(index, x, y)?.ok_or_else(outside)?);
                }
            }
            if batched {
                D::colour_row(
                    &mut out[start..],
                    color_runs(segment),
                    y,
                    region.x0,
                    scratch,
                    self.widths[index].output,
                )?;
            }
        }
        Ok(())
    }

    /// Segment `index`'s output over `region`, as the three planes a spatial operation reads:
    /// read row by row by a domain that reads the segment's rows itself
    /// ([`PixelDomain::fill_rows`]: the linear source or spatial frame), and otherwise pulled ([`Self::fill_pulled`]).
    ///
    /// This is how the stage a spatial entry reads is read everywhere: a tile's input, in a frame
    /// and in a point query, and the reduction its global estimates are prepared from.
    pub(super) fn fill_rows(
        &self,
        index: usize,
        region: Region,
        planes: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        match D::fill_rows(self, index, region, planes, parallelism) {
            Some(filled) => filled,
            None => self.fill_pulled(index, region, planes, parallelism),
        }
    }

    /// [`Self::fill_rows`] pulled through the evaluation: one [`Self::region_pulled`] per row, on
    /// the pool under [`Parallelism::Pool`], for a segment whose colour runs over rows. Any other
    /// segment is read pixel by pixel straight into the planes, since a row buffer would only copy
    /// what a pull already answers.
    pub(super) fn fill_pulled(
        &self,
        index: usize,
        region: Region,
        planes: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        let segment = &self.compiled.segments[index];
        if !segment.has_color {
            return fill_planes(region, planes, parallelism, |x, y| {
                let pixel = self
                    .pixel_in(index, x, y)?
                    .ok_or_else(|| Error::render("a spatial read was outside its input stage"))?;
                Ok(D::spatial_input(pixel))
            });
        }
        if region.is_empty() {
            return Ok(());
        }
        let len = region.pixels() as usize;
        let width = region.width as usize;
        let (red, rest) = planes[..3 * len].split_at_mut(len);
        let (green, blue) = rest.split_at_mut(len);
        let row = |scratch: &mut (Vec<D::Pixel>, RowScratch),
                   (row, ((red, green), blue)): PlaneRow<'_>|
         -> Result<(), Error> {
            let (pixels, scratch) = scratch;
            let line = Region {
                x0: region.x0,
                y0: region.y0 + row as u32,
                width: region.width,
                height: 1,
            };
            self.region_pulled(index, line, pixels, scratch)?;
            for (column, pixel) in pixels.iter().enumerate() {
                let [r, g, b] = D::spatial_input(*pixel);
                red[column] = r;
                green[column] = g;
                blue[column] = b;
            }
            Ok(())
        };
        match parallelism {
            Parallelism::Pool => red
                .par_chunks_mut(width)
                .zip(green.par_chunks_mut(width))
                .zip(blue.par_chunks_mut(width))
                .enumerate()
                .try_for_each_init(Default::default, row),
            Parallelism::Serial => {
                let mut scratch = Default::default();
                red.chunks_mut(width)
                    .zip(green.chunks_mut(width))
                    .zip(blue.chunks_mut(width))
                    .enumerate()
                    .try_for_each(|item| row(&mut scratch, item))
            }
        }
    }

    /// The global estimates of spatial segment `index`, whose entry is `entry`
    /// ([`SpatialEntry::globals`]): the ones it was handed, or one reduction of its stage read by
    /// rows as a render reads it ([`Self::fill_rows`]), through the frames of the spatial segments
    /// before it, which must be materialized ([`Self::framed`]).
    #[cfg(any(test, feature = "qualification"))]
    pub(super) fn spatial_globals(
        &self,
        index: usize,
        entry: &SpatialEntry,
    ) -> Result<Vec<Option<Global>>, Error> {
        let stage = self.spatial_stage(index);
        let fill = |region: Region, planes: &mut [f32]| {
            self.fill_rows(index - 1, region, planes, Parallelism::Serial)
        };
        entry.globals(self.context, || {
            build_reduction_cancellable(stage, &self.cancel, fill)
        })
    }
}

/// One row of three planes being filled, with its index in the region.
pub(super) type PlaneRow<'p> = (usize, ((&'p mut [f32], &'p mut [f32]), &'p mut [f32]));

/// The float rows a domain runs one row's colour through, reused by every row one worker takes.
#[derive(Default)]
pub(crate) struct RowScratch {
    /// The row itself, in `f32`.
    pub(super) linear: Vec<[f32; 3]>,
    /// One row of a masked operation's own input and its coverage.
    pub(super) snapshot: Vec<MaskedInput>,
}

/// The 4 × 4 pixels a Catmull-Rom sample at one continuous input coordinate reads, with indices
/// clamped to the stage's edge, and each axis's weights. Both domains blend these taps.
pub(super) struct Taps {
    pub(super) columns: [u32; 4],
    pub(super) rows: [u32; 4],
    across: [f64; 4],
    down: [f64; 4],
}

impl Taps {
    #[inline]
    pub(super) fn new(u: f64, v: f64, width: u32, height: u32) -> Self {
        // The mapped coordinate is a pixel center, so index space starts half a pixel earlier.
        let axis = |value: f64, limit: u32| {
            let at = value - 0.5;
            let low = at.floor();
            // Interior samples have four adjacent taps. Convert the integer
            // coordinate once. The border still clamps each tap independently.
            let indices = if low >= 1.0 && low + 2.0 < f64::from(limit) {
                let i = low as u32;
                [i - 1, i, i + 1, i + 2]
            } else {
                [-1.0, 0.0, 1.0, 2.0].map(|step| clamp_index(low + step, limit))
            };
            (indices, catmull_rom(at - low))
        };
        let (columns, across) = axis(u, width);
        let (rows, down) = axis(v, height);
        Self {
            columns,
            rows,
            across,
            down,
        }
    }

    /// The blend of the taps `fetch` reads, in linear light, held within the range of the taps
    /// themselves: the kernel's negative lobes sharpen a transition and never ring past the
    /// brightest or darkest pixel beside it, however far above white a RAW highlight is.
    #[inline(always)]
    pub(super) fn blend(
        &self,
        mut fetch: impl FnMut(u32, u32) -> Result<[f64; 3], Error>,
    ) -> Result<[f64; 3], Error> {
        let (mut sum, mut least, mut most) = ([0.0; 3], [f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for (&y, down) in self.rows.iter().zip(self.down) {
            let mut row = [0.0; 3];
            for (&x, across) in self.columns.iter().zip(self.across) {
                let pixel = fetch(x, y)?;
                for channel in 0..3 {
                    row[channel] += pixel[channel] * across;
                    if pixel[channel] < least[channel] {
                        least[channel] = pixel[channel];
                    }
                    if pixel[channel] > most[channel] {
                        most[channel] = pixel[channel];
                    }
                }
            }
            for channel in 0..3 {
                sum[channel] += row[channel] * down;
            }
        }
        // Not `clamp`: a non-finite pixel must reach the caller's check rather than panic here.
        Ok(std::array::from_fn(|channel| {
            let value: f64 = sum[channel];
            if value < least[channel] {
                least[channel]
            } else if value > most[channel] {
                most[channel]
            } else {
                value
            }
        }))
    }
}

/// The Catmull-Rom weights of the four taps around a point `t` of the way from the second to the
/// third. They sum to one, and at `t = 0` the second tap is the whole of it.
#[inline]
fn catmull_rom(t: f64) -> [f64; 4] {
    [
        t * (t * (2.0 - t) - 1.0) / 2.0,
        (t * t * (3.0 * t - 5.0) + 2.0) / 2.0,
        t * (t * (4.0 - 3.0 * t) + 1.0) / 2.0,
        t * t * (t - 1.0) / 2.0,
    ]
}

#[inline]
fn clamp_index(value: f64, limit: u32) -> u32 {
    let last = limit.saturating_sub(1);
    if value <= 0.0 {
        0
    } else if value >= f64::from(last) {
        last
    } else {
        value as u32
    }
}

/// A spatial boundary ([`super::Entry::Spatial`]): the operation and the estimates it was handed,
/// if any.
#[derive(Clone)]
pub(crate) struct SpatialEntry {
    pub(super) operation: SpatialOperation,
    pub(crate) stage: crate::EffectStage,
    /// The global estimates this operation is handed instead of reducing its own stage: set only
    /// by the qualification harness, which hands a frame the estimates it measures. `None`
    /// everywhere else.
    pub(super) globals: Option<Arc<Vec<Option<Global>>>>,
}

impl SpatialEntry {
    pub(super) fn new(operation: SpatialOperation) -> Self {
        Self {
            operation,
            stage: crate::EffectStage::Spatial,
            globals: None,
        }
    }

    /// The rectangle of its `received` stage that producing `window` of it reads: `window` grown by
    /// the operation's summed halo and clamped to the stage. A GPU preview's spatial step
    /// evaluates every pixel of the window it holds at once, so a unit's value at a pixel inside
    /// the window shrunk by its halo is the whole stage's whatever the window's origin. A reduced
    /// unit's
    /// halo already reaches the far end of every block its output reads (`reduced_halo`), so a
    /// window whose origin cuts a block reads only whole blocks for the pixels it is asked for.
    pub(super) fn halo_reads(&self, window: Region, received: Stage) -> Region {
        window.grown(self.operation.summed_halo(received), received)
    }

    /// The rectangle of its `received` stage that producing `window` of it reads when what lies
    /// outside its mask's bounds is its input unchanged, where coverage is exactly zero: `window`,
    /// and what the mask can cover of it grown by the halo ([`Self::halo_reads`]).
    pub(super) fn masked_reads(&self, window: Region, received: Stage) -> Region {
        let Some(mask) = self.operation.mask() else {
            return self.halo_reads(window, received);
        };
        let covered = window.intersection(mask.bounds());
        if covered.is_empty() {
            return window;
        }
        window.bounding(self.halo_reads(covered, received))
    }

    /// The global estimates this entry reads: the ones it was handed, or else one preparation from
    /// `reduce`'s reduction of its stage, which every frame and every point evaluation makes for
    /// itself.
    fn globals(
        &self,
        context: &RenderContext,
        reduce: impl FnOnce() -> Result<Reduction, Error>,
    ) -> Result<Vec<Option<Global>>, Error> {
        if let Some(globals) = &self.globals {
            return Ok(globals.as_ref().clone());
        }
        resolve_globals(context, &self.operation, reduce)
    }
}

/// One spatial entry's output over `area` of its `stage`, the whole stage but in the reference's
/// banded mode, written tile by tile into the domain's frame of the area: the one place either
/// driver materializes a spatial operation. A window of the stage is evaluated from the estimates
/// the entry was handed, which the banded mode's first pass prepares from the whole stage; a window
/// whose entry would reduce its own is refused, since a window is not the stage it reduces. `fill` reads one rectangle of the
/// stage it reads into three planes, for every tile and for the reduction its global estimates
/// ([`SpatialEntry::globals`]) are prepared from.
///
/// `_domain` names the domain whose frame it writes. Every tile runs through [`run_tile`], in a rolling window whose width the spatial budget sets,
/// checking `cancel` between tiles ([`run_tiles`]). No full-frame float buffer exists beside the
/// output, only one tile's working set per tile in flight, charged to the spatial budget before
/// the tiles it runs allocate, and held in the slot of the worker that runs it, which reuses its
/// planes for every tile it runs. Each tile's output is taken out of its slot in the parallel
/// phase ([`PixelDomain::tile_output`]) and written as it finishes.
#[allow(clippy::too_many_arguments)]
pub(super) fn spatial_entry<D: PixelDomain>(
    _domain: &D,
    entry: &SpatialEntry,
    stage: Stage,
    area: Region,
    tiling: Tiling,
    cancel: &Cancel,
    context: &RenderContext,
    wide: bool,
    fill: impl Fn(Region, &mut [f32], Parallelism) -> Result<(), Error> + Sync,
) -> Result<D::SpatialFrame, Error> {
    let operation = &entry.operation;
    let whole = area == Region::whole(stage);
    let plan = SpatialPlan::new(operation, stage, tiling)?.within(area);
    if !whole
        && entry.globals.is_none()
        && operation
            .units()
            .iter()
            .any(|unit| unit.estimate_key().is_some())
    {
        return Err(Error::internal(
            "a window of a spatial stage was asked for without the estimates of its whole stage",
        ));
    }
    let globals = entry.globals(context, || {
        build_reduction_cancellable(stage, cancel, |region, planes| {
            fill(region, planes, Parallelism::Serial)
        })
    })?;
    // A frame over a window is bounded as one; so is a frame over the whole stage, which in the
    // banded mode may be as wide as a paged source's stage.
    let mut frame = D::area_frame(area, wide)?;
    let held = Stage {
        width: area.width,
        height: area.height,
    };
    #[cfg(test)]
    context.note_spatial_frame();
    run_tiles(
        &plan,
        context.spatial(),
        cancel,
        |tile, parallelism, scratch| {
            let (region, values) = run_tile(
                &plan,
                operation,
                &globals,
                tile,
                parallelism,
                scratch,
                cancel,
                |region, planes| fill(region, planes, parallelism),
            )?;
            Ok(D::tile_output(region, values, tile, parallelism, wide))
        },
        |tile, output| {
            let at = Region {
                x0: tile.x0 - area.x0,
                y0: tile.y0 - area.y0,
                ..tile
            };
            D::write_tile(&mut frame, held, at, output);
            Ok(())
        },
    )?;
    Ok(frame)
}

/// How one domain holds a chunk of a segment's output rows while the segment's operations run over
/// them. [`segment_pass`] calls these in the one order both domains share.
pub(super) trait SegmentRows: Sync {
    type Sample: Send + Sync;
    fn samples_per_pixel(&self) -> usize {
        4
    }
    /// What one worker reuses for every chunk it takes.
    type Scratch: Default + Send;

    /// The float scratch one chunk of `rows` rows of `width` pixels holds while it runs, of which
    /// colour runs reach `coloured`, reserved from the colour budget; zero reserves nothing.
    fn scratch_bytes(&self, width: usize, rows: usize, coloured: usize) -> usize;

    /// Read the segment's input into the chunk of output rows starting at row `y0`: through the
    /// segment's exact geometry, from its input frame or its entry.
    fn load(
        &self,
        scratch: &mut Self::Scratch,
        y0: u32,
        chunk: &mut [Self::Sample],
    ) -> Result<(), Error>;

    /// Apply one colour run to the chunk's rows `rows`, which start at row `y0 + rows.start` of the
    /// stage. `snapshot` is one row of a masked operation's own input and its coverage.
    fn run(
        &self,
        scratch: &mut Self::Scratch,
        chunk: &mut [Self::Sample],
        run: &ColorRun<'_>,
        y0: u32,
        rows: Range<usize>,
        snapshot: &mut [MaskedInput],
    ) -> Result<(), Error>;

    /// Write the chunk's finished values as its bytes.
    fn store(&self, scratch: &mut Self::Scratch, chunk: &mut [Self::Sample]) -> Result<(), Error>;

    /// The resample [`Self::load`] evaluates inside the pass's own chunks, and the segment before
    /// it, whose pixels and colour its taps pull: the linear rows' entry
    /// ([`super::linear::LinearRows::load_resampled`]). `None` for rows that read a frame a
    /// boundary already wrote, as every byte pass does.
    fn pulled(&self) -> Option<(&ResampleEntry, &Segment)> {
        None
    }
}

/// The colour units of `runs`, and whether any of them is masked: which of the two colour
/// thresholds a pass that runs them asks.
fn colour_load<'a>(runs: impl Iterator<Item = ColorRun<'a>>) -> (usize, bool) {
    runs.fold((0, false), |(units, masked), run| {
        (
            units
                + run
                    .colour_operations()
                    .map(|(_, operation)| operation.len())
                    .sum::<usize>(),
            masked || run.has_mask(),
        )
    })
}

/// One segment's output over `area` of its stage, `frame`, written in bounded row chunks: each
/// chunk is loaded, then the segment's colour runs are applied to it in order, and it is stored.
/// `area` is the whole stage but in the reference's banded mode, whose rows hold that window
/// (`super::linear::LinearRows`); a chunk's rows are named to `rows` by the stage's own row index.
/// Colour runs reach only the rows in `band`, counted from the area's first; a resample that
/// follows reads no other.
///
/// The chunks run on the shared Rayon pool when the segment's geometry, a resample its rows
/// evaluate, its colour runs or its heavy colour runs reach their own threshold
/// (`super::parallel`); smaller passes stay serial.
/// No full-frame float buffer exists at any point: each chunk reserves its float scratch from
/// `budget` before it uses it, in a buffer allocated once per Rayon split and reused by that
/// split's chunks. `cancel` is read once per chunk, before the reservation.
///
/// Pointwise operations are independent per pixel and a unit is handed one row at a time with its
/// row and first column, so applying the phases chunk by chunk is the same arithmetic in the same
/// order as applying each run to the whole frame, and as [`Evaluation::pixel_in`] applying the
/// runs to one pixel.
pub(super) fn segment_pass<R: SegmentRows>(
    rows: &R,
    segment: &Segment,
    frame: &mut [R::Sample],
    area: Region,
    band: Range<usize>,
    cancel: &Cancel,
    budget: &ScratchBudget,
) -> Result<(), Error> {
    let width = area.width as usize;
    if frame.is_empty() || width == 0 {
        return Ok(());
    }
    let runs: Vec<ColorRun<'_>> = color_runs(segment).collect();
    // Whether this pass needs snapshot scratch at all, decided once for the pass: an unmasked
    // segment reserves and allocates exactly what it would without masks.
    let masked = runs.iter().any(|run| run.has_mask());
    // The segment's geometry runs on the pool from the transform threshold, counted over the whole
    // segment; a resample its rows evaluate from the resample's or a warp's, counted over the
    // output it writes; its colour runs from the colour threshold, or the lower heavy-colour one
    // with several colour units or a mask, counted over the rows they reach. The taps of a pulled
    // resample run the colour of the segment before it inside this pass, for about one pixel of
    // that segment per output pixel, so those units count with the segment's own, over every row.
    let parallel = {
        use super::parallel::{RenderPass, pooled, resample_pass};
        let whole = area.pixels();
        let pulled = rows.pulled();
        let (own, _) = colour_load(runs.iter().copied());
        let (before, before_masked) =
            pulled.map_or((0, false), |(_, before)| colour_load(color_runs(before)));
        let units = own + before;
        let colour = match units {
            _ if masked || before_masked || units >= 3 => Some(RenderPass::HeavyColour),
            0 => None,
            _ => Some(RenderPass::Colour),
        };
        let coloured = if before > 0 {
            whole
        } else {
            u64::from(area.width) * (band.end - band.start) as u64
        };
        pooled(RenderPass::Transform, whole)
            || pulled.is_some_and(|(entry, _)| pooled(resample_pass(&entry.resample), whole))
            || colour.is_some_and(|pass| pooled(pass, coloured))
    };
    let chunk_rows = color_chunk_rows(area.width);
    let chunk_bytes = chunk_rows * width * rows.samples_per_pixel();
    let process = |scratch: &mut (R::Scratch, Vec<MaskedInput>),
                   index: usize,
                   chunk: &mut [R::Sample]|
     -> Result<(), Error> {
        // Before the reservation, so a cancelled pass never takes scratch it will not use.
        cancel.check()?;
        let count = chunk.len() / (width * rows.samples_per_pixel());
        let y0 = index * chunk_rows;
        // The chunk's rows that colour runs reach, as rows of the chunk.
        let coloured = band.start.clamp(y0, y0 + count) - y0..band.end.clamp(y0, y0 + count) - y0;
        let colours = !runs.is_empty() && !coloured.is_empty();
        let bytes = rows.scratch_bytes(width, count, coloured.len());
        let _reservation = (bytes > 0).then(|| budget.reserve(bytes));
        // One row of snapshot scratch for a masked operation's own input and its coverage, 16
        // bytes a pixel, reserved before it is used and released with the chunk. It is a row and
        // not a chunk because a unit is handed one row at a time, and an unmasked segment takes
        // none of it.
        let _snapshot_reservation =
            (masked && colours).then(|| budget.reserve(width * std::mem::size_of::<MaskedInput>()));
        let (scratch, snapshot) = scratch;
        let mut unused = [MaskedInput::default(); 1];
        let snapshot: &mut [MaskedInput] = if masked {
            // Allocated by the worker's first chunk and exactly one row long from then on; a
            // masked operation overwrites what it reads, so an earlier chunk's values never show.
            snapshot.resize(width, MaskedInput::default());
            snapshot
        } else {
            &mut unused
        };
        let first = area.y0 + y0 as u32;
        rows.load(scratch, first, chunk)?;
        if colours {
            for run in &runs {
                rows.run(scratch, chunk, run, first, coloured.clone(), snapshot)?;
            }
        }
        rows.store(scratch, chunk)
    };
    if parallel {
        frame
            .par_chunks_mut(chunk_bytes)
            .enumerate()
            .try_for_each_init(Default::default, |scratch, (index, chunk)| {
                process(scratch, index, chunk)
            })
    } else {
        let mut scratch = Default::default();
        frame
            .chunks_mut(chunk_bytes)
            .enumerate()
            .try_for_each(|(index, chunk)| process(&mut scratch, index, chunk))
    }
}
