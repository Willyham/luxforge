//! A grid at the prepared source can read the selected texels in grid order. There
//! is no operation to observe their positions or their neighbours. Pack one tile
//! of source codes or viewed planes, then let the normal GPU pipeline derive and
//! read its boundary, including JPEG decoding and half rounding. Subsequent
//! geometry already entered the caller's choice of points.
use super::{
    Error, GpuSource, PreviewSource, ReadStage, ReadValues, Region, RestTile, Session, TileEnd,
    TilePixels, gpu_plan, plan_read,
};
use luxforge_core::{
    Cancel,
    tiles::{Answered, GRID_MAX_SIDE, GatherAnswer},
};
use std::sync::Arc;

/// The tile readback budget reserved by the grid reader. Use its sort-order
/// scratch for the packed input, even on a 32-bit host.
const SIDE: u32 = 256;

impl Session<'_> {
    /// None leaves the gather to the ordinary tiles, including their named
    /// fallback on any failure. Never combine results from two paths.
    pub(super) fn gather_source(
        &self,
        stage: ReadStage,
        points: &[[u32; 2]],
        cancel: &Cancel,
    ) -> Result<Option<GatherAnswer>, Error> {
        let source = self.stack.source();
        let (width, height) = source.dimensions();
        if !matches!(stage, ReadStage::Before { .. })
            || self.fallback.is_some()
            || width == 0
            || height == 0
            || source.paged().is_some()
            || points.len() > (GRID_MAX_SIDE * GRID_MAX_SIDE) as usize
            || points.len() <= (SIDE * SIDE) as usize
            || self.worker.unavailable().is_some()
        {
            return Ok(None);
        }
        cancel.check()?;
        self.cancel.check()?;
        let columns = width.min(SIDE);
        let rows = height.min(SIDE);
        let tile_bytes = columns as usize * rows as usize * size_of::<[f32; 3]>();
        if points.len() * size_of::<usize>() < tile_bytes {
            return Ok(None);
        }
        let rect = Region {
            x0: 0,
            y0: 0,
            width: columns,
            height: rows,
        };
        // In particular, refuse a drafted white balance here just as a read
        // of these points in their original positions would.
        let Ok(read) = plan_read(self.stack, stage, rect) else {
            return Ok(None);
        };
        let plan = &read.plan;
        if !plan.content.is_empty()
            || !plan.spatial.is_empty()
            || gpu_plan::has_tail(plan)
            || (read.size.width, read.size.height) != (width, height)
        {
            return Ok(None);
        }
        let mut linear = Vec::with_capacity(points.len());
        for batch in points.chunks(rect.pixels() as usize) {
            cancel.check()?;
            self.cancel.check()?;
            let height = batch.len().div_ceil(columns as usize) as u32;
            let rect = Region { height, ..rect };
            let Some(packed) = pack(self.worker.version(), source, batch, rect) else {
                return Err(Error::render("analysis grid point lies outside its stage"));
            };
            let tile = RestTile { rect, window: rect };
            let drawn = self
                .worker
                .convert(plan, &packed, None, tile)
                .and_then(|lowered| self.worker.run(&lowered, &packed, rect, TileEnd::Linear));
            let Ok(TilePixels::Linear(values)) = drawn else {
                return Ok(None);
            };
            let super::ReadPixels::Linear(values) =
                read.answer(ReadValues::Linear, values.into_iter().take(batch.len()))
            else {
                unreachable!("a linear read returns linear values")
            };
            linear.extend(values);
            self.worker.figures.borrow_mut().reads += 1;
        }
        Ok(Some(GatherAnswer {
            linear,
            answered: Some(Answered::gpu()),
        }))
    }
}

/// One tile of source samples in request order, padding only the last row.
fn pack(
    version: u64,
    source: &PreviewSource,
    points: &[[u32; 2]],
    rect: Region,
) -> Option<GpuSource> {
    let size = rect.pixels() as usize;
    match source {
        PreviewSource::Jpeg(image) => {
            let mut codes = Vec::with_capacity(size * 4);
            for &[x, y] in points {
                if x >= image.width || y >= image.height {
                    return None;
                }
                let start = (y as usize * image.width as usize + x as usize) * 4;
                codes.extend_from_slice(image.rgba.get(start..start + 4)?);
            }
            codes.resize(size * 4, 0);
            GpuSource::codes(version, Arc::new(codes), rect.width, rect.height)
        }
        PreviewSource::Raw { image, .. } => {
            let mut planes = vec![0.; size * 3];
            for (at, &[x, y]) in points.iter().enumerate() {
                let [r, g, b] = image.pixel(x, y)?;
                planes[at] = r;
                planes[at + size] = g;
                planes[at + size * 2] = b;
            }
            GpuSource::planes(
                version,
                Arc::new(planes),
                (rect.width, rect.height),
                [0, 0, rect.width, rect.height],
                1,
            )
        }
        PreviewSource::Paged(_) => None,
    }
}
