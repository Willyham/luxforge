//! A drag's light held while it does not move (`docs/design/gpu-preview.md`, "The global
//! estimate"). A step reading a light draws over all it covers when the light changes, so a masked
//! slider or a brush before Dehaze would redraw the photograph every tick, though most masks cover
//! none of the few blocks the light is taken from.
//!
//! An incremental tick whose light is sampled ([`super::light::GpuLight::hold`]) therefore draws
//! with the light the slot holds, and computes the tick's own beside it: into the light plane, read
//! out, and the held one put back, in one submission. Both come back once the GPU has finished,
//! with nothing waiting for them, and a later tick compares them. Past [`LIGHT_HELD_WITHIN`] the
//! light moves: that tick and every later one of the drag draws with its own. While a comparison is
//! outstanding no other light is computed, so a drag computes at most one at a time.
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// How far a tick's light may lie from the held one, as a share of it in any channel, before the
/// drag draws with its own: with a sampled light's own distance from the exact one, at most 0.2%
/// on the photographs measured, inside it.
pub const LIGHT_HELD_WITHIN: f32 = 0.005;

/// One light in a buffer: a texel, padded to the row a texture copy takes.
const ROW: u64 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;

/// What a watch's two buffers take, charged with the link that holds it.
pub const WATCH_BYTES: u64 = 4 * ROW;

const PENDING: u8 = 0;
const MAPPED: u8 = 1;
const FAILED: u8 = 2;

enum Phase {
    Idle,
    /// Its copies are encoded, on an encoder not yet submitted.
    Encoded,
    /// Its copies are submitted and being read back.
    Reading(Arc<AtomicU8>),
}

/// One light link's held light beside the last one computed.
pub struct LightWatch {
    /// The two lights as the passes leave them, then their copy to be read back.
    lights: wgpu::Buffer,
    read: wgpu::Buffer,
    phase: Phase,
    /// The content keys of the held light and of the one computed beside it.
    compared: (u64, u64),
    /// Whether the drag's light has moved from the one held at its start.
    moved: bool,
}

/// What a tick does about its light.
#[derive(Debug, PartialEq, Eq)]
pub enum Held {
    /// It draws with the held light, computing none.
    Kept,
    /// It draws with the held light and computes its own beside it.
    Compare,
    /// The light moved: it draws with its own.
    Moved,
}

/// Whether light `now` lies further from `held` than [`LIGHT_HELD_WITHIN`] in any channel. A light
/// that is not a number has moved.
fn moved(held: [f32; 3], now: [f32; 3]) -> bool {
    held.iter()
        .zip(now)
        .any(|(held, now)| now.is_nan() || (now - held).abs() > LIGHT_HELD_WITHIN * held.abs())
}

impl LightWatch {
    /// A watch on `device`, its [`WATCH_BYTES`] charged by its caller first.
    pub fn create(device: &wgpu::Device) -> Self {
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 2 * ROW,
                usage,
                mapped_at_creation: false,
            })
        };
        Self {
            lights: buffer(
                "luxforge.gpu_light.watch",
                wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            ),
            read: buffer(
                "luxforge.gpu_light.watch_read",
                wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            ),
            phase: Phase::Idle,
            compared: (0, 0),
            moved: false,
        }
    }

    /// Forget that the light moved: another drag starts from the light the slot holds.
    pub fn restart(&mut self) {
        self.moved = false;
    }

    /// Its buffers, to retire.
    pub fn into_buffers(self) -> [wgpu::Buffer; 2] {
        [self.lights, self.read]
    }

    /// What a tick whose light's key is `key` does while the slot holds the light of key `held`,
    /// the last comparison taken up if it has come back.
    pub fn tick(&mut self, held: u64, key: u64) -> Held {
        if let Phase::Reading(answer) = &self.phase {
            match answer.load(Ordering::Acquire) {
                PENDING if !self.moved => return Held::Kept,
                PENDING => return Held::Moved,
                MAPPED => {
                    let [was, now] = self.lights_read();
                    self.read.unmap();
                    // A comparison with a light the slot no longer holds says nothing.
                    self.moved |= self.compared.0 == held && moved(was, now);
                }
                _ => self.moved = true,
            }
            self.phase = Phase::Idle;
        }
        if self.moved {
            Held::Moved
        } else if self.compared == (held, key) {
            Held::Kept
        } else {
            self.compared = (held, key);
            Held::Compare
        }
    }

    fn lights_read(&self) -> [[f32; 3]; 2] {
        let bytes = self.read.slice(..).get_mapped_range();
        [0, ROW as usize].map(|at| {
            [0, 4, 8].map(|channel| {
                let at = at + channel;
                f32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
            })
        })
    }

    /// Copy the light `plane` holds out, the held one, before the tick's own is written over it.
    pub fn save(&self, encoder: &mut wgpu::CommandEncoder, plane: &wgpu::Texture) {
        encoder.copy_texture_to_buffer(plane.as_image_copy(), self.row(0), TEXEL);
    }

    /// Copy the tick's own light out of `plane`, put the held one back in it, and copy both to be
    /// read back.
    pub fn restore(&mut self, encoder: &mut wgpu::CommandEncoder, plane: &wgpu::Texture) {
        encoder.copy_texture_to_buffer(plane.as_image_copy(), self.row(ROW), TEXEL);
        encoder.copy_buffer_to_texture(self.row(0), plane.as_image_copy(), TEXEL);
        encoder.copy_buffer_to_buffer(&self.lights, 0, &self.read, 0, 2 * ROW);
        self.phase = Phase::Encoded;
    }

    fn row(&self, offset: u64) -> wgpu::TexelCopyBufferInfo<'_> {
        wgpu::TexelCopyBufferInfo {
            buffer: &self.lights,
            layout: wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(ROW as u32),
                rows_per_image: Some(1),
            },
        }
    }

    /// Its copies' encoder was submitted: ask for them back. Nothing waits.
    pub fn submitted(&mut self) {
        if !matches!(self.phase, Phase::Encoded) {
            return;
        }
        let answer = Arc::new(AtomicU8::new(PENDING));
        let told = Arc::clone(&answer);
        self.read
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let state = if result.is_ok() { MAPPED } else { FAILED };
                told.store(state, Ordering::Release);
            });
        self.phase = Phase::Reading(answer);
    }
}

const TEXEL: wgpu::Extent3d = wgpu::Extent3d {
    width: 1,
    height: 1,
    depth_or_array_layers: 1,
};

#[cfg(test)]
mod tests {
    use super::{Held, LightWatch, TEXEL, moved};
    use luxforge_test_macros::slow;

    /// A light is held while every channel stays within a two-hundredth of it, and moves past
    /// that, from zero, or when it is no number.
    #[test]
    fn a_light_moves_past_its_share_of_the_held_one() {
        let held = [0.8, 0.9, 1.0];
        assert!(!moved(held, held));
        assert!(!moved(held, [0.803, 0.896, 1.0]));
        assert!(moved(held, [0.8, 0.9, 1.006]));
        assert!(moved([0.0, 0.9, 1.0], [1.0e-6, 0.9, 1.0]));
        assert!(!moved([0.0; 3], [0.0; 3]));
        assert!(moved(held, [f32::NAN, 0.9, 1.0]));
    }

    /// A tick computing its light beside the held one leaves the held one in the plane, computes
    /// no other until the two come back, and keeps to the held light where they lie near and to
    /// its own from the first that does not, until another drag starts.
    #[test]
    #[slow]
    fn a_watch_keeps_the_held_light_until_one_moves() {
        let test = "a_watch_keeps_the_held_light_until_one_moves";
        let Some((device, queue)) = super::super::tests::headless(test) else {
            return;
        };
        let plane = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("a light plane"),
            size: TEXEL,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let write = |light: [f32; 4]| {
            let bytes: Vec<u8> = light.iter().flat_map(|value| value.to_le_bytes()).collect();
            queue.write_texture(
                plane.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(16),
                    rows_per_image: Some(1),
                },
                TEXEL,
            );
        };
        let mut watch = LightWatch::create(&device);
        // One tick's light `now` computed beside the held one, as a light link's passes do, the
        // submissions apart since a queue's writes come before the encoder's copies.
        let compare = |watch: &mut LightWatch, now: [f32; 4]| {
            let mut encoder = device.create_command_encoder(&Default::default());
            watch.save(&mut encoder, &plane);
            queue.submit([encoder.finish()]);
            write(now);
            let mut encoder = device.create_command_encoder(&Default::default());
            watch.restore(&mut encoder, &plane);
            queue.submit([encoder.finish()]);
            watch.submitted();
        };
        let finished = || {
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("the device");
        };
        write([0.8, 0.9, 1.0, 1.0]);
        assert_eq!(watch.tick(1, 2), Held::Compare);
        compare(&mut watch, [0.801, 0.9, 1.0, 1.0]);
        assert_eq!(watch.tick(1, 3), Held::Kept, "a comparison is outstanding");
        finished();
        assert_eq!(watch.tick(1, 2), Held::Kept, "the light just compared");
        assert_eq!(watch.tick(1, 3), Held::Compare);
        compare(&mut watch, [0.7, 0.9, 1.0, 1.0]);
        finished();
        assert_eq!(watch.tick(1, 4), Held::Moved);
        assert_eq!(watch.tick(4, 5), Held::Moved, "and it stays so");
        watch.restart();
        // The plane still holds the first light: nothing the ticks computed was left in it.
        assert_eq!(watch.tick(1, 6), Held::Compare);
        compare(&mut watch, [0.8, 0.9, 1.0, 1.0]);
        finished();
        assert_eq!(
            watch.tick(1, 7),
            Held::Compare,
            "the held light is unchanged"
        );
    }
}
