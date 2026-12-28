use super::filters::{self, Geometry, Kernel};
use crate::{
    Cancel, Error,
    modules::{Global, Parallelism, Planes, PlanesMut, Region, SamplingScale, SpatialUnit, Stage},
    render::gpu::GpuSpatialUnit,
};

/// The gain at an Amount: `GAIN * (amount / 100)^POWER`.
const GAIN: f64 = 3.6;
const POWER: f64 = 1.1;
/// The most sharpening moves a pixel's lightness, approached through `tanh`: a bright or dark line
/// beside an edge stops there however strong the gain, and a gain past it still sharpens finer
/// detail.
pub(super) const LIMIT: f32 = 0.11;

#[derive(Debug)]
pub(super) struct Sharpen {
    scale: SamplingScale,
    amount: f64,
    radius: f64,
    detail: f64,
    masking: f64,
    gain: f32,
    theta_squared: f32,
    mask_squared: f32,
    kernels: [Kernel; 2],
    guide: [Kernel; 2],
    /// Whether the blur's kernels are the guide's, as at Radius 1: the guide's smoothing, over the
    /// output grown by one, is then the blur as well, the same values at every pixel of the output.
    blur_is_guide: bool,
    halo: u32,
}
impl Sharpen {
    pub fn new(amount: f64, radius: f64, detail: f64, masking: f64, scale: SamplingScale) -> Self {
        let kernels = [
            Kernel::gaussian(radius * scale.x),
            Kernel::gaussian(radius * scale.y),
        ];
        let guide = [Kernel::gaussian(scale.x), Kernel::gaussian(scale.y)];
        let halo = (0..2)
            .map(|c| kernels[c].radius.max(guide[c].radius + 1))
            .max()
            .unwrap();
        debug_assert!(halo <= filters::SHARPEN_HALO_MAX);
        Self {
            scale,
            amount,
            radius,
            detail,
            masking,
            gain: (GAIN * (amount / 100.0).powf(POWER)) as f32,
            theta_squared: (0.01 * (1.0 - detail / 100.0).powi(2)).powi(2) as f32,
            mask_squared: (masking / 100.0 * 0.05).powi(2) as f32,
            blur_is_guide: kernels[0].same(&guide[0]) && kernels[1].same(&guide[1]),
            kernels,
            guide,
            halo,
        }
    }
}
impl Sharpen {
    /// The change of lightness of a pixel whose lightness is `centre` and blur `blurred`: the
    /// residual against the blur cored, gated by the gradient energy of the guide's central
    /// differences across its `[right, left, below, above]` neighbours, scaled by the gain and
    /// held within [`LIMIT`] by `tanh`.
    #[inline(always)]
    pub(super) fn change(&self, centre: f32, blurred: f32, guide: [f32; 4]) -> f32 {
        let residual = centre - blurred;
        let squared = residual * residual;
        let cored = if residual == 0.0 {
            0.0
        } else {
            residual * squared / (squared + self.theta_squared)
        };
        let [right, left, below, above] = guide;
        let dx = 0.5 * (right - left);
        let dy = 0.5 * (below - above);
        let energy = dx * dx + dy * dy;
        let mask = if self.mask_squared == 0.0 {
            1.0
        } else {
            energy / (energy + self.mask_squared)
        };
        LIMIT * (self.gain * cored * mask / LIMIT).tanh()
    }

    /// The gain, the coring threshold squared and the masking scale squared the unit holds.
    #[cfg(feature = "qualification")]
    pub(super) fn coefficients(&self) -> [f32; 3] {
        [self.gain, self.theta_squared, self.mask_squared]
    }

    /// The change of lightness over the columns of `out` in stage row `y`, into `row`, from the
    /// planes of the input's lightness `l`, its blur and its guide over `geometry.held`. Each is
    /// read as row slices; only the guide's neighbours of the first and last stage columns clamp.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn changes(
        &self,
        l: &[f32],
        blurred: &[f32],
        guide: &[f32],
        geometry: Geometry,
        out: Region,
        y: u32,
        row: &mut [f32],
    ) {
        let (n, y) = (row.len(), i64::from(y));
        let first = (out.x0 - geometry.held.x0) as usize;
        let l = geometry.span(l, y, first, n);
        let blurred = geometry.span(blurred, y, first, n);
        let [above, level, below] = [-1, 0, 1].map(|dy| geometry.row(guide, y + dy));
        let (above, below) = (&above[first..first + n], &below[first..first + n]);
        let last = geometry.stage.width - 1;
        let column = |x: u32| level[(x - geometry.held.x0) as usize];
        for j in 0..n {
            let x = out.x0 + j as u32;
            let sides = [column((x + 1).min(last)), column(x.saturating_sub(1))];
            row[j] = self.change(l[j], blurred[j], [sides[0], sides[1], below[j], above[j]]);
        }
    }

    /// The unit's last pass: each pixel of `output` reconstructed from its input, its Oklab `lab`
    /// (planar L, a and b over `geometry.held`) and its change of lightness, which waits in the
    /// row's red values until the row's pixels are reconstructed. A pixel's reconstruction reads
    /// its own place alone, which lies inside the stage, so it reads row slices of the planes and
    /// the input with no clamp, the columns checked once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        lab: &[f32],
        blurred: &[f32],
        guide: &[f32],
        geometry: Geometry,
        parallelism: Parallelism,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        let out = output.region();
        if out.is_empty() {
            return cancel.check();
        }
        filters::guard(geometry.held, out.grown(1, geometry.stage));
        let first = (out.x0 - geometry.held.x0) as usize;
        let columns = filters::input_columns(input, out.x0, out.x1());
        let len = geometry.held.pixels() as usize;
        let (l, ab) = lab[..3 * len].split_at(len);
        let (a, b) = ab.split_at(len);
        output.for_rows(parallelism, |y, red, green, blue| {
            if cancel.is_cancelled() {
                return;
            }
            self.changes(l, blurred, guide, geometry, out, y, red);
            let (n, y) = (red.len(), i64::from(y));
            let l = geometry.span(l, y, first, n);
            let (a, b) = (geometry.span(a, y, first, n), geometry.span(b, y, first, n));
            let rgb = filters::input_row(input, y, &columns, n);
            let (green, blue) = (&mut green[..n], &mut blue[..n]);
            for column in 0..n {
                let value = filters::reconstruct(
                    [rgb[0][column], rgb[1][column], rgb[2][column]],
                    [l[column], a[column], b[column]],
                    [red[column], 0.0, 0.0],
                );
                [red[column], green[column], blue[column]] = value;
            }
        });
        cancel.check()
    }
}
impl SpatialUnit for Sharpen {
    fn identity(&self) -> crate::OperationIdentity {
        crate::OperationIdentity::new(
            "detail.sharpen",
            [
                self.scale.x,
                self.scale.y,
                self.amount,
                self.radius,
                self.detail,
                self.masking,
            ]
            .map(f64::to_bits),
        )
        .with_words([
            u64::from(self.gain.to_bits()),
            u64::from(self.theta_squared.to_bits()),
            u64::from(self.mask_squared.to_bits()),
            u64::from(self.blur_is_guide),
            u64::from(self.halo),
        ])
        .with_words(self.kernels.iter().chain(&self.guide).flat_map(|k| {
            std::iter::once(u64::from(k.radius))
                .chain(std::iter::once(k.taps.len() as u64))
                .chain(
                    k.taps
                        .iter()
                        .flat_map(|&(at, w)| [at as u64, u64::from(w.to_bits())]),
                )
        }))
    }

    fn halo(&self, _: Stage) -> u32 {
        self.halo
    }
    fn scratch_bytes(&self, region: Stage) -> u64 {
        filters::scratch_bytes(region, 6)
    }
    fn apply(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
    ) -> Result<(), Error> {
        self.apply_cancellable(input, output, None, scratch, parallelism, &Cancel::never())
    }
    fn apply_cancellable(
        &self,
        input: &Planes<'_>,
        output: &mut PlanesMut<'_>,
        _: Option<&Global>,
        scratch: &mut [f32],
        parallelism: Parallelism,
        cancel: &Cancel,
    ) -> Result<(), Error> {
        cancel.check()?;
        let stage = input.stage();
        let out = output.region();
        if out.is_empty() {
            return Ok(());
        }
        let held = out.grown(self.halo, stage);
        let geometry = Geometry { stage, held };
        let len = held.pixels() as usize;
        let mut scratch = scratch;
        let lab = filters::take(&mut scratch, 3 * len)?;
        let temporary = filters::take(&mut scratch, len)?;
        let blurred = filters::take(&mut scratch, len)?;
        let guide = filters::take(&mut scratch, len)?;
        filters::lab(input, lab, geometry, parallelism, cancel)?;
        let l = &lab[..len];
        filters::smooth(
            l,
            guide,
            temporary,
            geometry,
            out.grown(1, stage),
            &self.guide,
            parallelism,
            cancel,
        )?;
        let guide = &*guide;
        let blurred = if self.blur_is_guide {
            guide
        } else {
            filters::smooth(
                l,
                blurred,
                temporary,
                geometry,
                out,
                &self.kernels,
                parallelism,
                cancel,
            )?;
            &*blurred
        };
        self.finish(
            input,
            output,
            lab,
            blurred,
            guide,
            geometry,
            parallelism,
            cancel,
        )
    }
    fn gpu(&self) -> Option<GpuSpatialUnit> {
        super::gpu::sharpen(
            &self.kernels,
            &self.guide,
            self.gain,
            self.theta_squared,
            self.mask_squared,
        )
    }
    fn is_finite(&self) -> bool {
        self.gain.is_finite() && self.theta_squared.is_finite() && self.mask_squared.is_finite()
    }
    fn describe(&self) -> String {
        format!(
            "detail sharpen(amount={}, radius={}, detail={}, masking={}, scale={:?}, halo={})",
            self.amount, self.radius, self.detail, self.masking, self.scale, self.halo
        )
    }
}
