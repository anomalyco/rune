//! Active soft-trim expiration, warm-cap policy, high-slot compaction for [`Layers::spare`],
//! and CPU-heap breakdown gauges for [`Layers`] and [`rune_staging::Staging`].

use super::super::*;

/// Warm spare layer target byte cap during periodic active soft trims (`Renderer::trim_unused`)
/// at 4 B/px SDR (`1 MiB`); scaled by bytes-per-pixel via [`warm_spare_bytes`] (`2 MiB` at 8 B/px HDR).
pub const WARM_SPARE_BYTES: u64 = 1024 * 1024;

/// Maximum warm spare layer targets kept during periodic active soft trims
/// (`Renderer::trim_unused`), allowing `LayerSlabs` to shrink back to `INITIAL_CAPACITY`.
pub const WARM_SPARE_TARGETS: usize = 4;

/// Drawn frames an unused spare layer target stays warm before frame-cadence expiry or a periodic
/// active soft trim (`Renderer::trim_unused`) evicts it (`120` frames ≈ `0.73 s` at `165 Hz`,
/// `2.0 s` at `60 Hz`).
pub const SPARE_TRIM_GRACE_FRAMES: u64 = 120;

/// Rust-heap breakdown gauge tracking CPU-side [`Layers`] plan/target/bind-group/hazard vectors
/// (strictly separate from `GpuLogical` texture/slab residency).
pub static LAYERS_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.layers_cpu");

/// Rust-heap breakdown gauge tracking CPU-side [`rune_staging::Staging`] ring bookkeeping
/// containers (strictly separate from `GpuLogical` staging buffer residency).
pub static STAGING_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.staging_cpu");

/// Scales [`WARM_SPARE_BYTES`] proportionally to `bpp` (`1 MiB` at 4 B/px SDR, `2 MiB` at 8 B/px HDR).
#[inline]
pub const fn warm_spare_bytes(bpp: u64) -> u64 {
    (WARM_SPARE_BYTES / 4).saturating_mul(bpp)
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn target_cpu_heap_bytes(t: &Target) -> usize {
    vec_cap_bytes(&t.images)
        .saturating_add(vec_cap_bytes(&t.glyphs))
        .saturating_add(vec_cap_bytes(&t.bound_images))
        .saturating_add(vec_cap_bytes(&t.bound_glyphs))
        .saturating_add(vec_cap_bytes(&t.needed_images))
        .saturating_add(vec_cap_bytes(&t.needed_glyphs))
        .saturating_add(vec_cap_bytes(&t.cached_images))
}

impl Layers {
    /// Evicts spare layer targets untouched for at least `grace_frames` drawn frames
    /// (`stamp.saturating_sub(t.last_used) >= grace_frames`), returning the number evicted.
    /// Keeps younger `< grace_frames` spares warm for active animation burst reuse while
    /// reclaiming stale post-transition spares on frame cadence instead of waiting for `30 s`
    /// `RestEffect::TrimUnused`.
    pub fn expire_aged_spares(&mut self, stamp: u64, grace_frames: u64) -> usize {
        let before = self.spare.len();
        self.spare
            .retain(|t| stamp.saturating_sub(t.last_used) < grace_frames);
        before - self.spare.len()
    }

    /// Evicts spare layer targets untouched for at least `grace_frames` drawn frames
    /// (`stamp.saturating_sub(t.last_used) >= grace_frames`) or individually exceeding `max_bytes`,
    /// then evicts remaining spares least-recently-used first (breaking ties by highest slab slot
    /// index so surviving warm spares stay densely packed near slot 0) until `spare.len() <=
    /// max_targets` and total spare bytes `<= max_bytes`.
    pub fn trim_spare_aged(
        &mut self,
        stamp: u64,
        grace_frames: u64,
        max_targets: usize,
        max_bytes: u64,
    ) {
        // One pass: drop aged or oversized spares and total the survivors' bytes.
        let mut bytes: u64 = 0;
        self.spare.retain(|t| {
            if stamp.saturating_sub(t.last_used) >= grace_frames {
                return false;
            }
            let b = Renderer::target_bytes(t);
            let keep = b <= max_bytes;
            if keep {
                bytes += b;
            }
            keep
        });
        while bytes > max_bytes || self.spare.len() > max_targets {
            let oldest = self
                .spare
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
                .expect("non-empty spare pool while over cap")
                .0;
            bytes -= Renderer::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    /// Reassigns any parked spare target holding a high slab slot into a strictly lower free slot
    /// when `LayerSlabs` exceeds `INITIAL_CAPACITY`, returning `true` if any spare moved (with its
    /// `slab_gen` invalidated so `rebind_stale_slab_targets` refreshes its `base` bind group).
    pub(crate) fn compact_spare_slots(&mut self) -> bool {
        if self.spare.is_empty() || !self.slabs.capacity_exceeds_initial() {
            return false;
        }
        let stale_gen = self.slabs.generation().wrapping_sub(1);
        let mut moved = false;
        for t in &mut self.spare {
            if self.slabs.try_lower_slot(&mut t.slab_slot) {
                t.slab_gen = stale_gen;
                moved = true;
            }
        }
        moved
    }

    /// Approximate Rust CPU-heap bytes owned by [`Layers`] planning, target, bind-group, and
    /// hazard vectors. Strictly excludes GPU textures and GPU slab buffers (`GpuLogical`).
    pub fn cpu_heap_bytes(&self) -> usize {
        let mut bytes = vec_cap_bytes(&self.plan)
            .saturating_add(vec_cap_bytes(&self.planner.dispositions))
            .saturating_add(vec_cap_bytes(&self.planner.moves))
            .saturating_add(vec_cap_bytes(&self.targets))
            .saturating_add(vec_cap_bytes(&self.retained))
            .saturating_add(vec_cap_bytes(&self.spare))
            .saturating_add(vec_cap_bytes(&self.stack))
            .saturating_add(vec_cap_bytes(&self.pipelines))
            .saturating_add(vec_cap_bytes(&self.blend_pipelines))
            .saturating_add(vec_cap_bytes(&self.inline_cutouts))
            .saturating_add(vec_cap_bytes(&self.pending_shaders))
            .saturating_add(vec_cap_bytes(&self.pending_masks))
            .saturating_add(vec_cap_bytes(&self.pending_motion_blurs))
            .saturating_add(vec_cap_bytes(&self.pending_scroll_fade_blurs))
            .saturating_add(vec_cap_bytes(&self.pending_drop_shadows))
            .saturating_add(vec_cap_bytes(&self.pending_backdrop_filters))
            .saturating_add(vec_cap_bytes(&self.explicit_formats))
            .saturating_add(vec_cap_bytes(&self.top_scopes))
            .saturating_add(vec_cap_bytes(&self.hazards.entries))
            .saturating_add(vec_cap_bytes(&self.hazards.scopes))
            .saturating_add(vec_cap_bytes(&self.tiled.active))
            .saturating_add(vec_cap_bytes(&self.tiled.retained))
            .saturating_add(vec_cap_bytes(&self.tiled.by_layer));
        for al in &self.tiled.active {
            bytes = bytes.saturating_add(vec_cap_bytes(&al.tiles));
            for tile in &al.tiles {
                bytes = bytes.saturating_add(target_cpu_heap_bytes(&tile.target));
            }
        }
        for t in self
            .targets
            .iter()
            .flatten()
            .chain(&self.retained)
            .chain(&self.spare)
            .chain(self.tiled.retained.iter().map(|rt| &rt.target))
        {
            bytes = bytes.saturating_add(target_cpu_heap_bytes(t));
        }
        bytes
    }
}

impl Renderer {
    /// Syncs `rune.render.layers_cpu` and `rune.render.staging_cpu` CPU-heap breakdown gauges
    /// (no-op when `procwatch::gauges_enabled()` is false).
    #[inline]
    pub fn sync_layers_and_staging_gauges(&self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        LAYERS_CPU_GAUGE.set(self.layers.cpu_heap_bytes());
        let staging_cpu = self
            .uploads
            .staging
            .as_ref()
            .map_or(0, rune_staging::Staging::cpu_heap_bytes)
            .saturating_add(
                self.uploads
                    .frame_writes
                    .as_ref()
                    .map_or(0, rune_staging::Staging::cpu_heap_bytes),
            );
        STAGING_CPU_GAUGE.set(staging_cpu);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_gauges_are_heap_kind_and_track_layers_vectors() {
        assert_eq!(LAYERS_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
        assert_eq!(STAGING_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
        let mut layers = Layers::default();
        assert_eq!(layers.cpu_heap_bytes(), 0);
        assert_eq!(layers.expire_aged_spares(200, SPARE_TRIM_GRACE_FRAMES), 0);

        layers.plan.reserve(32);
        layers.top_scopes.reserve(64);
        layers.hazards.scopes.reserve(16);
        let min_expected = layers.plan.capacity() * std::mem::size_of::<Layer>()
            + (layers.top_scopes.capacity() + layers.hazards.scopes.capacity())
                * std::mem::size_of::<(u32, u32)>();
        assert!(layers.cpu_heap_bytes() >= min_expected);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn test_device_and_queue() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        if let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            && let Ok(pair) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        {
            return Some(pair);
        }
        #[cfg(feature = "test-gpu-noop")]
        {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = wgpu::Backends::NOOP;
            descriptor.backend_options.noop.enable = true;
            let instance = wgpu::Instance::new(descriptor);
            let adapter = pollster::block_on(
                instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
            )
            .ok()?;
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
        }
        #[cfg(not(feature = "test-gpu-noop"))]
        {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn expire_aged_spares_keeps_young_spares_and_evicts_at_120_frame_grace() {
        use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};
        use bytemuck::Zeroable;

        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let mut renderer = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let rect = Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            fill: [0.2, 0.5, 0.8, 1.0],
            params: [0.0, KIND_RECT, 0.0, 0.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        };
        let isolated = [
            Instance::begin_layer(
                [0.0, 0.0, 24.0, 24.0],
                NO_CLIP,
                LayerSpec {
                    opacity: 0.5,
                    ..Default::default()
                },
            ),
            rect,
            Instance::end_layer(),
        ];

        // Draw one isolated group at stamp 1, then close it at stamp 2 so its target parks in spare.
        renderer.prepare_layers(&device, &queue, &isolated, (128, 64));
        renderer.prepare_layers(&device, &queue, &[], (128, 64));
        assert_eq!(renderer.spare_layers(), 1);
        let parked_stamp = renderer.layers.spare[0].last_used;
        assert_eq!(parked_stamp, 1);

        // Age 119 (< 120): expire_aged_spares keeps the warm spare intact.
        assert_eq!(
            renderer.layers.expire_aged_spares(
                parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1,
                SPARE_TRIM_GRACE_FRAMES
            ),
            0,
        );
        assert_eq!(renderer.spare_layers(), 1);

        // Frame-cadence expiry via prepare_layers keeps the spare through age 119 and evicts it on
        // the first `(stamp & 15) == 0` frame at age >= 120 without calling `trim_unused`.
        while renderer.layers.frame_stamp < parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1 {
            renderer.prepare_layers(&device, &queue, &[], (128, 64));
        }
        assert_eq!(
            renderer.spare_layers(),
            1,
            "spare below 120 frames stays warm"
        );

        // Advance until the first `(stamp & 15) == 0` frame at age >= 120 (at most 16 frames).
        for _ in 0..16 {
            renderer.prepare_layers(&device, &queue, &[], (128, 64));
            if renderer.spare_layers() == 0 {
                break;
            }
        }
        assert_eq!(
            renderer.spare_layers(),
            0,
            "aged spare must evict on frame cadence"
        );
        assert_eq!(renderer.layers.slabs.buffer_bytes(), (0, 0));

        assert!(
            renderer
                .uploads
                .staging
                .as_ref()
                .is_some_and(|s| s.cpu_heap_bytes() > 0),
        );
        renderer.sync_layers_and_staging_gauges();
    }
}
