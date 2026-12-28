//! The light link (`docs/design/gpu-preview.md`, "The global estimate"): a global estimate —
//! Dehaze's atmospheric light — computed on the GPU per frame from its whole input stage at full
//! resolution, as the measurement of the per-frame light's input set it (`docs/specs/
//! performance.md`, "The per-frame light's reduction factor").
//!
//! - **What it runs.** A light link ([`GpuLight`]) is a link of steps like any other: the prefix's
//!   colour and masked colour steps, then one spatial step of no apply, the estimating unit's light
//!   passes. Its sequence compiles through the stage's own compile path, on the compile thread,
//!   and its passes are the chain's own pass modules, so `lf_source` runs the colour steps at each
//!   texel the reduction reads, clamped where the byte path clamps, with nothing held between them.
//! - **Tiles.** Its input is the whole content stage, cut from the source the pipeline holds at
//!   full scale ([`super::Derivation::Cut`]), one tile of [`LIGHT_TILE`] pixels at a time into one
//!   texture, row by row; a stage held in two source textures across or down is cut across their
//!   seam as any boundary is. Each tile's reduction writes the stage's 16-pixel blocks it holds,
//!   and no other, into the whole stage's block plane: the tiles' origins are multiples of the
//!   block, so every block is one tile's, read in the order the whole stage would read it, and the
//!   block plane is the same, bit for bit, however the stage is tiled. Then one workgroup selects
//!   the light from the block plane into the slot's light plane ([`spatial::PlaneSize::Light`]).
//! - **Keys.** The light plane keeps the content key of what its light link wrote — the source,
//!   the stage, the steps' words and blocks and the pipeline — and a link whose key did not change
//!   encodes nothing. A step reading the light folds that key into its passes' keys and draws whole
//!   when it changes ([`spatial::GpuSpatial::global`]), the slot evaluating its plan whole then
//!   ([`Executor::evaluate_lit`]).
//! - **Bounds.** A link holds the stage's block plane, every tile's words and cut's words, the
//!   blocks and the passes' parameters, charged to the GPU-preview budget before they are created;
//!   the light plane is the slot's pool's, one texel. The tile texture is the surface's one
//!   ([`Lights`]): the links run one after another, each cutting its tiles into it in turn, so a
//!   plan's links take one tile texture between them, the largest any of them cuts
//!   ([`lights_charge`]). Nothing
//!   is read back and nothing waits for the GPU: the light is never planned from.
//!
//! - **Where it runs.** A slot evaluating a plan that reads lights ([`super::GpuPlan::lights`]) runs
//!   each light link first, in the same frame, into its pool's light planes
//!   ([`Executor::evaluate_lit`]): the main slot's plan and every tile of a picture at rest
//!   alike. A link whose light did not change encodes nothing; a light that changed makes the slot
//!   evaluate the plan whole, every link reading it drawn again.
//! - **Kept across refits.** The pipeline keeps the last [`LIGHT_CACHE`] lights its links wrote,
//!   one texel each under its content key ([`LightCache`]): a slot refitted to another window's
//!   shape, whose new pool's light planes hold no light, copies an unchanged light in and encodes
//!   no light pass. They are charged as scratch and retire with the source.
//! - **A light behind a spatial step** ([`LightInput`]) reads that step's exact output over the
//!   whole stage, which only a picture at rest's staged sweep writes, into a stage texture: the
//!   tile of the sweep reading the light reduces it from that texture, copied a tile at a time into
//!   the tile texture, its steps the light step alone ([`LightInput::Stage`]), and keeps it under
//!   its input's key. Every other slot reads it kept ([`LightInput::Kept`]): a drag's computes its
//!   stand-in over the source where none is kept, and a picture at rest's view plan waits for it
//!   ([`GpuFallback::LightPending`]), never drawing a stand-in.
use super::super::{Executor, State};
use super::BoundaryTexture;
use super::spatial::PlaneTextureFormat;
use super::{
    BLOCK_CHUNK, BoundaryFormat, Charged, Compiled, GpuFallback, GpuStep, Held, TexelMap,
    blocks::{self, WrittenBlocks},
    buffer_capacity, chain,
    light_watch::{Held as Tick, LightWatch, WATCH_BYTES},
    source::Derivation,
    spatial::{self, GpuSpatial, Place, PlaneSize, Pool, PoolTexture, Rect},
    storage_buffer,
};
use luxforge_gpu_types::PlaneSize as PlaneExtent;
use std::sync::atomic::Ordering;

/// The side, in stage pixels, of the tiles a light link cuts its stage into: each tile is cut from
/// the source into one texture of this side in turn, so a link holds one tile's texels whatever the
/// stage, 32 MiB of a JPEG's half floats and 64 MiB of a RAW's `f32` at most. A multiple of every
/// block side a reduction reads, so each block of the stage's grid lies in one tile. On a device
/// whose largest texture is smaller, that side rounded down to a multiple of the block.
pub const LIGHT_TILE: u32 = 2048;

/// The format a light link's sequence is compiled to write: its frame is never drawn, and its last
/// pass writes linear values, as a qualification's does, which needs no output encoding.
pub const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;

/// A light link the surface evaluates: plain data, as a plan is, so this crate names no core type.
#[derive(Clone, Debug, PartialEq)]
pub struct GpuLight {
    /// The content stage it reduces, whole and at full scale: the source's.
    pub stage: (u32, u32),
    /// Its steps: the prefix's colour and masked colour steps, run per texel over the source's
    /// texels, then its own spatial step, which draws nothing: the reduction into the stage's block
    /// plane, a [`PlaneExtent::Reduced`] plane of the whole stage, and the selection into the light
    /// plane it declares ([`PlaneSize::Light`]). A light whose input is a stage texture has its own
    /// step alone.
    pub steps: Vec<GpuStep>,
    /// What it reduces.
    pub input: LightInput,
    /// Whether an incremental tick may draw with the light its slot holds while this one stays
    /// near it ([`super::light_watch`]): a drag's sampled light's alone.
    pub hold: bool,
}

/// What a light link reduces ([module documentation](self)).
#[derive(Clone, Debug, PartialEq)]
pub enum LightInput {
    /// The source the pipeline holds, cut a tile at a time, through the link's colour steps.
    Source,
    /// Stage texture `texture` of the picture at rest whose tile reads the light, which the sweep
    /// before it wrote over the whole content stage: the exact output of the spatial steps before
    /// the light. Kept under `key`, its input's identity, beside the source's version and the
    /// stage.
    Stage { key: u64, texture: u32 },
    /// The light a picture at rest's sweep computed from a stage texture, kept under `key`
    /// ([`LightInput::Stage`]): restored from the pipeline's kept lights. Where none is kept,
    /// `stand_in`, a link over the source writing the same light plane, is computed in its place —
    /// a drag's — or, with none, the plan waits ([`GpuFallback::LightPending`]) — a picture at
    /// rest's view plan.
    Kept {
        key: u64,
        stand_in: Option<Box<GpuLight>>,
    },
}

/// Where a light link's tiles are cut from when its input is a stage texture
/// ([`LightInput::Stage`]): the picture at rest's stage textures and the format they hold.
#[derive(Clone, Copy)]
pub struct StagesIn<'a> {
    pub holders: &'a [super::staged::StageHolder],
    pub format: BoundaryFormat,
}

impl GpuLight {
    /// Its spatial step, the last, when the steps are a light link's: colour and masked colour
    /// steps, then one spatial step of no apply whose first pass writes a reduced plane, its block
    /// plane, and whose last writes the light plane it declares.
    fn step(&self) -> Option<&GpuSpatial> {
        let (last, before) = self.steps.split_last()?;
        let GpuStep::Spatial(spatial) = last else {
            return None;
        };
        let colour = before
            .iter()
            .all(|step| matches!(step, GpuStep::Colour { .. } | GpuStep::Masked(_)));
        let first = spatial.passes.first()?;
        let last = spatial.passes.last()?;
        let blocks = matches!(
            spatial.planes.get(first.output as usize)?.size,
            PlaneSize::Extent(PlaneExtent::Reduced(_))
        );
        let light = matches!(
            spatial.planes.get(last.output as usize)?.size,
            PlaneSize::Light(_)
        );
        (colour && blocks && light && spatial.applies.is_empty() && spatial.passes.len() == 2)
            .then_some(spatial)
    }

    /// The slot's light plane it writes, `k` of [`PlaneSize::Light`]; `None` for steps that are
    /// not a light link's.
    pub fn index(&self) -> Option<u32> {
        let spatial = self.step()?;
        let last = spatial.passes.last()?;
        match spatial.planes[last.output as usize].size {
            PlaneSize::Light(k) => Some(k),
            PlaneSize::Extent(PlaneExtent::Reduced(_))
            | PlaneSize::Extent(PlaneExtent::Fixed { .. }) => None,
        }
    }

    /// The side of the blocks its reduction writes.
    fn block(&self) -> Option<u32> {
        let spatial = self.step()?;
        match spatial.planes[spatial.passes[0].output as usize].size {
            PlaneSize::Extent(PlaneExtent::Reduced(s)) => Some(s.max(1)),
            PlaneSize::Extent(PlaneExtent::Fixed { .. }) | PlaneSize::Light(_) => None,
        }
    }
}

/// The tile side a light link of block side `block` cuts its stage into on a device whose largest
/// texture is `limit`: [`LIGHT_TILE`], or the limit, rounded down to a multiple of the block.
fn tile_side(limit: u32, block: u32) -> u32 {
    (LIGHT_TILE.min(limit) / block * block).max(block)
}

/// The tiles of `stage` at `side`, row by row: each one's rectangle `[x0, y0, x1, y1)`.
fn tiles(stage: (u32, u32), side: u32) -> Vec<[u32; 4]> {
    let mut tiles = Vec::new();
    for y0 in (0..stage.1).step_by(side as usize) {
        for x0 in (0..stage.0).step_by(side as usize) {
            tiles.push([x0, y0, (x0 + side).min(stage.0), (y0 + side).min(stage.1)]);
        }
    }
    tiles
}

/// The bytes a tile's words take in the link's words buffer: a storage binding's offset alignment.
fn region(words: usize) -> u64 {
    ((words * 4) as u64).div_ceil(spatial::PARAMS_STRIDE) * spatial::PARAMS_STRIDE
}

/// What a light link of `light` alone over a source whose cut is held as `format` takes of the
/// GPU-preview budget on a device whose largest texture is `limit` and whose largest storage
/// binding is `binding`, as it is charged when created: the tile texture it cuts its tiles into,
/// the stage's block plane, every tile's words, the blocks, every tile's cut's words and the
/// passes' parameters. Beside it the slot's pool holds the light plane, one texel
/// ([`spatial::LIGHT_BYTES`]). It creates nothing. `None` for steps that are not a light link's.
pub fn light_charge(
    light: &GpuLight,
    format: BoundaryFormat,
    limit: u32,
    binding: u64,
) -> Option<u64> {
    lights_charge(std::slice::from_ref(light), format, limit, binding)
}

/// What the light links of `lights`, a plan's, take together, as [`light_charge`] charges one:
/// each link's block plane and buffers, and the one tile texture they cut their tiles into in
/// turn, the largest any of them needs ([`Lights`]). What the desktop holds a plan's light links
/// to before any exists; it creates nothing. `None` when any of them is not a light link's.
pub fn lights_charge(
    lights: &[GpuLight],
    format: BoundaryFormat,
    limit: u32,
    binding: u64,
) -> Option<u64> {
    let mut links = 0;
    let mut tile = 0;
    for light in lights {
        let shape = Shape::of(light, format, limit)?;
        links += shape.texture_bytes() + shape.buffer_bytes(binding).ok()?;
        links += if light.hold { WATCH_BYTES } else { 0 };
        tile = tile.max(shape.tile_bytes());
    }
    Some(links + tile)
}

/// What a link is created for, which decides every resource it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shape {
    stage: (u32, u32),
    format: BoundaryFormat,
    /// The tile side and the block side.
    side: u32,
    block: u32,
    /// The words of one tile and of the blocks.
    words: usize,
    blocks: usize,
}

impl Shape {
    /// Whether a link made for `self` holds what a light of `other` needs: everything but its
    /// blocks' words, which a stroke on a mask before the light grows every tick and which the
    /// link's blocks buffer grows to in place, as a chain's links grow theirs.
    fn holds(&self, other: &Self) -> bool {
        (self.stage, self.format, self.side, self.block, self.words)
            == (
                other.stage,
                other.format,
                other.side,
                other.block,
                other.words,
            )
    }

    fn of(light: &GpuLight, format: BoundaryFormat, limit: u32) -> Option<Self> {
        let block = light.block()?;
        let mut words = Vec::new();
        chain::pack_words(TexelMap::IDENTITY, (0, 0), &light.steps, &mut words);
        Some(Self {
            stage: light.stage,
            format,
            side: tile_side(limit, block),
            block,
            words: words.len(),
            blocks: blocks::block_len(&light.steps),
        })
    }

    fn tiles(&self) -> Vec<[u32; 4]> {
        tiles(self.stage, self.side)
    }

    /// The tile texture's extent: the side, or the stage where it is smaller.
    fn tile(&self) -> (u32, u32) {
        (self.side.min(self.stage.0), self.side.min(self.stage.1))
    }

    /// The block plane's extent: the stage's blocks.
    fn grid(&self) -> (u32, u32) {
        (
            self.stage.0.div_ceil(self.block),
            self.stage.1.div_ceil(self.block),
        )
    }

    /// The link's own texture: the block plane.
    fn texture_bytes(&self) -> u64 {
        let grid = self.grid();
        u64::from(grid.0) * u64::from(grid.1) * spatial::PlaneFormat::Quad.texel_bytes()
    }

    /// The tile texture it cuts its tiles into, the surface's one ([`LightTile`]).
    fn tile_bytes(&self) -> u64 {
        let tile = self.tile();
        u64::from(tile.0) * u64::from(tile.1) * self.format.texel_bytes() as u64
    }

    /// Each buffer's bytes at the capacity a device whose largest storage binding is `binding`
    /// gives it: every tile's words, the blocks, each tile's cut's words and the parameters.
    fn buffer_sizes(&self, binding: u64) -> Result<Vec<u64>, GpuFallback> {
        let capacity = |bytes: u64| -> Result<u64, GpuFallback> {
            let limit = binding & !3;
            if bytes > limit {
                return Err(GpuFallback::BufferLimit { bytes, limit });
            }
            Ok(bytes.max(super::MIN_BUFFER).next_power_of_two().min(limit))
        };
        let tiles = self.tiles().len() as u64;
        let mut sizes = vec![
            capacity(tiles * region(self.words))?,
            capacity((self.blocks * 4) as u64)?,
            capacity((tiles + 1) * spatial::PARAMS_STRIDE)?,
        ];
        for _ in 0..tiles {
            sizes.push(capacity(CUT_WORDS * 4)?);
        }
        Ok(sizes)
    }

    fn buffer_bytes(&self, binding: u64) -> Result<u64, GpuFallback> {
        Ok(self.buffer_sizes(binding)?.iter().sum())
    }
}

/// The words a cut's pass reads: the tile side, the held size, the content-to-held map and the
/// origin ([`super::source`]).
const CUT_WORDS: u64 = 11;

/// The tile texture a surface's light links cut each tile of the source into in turn, one tile of
/// the source at full scale in its boundary format: the links run one after another, in one
/// encoder, so they take this one between them rather than one each, which only their own passes
/// read. Charged to the GPU-preview budget as scratch.
pub struct LightTile {
    format: BoundaryFormat,
    extent: (u32, u32),
    texture: PoolTexture,
    bytes: u64,
}

impl LightTile {
    /// A tile texture of `extent` in `format` on `device`, charged by its caller.
    fn create(device: &wgpu::Device, format: BoundaryFormat, extent: (u32, u32)) -> Self {
        let texture = PoolTexture::new(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("luxforge.gpu_light.tile"),
            size: wgpu::Extent3d {
                width: extent.0,
                height: extent.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format.texture(),
            // Rendered into from the source, or copied into from a stage texture.
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        Self {
            format,
            extent,
            texture,
            bytes: u64::from(extent.0) * u64::from(extent.1) * format.texel_bytes() as u64,
        }
    }

    fn view(&self) -> &wgpu::TextureView {
        self.texture.view()
    }
}

/// How many lights a pipeline keeps beside its slots' pools ([`LightCache`]), the least recently
/// used overwritten first: a plan reads at most one for each estimating layer, and all a plan reads
/// must be held at once ([`LightInput::Kept`]), beside those a drag's ticks leave.
pub const LIGHT_CACHE: usize = 64;

/// The lights a pipeline keeps, each under its content key, one [`spatial::LIGHT_BYTES`] texel
/// apiece, so a slot refitted to another window's shape — whose new pool's light planes hold no
/// light — copies an unchanged light in rather than computing it again over the whole stage.
///
/// - **Kept.** After a light link encodes its passes, its light plane is copied into the cache
///   under its key, in the same encoder, overwriting the least recently used entry once
///   [`LIGHT_CACHE`] are held.
/// - **Restored.** A light link whose plane does not hold its key, but the cache does, copies the
///   kept texel into its plane and records the key: no light pass is encoded.
/// - **Bounds.** At most [`LIGHT_CACHE`] one-texel textures, 1 KiB, each charged to the
///   GPU-preview budget as scratch before it is created; one the budget refuses is not kept. They
///   retire with the source they were computed from ([`Executor::retire_kept_lights`]),
///   whose version every key holds.
#[derive(Default)]
pub struct LightCache {
    entries: Vec<KeptLight>,
    clock: u64,
    /// Over the pipeline's life: light links whose passes were encoded, lights copied in from the
    /// cache instead, and light links' blocks buffers outgrown and bound again.
    encoded: u64,
    restored: u64,
    rebinds: u64,
}

/// One kept light: its key, its texel and when it was last used.
struct KeptLight {
    key: u64,
    texture: PoolTexture,
    used: u64,
}

/// What a kept light's texture is created with: a light plane copied into it, and it into one.
const KEPT_USAGE: wgpu::TextureUsages =
    wgpu::TextureUsages::COPY_SRC.union(wgpu::TextureUsages::COPY_DST);

impl LightCache {
    /// Whether it keeps a light under `key`, its use unchanged.
    fn holds(&self, key: u64) -> bool {
        self.entries.iter().any(|kept| kept.key == key)
    }

    /// The texel kept under `key`, now the most recently used.
    fn find(&mut self, key: u64) -> Option<&wgpu::Texture> {
        self.clock += 1;
        let clock = self.clock;
        let kept = self.entries.iter_mut().find(|kept| kept.key == key)?;
        kept.used = clock;
        Some(kept.texture.texture())
    }

    /// The texture to keep `key`'s light in: its own, the least recently used one's once the cache
    /// is full, or a new one, charged by `charge` first; `None` when the charge is refused.
    fn slot(
        &mut self,
        device: &wgpu::Device,
        key: u64,
        charge: impl FnOnce(u64) -> Result<(), GpuFallback>,
    ) -> Option<&wgpu::Texture> {
        self.clock += 1;
        let clock = self.clock;
        let at = match self.entries.iter().position(|kept| kept.key == key) {
            Some(at) => at,
            None if self.entries.len() >= LIGHT_CACHE => {
                let (at, _) = self
                    .entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, kept)| kept.used)?;
                self.entries[at].key = key;
                at
            }
            None => {
                charge(spatial::LIGHT_BYTES).ok()?;
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("luxforge.gpu_light.kept"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: spatial::PlaneFormat::Quad.texture(),
                    usage: KEPT_USAGE,
                    view_formats: &[],
                });
                self.entries.push(KeptLight {
                    key,
                    texture: PoolTexture::new(texture),
                    used: clock,
                });
                self.entries.len() - 1
            }
        };
        self.entries[at].used = clock;
        Some(self.entries[at].texture.texture())
    }

    /// The lights it keeps, and the bytes they are charged.
    #[cfg(any(test, feature = "qualification"))]
    pub fn held(&self) -> (usize, u64) {
        (
            self.entries.len(),
            self.entries.len() as u64 * spatial::LIGHT_BYTES,
        )
    }

    /// The kept lights' texels, in the order they were first kept.
    #[cfg(any(test, feature = "qualification"))]
    pub fn textures(&self) -> impl Iterator<Item = &wgpu::Texture> {
        self.entries.iter().map(|kept| kept.texture.texture())
    }

    /// Light links encoded, lights restored from the cache and light links' blocks rebound, over
    /// the pipeline's life.
    pub fn counts(&self) -> (u64, u64, u64) {
        (self.encoded, self.restored, self.rebinds)
    }
}

/// Copy the one texel of `from` into `to` on `encoder`.
fn copy_light(encoder: &mut wgpu::CommandEncoder, from: &wgpu::Texture, to: &wgpu::Texture) {
    encoder.copy_texture_to_texture(
        from.as_image_copy(),
        to.as_image_copy(),
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
}

/// A surface's light links, light `k` the `k`-th, and the one tile texture they cut their tiles
/// into in turn ([`LightTile`]).
#[derive(Default)]
pub struct Lights {
    links: Vec<Option<LightLink>>,
    tile: Option<LightTile>,
}

impl Lights {
    /// The links held, and what they and the tile texture hold, as charged.
    #[cfg(any(test, feature = "qualification"))]
    fn held(&self) -> (usize, u64) {
        let links = self.links.iter().flatten();
        (
            links.clone().count(),
            links.map(LightLink::bytes).sum::<u64>()
                + self.tile.as_ref().map_or(0, |tile| tile.bytes),
        )
    }
}

/// What a light link holds on the GPU, charged to the GPU-preview budget: the stage's block plane,
/// which only its own passes read, and its buffers; and the content key of the light it last wrote.
/// It cuts its tiles into its surface's tile texture ([`LightTile`]).
pub struct LightLink {
    shape: Shape,
    /// The whole stage's block means beside each block's channel minimum, `rgba32float`.
    blocks: PoolTexture,
    /// Every tile's words, a storage binding's offset apart: the link's packed words with the texel
    /// map at the tile.
    words: Charged,
    written_words: Vec<u32>,
    /// The steps' storage blocks, the curve's knots or a brush's grid, written where they change.
    block_words: Charged,
    written_blocks: WrittenBlocks,
    /// Each tile's cut's words, the source's map and the tile's origin.
    cuts: Vec<Charged>,
    /// Each tile's reduction's parameters, then the selection's, a slice each.
    params: Charged,
    written_params: Vec<u32>,
    /// The bytes of its textures and of its buffers, charged.
    texture_bytes: u64,
    buffer_bytes: u64,
    /// The held light a drag's ticks draw with while theirs stays near it, from the first that may.
    watch: Option<LightWatch>,
}

impl LightLink {
    /// Everything it holds, as charged.
    #[cfg(any(test, feature = "qualification"))]
    pub fn bytes(&self) -> u64 {
        self.texture_bytes + self.buffer_bytes
    }

    /// The block plane, for a readback.
    #[cfg(any(test, feature = "qualification"))]
    fn blocks(&self) -> (&wgpu::Texture, (u32, u32)) {
        (self.blocks.texture(), self.shape.grid())
    }
}

impl LightLink {
    /// What a link of `shape` takes on `device`: its block plane's bytes and each buffer's, every
    /// side of it and of the tile it cuts checked against the device's largest texture first.
    fn sized(device: &wgpu::Device, shape: &Shape) -> Result<(u64, Vec<u64>), GpuFallback> {
        let limit = device.limits().max_texture_dimension_2d;
        let (tile, grid) = (shape.tile(), shape.grid());
        if [tile.0, tile.1, grid.0, grid.1]
            .iter()
            .any(|side| *side > limit)
        {
            return Err(GpuFallback::TextureLimit {
                width: grid.0.max(tile.0),
                height: grid.1.max(tile.1),
                limit,
            });
        }
        let binding = u64::from(device.limits().max_storage_buffer_binding_size);
        Ok((shape.texture_bytes(), shape.buffer_sizes(binding)?))
    }

    /// A link of `shape` on `device`, its buffers of `sizes` ([`LightLink::sized`]), charged by its
    /// caller before it is created.
    fn create(
        device: &wgpu::Device,
        shape: Shape,
        (texture_bytes, sizes): (u64, Vec<u64>),
    ) -> Self {
        let buffer_bytes = sizes.iter().sum::<u64>();
        let grid = shape.grid();
        let texture = |label, (width, height), format, usage| {
            PoolTexture::new(device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            }))
        };
        let charged = |label, bytes| Charged {
            buffer: storage_buffer(device, label, bytes),
            bytes,
        };
        let mut sizes = sizes.into_iter();
        let mut next = || sizes.next().expect("a size for every buffer");
        let words = charged("luxforge.gpu_light.words", next());
        let block_words = charged("luxforge.gpu_light.blocks", next());
        let params = charged("luxforge.gpu_light.params", next());
        let cuts = (0..shape.tiles().len())
            .map(|_| charged("luxforge.gpu_light.cut", next()))
            .collect();
        LightLink {
            blocks: texture(
                "luxforge.gpu_light.blocks",
                grid,
                spatial::PlaneFormat::Quad.texture(),
                BLOCK_USAGE,
            ),
            shape,
            words,
            written_words: Vec::new(),
            block_words,
            written_blocks: WrittenBlocks::default(),
            cuts,
            params,
            written_params: Vec::new(),
            texture_bytes,
            buffer_bytes,
            watch: None,
        }
    }
}

impl Executor {
    /// A light link of `shape`, charged to the GPU-preview budget before anything is created: its
    /// block plane as the scratch it is, which only its own passes read.
    fn light_link(&self, device: &wgpu::Device, shape: Shape) -> Result<LightLink, GpuFallback> {
        let (texture_bytes, sizes) = LightLink::sized(device, &shape)?;
        let preview = &self.figures.preview;
        preview.charge(texture_bytes + sizes.iter().sum::<u64>())?;
        preview.scratch.fetch_add(texture_bytes, Ordering::AcqRel);
        Ok(LightLink::create(device, shape, (texture_bytes, sizes)))
    }

    /// Retire `link` through the retirement worker, still charged until the GPU is done with it:
    /// its textures as the scratch they were charged as, and its buffers.
    pub fn retire_light(&self, link: LightLink) {
        let LightLink {
            blocks,
            words,
            block_words,
            cuts,
            params,
            texture_bytes,
            watch,
            ..
        } = link;
        self.retire_preview(Held::Pool(vec![blocks]), texture_bytes);
        for charged in [words, block_words, params].into_iter().chain(cuts) {
            self.retire_preview(Held::Buffer(charged.buffer), charged.bytes);
        }
        for buffer in watch.into_iter().flat_map(LightWatch::into_buffers) {
            self.retire_preview(Held::Buffer(buffer), WATCH_BYTES / 2);
        }
    }

    /// Retire `tile` through the retirement worker, still charged as scratch until the GPU is done
    /// with it.
    fn retire_light_tile(&self, tile: LightTile) {
        self.retire_preview(Held::Pool(vec![tile.texture]), tile.bytes);
    }

    /// Make `tile` a tile texture of `extent` in `format`, a tile of another retiring: charged to
    /// the GPU-preview budget as scratch before it is created.
    fn fit_light_tile(
        &self,
        device: &wgpu::Device,
        tile: &mut Option<LightTile>,
        format: BoundaryFormat,
        extent: (u32, u32),
    ) -> Result<(), GpuFallback> {
        if tile
            .as_ref()
            .is_some_and(|held| held.format == format && held.extent == extent)
        {
            return Ok(());
        }
        if let Some(old) = tile.take() {
            self.retire_light_tile(old);
        }
        let bytes = u64::from(extent.0) * u64::from(extent.1) * format.texel_bytes() as u64;
        let preview = &self.figures.preview;
        preview.charge(bytes)?;
        preview.scratch.fetch_add(bytes, Ordering::AcqRel);
        *tile = Some(LightTile::create(device, format, extent));
        Ok(())
    }

    /// Encode `light`'s passes on `encoder`, when the light plane it writes does not hold its light
    /// already: each tile of its stage cut from the source the pipeline holds into `tile`, the
    /// surface's tile texture, and reduced into the stage's block plane, then the selection of the
    /// light into `pool`'s light plane, whose key it records. `link` is fitted to the light first,
    /// a link of another shape retiring, and `tile` to the tile it cuts; `pool` must
    /// hold the light plane, as fitting it to a plan whose links read the light, or to the light
    /// itself ([`spatial::PoolKey::with_lights`]), makes it. Answers the light plane's key, the
    /// content key of the light it holds.
    ///
    /// Names why it encodes nothing: the stage cannot run, the light's sequence is compiling
    /// ([`GpuFallback::Compiling`]), the source is still uploading or is not the light's whole
    /// stage, or the steps are not a light link's. Nothing waits for the GPU, and nothing is read
    /// back.
    ///
    /// A light whose input is a stage texture ([`LightInput::Stage`]) cuts its tiles from
    /// `stages`, the picture at rest's, rather than the source, and is restored from the kept
    /// lights where they hold it; a kept one ([`LightInput::Kept`]) is restored, or its stand-in
    /// encoded in its place, or the plan waits ([`GpuFallback::LightPending`]).
    ///
    /// With `incremental`, a light that may be held ([`GpuLight::hold`]) leaves the one the plane
    /// holds there, its key with it, while it stays near it: `link`'s watch computes it beside the
    /// held one, and its caller tells the watch once `encoder` is submitted.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_light(
        &mut self,
        link: &mut Option<LightLink>,
        tile: &mut Option<LightTile>,
        pool: &mut Pool,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        light: &GpuLight,
        stages: Option<StagesIn<'_>>,
        incremental: bool,
    ) -> Result<u64, GpuFallback> {
        match &light.input {
            LightInput::Source => {}
            LightInput::Stage { key, texture } => {
                return self.encode_staged(
                    (link, tile, pool),
                    (device, queue, encoder),
                    light,
                    (*key, *texture),
                    stages,
                );
            }
            LightInput::Kept { key, stand_in } => {
                let k = light.index().ok_or(GpuFallback::PipelineFailed)?;
                let key = self.staged_key(light, *key)?;
                if self.restore_kept(pool, encoder, k, key)? {
                    return Ok(key);
                }
                return match stand_in.as_deref() {
                    Some(stand_in) if stand_in.index() == Some(k) => self.encode_light(
                        link, tile, pool, device, queue, encoder, stand_in, None, false,
                    ),
                    Some(_) => Err(GpuFallback::PipelineFailed),
                    None => Err(GpuFallback::LightPending),
                };
            }
        }
        if self.gpu.support.is_none() {
            return Err(GpuFallback::NoAdapter);
        }
        if self.gpu.lost.load(Ordering::Acquire) {
            return Err(GpuFallback::DeviceLost);
        }
        if !spatial::supported(&device.limits()) {
            return Err(GpuFallback::NoAdapter);
        }
        let k = light.index().ok_or(GpuFallback::PipelineFailed)?;
        if pool.light_view(k).is_none() {
            return Err(GpuFallback::PipelineFailed);
        }
        let (compiled, pipeline) =
            self.gpu
                .pipeline(device, &light.steps, LIGHT_FORMAT, &self.figures.preview)?;
        let source = self.gpu.source.as_ref().ok_or(GpuFallback::SourceMissing)?;
        if !source.ready() {
            let figures = source.figures();
            return Err(GpuFallback::SourceUploading {
                uploaded: figures.uploaded,
                bytes: figures.bytes,
            });
        }
        let layouts = self
            .gpu
            .layouts
            .as_ref()
            .ok_or(GpuFallback::PipelineFailed)?;
        // The source's cut is the light's input, so it holds the light's whole stage.
        let whole = Derivation::Cut { origin: (0, 0) };
        if source.words(&whole, light.stage).is_none() {
            return Err(GpuFallback::SourceMissing);
        }
        let limit = device.limits().max_texture_dimension_2d;
        let shape =
            Shape::of(light, source.kind().boundary(), limit).ok_or(GpuFallback::PipelineFailed)?;
        if link.as_ref().is_none_or(|held| !held.shape.holds(&shape)) {
            if let Some(old) = link.take() {
                self.retire_light(old);
            }
            *link = Some(self.light_link(device, shape.clone())?);
        }
        self.fit_light_tile(device, tile, shape.format, shape.tile())?;
        let tile = tile.as_ref().expect("a fitted tile");
        let held = link.as_mut().expect("a fitted light link");
        // Blocks past what its buffer holds: a larger buffer, charged before it is created, the
        // old one retiring with its charge, every chunk written again.
        let need = (shape.blocks * 4) as u64;
        if need > held.block_words.bytes {
            let capacity = buffer_capacity(device, need)?;
            self.figures.preview.charge(capacity)?;
            let old = std::mem::replace(
                &mut held.block_words,
                Charged {
                    buffer: storage_buffer(device, "luxforge.gpu_light.blocks", capacity),
                    bytes: capacity,
                },
            );
            held.buffer_bytes = held.buffer_bytes - old.bytes + capacity;
            self.retire_preview(Held::Buffer(old.buffer), old.bytes);
            held.written_blocks.forget();
            self.kept_lights.rebinds += 1;
        }
        held.shape.blocks = shape.blocks;
        // The steps' blocks first, whose key the light's is made of.
        let update =
            held.written_blocks
                .write(queue, &held.block_words.buffer, &light.steps, BLOCK_CHUNK);
        self.figures.preview.blocks_updated(&update);
        let mut template = Vec::new();
        chain::pack_words(TexelMap::IDENTITY, (0, 0), &light.steps, &mut template);
        let key = light_key((
            source.version(),
            light.stage,
            held.shape.side,
            &template,
            held.written_blocks.key(),
            pipeline,
        ));
        if pool.light_key(k) == Some(key) {
            return Ok(key);
        }
        let plane = pool
            .light_texture(k)
            .expect("the pool holds the light plane");
        // The light the plane holds, while the tick's own stays near it.
        let mut beside = None;
        if incremental
            && light.hold
            && let Some(held_key) = pool.light_key(k)
        {
            if held.watch.is_none() {
                self.figures.preview.charge(WATCH_BYTES)?;
                held.watch = Some(LightWatch::create(device));
                held.buffer_bytes += WATCH_BYTES;
            }
            let watch = held.watch.as_mut().expect("a watch");
            match watch.tick(held_key, key) {
                Tick::Kept => return Ok(held_key),
                Tick::Compare => {
                    watch.save(encoder, plane);
                    beside = Some(held_key);
                }
                Tick::Moved => {}
            }
        } else if let Some(watch) = held.watch.as_mut() {
            watch.restart();
        }
        // A light the pipeline keeps, its plane's pool refitted since it was computed: copied in.
        if beside.is_none()
            && let Some(kept) = self.kept_lights.find(key)
        {
            copy_light(encoder, kept, plane);
            self.kept_lights.restored += 1;
            pool.set_light_key(k, key);
            return Ok(key);
        }
        encode_tiles(
            (held, tile.view()),
            (device, queue, &mut *encoder),
            (
                &compiled,
                self.gpu.support.as_deref().expect("a supported stage"),
            ),
            (source, layouts),
            light,
            pool.light_view(k).expect("the pool holds the light plane"),
        )?;
        self.kept_lights.encoded += 1;
        if let Some(held_key) = beside {
            let watch = held.watch.as_mut().expect("a watch");
            watch.restore(encoder, plane);
            return Ok(held_key);
        }
        // Kept for a pool refitted later, charged before its texel is created.
        let preview = &self.figures.preview;
        if let Some(kept) = self.kept_lights.slot(device, key, |bytes| {
            preview.charge(bytes)?;
            preview.scratch.fetch_add(bytes, Ordering::AcqRel);
            Ok(())
        }) {
            copy_light(encoder, plane, kept);
        }
        pool.set_light_key(k, key);
        Ok(key)
    }

    /// The content key of a light whose input is a stage texture, `key` its input's identity: the
    /// source's version, the stage and that identity, whichever plan's light plane `k` it writes,
    /// so the light a picture at rest's tile computes is the one its view plan and a drag read.
    fn staged_key(&self, light: &GpuLight, key: u64) -> Result<u64, GpuFallback> {
        let source = self.gpu.source.as_ref().ok_or(GpuFallback::SourceMissing)?;
        Ok(light_key(("stage", source.version(), light.stage, key)))
    }

    /// Whether light plane `k` of `pool` holds the light kept under `key`: already, or copied in
    /// on `encoder` from the pipeline's kept lights, its key recorded.
    fn restore_kept(
        &mut self,
        pool: &mut Pool,
        encoder: &mut wgpu::CommandEncoder,
        k: u32,
        key: u64,
    ) -> Result<bool, GpuFallback> {
        if pool.light_key(k) == Some(key) {
            return Ok(true);
        }
        let plane = pool.light_texture(k).ok_or(GpuFallback::PipelineFailed)?;
        let Some(kept) = self.kept_lights.find(key) else {
            return Ok(false);
        };
        copy_light(encoder, kept, plane);
        self.kept_lights.restored += 1;
        pool.set_light_key(k, key);
        Ok(true)
    }

    /// Whether `plan` reads a light kept from a picture at rest's sweep that is not kept and that
    /// it has no stand-in for, light plane `k` of `pool` not holding it either: the plan must wait
    /// for the picture at rest to compute it ([`GpuFallback::LightPending`]).
    pub fn light_pending(&self, plan: &super::GpuPlan, pool: Option<&Pool>) -> bool {
        plan.lights.iter().any(|light| {
            let LightInput::Kept {
                key,
                stand_in: None,
            } = &light.input
            else {
                return false;
            };
            let Ok(key) = self.staged_key(light, *key) else {
                return false;
            };
            let held = light
                .index()
                .zip(pool)
                .is_some_and(|(k, pool)| pool.light_key(k) == Some(key));
            !held && !self.kept_lights.holds(key)
        })
    }

    /// Encode a light whose input is stage texture `texture` of `stages` ([`LightInput::Stage`]),
    /// when light plane `k` of `pool` does not hold it already and the kept lights do not either:
    /// each tile of its stage copied out of the stage texture into `tile` and reduced into the
    /// stage's block plane, then the selection into the light plane, which is kept under its key
    /// ([`Executor::staged_key`]). Answers that key.
    fn encode_staged(
        &mut self,
        (link, tile, pool): (&mut Option<LightLink>, &mut Option<LightTile>, &mut Pool),
        (device, queue, encoder): (&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder),
        light: &GpuLight,
        (key, texture): (u64, u32),
        stages: Option<StagesIn<'_>>,
    ) -> Result<u64, GpuFallback> {
        if self.gpu.support.is_none() {
            return Err(GpuFallback::NoAdapter);
        }
        if self.gpu.lost.load(Ordering::Acquire) {
            return Err(GpuFallback::DeviceLost);
        }
        let k = light.index().ok_or(GpuFallback::PipelineFailed)?;
        let key = self.staged_key(light, key)?;
        if self.restore_kept(pool, encoder, k, key)? {
            return Ok(key);
        }
        let stages = stages.ok_or(GpuFallback::PipelineFailed)?;
        let holder = stages
            .holders
            .get(texture as usize)
            .filter(|holder| holder.stage() == light.stage)
            .ok_or(GpuFallback::PipelineFailed)?;
        let (compiled, _) =
            self.gpu
                .pipeline(device, &light.steps, LIGHT_FORMAT, &self.figures.preview)?;
        let limit = device.limits().max_texture_dimension_2d;
        let shape = Shape::of(light, stages.format, limit).ok_or(GpuFallback::PipelineFailed)?;
        if link.as_ref().is_none_or(|held| !held.shape.holds(&shape)) {
            if let Some(old) = link.take() {
                self.retire_light(old);
            }
            *link = Some(self.light_link(device, shape.clone())?);
        }
        self.fit_light_tile(device, tile, shape.format, shape.tile())?;
        let tile = tile.as_ref().expect("a fitted tile");
        let held = link.as_mut().expect("a fitted light link");
        held.shape.blocks = shape.blocks;
        let update =
            held.written_blocks
                .write(queue, &held.block_words.buffer, &light.steps, BLOCK_CHUNK);
        self.figures.preview.blocks_updated(&update);
        let support = self.gpu.support.as_deref().expect("a supported stage");
        let places = prepare_tiles(held, queue, light)?;
        for (index, (cut, place)) in held.shape.tiles().into_iter().zip(&places).enumerate() {
            let [x0, y0, x1, y1] = cut;
            holder.copy_out(encoder, tile.texture.texture(), [x0, y0, x1 - x0, y1 - y0]);
            encode_reduce_held(
                (held, tile.view()),
                (device, encoder),
                (&compiled, support),
                index,
                place,
            )?;
        }
        let plane = pool.light_view(k).ok_or(GpuFallback::PipelineFailed)?;
        encode_select(
            (held, tile.view()),
            (device, encoder),
            (&compiled, support),
            plane,
        )?;
        self.kept_lights.encoded += 1;
        let plane = pool
            .light_texture(k)
            .expect("the pool holds the light plane");
        let preview = &self.figures.preview;
        if let Some(kept) = self.kept_lights.slot(device, key, |bytes| {
            preview.charge(bytes)?;
            preview.scratch.fetch_add(bytes, Ordering::AcqRel);
            Ok(())
        }) {
            copy_light(encoder, plane, kept);
        }
        pool.set_light_key(k, key);
        Ok(key)
    }

    /// Retire every light the pipeline keeps ([`LightCache`]), through the retirement worker,
    /// still charged as scratch until the GPU is done with them: the source they were computed
    /// from is let go.
    pub fn retire_kept_lights(&mut self) {
        let entries = std::mem::take(&mut self.kept_lights.entries);
        if entries.is_empty() {
            return;
        }
        let bytes = entries.len() as u64 * spatial::LIGHT_BYTES;
        let textures = entries.into_iter().map(|kept| kept.texture).collect();
        self.retire_preview(Held::Pool(textures), bytes);
    }
}

impl Executor {
    /// Evaluate `plan` into `surface`'s slot as [`Executor::evaluate`] does, each light its
    /// steps read written first ([`super::GpuPlan::lights`]): a slot not yet fitted to the plan is
    /// fitted by a first evaluation, which makes its pool hold the light planes; then every light
    /// link is encoded into its plane and submitted, encoding nothing where the plane holds its
    /// light already ([`Executor::encode_light`]); and every link reading a light that changed
    /// draws with the new one, over all its mask covers, the others only where their input changed
    /// ([`super::chain::lit_key`]). The surface keeps one link for each light, light `k` the `k`-th, and lets
    /// the ones past the plan's go. Names why the frame is not the GPU's, as `evaluate` does: a
    /// light's sequence compiling, the source still uploading or not held whole among them, the
    /// source checked before anything is fitted.
    pub fn evaluate_lit(
        &mut self,
        surface: &mut State,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &super::GpuPlan,
        change: Option<super::GpuChange>,
    ) -> Result<u64, GpuFallback> {
        let mut evaluated = self.evaluate_staged(surface, device, queue, plan, change, None);
        // The picture on screen goes before the counts of the whole stage: a lean slot the budget
        // refuses beside a picture at rest part way through its tiles takes that one's place, which
        // starts again once the slot is drawn ([`Executor::prepare_rest`]).
        if let Err(refused @ GpuFallback::BudgetExceeded { .. }) = evaluated
            && plan.lean
            && surface.rest.as_ref().is_some_and(|rest| rest.pending())
        {
            self.release_rest(surface);
            if self.retiring_since(&refused) {
                self.making_room = true;
                evaluated = Err(GpuFallback::Drawing);
            }
        }
        surface.drawing = evaluated == Err(GpuFallback::Drawing);
        // A region waits for its lights with nothing at full detail in its place; a whole frame is
        // the picture at rest's own once that is drawn.
        surface.lights_wanted =
            plan.region.is_some() && evaluated == Err(GpuFallback::LightPending);
        surface.relit = surface.relit.filter(|_| surface.lights_wanted);
        evaluated
    }

    /// [`Executor::evaluate_lit`] for a tile of a picture at rest drawn in staged sweeps,
    /// whose lights behind a spatial step are reduced from `stages` ([`LightInput::Stage`]). A plan
    /// reading a kept light that is not kept and has no stand-in ([`LightInput::Kept`]) waits,
    /// `light-pending`, before anything is fitted: the slot and what it shows stay as they were.
    pub fn evaluate_staged(
        &mut self,
        surface: &mut State,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &super::GpuPlan,
        change: Option<super::GpuChange>,
        stages: Option<StagesIn<'_>>,
    ) -> Result<u64, GpuFallback> {
        let evaluated = self.evaluate_with_lights(surface, device, queue, plan, change, stages);
        // The stage texture kept between pictures at rest is the first thing the budget lets go:
        // the plan it refused waits, a frame at a time, until that has retired.
        if let Err(refused @ GpuFallback::BudgetExceeded { .. }) = &evaluated {
            self.making_room |= self.kept_stage.is_some();
            self.release_kept_stage();
            if self.making_room && self.retiring_since(refused) {
                return Err(GpuFallback::Drawing);
            }
        }
        self.making_room = false;
        evaluated
    }

    fn evaluate_with_lights(
        &mut self,
        surface: &mut State,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &super::GpuPlan,
        change: Option<super::GpuChange>,
        stages: Option<StagesIn<'_>>,
    ) -> Result<u64, GpuFallback> {
        surface.evaluation = super::EvaluationFigures::default();
        // A lean slot, or one trimmed for the counts, holds nothing but its output once it is drawn:
        // its lights go with the rest.
        if !self.gpu.lost.load(Ordering::Acquire)
            && surface
                .gpu
                .as_ref()
                .is_some_and(|slot| slot.lean_drawn(plan, change))
        {
            return Ok(plan.boundary.version());
        }
        self.retire_lights(&mut surface.gpu_lights, plan.lights.len());
        if plan.lights.is_empty() {
            return self.evaluate(surface, device, queue, plan, change);
        }
        // The lights read the source the pipeline holds: until it is whole the frame is the CPU's,
        // and no slot is fitted that a later frame would let go of before its boundary uploads.
        match self.gpu.source.as_ref() {
            None => return Err(GpuFallback::SourceMissing),
            Some(source) if !source.ready() => {
                let figures = source.figures();
                return Err(GpuFallback::SourceUploading {
                    uploaded: figures.uploaded,
                    bytes: figures.bytes,
                });
            }
            Some(_) => {}
        }
        if self.light_pending(plan, surface.gpu.as_ref().map(|slot| &slot.pool)) {
            // What a lean slot let go of part way through its picture holds is the room the sweeps
            // that compute the light need.
            if let Some(slot) = surface.gpu.as_mut().filter(|slot| slot.part_drawn()) {
                self.trim(slot, device)?;
            }
            return Err(GpuFallback::LightPending);
        }
        let count = plan.lights.len() as u32;
        let fitted = surface.gpu.as_ref().is_some_and(|slot| {
            slot.shape == super::Shape::of(plan)
                && slot.boundary_version == Some(plan.boundary.version())
                && (0..count).all(|k| slot.pool.light_view(k).is_some())
        });
        // Fitted only, its light planes made: the chain runs once, below, with its lights.
        if !fitted {
            self.fit(surface, device, queue, plan)?;
        }
        let slot = surface.gpu.as_mut().ok_or(GpuFallback::PipelineFailed)?;
        let Lights { links, tile } = &mut surface.gpu_lights;
        links.resize_with(plan.lights.len(), || None);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_light.encoder"),
        });
        let mut encoded = Ok(());
        let before = self.kept_lights.counts();
        for (light, link) in plan.lights.iter().zip(links.iter_mut()) {
            encoded = self
                .encode_light(
                    link,
                    tile,
                    &mut slot.pool,
                    device,
                    queue,
                    &mut encoder,
                    light,
                    stages,
                    change.is_some_and(|change| change.since.is_some()),
                )
                .map(|_| ());
            if encoded.is_err() {
                break;
            }
        }
        // What was encoded is submitted whatever stopped the rest: each light plane's key names
        // the light its passes write.
        queue.submit([encoder.finish()]);
        for watch in links
            .iter_mut()
            .flatten()
            .filter_map(|link| link.watch.as_mut())
        {
            watch.submitted();
        }
        let after = self.kept_lights.counts();
        let figures = &mut surface.evaluation;
        figures.lights_encoded += (after.0 - before.0) as u32;
        figures.lights_restored += (after.1 - before.1) as u32;
        figures.rebinds += (after.2 - before.2) as u32;
        encoded?;
        let evaluated = self.evaluate(surface, device, queue, plan, change)?;
        if plan.lean {
            self.retire_lights(&mut surface.gpu_lights, 0);
        }
        Ok(evaluated)
    }

    /// Retire every light link of `lights` past the first `keep`, through the retirement worker,
    /// and with none kept the tile texture they cut into.
    pub fn retire_lights(&self, lights: &mut Lights, keep: usize) {
        if lights.links.len() > keep {
            for link in lights.links.drain(keep..).flatten() {
                self.retire_light(link);
            }
        }
        if keep == 0
            && let Some(tile) = lights.tile.take()
        {
            self.retire_light_tile(tile);
        }
    }
}

/// The content key of a light: its source's version, its stage, its tile side, the steps' words,
/// their blocks' key and its pipeline.
fn light_key(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::hash::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// Encode a light's passes over every tile of its stage, then its selection into `light`, the light
/// plane's view: what [`Executor::encode_light`] runs once it knows the light changed.
fn encode_tiles(
    (held, tile_view): (&mut LightLink, &wgpu::TextureView),
    (device, queue, encoder): (&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder),
    (compiled, support): (&Compiled, &super::Support),
    (source, layouts): (&super::SourceSlot, &super::SourceLayouts),
    light: &GpuLight,
    light_view: &wgpu::TextureView,
) -> Result<(), GpuFallback> {
    let places = prepare_tiles(held, queue, light)?;
    for (index, (tile, place)) in held.shape.tiles().into_iter().zip(&places).enumerate() {
        encode_reduce(
            (held, tile_view),
            (device, queue, encoder),
            (compiled, support),
            (source, layouts),
            (index, tile, place),
        )?;
    }
    encode_select(
        (held, tile_view),
        (device, encoder),
        (compiled, support),
        light_view,
    )
}

/// Write `light`'s words for every tile of its stage, its texel map at the tile, and every tile's
/// reduction's parameters over its blocks, then the selection's, where they changed: each tile's
/// place, in tile order.
fn prepare_tiles(
    held: &mut LightLink,
    queue: &wgpu::Queue,
    light: &GpuLight,
) -> Result<Vec<Place>, GpuFallback> {
    let shape = held.shape.clone();
    let tiles = shape.tiles();
    if tiles.is_empty() {
        return Err(GpuFallback::PipelineFailed);
    }
    let block = shape.block;
    // Every tile's words, its texel map at the tile, a binding's offset apart; and every tile's
    // reduction's parameters over its blocks, then the selection's.
    let stride = region(shape.words);
    let mut words = vec![0u32; (tiles.len() as u64 * stride / 4) as usize];
    let mut packed = Vec::new();
    let mut params = Vec::new();
    let mut places = Vec::with_capacity(tiles.len());
    for (index, &[x0, y0, x1, y1]) in tiles.iter().enumerate() {
        let texels = TexelMap {
            origin: [x0 as f32, y0 as f32],
            step: [1.0, 1.0],
        };
        chain::pack_words(texels, (0, 0), &light.steps, &mut packed);
        let at = (index as u64 * stride / 4) as usize;
        words[at..at + packed.len()].copy_from_slice(&packed);
        // The blocks whose first pixel the tile holds, which are every block it holds whole.
        let covered = Rect {
            x0: x0 / block,
            y0: y0 / block,
            x1: x1.div_ceil(block),
            y1: y1.div_ceil(block),
        };
        let place = Place {
            origin: [covered.x0, covered.y0],
            limit: covered,
            dispatch: [
                (covered.x1 - covered.x0).div_ceil(spatial::GROUP_SIDE),
                (covered.y1 - covered.y0).div_ceil(spatial::GROUP_SIDE),
                1,
            ],
        };
        let slices = spatial::parameters(&light.steps, &[place, SELECTION]);
        params.extend_from_slice(&slices[..slices.len() / 2]);
        places.push(place);
    }
    let slices = spatial::parameters(&light.steps, &[places[0], SELECTION]);
    params.extend_from_slice(&slices[slices.len() / 2..]);
    if held.written_words != words {
        queue.write_buffer(&held.words.buffer, 0, &super::le_bytes(&words));
        held.written_words = words;
    }
    if held.written_params != params {
        queue.write_buffer(&held.params.buffer, 0, &super::le_bytes(&params));
        held.written_params = params;
    }
    Ok(places)
}

/// Where the selection runs: one workgroup over the whole block plane.
const SELECTION: Place = Place {
    origin: [0, 0],
    limit: Rect {
        x0: 0,
        y0: 0,
        x1: spatial::UNLIMITED,
        y1: spatial::UNLIMITED,
    },
    dispatch: [1, 1, 1],
};

/// The bind group of the light's programs for tile `index`: its words, a binding's offset apart, the
/// steps' blocks and the tile texture, `tile_view`. The selection binds tile 0's.
fn programs(
    (held, tile_view): (&LightLink, &wgpu::TextureView),
    device: &wgpu::Device,
    support: &super::Support,
    index: usize,
) -> wgpu::BindGroup {
    let stride = region(held.shape.words);
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("luxforge.gpu_light.bindings"),
        layout: &support.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &held.words.buffer,
                    offset: index as u64 * stride,
                    size: std::num::NonZeroU64::new((held.shape.words * 4) as u64),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: held.block_words.buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(tile_view),
            },
        ],
    })
}

/// The bind group of a light pass's planes: the plane it reads, when it reads one, its output and
/// its parameters, slice `number`.
fn planes(
    held: &LightLink,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    (plane, view): (Option<&wgpu::TextureView>, &wgpu::TextureView),
    number: usize,
) -> wgpu::BindGroup {
    let mut entries = Vec::with_capacity(3);
    if let Some(plane) = plane {
        entries.push(wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(plane),
        });
    }
    entries.push(wgpu::BindGroupEntry {
        binding: spatial::OUTPUT_BINDING,
        resource: wgpu::BindingResource::TextureView(view),
    });
    entries.push(wgpu::BindGroupEntry {
        binding: spatial::PARAMS_BINDING,
        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &held.params.buffer,
            offset: spatial::PARAMS_STRIDE * number as u64,
            size: std::num::NonZeroU64::new(spatial::PARAMS_STRIDE),
        }),
    });
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("luxforge.gpu_light.planes"),
        layout,
        entries: &entries,
    })
}

/// The light's two passes, the reduction and the selection; the reduction reads no plane and the
/// selection reads the block plane.
fn passes(compiled: &Compiled) -> Result<[&spatial::CompiledPass; 2], GpuFallback> {
    let [reduce, select] = &compiled.spatial.passes[..] else {
        return Err(GpuFallback::PipelineFailed);
    };
    if !reduce.slots().is_empty() || select.slots().len() != 1 {
        return Err(GpuFallback::PipelineFailed);
    }
    Ok([reduce, select])
}

/// Encode tile `index` of the light's stage, `tile` at `place`: cut from `source`, which holds it,
/// into the tile texture, and reduced into the block plane's blocks it holds.
fn encode_reduce(
    (held, tile_view): (&LightLink, &wgpu::TextureView),
    (device, queue, encoder): (&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder),
    (compiled, support): (&Compiled, &super::Support),
    (source, layouts): (&super::SourceSlot, &super::SourceLayouts),
    (index, [x0, y0, x1, y1], place): (usize, [u32; 4], &Place),
) -> Result<(), GpuFallback> {
    let [reduce, _] = passes(compiled)?;
    let size = (x1 - x0, y1 - y0);
    let cut = Derivation::Cut { origin: (x0, y0) };
    let words = source.words(&cut, size).ok_or(GpuFallback::SourceMissing)?;
    queue.write_buffer(&held.cuts[index].buffer, 0, &super::le_bytes(&words));
    source.encode(
        device,
        encoder,
        layouts,
        &cut,
        &held.cuts[index].buffer,
        tile_view,
        size,
    );
    let bindings = programs((held, tile_view), device, support, index);
    let planes = planes(
        held,
        device,
        reduce.layout(),
        (None, held.blocks.view()),
        index,
    );
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some("luxforge.gpu_light.reduce"),
        timestamp_writes: None,
    });
    pass.set_pipeline(reduce.pipeline());
    pass.set_bind_group(0, &bindings, &[]);
    pass.set_bind_group(1, &planes, &[]);
    pass.dispatch_workgroups(place.dispatch[0], place.dispatch[1], place.dispatch[2]);
    Ok(())
}

/// Encode the reduction of tile `index` at `place`, its texels already in the tile texture
/// `tile_view` (copied out of a stage texture), into the block plane's blocks it holds.
fn encode_reduce_held(
    (held, tile_view): (&LightLink, &wgpu::TextureView),
    (device, encoder): (&wgpu::Device, &mut wgpu::CommandEncoder),
    (compiled, support): (&Compiled, &super::Support),
    index: usize,
    place: &Place,
) -> Result<(), GpuFallback> {
    let [reduce, _] = passes(compiled)?;
    let bindings = programs((held, tile_view), device, support, index);
    let planes = planes(
        held,
        device,
        reduce.layout(),
        (None, held.blocks.view()),
        index,
    );
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some("luxforge.gpu_light.reduce_stage"),
        timestamp_writes: None,
    });
    pass.set_pipeline(reduce.pipeline());
    pass.set_bind_group(0, &bindings, &[]);
    pass.set_bind_group(1, &planes, &[]);
    pass.dispatch_workgroups(place.dispatch[0], place.dispatch[1], place.dispatch[2]);
    Ok(())
}

/// Encode the selection of the light from the block plane into `light_view`.
fn encode_select(
    (held, tile_view): (&LightLink, &wgpu::TextureView),
    (device, encoder): (&wgpu::Device, &mut wgpu::CommandEncoder),
    (compiled, support): (&Compiled, &super::Support),
    light_view: &wgpu::TextureView,
) -> Result<(), GpuFallback> {
    let [_, select] = passes(compiled)?;
    let bindings = programs((held, tile_view), device, support, 0);
    let planes = planes(
        held,
        device,
        select.layout(),
        (Some(held.blocks.view()), light_view),
        held.shape.tiles().len(),
    );
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some("luxforge.gpu_light.select"),
        timestamp_writes: None,
    });
    pass.set_pipeline(select.pipeline());
    pass.set_bind_group(0, &bindings, &[]);
    pass.set_bind_group(1, &planes, &[]);
    pass.dispatch_workgroups(1, 1, 1);
    Ok(())
}

/// What [`read_light`] holds at once on `device` for `light` over `source`: the link's textures and
/// buffers, the largest window of the source one of its tiles is cut from, the light texture and
/// its readback copy. Creates nothing and reads no pixel; refused as [`read_light`] would be for a
/// light whose steps are not a light link's or whose tiles the device cannot hold.
pub fn read_light_charge(
    device: &wgpu::Device,
    source: &super::GpuSource,
    light: &GpuLight,
) -> Result<u64, GpuFallback> {
    if light.input != LightInput::Source {
        return Err(GpuFallback::PipelineFailed);
    }
    let limit = device.limits().max_texture_dimension_2d;
    let shape =
        Shape::of(light, source.kind().boundary(), limit).ok_or(GpuFallback::PipelineFailed)?;
    let (textures, sizes) = LightLink::sized(device, &shape)?;
    let textures = textures + shape.tile_bytes();
    // The largest tile's window of the source, as it holds its pixels whatever their orientation.
    let window = shape
        .tiles()
        .iter()
        .map(|[x0, y0, x1, y1]| u64::from(x1 - x0) * u64::from(y1 - y0))
        .max()
        .unwrap_or(0)
        * source.kind().pixel_bytes();
    Ok(textures + sizes.iter().sum::<u64>() + window + spatial::LIGHT_BYTES + LIGHT_READBACK)
}

/// The bytes the light's readback copy takes: one texel, its row padded to a copy's alignment.
const LIGHT_READBACK: u64 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;

/// `light` computed on `device` from `source` and read back, `[r, g, b, 1]`, its sequence
/// `compiled`: what a tile runner, which holds a window of the source for each tile it draws, runs
/// once for the light every tile of a plan reads, and then writes into each tile's light plane
/// ([`Pool::write_light`]). Each tile of the light's stage is cut from a window of `source` of its
/// own, uploaded, reduced into the stage's block plane and let go, the device waited for, before
/// the next: the block plane is the one a link over the whole source writes, bit for bit, since
/// every block is one tile's, read in the same order. Then the selection writes the light, which
/// is copied out and read back. Blocks its caller until the device is done; never on the
/// interface thread. The caller charges [`read_light_charge`] first.
pub(crate) fn read_light(
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    (compiled, support, layouts): (&Compiled, &super::Support, &super::SourceLayouts),
    source: &super::GpuSource,
    light: &GpuLight,
) -> Result<[f32; 4], GpuFallback> {
    // Over the source alone: a light behind a spatial step reads a stage no window of it holds.
    if light.input != LightInput::Source {
        return Err(GpuFallback::PipelineFailed);
    }
    let limit = device.limits().max_texture_dimension_2d;
    let shape =
        Shape::of(light, source.kind().boundary(), limit).ok_or(GpuFallback::PipelineFailed)?;
    let sized = LightLink::sized(device, &shape)?;
    let cut_into = LightTile::create(device, shape.format, shape.tile());
    let mut link = LightLink::create(device, shape, sized);
    link.written_blocks
        .write(queue, &link.block_words.buffer, &light.steps, BLOCK_CHUNK);
    let places = prepare_tiles(&mut link, queue, light)?;
    let wait = || super::wait_for_submission(device, None).map_err(|_| GpuFallback::DeviceLost);
    for (index, (tile, place)) in link.shape.tiles().into_iter().zip(&places).enumerate() {
        let [x0, y0, x1, y1] = tile;
        let window = source
            .window([x0, y0, x1 - x0, y1 - y0])
            .ok_or(GpuFallback::SourceMissing)?;
        let mut held = super::SourceSlot::new(device, &window, layouts, |_| Ok(()))?;
        while !held.ready() {
            if held.upload(queue, &window, u64::MAX) == 0 {
                return Err(GpuFallback::SourceMissing);
            }
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_light.read"),
        });
        encode_reduce(
            (&link, cut_into.view()),
            (device, queue, &mut encoder),
            (compiled, support),
            (&held, layouts),
            (index, tile, place),
        )?;
        queue.submit([encoder.finish()]);
        // The window goes before the next is created: the device is done with it.
        drop(held);
        wait()?;
    }
    select_and_read((device, queue), (compiled, support), &link, &cut_into)
}

/// What [`read_staged_light`] holds at once on `device` for `light`, a light behind a spatial
/// step, over a stage texture in `format`: the link's textures and buffers, the tile it copies each
/// of the stage's tiles into, the light texture and its readback copy. Creates nothing; refused for
/// a light over the source or whose tiles the device cannot hold.
pub fn read_staged_light_charge(
    device: &wgpu::Device,
    format: BoundaryFormat,
    light: &GpuLight,
) -> Result<u64, GpuFallback> {
    if light.input == LightInput::Source {
        return Err(GpuFallback::PipelineFailed);
    }
    let limit = device.limits().max_texture_dimension_2d;
    let shape = Shape::of(light, format, limit).ok_or(GpuFallback::PipelineFailed)?;
    let (textures, sizes) = LightLink::sized(device, &shape)?;
    Ok(textures
        + shape.tile_bytes()
        + sizes.iter().sum::<u64>()
        + spatial::LIGHT_BYTES
        + LIGHT_READBACK)
}

/// `light`, whose input is a stage texture ([`LightInput::Stage`]), computed on `device` from
/// `holder`, the whole content stage in `format` a staged sweep wrote, and read back, `[r, g, b,
/// 1]`, its sequence `compiled`: what a tile runner drawing a staged stream runs once before the
/// sweep that reads the light, which every tile of that sweep then writes into its light plane.
/// Each tile of the stage is copied out of the stage texture into one tile texture and reduced into
/// the stage's block plane, in the order a link over the whole stage reduces it, so the light is
/// the photo surface's own from the same stage, bit for bit. Blocks its caller until the device is
/// done; never on the interface thread. The caller charges [`read_staged_light_charge`] first.
pub(crate) fn read_staged_light(
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    (compiled, support): (&Compiled, &super::Support),
    (holder, format): (&super::staged::StageHolder, BoundaryFormat),
    light: &GpuLight,
) -> Result<[f32; 4], GpuFallback> {
    if !matches!(light.input, LightInput::Stage { .. }) || holder.stage() != light.stage {
        return Err(GpuFallback::PipelineFailed);
    }
    let limit = device.limits().max_texture_dimension_2d;
    let shape = Shape::of(light, format, limit).ok_or(GpuFallback::PipelineFailed)?;
    let sized = LightLink::sized(device, &shape)?;
    let cut_into = LightTile::create(device, shape.format, shape.tile());
    let mut link = LightLink::create(device, shape, sized);
    link.written_blocks
        .write(queue, &link.block_words.buffer, &light.steps, BLOCK_CHUNK);
    let places = prepare_tiles(&mut link, queue, light)?;
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("luxforge.gpu_light.read_stage"),
    });
    for (index, (tile, place)) in link.shape.tiles().into_iter().zip(&places).enumerate() {
        let [x0, y0, x1, y1] = tile;
        holder.copy_out(
            &mut encoder,
            cut_into.texture.texture(),
            [x0, y0, x1 - x0, y1 - y0],
        );
        encode_reduce_held(
            (&link, cut_into.view()),
            (device, &mut encoder),
            (compiled, support),
            index,
            place,
        )?;
    }
    queue.submit([encoder.finish()]);
    select_and_read((device, queue), (compiled, support), &link, &cut_into)
}

/// The selection of `link`'s light from its block plane, copied out and read back, the device
/// waited for: the end of [`read_light`] and [`read_staged_light`].
fn select_and_read(
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    (compiled, support): (&Compiled, &super::Support),
    link: &LightLink,
    cut_into: &LightTile,
) -> Result<[f32; 4], GpuFallback> {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("luxforge.gpu_light.read.light"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: spatial::PlaneFormat::Quad.texture(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    select_into_and_read(
        (device, queue),
        (compiled, support),
        link,
        cut_into,
        &texture,
    )
}

/// The selection of `link`'s light from its block plane into `texture`, one `rgba32float` texel
/// with storage binding, copied out and read back, the device waited for.
fn select_into_and_read(
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    (compiled, support): (&Compiled, &super::Support),
    link: &LightLink,
    cut_into: &LightTile,
    texture: &wgpu::Texture,
) -> Result<[f32; 4], GpuFallback> {
    let wait = || super::wait_for_submission(device, None).map_err(|_| GpuFallback::DeviceLost);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("luxforge.gpu_light.read.readback"),
        size: LIGHT_READBACK,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("luxforge.gpu_light.read"),
    });
    encode_select(
        (link, cut_into.view()),
        (device, &mut encoder),
        (compiled, support),
        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
    )?;
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(LIGHT_READBACK as u32),
                rows_per_image: Some(1),
            },
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let (sender, mapped) = std::sync::mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |answer| {
            let _ = sender.send(answer);
        });
    wait()?;
    mapped
        .recv()
        .ok()
        .and_then(Result::ok)
        .ok_or(GpuFallback::DeviceLost)?;
    let light = {
        let bytes = readback.slice(..).get_mapped_range();
        let value = |at: usize| {
            f32::from_le_bytes(bytes[at * 4..at * 4 + 4].try_into().expect("four bytes"))
        };
        [value(0), value(1), value(2), value(3)]
    };
    readback.unmap();
    Ok(light)
}

/// A light reduced tile by tile from a sweep's tiles with no stage texture (`docs/design/
/// gpu-preview.md`, "The global estimate"; the core's `GpuLightSweep`): each tile of the light's
/// stage, drawn by a slot over its own window, has its rectangle of the slot's output copied into
/// the reducer's tile texture and reduced into the stage's block plane, the blocks it holds and no
/// other; after the last, the selection writes the light into the reducer's own light texture.
/// The tiles are the light link's own at the sweep's side, a multiple of the block, so every block
/// is one tile's, read in the order the whole stage would read it: the light is a stage texture's,
/// bit for bit. Holds the link's block plane and buffers, one tile texture of the side and the
/// light texel, charged by its caller before it is created ([`LightReducer::charge`]).
pub struct LightReducer {
    link: LightLink,
    tile: LightTile,
    /// The light the selection writes, one `rgba32float` texel, copied out to be kept or read.
    light: PoolTexture,
    places: Vec<Place>,
    /// Which of the stage's tiles have been reduced.
    reduced: Vec<bool>,
}

/// What a light reducer's light texture is created with: written by the selection, copied out.
const REDUCED_LIGHT_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::TEXTURE_BINDING
    .union(wgpu::TextureUsages::STORAGE_BINDING)
    .union(wgpu::TextureUsages::COPY_SRC);

impl LightReducer {
    /// The shape of a reducer of `light` over stage tiles of `side` in `format`: `None` for steps
    /// that are not a light link's or a side that is not a multiple of its block.
    fn shape(light: &GpuLight, format: BoundaryFormat, side: u32) -> Option<Shape> {
        let mut shape = Shape::of(light, format, u32::MAX)?;
        if side == 0 || !side.is_multiple_of(shape.block) {
            return None;
        }
        shape.side = side;
        Some(shape)
    }

    /// What a reducer of `light` over tiles of `side` in `format` takes on `device`: the link's
    /// block plane and buffers, its tile texture and the light texel. Creates nothing.
    pub fn charge(
        device: &wgpu::Device,
        light: &GpuLight,
        format: BoundaryFormat,
        side: u32,
    ) -> Result<u64, GpuFallback> {
        let shape = Self::shape(light, format, side).ok_or(GpuFallback::PipelineFailed)?;
        let (textures, sizes) = LightLink::sized(device, &shape)?;
        Ok(textures + shape.tile_bytes() + sizes.iter().sum::<u64>() + spatial::LIGHT_BYTES)
    }

    /// A reducer of `light` over tiles of `side` in `format` on `device`, its words, blocks and
    /// parameters written: its caller charges [`LightReducer::charge`] first.
    pub fn create(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        light: &GpuLight,
        format: BoundaryFormat,
        side: u32,
    ) -> Result<Self, GpuFallback> {
        let shape = Self::shape(light, format, side).ok_or(GpuFallback::PipelineFailed)?;
        let sized = LightLink::sized(device, &shape)?;
        let tile = LightTile::create(device, shape.format, shape.tile());
        let mut link = LightLink::create(device, shape, sized);
        link.written_blocks
            .write(queue, &link.block_words.buffer, &light.steps, BLOCK_CHUNK);
        let places = prepare_tiles(&mut link, queue, light)?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("luxforge.gpu_light.reduced"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: spatial::PlaneFormat::Quad.texture(),
            usage: REDUCED_LIGHT_USAGE,
            view_formats: &[],
        });
        let reduced = vec![false; places.len()];
        Ok(Self {
            link,
            tile,
            light: PoolTexture::new(texture),
            places,
            reduced,
        })
    }

    /// Whether every tile of the stage has been reduced.
    pub fn complete(&self) -> bool {
        self.reduced.iter().all(|reduced| *reduced)
    }

    /// Encode the reduction of `rect` (`[x0, y0, x1, y1)` of the stage, one of its tiles), whose
    /// texels `from` holds from texel `origin` on in the stage's format: copied into the tile
    /// texture and reduced into the block plane's blocks it holds.
    pub(crate) fn reduce(
        &mut self,
        (device, encoder): (&wgpu::Device, &mut wgpu::CommandEncoder),
        (compiled, support): (&Compiled, &super::Support),
        from: &wgpu::Texture,
        origin: (u32, u32),
        rect: [u32; 4],
    ) -> Result<(), GpuFallback> {
        let index = self
            .link
            .shape
            .tiles()
            .iter()
            .position(|tile| *tile == rect)
            .ok_or(GpuFallback::PipelineFailed)?;
        let [x0, y0, x1, y1] = rect;
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: from,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: origin.0,
                    y: origin.1,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            self.tile.texture.texture().as_image_copy(),
            wgpu::Extent3d {
                width: x1 - x0,
                height: y1 - y0,
                depth_or_array_layers: 1,
            },
        );
        encode_reduce_held(
            (&self.link, self.tile.view()),
            (device, encoder),
            (compiled, support),
            index,
            &self.places[index],
        )?;
        self.reduced[index] = true;
        Ok(())
    }

    /// Encode the selection of the light from the block plane into its light texture, once every
    /// tile is reduced.
    pub(crate) fn select(
        &self,
        (device, encoder): (&wgpu::Device, &mut wgpu::CommandEncoder),
        (compiled, support): (&Compiled, &super::Support),
    ) -> Result<(), GpuFallback> {
        if !self.complete() {
            return Err(GpuFallback::PipelineFailed);
        }
        encode_select(
            (&self.link, self.tile.view()),
            (device, encoder),
            (compiled, support),
            self.light.view(),
        )
    }

    /// The light texel the selection wrote.
    pub fn light(&self) -> &wgpu::Texture {
        self.light.texture()
    }

    /// The light selected once every tile is reduced, and read back, `[r, g, b, 1]`: what a tile
    /// runner keeps. Blocks its caller until the device is done.
    pub(crate) fn read(
        &self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (compiled, support): (&Compiled, &super::Support),
    ) -> Result<[f32; 4], GpuFallback> {
        if !self.complete() {
            return Err(GpuFallback::PipelineFailed);
        }
        select_into_and_read(
            (device, queue),
            (compiled, support),
            &self.link,
            &self.tile,
            self.light.texture(),
        )
    }
}

impl Executor {
    /// A reducer of `light` over tiles of `side` in `format` ([`LightReducer`]), charged to the
    /// GPU-preview budget as scratch before it is created.
    pub fn light_reducer(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        light: &GpuLight,
        format: BoundaryFormat,
        side: u32,
    ) -> Result<LightReducer, GpuFallback> {
        let bytes = LightReducer::charge(device, light, format, side)?;
        let preview = &self.figures.preview;
        preview.charge(bytes)?;
        preview.scratch.fetch_add(bytes, Ordering::AcqRel);
        LightReducer::create(device, queue, light, format, side)
    }

    /// Retire `reducer` through the retirement worker, still charged until the GPU is done with it.
    pub fn retire_reducer(&self, reducer: LightReducer) {
        let LightReducer {
            link, tile, light, ..
        } = reducer;
        self.retire_light(link);
        self.retire_light_tile(tile);
        self.retire_preview(Held::Pool(vec![light]), spatial::LIGHT_BYTES);
    }

    /// Keep the light `reducer` selected under `key`, the input key of `light` as
    /// [`LightInput::Stage`] keeps it, so every plan reading it kept restores it: copied into the
    /// kept lights on `encoder`. `false` when the kept lights refuse its charge.
    pub fn keep_reduced(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        reducer: &LightReducer,
        light: &GpuLight,
        key: u64,
    ) -> Result<bool, GpuFallback> {
        let key = self.staged_key(light, key)?;
        let preview = &self.figures.preview;
        let Some(kept) = self.kept_lights.slot(device, key, |bytes| {
            preview.charge(bytes)?;
            preview.scratch.fetch_add(bytes, Ordering::AcqRel);
            Ok(())
        }) else {
            return Ok(false);
        };
        copy_light(encoder, reducer.light(), kept);
        self.kept_lights.encoded += 1;
        Ok(true)
    }

    /// Whether the pipeline keeps the light of `light` whose input key is `key`.
    pub fn keeps_light(&self, light: &GpuLight, key: u64) -> bool {
        self.staged_key(light, key)
            .is_ok_and(|key| self.kept_lights.holds(key))
    }
}

/// What the block plane is created with: written by the reductions, read by the selection, and in
/// a build with a readback copied out by a test.
#[cfg(not(any(test, feature = "qualification")))]
const BLOCK_USAGE: wgpu::TextureUsages =
    wgpu::TextureUsages::TEXTURE_BINDING.union(wgpu::TextureUsages::STORAGE_BINDING);
#[cfg(any(test, feature = "qualification"))]
const BLOCK_USAGE: wgpu::TextureUsages = wgpu::TextureUsages::TEXTURE_BINDING
    .union(wgpu::TextureUsages::STORAGE_BINDING)
    .union(wgpu::TextureUsages::COPY_SRC);

#[cfg(any(test, feature = "qualification"))]
pub use bench::{LightBench, Lit};

/// Qualification only: a light link and a plan reading its light drawn on a headless device and
/// read back, through the photo surface's own slot, as a test or the corpus harness holds them to
/// the CPU's. Everything here blocks the calling thread on the GPU, which no surface of the desktop
/// does.
#[cfg(any(test, feature = "qualification"))]
mod bench {
    use super::super::super::{Executor, State};
    use super::super::{GpuChange, GpuFallback, GpuPlan, GpuSource, Held, spatial};
    use super::{GpuLight, LightLink, LightTile};
    use std::sync::Arc;

    /// A light read back: its value, `[r, g, b, 1]`, and the stage's block means beside each
    /// block's channel minimum, row by row, `grid` of them.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Lit {
        pub light: [f32; 4],
        pub blocks: Vec<[f32; 4]>,
        pub grid: (u32, u32),
        /// The light plane's content key, as its light link recorded it.
        pub key: u64,
    }

    /// One surface of a pipeline of its own on a headless device, its slot drawing a plan as the
    /// desktop's does, its light links run before its chain, and a light link of its own beside it
    /// that computes a light alone ([`Executor::encode_light`]).
    pub struct LightBench {
        device: wgpu::Device,
        queue: wgpu::Queue,
        pipeline: Executor,
        surface: State,
        /// The pool a light is drawn into when no plan reads it.
        pool: spatial::Pool,
        link: Option<LightLink>,
        tile: Option<LightTile>,
        poisoned: bool,
    }

    impl LightBench {
        pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
            let pipeline = Executor::with_figures(
                device,
                queue,
                wgpu::TextureFormat::Bgra8UnormSrgb,
                Arc::default(),
            );
            let surface = pipeline.new_surface();
            Self {
                device: device.clone(),
                queue: queue.clone(),
                pipeline,
                surface,
                pool: spatial::Pool::default(),
                link: None,
                tile: None,
                poisoned: false,
            }
        }

        /// A bench on a device of this host's default adapter, its largest texture `texture_limit`
        /// pixels when given, as a device past whose limit a stage is held in tiles; and the
        /// adapter, its backend and its driver, for the report. `None`, having printed that `test`
        /// was skipped, without one: a run without one is not GPU evidence.
        pub fn headless(test: &str, texture_limit: Option<u32>) -> Option<(Self, String)> {
            let limits = wgpu::Limits {
                max_texture_dimension_2d: texture_limit
                    .unwrap_or(wgpu::Limits::default().max_texture_dimension_2d),
                ..wgpu::Limits::default()
            };
            let (device, queue, info) = super::super::headless::device(test, limits)?;
            let adapter = format!(
                "{} ({:?}, {:?}, driver {:?} {:?})",
                info.name, info.backend, info.device_type, info.driver, info.driver_info
            );
            Some((Self::new(&device, &queue), adapter))
        }

        /// Another bench on this one's device: a pipeline and a surface of its own, its figures its
        /// own.
        pub fn another(&self) -> Self {
            Self::new(&self.device, &self.queue)
        }

        /// While `poisoned`, every later draw starts each link's passes from NaN in every scratch
        /// texture of the slot's pool, every record forgotten ([`spatial::Pool::poison`]).
        pub fn set_poison(&mut self, poisoned: bool) {
            self.poisoned = poisoned;
            #[cfg(any(test, feature = "qualification"))]
            self.pipeline.set_scratch_poison(poisoned);
            if let Some(slot) = self.surface.gpu.as_mut() {
                slot.pool.set_poisoned(poisoned);
            }
        }

        /// The source handed to the pipeline for one frame, a frame's rows of it written.
        fn hand(&mut self, source: &GpuSource) {
            self.pipeline
                .fit_source(&self.device, &self.queue, Some(source));
        }

        /// The end of a frame: a source no surface handed retires.
        fn trim(&mut self) {
            self.pipeline.trim_source();
        }

        /// `light` over `source`, encoded into `pool`'s light plane and submitted, waiting out a
        /// compile and the upload; its key. The fallback that stops it, or the one that kept it
        /// waiting past the test base's hang bound.
        fn encode(
            &mut self,
            source: &GpuSource,
            light: &GpuLight,
            into_slot: bool,
        ) -> Result<u64, GpuFallback> {
            let mut waited = GpuFallback::Compiling;
            // One frame a look, through the one hang-bounded wait, while the light's sequence
            // compiles or its source's rows are written.
            luxforge_testbase::try_wait_for("a light link's passes", || {
                self.hand(source);
                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("luxforge.gpu_light.bench"),
                        });
                let pool = match (into_slot, self.surface.gpu.as_mut()) {
                    (true, Some(slot)) => &mut slot.pool,
                    (true, None) => return Some(Err(GpuFallback::PipelineFailed)),
                    (false, _) => &mut self.pool,
                };
                let outcome = self.pipeline.encode_light(
                    &mut self.link,
                    &mut self.tile,
                    pool,
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    light,
                    None,
                    false,
                );
                self.queue.submit([encoder.finish()]);
                self.trim();
                match outcome {
                    Err(
                        waiting @ (GpuFallback::Compiling | GpuFallback::SourceUploading { .. }),
                    ) => {
                        waited = waiting;
                        None
                    }
                    other => Some(other),
                }
            })
            .unwrap_or(Err(waited))
        }

        /// `light` over `source` alone, into a pool of the bench's own holding its light plane,
        /// read back: the light, the stage's block means and the light's key.
        pub fn light(&mut self, source: &GpuSource, light: &GpuLight) -> Result<Lit, GpuFallback> {
            let k = light.index().ok_or(GpuFallback::PipelineFailed)?;
            let key = spatial::PoolKey::of(std::iter::empty(), (0, 0), (0, 0)).with_lights(k + 1);
            let preview = &self.pipeline.figures.preview;
            self.pool.fit(
                &self.device,
                &key,
                &mut |bytes| {
                    preview.charge(bytes)?;
                    preview
                        .scratch
                        .fetch_add(bytes, std::sync::atomic::Ordering::AcqRel);
                    Ok(())
                },
                &mut |_, _| {},
            )?;
            let key = self.encode(source, light, false)?;
            let plane = self
                .pool
                .light_texture(k)
                .ok_or(GpuFallback::PipelineFailed)?;
            let light_texels = read(&self.device, &self.queue, plane, (1, 1), 16)?;
            let (blocks, grid) = self
                .link
                .as_ref()
                .map(LightLink::blocks)
                .ok_or(GpuFallback::PipelineFailed)?;
            let block_texels = read(&self.device, &self.queue, blocks, grid, 16)?;
            Ok(Lit {
                light: floats(&light_texels)[0],
                blocks: floats(&block_texels),
                grid,
                key,
            })
        }

        /// `plan` drawn through the surface's own slot over `source`, waiting out a compile and the
        /// upload, as the slot draws it with `change`: its output's codes, RGBA row by row, the
        /// boundary's size or its region's.
        fn evaluate(
            &mut self,
            source: &GpuSource,
            plan: &GpuPlan,
            change: Option<GpuChange>,
        ) -> Result<(), GpuFallback> {
            let mut waited = GpuFallback::Compiling;
            // One frame a look, through the one hang-bounded wait, while its sequences compile or
            // its source's rows are written.
            luxforge_testbase::try_wait_for("a plan's evaluation", || {
                self.hand(source);
                let outcome = self.pipeline.evaluate_lit(
                    &mut self.surface,
                    &self.device,
                    &self.queue,
                    plan,
                    change,
                );
                if let Some(slot) = self.surface.gpu.as_mut() {
                    slot.pool.set_poisoned(self.poisoned);
                }
                self.trim();
                match outcome {
                    Ok(_) => Some(Ok(())),
                    Err(
                        waiting @ (GpuFallback::Compiling | GpuFallback::SourceUploading { .. }),
                    ) => {
                        waited = waiting;
                        None
                    }
                    Err(fallback) => Some(Err(fallback)),
                }
            })
            .unwrap_or(Err(waited))
        }

        /// `plan` drawn over `source` through the surface's own slot with `change`, reading
        /// `light`, when given, in place of the light links it carries, as the slot runs them
        /// before its chain ([`Executor::evaluate_lit`]). Its output's codes, RGBA row by row.
        pub fn draw(
            &mut self,
            source: &GpuSource,
            light: Option<&GpuLight>,
            plan: &GpuPlan,
            change: Option<GpuChange>,
        ) -> Result<Vec<[u8; 4]>, GpuFallback> {
            let plan = match light {
                Some(light) => GpuPlan {
                    lights: vec![light.clone()],
                    ..plan.clone()
                },
                None => plan.clone(),
            };
            self.evaluate(source, &plan, change)?;
            let slot = self
                .surface
                .gpu
                .as_ref()
                .ok_or(GpuFallback::PipelineFailed)?;
            let output = slot.output();
            let size = (output.width, output.height);
            let bytes = read(&self.device, &self.queue, &output.tiles[0].texture, size, 4)?;
            Ok(bytes
                .chunks_exact(4)
                .map(|texel| [texel[0], texel[1], texel[2], texel[3]])
                .collect())
        }

        /// `plan` drawn over `source` as the desktop's surface draws a frame of it
        /// ([`Executor::prepare_gpu`]): the slot running the light links the plan carries
        /// ([`super::super::GpuPlan::lights`]) before its chain, as each frame does, waiting out a
        /// compile and the upload, with `change`. Its output's codes, RGBA row by row.
        pub fn prepare(
            &mut self,
            source: &GpuSource,
            plan: &GpuPlan,
            change: Option<GpuChange>,
        ) -> Result<Vec<[u8; 4]>, GpuFallback> {
            let mut waited = GpuFallback::Compiling;
            luxforge_testbase::try_wait_for("a frame's lights and chain", || {
                self.hand(source);
                let outcome = self.pipeline.evaluate_lit(
                    &mut self.surface,
                    &self.device,
                    &self.queue,
                    plan,
                    change,
                );
                self.trim();
                match outcome {
                    Ok(_) => Some(Ok(())),
                    Err(
                        waiting @ (GpuFallback::Compiling
                        | GpuFallback::SourceUploading { .. }
                        | GpuFallback::BoundaryUploading { .. }),
                    ) => {
                        waited = waiting;
                        None
                    }
                    Err(fallback) => Some(Err(fallback)),
                }
            })
            .unwrap_or(Err(waited))?;
            let slot = self
                .surface
                .gpu
                .as_ref()
                .ok_or(GpuFallback::PipelineFailed)?;
            let output = slot.output();
            let size = (output.width, output.height);
            let bytes = read(&self.device, &self.queue, &output.tiles[0].texture, size, 4)?;
            Ok(bytes
                .chunks_exact(4)
                .map(|texel| [texel[0], texel[1], texel[2], texel[3]])
                .collect())
        }

        /// How many light links the surface holds for its slot, and what they hold, as charged.
        pub fn surface_lights(&self) -> (usize, u64) {
            self.surface.gpu_lights.held()
        }

        /// What the slot's last evaluation did: refits, rebinds, links run, lights encoded or
        /// restored.
        pub fn evaluation(&self) -> super::super::EvaluationFigures {
            self.surface.evaluation
        }

        /// How many lights the pipeline keeps, and what they are charged
        /// ([`super::LightCache`]).
        pub fn kept_lights(&self) -> (usize, u64) {
            self.pipeline.kept_lights.held()
        }

        /// Over the pipeline's life: light links encoded, lights restored from the ones it keeps,
        /// and light links' blocks rebound.
        pub fn light_counts(&self) -> (u64, u64, u64) {
            self.pipeline.kept_lights.counts()
        }

        /// How many spatial passes the slot has dispatched, over every draw.
        pub fn spatial_passes(&self) -> u64 {
            self.pipeline.figures.preview.spatial_passes()
        }

        /// What the GPU-preview budget holds charged, and of it the scratch.
        pub fn charged(&self) -> (u64, u64) {
            let preview = &self.pipeline.figures.preview;
            (preview.in_use(), preview.scratch())
        }

        /// What the bench's light link and the tile texture it cuts into hold, as charged.
        pub fn light_bytes(&self) -> Option<u64> {
            self.link
                .as_ref()
                .map(|link| link.bytes() + self.tile.as_ref().map_or(0, |tile| tile.bytes))
        }

        /// Let everything go — the slot, the light link, the bench's pool's light plane and the
        /// source, which no frame hands again — through the retirement worker, and wait until it
        /// has retired them.
        pub fn release(&mut self) {
            self.pipeline.release_gpu(&mut self.surface);
            if let Some(link) = self.link.take() {
                self.pipeline.retire_light(link);
            }
            if let Some(tile) = self.tile.take() {
                self.pipeline.retire_light_tile(tile);
            }
            self.trim();
            // The bench's pool holds light planes alone, charged as the slot's pool's are: fitted
            // to none, it hands them back to retire.
            let mut retired = Vec::new();
            let _ = self.pool.fit(
                &self.device,
                &spatial::PoolKey::of(std::iter::empty(), (0, 0), (0, 0)),
                &mut |_| Ok::<(), GpuFallback>(()),
                &mut |textures, bytes| retired.push((textures, bytes)),
            );
            for (textures, bytes) in retired {
                self.pipeline.retire_preview(Held::Pool(textures), bytes);
            }
            let figures = &self.pipeline.figures;
            luxforge_testbase::wait_until("the bench's retirements", || {
                figures
                    .retirement_pending
                    .load(std::sync::atomic::Ordering::Acquire)
                    == 0
            });
        }
    }

    /// `texels` of `texture` at its origin, `bytes` a texel, read back unpadded: the submission
    /// waited for.
    fn read(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        texture: &wgpu::Texture,
        (width, height): (u32, u32),
        bytes: u32,
    ) -> Result<Vec<u8>, GpuFallback> {
        let row = width * bytes;
        let padded =
            row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("luxforge.gpu_light.readback"),
            size: u64::from(padded) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("luxforge.gpu_light.read"),
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let index = queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        // The bench's pipelines retire through workers that poll this device too, and wgpu calls a
        // mapping's callback from whichever poll finds it ready: a worker's poll can take it up
        // and call it only after this wait returns. So an unmapped readback, or a wait the driver
        // times out on a loaded host, is waited again through the test base's one hang-bounded
        // wait, as the headless surface's readback is; only a lost device or a failed mapping
        // ends it.
        luxforge_testbase::try_wait_for("a bench readback's mapping", || {
            match device.poll(wgpu::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: None,
            }) {
                Ok(_) | Err(wgpu::PollError::Timeout) => {}
                Err(_) => return Some(Err(GpuFallback::DeviceLost)),
            }
            match receiver.try_recv() {
                Ok(Ok(())) => Some(Ok(())),
                Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(GpuFallback::DeviceLost))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            }
        })
        .map_err(|_| GpuFallback::DeviceLost)??;
        let mapped = readback.slice(..).get_mapped_range();
        let mut texels = Vec::with_capacity((row * height) as usize);
        for line in mapped.chunks_exact(padded as usize) {
            texels.extend_from_slice(&line[..row as usize]);
        }
        drop(mapped);
        readback.unmap();
        Ok(texels)
    }

    /// `rgba32float` texels' bytes as values.
    fn floats(bytes: &[u8]) -> Vec<[f32; 4]> {
        bytes
            .chunks_exact(16)
            .map(|texel| {
                std::array::from_fn(|channel| {
                    f32::from_le_bytes(
                        texel[channel * 4..channel * 4 + 4]
                            .try_into()
                            .expect("four bytes"),
                    )
                })
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "light_tests.rs"]
mod tests;
