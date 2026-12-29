//! The closer look (`docs/design/ai-editing.md`, "Picking: hover, click, box and brush"): a small
//! object clicked on a large photograph, segmented again from its own surroundings.
//!
//! The segmenter sees the whole photograph 512 px across, so a kayak 200 px long on a 6,000 px
//! photograph is 17 px of its input and four cells of its answer, and what it selects is a rough
//! half of the kayak. `task.select-object` therefore reads the square around the object it chose,
//! three times the object's size, runs the encoder over that and asks the same point again. The
//! square is read at the stage's own resolution, so this helps only where the photograph holds
//! detail the first look did not see ([`window`]): enlarging what it saw already makes the answer
//! worse. Over 45 labelled COCO objects a few hundredths of the frame long, the median IoU with
//! the label went from 0.45 to 0.74, and over 132 on photographs with no more detail to read it
//! fell from 0.66 to 0.49. The figures are the basis of the limits below, not a budget.
use super::{
    analysis::{Guide, models::SessionModel, reduce},
    objects::{self, PREVIEW_PIXELS, Request, area_share, rounded},
    pick,
    segment::{Candidate, ENCODER_SIDE, Logits, Point, Prompt, Segmenter},
};
use crate::{
    Cancel, Error, Region, artifacts::candidates::base64, capabilities::context::ModuleContext,
    inference::Session, mask::guided, modules::Stage,
};
use serde_json::{Value, json};

/// The square's side in the first look's longest object side.
const SURROUNDINGS: f64 = 3.0;
/// The square's side at least, in stage pixels.
const MIN_SIDE: f64 = 256.0;
/// How many times finer than the first look the square must be seen.
const MIN_GAIN: f64 = 2.0;
/// The first look's object is small: at most this share of the photograph's long side.
const SMALL: f64 = 0.25;

/// What a closer look found: the object in the square's own analysis pixels, and the square.
pub(crate) struct Closer {
    logits: Logits,
    predicted_iou: f32,
    square: Region,
    stage: (u32, u32),
}

/// The square of a stage of `stage` size to look at for an object of `bounds` (`[x0, y0, x1, y1)`
/// in the pixels of an input of `source` size), or `None` when the object is not small or the
/// stage holds too little detail beyond what the first look saw.
pub(crate) fn window(bounds: [u32; 4], source: (u32, u32), stage: (u32, u32)) -> Option<Region> {
    let (sx, sy) = (
        f64::from(stage.0) / f64::from(source.0.max(1)),
        f64::from(stage.1) / f64::from(source.1.max(1)),
    );
    let [x0, x1] = [bounds[0], bounds[2]].map(|x| f64::from(x) * sx);
    let [y0, y1] = [bounds[1], bounds[3]].map(|y| f64::from(y) * sy);
    let (object, long) = ((x1 - x0).max(y1 - y0), f64::from(stage.0.max(stage.1)));
    if object > SMALL * long {
        return None;
    }
    let side = (SURROUNDINGS * object)
        .max(MIN_SIDE)
        .min(f64::from(stage.0.min(stage.1)))
        .round();
    // Stage pixels an encoder pixel: never finer than one, however small the square.
    let encoder = f64::from(ENCODER_SIDE);
    if long / encoder < MIN_GAIN * (side / encoder).max(1.0) {
        return None;
    }
    let from = |a: f64, b: f64, whole: u32| {
        ((a + b - side) / 2.0)
            .round()
            .clamp(0.0, f64::from(whole) - side) as u32
    };
    Some(Region {
        x0: from(x0, x1, stage.0),
        y0: from(y0, y1, stage.1),
        width: side as u32,
        height: side as u32,
    })
}

/// Look closer at the object `first` holds, which `prompt`'s single point picked: `None` when the
/// prompt is not one point, [`window`] says there is nothing more to see, or the closer answer
/// holds no object under the point.
pub(crate) fn look(
    context: &ModuleContext,
    encoder: &SessionModel,
    decoder: &dyn Session,
    prompt: &Prompt,
    first: &Logits,
) -> Result<Option<Closer>, Error> {
    let ([point], [], None) = (
        prompt.positive.as_slice(),
        prompt.negative.as_slice(),
        prompt.bbox,
    ) else {
        return Ok(None);
    };
    let Stage { width, height } = context.identity()?.size;
    let stage = (width, height);
    let Some(square) = pick::bounds(first).and_then(|bounds| window(bounds, first.source, stage))
    else {
        return Ok(None);
    };
    context.progress(Some(0.65), "looking closer");
    let mut reader = context.stage_reader()?;
    let (raster, _) = reduce(
        (square.width, square.height),
        &mut |region| {
            reader
                .read(Region {
                    x0: square.x0 + region.x0,
                    y0: square.y0 + region.y0,
                    ..region
                })
                .map(|read| read.linear)
        },
        &|| context.checkpoint(),
    )?;
    drop(reader);
    let source = (raster.width, raster.height);
    let session = context.session(encoder.runtime)?;
    let mut embedding = Segmenter::encode(&*session, &raster.codes(), source, context.cancel())?;
    drop(session);
    let point = Point::from_normalized(
        [
            (f64::from(point.x) / f64::from(first.source.0) * f64::from(width)
                - f64::from(square.x0))
                / f64::from(square.width),
            (f64::from(point.y) / f64::from(first.source.1) * f64::from(height)
                - f64::from(square.y0))
                / f64::from(square.height),
        ],
        source,
    );
    let request = Request::Prompt(Prompt {
        positive: vec![point],
        ..Prompt::default()
    });
    let mut picked = objects::pick(decoder, &mut embedding, &request, context.cancel())?;
    let chosen = picked.chosen().first().copied();
    Ok(chosen
        .map(|position| picked.candidates.swap_remove(position).candidate)
        .filter(|found| !pick::surrounds(found, point))
        .map(
            |Candidate {
                 logits,
                 predicted_iou,
             }| Closer {
                logits,
                predicted_iou,
                square,
                stage,
            },
        ))
}

impl Closer {
    /// The square on an output of `size` stretched over the stage: the output pixels whose centres
    /// it holds, or `None` when it holds none.
    fn on(&self, size: (u32, u32)) -> Option<Region> {
        let span = |from: u32, length: u32, stage: u32, size: u32| {
            let scale = f64::from(size) / f64::from(stage);
            let a = (f64::from(from) * scale - 0.5).ceil().max(0.0) as u32;
            let b = (f64::from(from + length) * scale - 0.5).ceil().max(0.0) as u32;
            (b.min(size) > a).then(|| (a, b.min(size) - a))
        };
        let (x0, width) = span(self.square.x0, self.square.width, self.stage.0, size.0)?;
        let (y0, height) = span(self.square.y0, self.square.height, self.stage.1, size.1)?;
        Some(Region {
            x0,
            y0,
            width,
            height,
        })
    }

    /// The object refined against the part of `guide` the square covers, as a raster of the whole
    /// guide's size, zero outside the square; `None` when it covers no pixel.
    pub(crate) fn refine(&self, guide: &Guide, cancel: &Cancel) -> Result<Option<Vec<u8>>, Error> {
        let Some(part) = self.on((guide.width, guide.height)) else {
            return Ok(None);
        };
        let row = guide.width as usize;
        let mut values = Vec::with_capacity(part.width as usize * part.height as usize);
        for y in part.y0..part.y0 + part.height {
            let start = y as usize * row + part.x0 as usize;
            values.extend(
                guide.codes[start..start + part.width as usize]
                    .iter()
                    .map(|&code| f32::from(code) / 255.0),
            );
        }
        // One prior cell a logit cell, and never finer than the guide.
        let cells = pick::prior_size(&self.logits);
        let size = (cells.0.min(part.width), cells.1.min(part.height));
        // The part's centres sit on whole guide pixels, so its prior is read where they are on the
        // stage, not stretched over the square.
        let at = |i: u32, n: u32, from: u32, length: u32, whole: u32, stage: u32| {
            (f64::from(from) + (f64::from(i) + 0.5) * f64::from(length) / f64::from(n))
                * f64::from(stage)
                / f64::from(whole)
        };
        let mut prior = Vec::with_capacity(size.0 as usize * size.1 as usize);
        for j in 0..size.1 {
            let y = at(j, size.1, part.y0, part.height, guide.height, self.stage.1);
            for i in 0..size.0 {
                let x = at(i, size.0, part.x0, part.width, guide.width, self.stage.0);
                let logit = self.logits.sample(Point::from_normalized(
                    [
                        (x - f64::from(self.square.x0)) / f64::from(self.square.width),
                        (y - f64::from(self.square.y0)) / f64::from(self.square.height),
                    ],
                    self.logits.source,
                ));
                prior.push((0.5 + logit / 4.0).clamp(0.0, 1.0));
            }
        }
        let output = (part.width, part.height);
        let upsampled = guided::upsample(
            guided::Plane {
                width: size.0,
                height: size.1,
                values: &prior,
            },
            guided::Plane {
                width: output.0,
                height: output.1,
                values: &values,
            },
            guided::Params::for_sizes(size, output),
            cancel,
        )?;
        Ok(upsampled.map(|mut found| {
            found.window.x += part.x0;
            found.window.y += part.y0;
            found.into_raster(guide.width, guide.height)
        }))
    }

    /// The candidate's fields as the closer look has them: its scores, its bounds and area on the
    /// photograph and the coverage preview an overlay draws over those bounds.
    pub(crate) fn outline(&self) -> Option<[(&'static str, Value); 5]> {
        let bounds = pick::bounds(&self.logits)?;
        let (w, h) = (
            f64::from(self.logits.source.0),
            f64::from(self.logits.source.1),
        );
        let (sw, sh) = (f64::from(self.stage.0), f64::from(self.stage.1));
        let x = |x: u32| {
            (f64::from(self.square.x0) + f64::from(x) / w * f64::from(self.square.width)) / sw
        };
        let y = |y: u32| {
            (f64::from(self.square.y0) + f64::from(y) / h * f64::from(self.square.height)) / sh
        };
        let share = f64::from(self.square.width) * f64::from(self.square.height) / (sw * sh);
        let ((width, height), codes) = pick::coverage_preview(&self.logits, bounds, PREVIEW_PIXELS);
        Some([
            ("predicted_iou", json!(rounded(self.predicted_iou))),
            (
                "stability",
                json!(rounded(pick::stability(&self.logits, 1.0))),
            ),
            (
                "area",
                json!((area_share(&self.logits) * share * 1e6).round() / 1e6),
            ),
            (
                "bounds",
                json!([x(bounds[0]), y(bounds[1]), x(bounds[2]), y(bounds[3])]),
            ),
            (
                "preview",
                json!({"width": width, "height": height, "codes": base64(&codes)}),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A closer look at `square` of a `stage`, whose object is a disc of `radius` stage pixels
    /// around the square's centre.
    fn disc(square: Region, stage: (u32, u32), radius: f64) -> Closer {
        let side = f64::from(square.width);
        let data = (0..256 * 256)
            .map(|i| {
                let at = |n: usize| ((n as f64 + 0.5) / 256.0 - 0.5) * side;
                (radius - at(i % 256).hypot(at(i / 256))) as f32
            })
            .collect();
        Closer {
            logits: Logits {
                width: 256,
                height: 256,
                data,
                source: (square.width, square.height),
                cells_per_px: (256.0 / side as f32, 256.0 / side as f32),
            },
            predicted_iou: 0.9,
            square,
            stage,
        }
    }

    #[test]
    fn only_a_small_object_with_more_detail_to_read_is_looked_at_closer() {
        // A kayak 40 px long in the 1024 px input of a 24 MP photograph is 234 px on the stage: a
        // square three times that, centred on it.
        let square = window([500, 300, 540, 310], (1024, 683), (6000, 4000)).unwrap();
        assert_eq!((square.width, square.height), (703, 703));
        assert!(
            square.x0.abs_diff(2695) <= 1 && square.y0.abs_diff(1435) <= 1,
            "{square:?}"
        );
        // In a corner the square stays inside the stage, and a speck gets the least square.
        let corner = window([0, 0, 4, 4], (1024, 683), (6000, 4000)).unwrap();
        assert_eq!((corner.x0, corner.y0, corner.width), (0, 0, 256));
        // A large object, and any object of a photograph the first look already saw whole.
        assert_eq!(
            window([100, 100, 400, 300], (1024, 683), (6000, 4000)),
            None
        );
        assert_eq!(window([300, 200, 340, 210], (640, 480), (640, 480)), None);
        assert_eq!(window([0, 0, 0, 0], (1, 1), (1, 1)), None);
    }

    #[test]
    fn a_closer_look_lands_where_the_object_is_and_nowhere_else() {
        let stage = (6000, 4000);
        let square = Region {
            x0: 2700,
            y0: 1440,
            width: 600,
            height: 600,
        };
        let closer = disc(square, stage, 100.0);
        let guide = Guide {
            width: 3000,
            height: 2000,
            codes: vec![128; 3000 * 2000],
        };
        let raster = closer
            .refine(&guide, &Cancel::new())
            .unwrap()
            .expect("covered");
        assert_eq!(raster.len(), guide.codes.len());
        // The disc is 50 guide pixels around (1500, 870): full inside, clear outside, everywhere.
        for (i, &code) in raster.iter().enumerate() {
            let (x, y) = ((i % 3000) as f64 + 0.5, (i / 3000) as f64 + 0.5);
            let d = (x - 1500.0).hypot(y - 870.0);
            assert!(d > 44.0 || code > 250, "{code} at {x}, {y}");
            assert!(d < 56.0 || code < 5, "{code} at {x}, {y}");
        }
        let outline = closer.outline().unwrap();
        let field = |name: &str| &outline.iter().find(|(n, _)| *n == name).unwrap().1;
        let near = |i: usize, want: f64| {
            let got = field("bounds")[i].as_f64().unwrap();
            assert!((got - want).abs() < 0.001, "{got} for {want}");
        };
        near(0, 2900.0 / 6000.0);
        near(1, 1640.0 / 4000.0);
        near(2, 3100.0 / 6000.0);
        near(3, 1840.0 / 4000.0);
        let area = field("area").as_f64().unwrap();
        assert!((area - 31_416.0 / 24e6).abs() < 5e-5, "{area}");
    }
}
