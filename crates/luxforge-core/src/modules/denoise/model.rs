//! The noise-reduction models and their tasks: the mosaic put to the model a tile at a time, its
//! colour held to the mosaic's own, and the result published as the photo's cleaned frame
//! (`docs/design/ai-denoise.md`, "Cleaning a photo").
use super::frame::{self, FRAME_KIND, each};
use crate::{
    ArtifactId, Cancel, Error,
    artifacts::ArtifactMeta,
    capabilities::{
        context::ModuleContext,
        descriptor::{CapabilityDescriptor, CapabilityKind, ModelKind},
    },
    inference::{Precision, Session, Tensor, TensorData},
    modules::ai::{
        analysis::models::HUGGING_FACE_REDIRECTS,
        models::{ModelFile, Published},
    },
};
use luxforge_raw::{MosaicKind, PlanarRgb, RawSource};
use std::sync::{Mutex, PoisonError, atomic::AtomicBool};

/// One quality's model: a package of two networks, one for a Bayer mosaic and one for demosaiced
/// colour, which an X-Trans photo is put to as.
#[derive(Debug)]
pub(super) struct Model {
    pub file: ModelFile,
    pub runtime: &'static str,
    resident_bytes: u64,
    bayer: &'static str,
    linear: &'static str,
}

/// RawNIND, as darktable packages it.
pub(super) const FAST: Model = Model {
    file: ModelFile {
        resource: "denoise-rawnind",
        title: "AI noise reduction: Fast (RawNIND)",
        purpose: "Set up AI noise reduction: this downloads the Fast model, which cleans the \
            noise out of RAW photos. It runs on this computer, so your photos stay on it",
        version: "rawdenoise-nind-1.0-d71b5f1e",
        bytes: &[],
        published: Some(Published {
            url: "https://github.com/darktable-org/darktable-ai/releases/download/release-5.6.0/rawdenoise-nind.dtmodel",
            bytes: 57_700_134,
        }),
        sha256: "d71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af",
        format: "dtmodel",
        license: "GPL-3.0",
        provenance: "RawNIND UtNet2 raw denoisers by Benoit Brummer (UCLouvain), trained on the \
            Raw Natural Image Noise Dataset; ONNX exports as packaged in \
            darktable-org/darktable-ai release-5.6.0",
        download: "download-denoise-rawnind",
        files: &[],
        tradeoff: Some("Quick and good for most RAW photos; about 55 MB"),
        use_restriction: None,
        min_memory_bytes: None,
        redirect_origins: &[
            "https://release-assets.githubusercontent.com",
            "https://objects.githubusercontent.com",
        ],
    },
    runtime: "run-denoise-rawnind",
    resident_bytes: 1536 * 1024 * 1024,
    bayer: "rawdenoise-nind/model_bayer.onnx",
    linear: "rawdenoise-nind/model_linear.onnx",
};

/// Okeinla 1.2, at the publisher's revision `58c5c5c7`.
pub(super) const BEST: Model = Model {
    file: ModelFile {
        resource: "denoise-okeinla",
        title: "AI noise reduction: Best quality (Okeinla)",
        purpose: "Set up Best quality noise reduction: this downloads a larger, slower model that \
            keeps more detail, most of all on Fujifilm photos. It runs on this computer, so your \
            photos stay on it",
        version: "okeinla-1.2-58c5c5c7",
        bytes: &[],
        published: Some(Published {
            url: "https://huggingface.co/AyedaOk/okeinla/resolve/58c5c5c732d259ac55250bfb05df68e972e4bf1c/darktable/okeinla.dtmodel",
            bytes: 217_159_232,
        }),
        sha256: "9f27ccc29a3926e2940df33e300a276407af5cbdcde8d6f9ce776301e307419b",
        format: "dtmodel",
        license: "GPL-3.0-only",
        provenance: "Okeinla 1.2 by Ayeda Okambawa, a NAFNet raw denoiser derived from RawNIND; \
            AyedaOk/okeinla@58c5c5c7 (darktable/okeinla.dtmodel)",
        download: "download-denoise-okeinla",
        files: &[],
        tradeoff: Some("Keeps more detail and takes several times longer; about 207 MB"),
        use_restriction: None,
        min_memory_bytes: None,
        redirect_origins: HUGGING_FACE_REDIRECTS,
    },
    runtime: "run-denoise-okeinla",
    resident_bytes: 2048 * 1024 * 1024,
    bayer: "rawdenoise-okeinla/model_bayer.onnx",
    linear: "rawdenoise-okeinla/model_linear.onnx",
};

pub(super) fn capabilities() -> Vec<CapabilityDescriptor> {
    [&FAST, &BEST]
        .into_iter()
        .flat_map(|model| {
            [
                model.file.capability(),
                CapabilityDescriptor {
                    id: model.runtime.into(),
                    kind: CapabilityKind::LocalRuntime {
                        resource: model.file.resource.into(),
                        model: ModelKind::Session,
                        resident_bytes: model.resident_bytes,
                        // The processor on every system: the models leave 16-bit range on the
                        // accelerators.
                        backends: vec!["cpu".into()],
                        precision: Precision::Fp32,
                        with: Vec::new(),
                    },
                    purpose: "Clean the noise out of a RAW photo".into(),
                },
            ]
        })
        .collect()
}

/// The side of a tile the models take, and what each side of it lends its neighbours.
const TILE: usize = 512;
const OVERLAP: usize = 32;
const CORE: usize = TILE - 2 * OVERLAP;
/// XYZ to linear Rec. 2020.
const REC2020: [[f64; 3]; 3] = [
    [1.716_663_43, -0.355_673_32, -0.253_368_09],
    [-0.666_673_84, 1.616_455_74, 0.015_768_3],
    [0.017_642_48, -0.042_776_98, 0.942_243_28],
];
/// The side, in pixels, of a cell the cleaned colour is compared with the mosaic's over.
const COLOUR_CELL: usize = 32;
/// The side of a cell the mosaic's highlights are found over, and the range, of sensor white, the
/// demosaic takes over in: a cleaned highlight falls short of white, and the rebuild would miss it.
const LIGHT_CELL: usize = 8;
const LIGHT: (f32, f32) = (0.85, 0.95);

/// `at` mirrored into `0..n`, the edge itself not repeated, so a site keeps its colour.
fn mirror(at: isize, n: usize) -> usize {
    let last = n as isize - 1;
    if last == 0 {
        return 0;
    }
    let turned = at.rem_euclid(2 * last);
    turned.min(2 * last - turned) as usize
}

type Matrix = [[f32; 3]; 3];

fn turned(matrix: &Matrix, v: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// Camera RGB to linear Rec. 2020 and back, for a camera's response to XYZ.
fn matrices(cam_xyz: &[[f32; 3]; 4]) -> (Matrix, Matrix) {
    use crate::colour::mat3;
    let camera = [0, 1, 2].map(|row| cam_xyz[row].map(f64::from));
    let from_camera = mat3::inverse(&camera);
    let to: [[f64; 3]; 3] = std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            (0..3)
                .map(|k| REC2020[row][k] * from_camera[k][column])
                .sum()
        })
    });
    let narrowed = |m: &[[f64; 3]; 3]| m.map(|row| row.map(|value| value as f32));
    (narrowed(&to), narrowed(&mat3::inverse(&to)))
}

/// Run one tile and scale its answer to the tile's own mean, which the models leave free.
fn answer(
    session: &dyn Session,
    cancel: &Cancel,
    planes: Vec<f32>,
    channels: usize,
    side: usize,
) -> Result<Vec<f32>, Error> {
    let mean = planes.iter().sum::<f32>() / planes.len() as f32;
    let name = session
        .inputs()
        .first()
        .map(|input| input.name.clone())
        .unwrap_or_default();
    let input = Tensor::new(
        &name,
        vec![1, channels as u64, TILE as u64, TILE as u64],
        TensorData::F32(planes),
    )?;
    let outputs = session.run(std::slice::from_ref(&input), cancel)?;
    let wrong = || Error::incompatible("the noise reduction model answered no picture");
    let output = outputs.into_iter().next().ok_or_else(wrong)?;
    if output.shape() != [1, 3, side as u64, side as u64] {
        return Err(wrong());
    }
    let mut values = output.f32().ok_or_else(wrong)?.to_vec();
    let answered = values.iter().sum::<f32>() / values.len() as f32;
    // RawNIND's scale is thousands of times its input's, and Okeinla's is negative.
    let gain = mean.abs() / answered;
    if gain.is_finite() {
        values.iter_mut().for_each(|value| *value *= gain);
    } else {
        values.fill(mean);
    }
    Ok(values)
}

/// Where the tiles' cores start along `n` pixels, each `core` long, the first at `first`.
fn starts(first: isize, n: usize, core: usize) -> Vec<isize> {
    (first..n as isize).step_by(core).collect()
}

/// Copy the core of a tile's answer, `side` wide with `border` around the core, to `frame` with the
/// core's first pixel at `(x0, y0)`; what falls outside the photo is left out.
fn place(
    frame: &mut PlanarRgb,
    values: &[f32],
    (side, border): (usize, usize),
    (x0, y0): (isize, isize),
    pixel: impl Fn([f32; 3]) -> [f32; 3],
) {
    let (width, height, n) = (
        frame.width as isize,
        frame.height as isize,
        frame.plane_len(),
    );
    for y in border..side - border {
        let row = y0 + (y - border) as isize;
        if !(0..height).contains(&row) {
            continue;
        }
        for x in border..side - border {
            let column = x0 + (x - border) as isize;
            if !(0..width).contains(&column) {
                continue;
            }
            let from = y * side + x;
            let value = pixel([0, 1, 2].map(|c| values[c * side * side + from]));
            let to = (row * width + column) as usize;
            for (c, value) in value.into_iter().enumerate() {
                frame.data[c * n + to] = value;
            }
        }
    }
}

/// A bilinear read of a grid of cells `side` pixels wide.
struct Grid {
    width: usize,
    height: usize,
    side: usize,
    cells: Vec<f32>,
}

impl Grid {
    fn at(&self, x: usize, y: usize) -> f32 {
        let axis = |at: usize, count: usize| {
            let at = ((at as f32 + 0.5) / self.side as f32 - 0.5).clamp(0.0, (count - 1) as f32);
            let low = at as usize;
            (low, (low + 1).min(count - 1), at - low as f32)
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (axis(x, self.width), axis(y, self.height));
        let row = |y: usize| {
            self.cells[y * self.width + x0] * (1.0 - fx) + self.cells[y * self.width + x1] * fx
        };
        row(y0) * (1.0 - fy) + row(y1) * fy
    }
}

/// The two sums smoothed together over their neighbours by a Gaussian of one cell, and divided.
fn smoothed(sums: &[(f32, f32)], width: usize, height: usize) -> Vec<f32> {
    let kernel: Vec<f32> = (-3..=3).map(|d| (-0.5 * (d * d) as f32).exp()).collect();
    let pass = |from: &[(f32, f32)], step: &dyn Fn(usize, usize, isize) -> usize| {
        (0..width * height)
            .map(|i| {
                let (x, y) = (i % width, i / width);
                kernel.iter().zip(-3..=3).fold((0.0, 0.0), |sum, (k, d)| {
                    let held = from[step(x, y, d)];
                    (sum.0 + k * held.0, sum.1 + k * held.1)
                })
            })
            .collect::<Vec<_>>()
    };
    let near = |at: usize, d: isize, n: usize| (at as isize + d).clamp(0, n as isize - 1) as usize;
    let across = pass(sums, &|x, y, d| y * width + near(x, d, width));
    pass(&across, &|x, y, d| near(y, d, height) * width + x)
        .into_iter()
        .map(|(sum, count)| if count > 1e-6 { sum / count } else { 0.0 })
        .collect()
}

/// Hold each colour's local average to the mosaic's own, which noise does not move: what the model
/// changed slower than [`COLOUR_CELL`] is colour it got wrong.
fn hold_colour(
    sensor: &RawSource,
    mosaic: &[f32],
    cleaned: &mut PlanarRgb,
    cancel: &AtomicBool,
) -> Result<(), Error> {
    let (width, height, n) = (
        cleaned.width as usize,
        cleaned.height as usize,
        cleaned.plane_len(),
    );
    let (columns, rows) = (width.div_ceil(COLOUR_CELL), height.div_ceil(COLOUR_CELL));
    let held = &*cleaned;
    let sums = each(rows, cancel, |row| {
        let mut sums = vec![[(0.0_f32, 0.0_f32); 3]; columns];
        for y in row * COLOUR_CELL..((row + 1) * COLOUR_CELL).min(height) {
            for x in 0..width {
                let c = sensor.site_colour(x, y);
                let sum = &mut sums[x / COLOUR_CELL][c];
                sum.0 += mosaic[y * width + x] - held.data[c * n + y * width + x];
                sum.1 += 1.0;
            }
        }
        Ok(sums)
    })?;
    let sums: Vec<_> = sums.into_iter().flatten().collect();
    let grids = [0, 1, 2].map(|c| Grid {
        width: columns,
        height: rows,
        side: COLOUR_CELL,
        cells: smoothed(
            &sums.iter().map(|cell| cell[c]).collect::<Vec<_>>(),
            columns,
            rows,
        ),
    });
    over_rows(cleaned, cancel, |c, y, row| {
        for (x, value) in row.iter_mut().enumerate() {
            *value += grids[c].at(x, y);
        }
    })
}

/// `edit` every row of every plane, over every core: the channel, the row and its values.
fn over_rows(
    frame: &mut PlanarRgb,
    cancel: &AtomicBool,
    edit: impl Fn(usize, usize, &mut [f32]) + Sync,
) -> Result<(), Error> {
    const ROWS: usize = 64;
    let (width, n) = (frame.width as usize, frame.plane_len());
    let jobs: Vec<_> = frame
        .data
        .chunks_mut(n)
        .enumerate()
        .flat_map(|(c, plane)| {
            plane
                .chunks_mut(width * ROWS)
                .enumerate()
                .map(move |(job, rows)| Mutex::new((c, job * ROWS, rows)))
        })
        .collect();
    each(jobs.len(), cancel, |i| {
        let mut job = jobs[i].lock().unwrap_or_else(PoisonError::into_inner);
        let (c, first, rows) = &mut *job;
        for (y, row) in rows.chunks_mut(width).enumerate() {
            edit(*c, *first + y, row);
        }
        Ok(())
    })
    .map(drop)
}

/// How much of the demosaic each part of the photo keeps: one near sensor white. `None` for a
/// photo with no highlight that bright.
fn highlights(
    mosaic: &[f32],
    (width, height): (usize, usize),
    cancel: &AtomicBool,
) -> Result<Option<Grid>, Error> {
    let (columns, rows) = (width.div_ceil(LIGHT_CELL), height.div_ceil(LIGHT_CELL));
    let most = each(rows, cancel, |row| {
        let mut most = vec![0.0_f32; columns];
        for y in row * LIGHT_CELL..((row + 1) * LIGHT_CELL).min(height) {
            for (x, &value) in mosaic[y * width..(y + 1) * width].iter().enumerate() {
                most[x / LIGHT_CELL] = most[x / LIGHT_CELL].max(value);
            }
        }
        Ok(most)
    })?;
    if most.iter().flatten().all(|&value| value <= LIGHT.0) {
        return Ok(None);
    }
    let cells = (0..columns * rows)
        .map(|i| {
            let (x, y) = (i % columns, i / columns);
            let near = |at: usize, n: usize| at.saturating_sub(1)..(at + 2).min(n);
            let peak = near(y, rows)
                .flat_map(|y| near(x, columns).map(move |x| (x, y)))
                .fold(0.0_f32, |peak, (x, y)| peak.max(most[y][x]));
            let t = ((peak - LIGHT.0) / (LIGHT.1 - LIGHT.0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        })
        .collect();
    Ok(Some(Grid {
        width: columns,
        height: rows,
        side: LIGHT_CELL,
        cells,
    }))
}

/// The cleaned planes of `sensor` as `model` makes them.
pub(super) fn cleaned(context: &ModuleContext, model: &Model) -> Result<PlanarRgb, Error> {
    let sensor = context.sensor()?.clone();
    let kind = sensor.mosaic_kind().ok_or_else(|| {
        Error::validation("AI noise reduction needs a RAW photo from a Bayer or X-Trans sensor")
    })?;
    let failed = |error: luxforge_raw::RawError| match error {
        luxforge_raw::RawError::Cancelled => Error::cancelled("noise reduction was cancelled"),
        error => Error::incompatible(format!("the RAW cannot be read for cleaning: {error}")),
    };
    context.progress(Some(0.0), "reading the photo");
    let cancel = context.cancel().flag();
    let mosaic = sensor.normalized_mosaic(cancel).map_err(failed)?;
    let metadata = sensor.metadata();
    let (width, height) = (
        metadata.sensor_width as usize,
        metadata.sensor_height as usize,
    );
    let mut frame = PlanarRgb {
        width: metadata.sensor_width,
        height: metadata.sensor_height,
        data: vec![0.0; 3 * width * height],
    };
    context.progress(Some(0.02), "opening the model");
    let run = |index: usize, count: usize| {
        context.progress(
            Some(0.05 + 0.85 * index as f64 / count as f64),
            "reducing noise",
        );
        context.checkpoint()
    };
    let mut demosaiced = None;
    match kind {
        MosaicKind::Bayer { red } => {
            let session = context.session_of(model.runtime, model.bayer)?;
            // The first packed cell starts at the last red site at or before the sensor's origin.
            let first = [red.0, red.1].map(|at| at as isize - if at > 0 { 2 } else { 0 });
            let core = 2 * CORE;
            let (across, down) = (
                starts(first[0], width, core),
                starts(first[1], height, core),
            );
            let count = across.len() * down.len();
            for (index, (&y0, &x0)) in down
                .iter()
                .flat_map(|y| across.iter().map(move |x| (y, x)))
                .enumerate()
            {
                run(index, count)?;
                let mut planes = vec![0.0; 4 * TILE * TILE];
                for (k, plane) in planes.chunks_exact_mut(TILE * TILE).enumerate() {
                    for (row, values) in plane.chunks_exact_mut(TILE).enumerate() {
                        let y = y0 + 2 * (row as isize - OVERLAP as isize) + (k / 2) as isize;
                        let line = &mosaic[mirror(y, height) * width..][..width];
                        for (column, value) in values.iter_mut().enumerate() {
                            let x =
                                x0 + 2 * (column as isize - OVERLAP as isize) + (k % 2) as isize;
                            *value = line[mirror(x, width)];
                        }
                    }
                }
                let side = 2 * TILE;
                let values = answer(&*session, context.cancel(), planes, 4, side)?;
                place(&mut frame, &values, (side, 2 * OVERLAP), (x0, y0), |v| v);
            }
        }
        MosaicKind::XTrans => {
            let source = sensor.demosaiced([1.0; 3], cancel).map_err(failed)?;
            let (to, back) = matrices(&metadata.cam_xyz);
            let session = context.session_of(model.runtime, model.linear)?;
            let (across, down) = (starts(0, width, CORE), starts(0, height, CORE));
            let count = across.len() * down.len();
            let n = source.plane_len();
            for (index, (&y0, &x0)) in down
                .iter()
                .flat_map(|y| across.iter().map(move |x| (y, x)))
                .enumerate()
            {
                run(index, count)?;
                let mut planes = vec![0.0; 3 * TILE * TILE];
                for row in 0..TILE {
                    let y = mirror(y0 + row as isize - OVERLAP as isize, height);
                    for column in 0..TILE {
                        let x = mirror(x0 + column as isize - OVERLAP as isize, width);
                        let at = y * width + x;
                        let value = turned(&to, [0, 1, 2].map(|c| source.data[c * n + at]));
                        for (c, value) in value.into_iter().enumerate() {
                            planes[(c * TILE + row) * TILE + column] = value;
                        }
                    }
                }
                let values = answer(&*session, context.cancel(), planes, 3, TILE)?;
                place(&mut frame, &values, (TILE, OVERLAP), (x0, y0), |v| {
                    turned(&back, v)
                });
            }
            demosaiced = Some(source);
        }
    }
    context.progress(Some(0.9), "matching the colour");
    hold_colour(&sensor, &mosaic, &mut frame, cancel)?;
    if let Some(light) = highlights(&mosaic, (width, height), cancel)? {
        drop(mosaic);
        let source = match demosaiced {
            Some(source) => source,
            None => sensor.demosaiced([1.0; 3], cancel).map_err(failed)?,
        };
        let n = source.plane_len();
        over_rows(&mut frame, cancel, |c, y, row| {
            for (x, value) in row.iter_mut().enumerate() {
                *value += (source.data[c * n + y * width + x] - *value) * light.at(x, y);
            }
        })?;
    }
    Ok(frame)
}

/// Clean the context's photo with `model` and publish the frame: the artifact with its size.
pub(super) fn clean(
    context: &ModuleContext,
    model: &Model,
) -> Result<(ArtifactId, u32, u32), Error> {
    let cleaned = cleaned(context, model)?;
    context.progress(Some(0.95), "keeping the result");
    let bytes = frame::encode(&cleaned, context.cancel().flag())?;
    let (width, height) = (cleaned.width, cleaned.height);
    drop(cleaned);
    let artifact = context.publish_artifact(
        &bytes,
        ArtifactMeta {
            kind: FRAME_KIND.into(),
            width: Some(width),
            height: Some(height),
            colour: None,
        },
    )?;
    context.progress(Some(1.0), "cleaned");
    Ok((artifact, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::{Device, ModelIdentity, Placement, TensorSpec};

    /// A model whose answer is its input's first site times `scale`, everywhere.
    struct Scaled {
        scale: f32,
        model: ModelIdentity,
        placement: Placement,
    }

    impl Session for Scaled {
        fn model(&self) -> &ModelIdentity {
            &self.model
        }

        fn placement(&self) -> &Placement {
            &self.placement
        }

        fn inputs(&self) -> &[TensorSpec] {
            &[]
        }

        fn outputs(&self) -> &[TensorSpec] {
            &[]
        }

        fn run(&self, inputs: &[Tensor], _: &Cancel) -> Result<Vec<Tensor>, Error> {
            let value = inputs[0].f32().unwrap()[0] * self.scale;
            let shape = vec![1, 3, TILE as u64, TILE as u64];
            Ok(vec![Tensor::new(
                "output",
                shape,
                TensorData::F32(vec![value; 3 * TILE * TILE]),
            )?])
        }
    }

    /// RawNIND answers thousands of times its input and Okeinla a negative of it, and a model may
    /// answer nothing at all.
    #[test]
    fn a_tile_comes_back_at_its_own_brightness_whatever_the_models_scale() {
        for (scale, value) in [
            (5000.0, 0.02),
            (1.0, 0.4),
            (-70.0, 0.4),
            (1e-4, 0.4),
            (0.0, 0.3),
        ] {
            let session = Scaled {
                scale,
                model: ModelIdentity {
                    id: "scaled".into(),
                    version: "1".into(),
                    sha256: "0".repeat(64),
                },
                placement: Placement {
                    backend: "test".into(),
                    device: Device::Cpu,
                    precision: Precision::Fp32,
                    partitions: None,
                },
            };
            let planes = vec![value; 3 * TILE * TILE];
            let answered = answer(&session, &Cancel::new(), planes, 3, TILE).unwrap();
            assert!(
                answered.iter().all(|got| (got / value - 1.0).abs() < 0.02),
                "{scale}: {}",
                answered[0]
            );
        }
    }

    #[test]
    fn a_mirrored_site_keeps_its_colour() {
        for at in -40..40 {
            let turned = mirror(at, 12);
            assert!(turned < 12);
            assert_eq!(turned as isize % 2, at.rem_euclid(2), "{at}");
        }
        assert_eq!((mirror(-1, 12), mirror(12, 12), mirror(5, 12)), (1, 10, 5));
    }

    #[test]
    fn a_camera_matrix_turns_back() {
        let camera = [
            [0.9, -0.3, -0.1],
            [-0.4, 1.2, 0.2],
            [-0.1, 0.2, 0.6],
            [0.0; 3],
        ];
        let (to, back) = matrices(&camera);
        let value = turned(&back, turned(&to, [0.2, 0.5, 0.9]));
        for (a, b) in value.into_iter().zip([0.2, 0.5, 0.9]) {
            assert!((a - b).abs() < 1e-5);
        }
    }
}
