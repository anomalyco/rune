//! Active soft-trim expiration, warm-cap policy, high-slot compaction for [`Layers::spare`],
//! and per-renderer CPU-heap breakdown leases for [`Layers`] and [`rune_staging::Staging`].

use super::super::*;

/// Warm spare layer target byte cap during periodic active soft trims (`Renderer::trim_unused`)
/// at 4 B/px SDR (`1 MiB`); scaled by bytes-per-pixel via [`warm_spare_bytes`] (`2 MiB` at 8 B/px HDR).
pub const WARM_SPARE_BYTES: u64 = 1024 * 1024;

/// Maximum warm spare layer targets kept during periodic active soft trims
/// (`Renderer::trim_unused`), allowing `LayerSlabs` to shrink back to `INITIAL_CAPACITY`.
pub const WARM_SPARE_TARGETS: usize = 4;

/// Tighter warm spare target cap kept on integrated GPUs (`SparePolicy::INTEGRATED_GPU`) during
/// explicit post-close cold trims (`Renderer::trim_spare_to_warm`).
pub const IGPU_WARM_SPARE_TARGETS: usize = 2;

/// Drawn frames an unused spare layer target stays warm before frame-cadence expiry or a periodic
/// active soft trim (`Renderer::trim_unused`) evicts it (`120` frames ≈ `0.73 s` at `165 Hz`,
/// `2.0 s` at `60 Hz`; frame-cadence sweep on `(stamp & 15) == 0` reclaims within `120–135` frames).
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

    /// Evicts spare layer targets beyond `keep_targets` once they have stayed unused for at least
    /// `grace_frames` drawn frames (`stamp.saturating_sub(t.last_used) >= grace_frames`), dropping
    /// least-recently-used targets first (breaking ties by highest slab slot so surviving warm
    /// spares stay packed near slot 0). Returns the number evicted.
    pub fn expire_excess_spares(
        &mut self,
        stamp: u64,
        grace_frames: u64,
        keep_targets: usize,
    ) -> usize {
        let mut evicted = 0;
        while self.spare.len() > keep_targets {
            let Some((oldest, _)) = self
                .spare
                .iter()
                .enumerate()
                .filter(|(_, t)| stamp.saturating_sub(t.last_used) >= grace_frames)
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
            else {
                break;
            };
            self.spare.swap_remove(oldest);
            evicted += 1;
        }
        evicted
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

    /// Immediately evicts spare layer targets individually exceeding `max_bytes` and then drops
    /// least-recently-used spares (breaking ties by highest slab slot index) until
    /// `spare.len() <= max_targets` and total spare bytes `<= max_bytes`, without waiting for
    /// `SPARE_TRIM_GRACE_FRAMES`.
    pub fn trim_spare_to(&mut self, max_targets: usize, max_bytes: u64) {
        let mut bytes: u64 = 0;
        self.spare.retain(|t| {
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
            .saturating_add(vec_cap_bytes(&self.tiled.by_layer))
            .saturating_add(self.blur_atlas.scratch.heap_bytes());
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

    /// Syncs this renderer's per-owner `rune.render.layers_cpu` lease.
    #[inline]
    pub fn sync_cpu_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.cpu_heap_bytes();
            self.layers_cpu_gauge.set(bytes);
        }
    }
}

impl Renderer {
    /// Sweeps aged spares (`>= SPARE_TRIM_GRACE_FRAMES`) on `(stamp & 15) == 0` cadence, trims
    /// integrated-GPU spares exceeding `WARM_SPARE_TARGETS` once they pass
    /// `excess_trim_grace_frames`, compacts any surviving high-slot spares, and clears empty
    /// `LayerSlabs`. Returns `true` when at least one spare was evicted.
    pub(crate) fn maybe_expire_aged_spares(&mut self, device: &wgpu::Device) -> bool {
        let stamp = self.layers.frame_stamp;
        if self.layers.spare.is_empty() {
            return false;
        }
        let sweep_due = (stamp & 15) == 0;
        let mut evicted = if sweep_due {
            self.layers
                .expire_aged_spares(stamp, self.layers.spare_policy.trim_grace_frames)
        } else {
            0
        };
        if let Some(excess_grace) = self.layers.spare_policy.excess_trim_grace_frames
            && self.layers.spare.len() > WARM_SPARE_TARGETS
        {
            evicted += self
                .layers
                .expire_excess_spares(stamp, excess_grace, WARM_SPARE_TARGETS);
        }
        if (sweep_due || evicted > 0) && self.layers.compact_spare_slots() {
            self.rebind_stale_slab_targets(device);
        }
        if evicted > 0 && !self.layers.has_any_targets() {
            self.layers.slabs.clear();
        }
        evicted > 0
    }

    /// Advances retained/spare age on kept-layer and pose-only frames, running the same
    /// `(stamp & 15) == 0` spare-expiry sweep and resyncing CPU leases when spares evict.
    pub(crate) fn tick_retained_age_and_expire_spares(&mut self, device: &wgpu::Device) {
        self.layers.tick_retained_age();
        if self.maybe_expire_aged_spares(device) {
            self.sync_layers_and_staging_gauges();
        }
    }

    /// Post-close cold trim (`Tx::request_cold_trim`): immediately trims parked `Layers::spare`
    /// targets down to the warm floor (`<= 1 MiB` SDR / `<= 2 MiB` HDR, `<= 4` targets on discrete
    /// GPUs or `<= 2` targets on integrated GPUs) without waiting for `SPARE_TRIM_GRACE_FRAMES` or
    /// `REST_AFTER`, compacts surviving slab slots, and updates layer/staging CPU gauges.
    pub fn trim_spare_to_warm(&mut self) {
        let bpp = self.layer_format().block_copy_size(None).map_or(4, u64::from);
        let max_targets = if self.layers.spare_policy == SparePolicy::INTEGRATED_GPU {
            IGPU_WARM_SPARE_TARGETS
        } else {
            WARM_SPARE_TARGETS
        };
        let max_bytes = warm_spare_bytes(bpp);
        self.layers.trim_spare_to(max_targets, max_bytes);
        self.trim_layer_slabs();
        self.layers.forget_descriptors();
        self.sync_layers_and_staging_gauges();
    }

    /// Syncs this renderer's per-owner `rune.render.staging_cpu` lease from `&self`.
    #[inline]
    pub fn sync_staging_cpu_gauge(&self) {
        if !procwatch::gauges_enabled() {
            return;
        }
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
        self.layers
            .staging_cpu_gauge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set(staging_cpu);
    }

    /// Syncs per-renderer `rune.render.layers_cpu` and `rune.render.staging_cpu` CPU-heap
    /// breakdown leases (no-op when `procwatch::gauges_enabled()` is false).
    #[inline]
    pub fn sync_layers_and_staging_gauges(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        self.layers.sync_cpu_gauge();
        self.sync_staging_cpu_gauge();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_gauges_are_heap_kind_and_per_owner_leases_sum_and_release_on_drop() {
        assert_eq!(LAYERS_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
        assert_eq!(STAGING_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);
        let mut a = Layers::default();
        let mut b = Layers::default();
        assert_eq!(a.cpu_heap_bytes(), 0);
        assert_eq!(a.expire_aged_spares(200, SPARE_TRIM_GRACE_FRAMES), 0);

        a.plan.reserve(32);
        a.top_scopes.reserve(64);
        a.hazards.scopes.reserve(16);
        b.plan.reserve(16);
        let min_a = a.plan.capacity() * std::mem::size_of::<Layer>()
            + (a.top_scopes.capacity() + a.hazards.scopes.capacity())
                * std::mem::size_of::<(u32, u32)>();
        assert!(a.cpu_heap_bytes() >= min_a);

        a.sync_cpu_gauge();
        b.sync_cpu_gauge();
        if procwatch::gauges_enabled() {
            let leased_a = a.layers_cpu_gauge.bytes();
            let leased_b = b.layers_cpu_gauge.bytes();
            assert_eq!(leased_a, a.cpu_heap_bytes());
            assert_eq!(leased_b, b.cpu_heap_bytes());
            assert!(LAYERS_CPU_GAUGE.get() >= (leased_a + leased_b) as i64);
            drop(a);
            assert!(LAYERS_CPU_GAUGE.get() >= leased_b as i64);
        }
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
    fn expire_aged_spares_runs_on_prepare_and_kept_layer_cadence() {
        use bytemuck::Zeroable;

        use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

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

        // 1. Full prepare_layers cadence keeps spares < 120 frames and evicts within 120-135.
        renderer.prepare_layers(&device, &queue, &isolated, (128, 64));
        renderer.prepare_layers(&device, &queue, &[], (128, 64));
        assert_eq!(renderer.spare_layers(), 1);
        let parked_stamp = renderer.layers.spare[0].last_used;
        assert_eq!(parked_stamp, 1);
        assert_eq!(
            renderer.layers.expire_aged_spares(
                parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1,
                SPARE_TRIM_GRACE_FRAMES,
            ),
            0,
        );
        while renderer.layers.frame_stamp < parked_stamp + SPARE_TRIM_GRACE_FRAMES - 1 {
            renderer.prepare_layers(&device, &queue, &[], (128, 64));
        }
        assert_eq!(renderer.spare_layers(), 1, "spare < 120 frames stays warm");
        for _ in 0..16 {
            renderer.prepare_layers(&device, &queue, &[], (128, 64));
            if renderer.spare_layers() == 0 {
                break;
            }
        }
        assert_eq!(renderer.spare_layers(), 0);
        assert_eq!(renderer.layers.slabs.buffer_bytes(), (0, 0));

        // 2. Kept-layer / pose-only tick cadence also expires spares without full prepare_layers.
        renderer.prepare_layers(&device, &queue, &isolated, (128, 64));
        renderer.prepare_layers(&device, &queue, &[], (128, 64));
        assert_eq!(renderer.spare_layers(), 1);
        let parked2 = renderer.layers.spare[0].last_used;
        while renderer.layers.frame_stamp < parked2 + SPARE_TRIM_GRACE_FRAMES - 1 {
            renderer.tick_retained_age_and_expire_spares(&device);
        }
        assert_eq!(renderer.spare_layers(), 1);
        for _ in 0..16 {
            renderer.tick_retained_age_and_expire_spares(&device);
            if renderer.spare_layers() == 0 {
                break;
            }
        }
        assert_eq!(
            renderer.spare_layers(),
            0,
            "kept/pose cadence must evict aged spares"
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

    #[test]
    fn spare_policy_selects_tight_igpu_caps_and_standard_defaults() {
        let igpu = SparePolicy::for_device_type(wgpu::DeviceType::IntegratedGpu);
        assert_eq!(igpu, SparePolicy::INTEGRATED_GPU);
        assert_eq!(igpu.max_targets, IGPU_MAX_SPARE_TARGETS);
        assert_eq!(igpu.max_bytes_for_bpp(4), 2 * 1024 * 1024);
        assert_eq!(igpu.max_bytes_for_bpp(8), 4 * 1024 * 1024);
        assert_eq!(igpu.excess_trim_grace_frames, Some(IGPU_EXCESS_SPARE_GRACE_FRAMES));

        for dt in [
            wgpu::DeviceType::DiscreteGpu,
            wgpu::DeviceType::VirtualGpu,
            wgpu::DeviceType::Cpu,
            wgpu::DeviceType::Other,
        ] {
            let std = SparePolicy::for_device_type(dt);
            assert_eq!(std, SparePolicy::STANDARD);
            assert_eq!(std.max_targets, MAX_SPARE_TARGETS);
            assert_eq!(std.max_bytes_for_bpp(4), spare_bytes_for_bpp(4));
            assert_eq!(std.max_bytes_for_bpp(8), spare_bytes_for_bpp(8));
            assert_eq!(std.excess_trim_grace_frames, None);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn igpu_spare_pool_caps_targets_and_bytes_and_trims_excess_after_grace_frames() {
        use bytemuck::Zeroable;

        use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let mut renderer = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        renderer.layers.spare_policy = SparePolicy::INTEGRATED_GPU;

        let mk_group = |x: f32, y: f32, w: f32, h: f32| -> [Instance; 3] {
            let rect = Instance {
                rect: [x, y, w, h],
                fill: [0.2, 0.5, 0.8, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            };
            [
                Instance::begin_layer(
                    [x, y, w, h],
                    NO_CLIP,
                    LayerSpec {
                        opacity: 0.5,
                        ..Default::default()
                    },
                ),
                rect,
                Instance::end_layer(),
            ]
        };

        // 1. Burst of 19 isolated layers dropping to 0 immediately caps spares at 6 (not 19!).
        let burst: Vec<Instance> = (0..19)
            .flat_map(|i| mk_group((i as f32) * 28.0, 0.0, 24.0, 24.0))
            .collect();
        renderer.prepare_layers(&device, &queue, &burst, (600, 64));
        renderer.prepare_layers(&device, &queue, &[], (600, 64));
        assert_eq!(
            renderer.spare_layers(),
            IGPU_MAX_SPARE_TARGETS,
            "iGPU spare pool must cap 19 closed layers to 6 targets immediately",
        );
        let parked_stamp = renderer.layers.spare[0].last_used;

        // 2. For the first 15 drawn frames (age < 16), all 6 spares remain warm.
        while renderer.layers.frame_stamp < parked_stamp + IGPU_EXCESS_SPARE_GRACE_FRAMES - 1 {
            renderer.prepare_layers(&device, &queue, &[], (600, 64));
        }
        assert_eq!(
            renderer.spare_layers(),
            IGPU_MAX_SPARE_TARGETS,
            "spares younger than 16 drawn frames stay warm",
        );

        // 3. On the 16th drawn frame (age == 16), excess spares above WARM_SPARE_TARGETS (4) trim promptly.
        renderer.prepare_layers(&device, &queue, &[], (600, 64));
        assert_eq!(
            renderer.spare_layers(),
            WARM_SPARE_TARGETS,
            "iGPU excess spares above 4 must trim after 16 drawn frames",
        );

        // 4. Kept-layer / pose-only tick cadence also trims excess iGPU spares after 16 drawn frames.
        renderer.prepare_layers(&device, &queue, &burst, (600, 64));
        renderer.prepare_layers(&device, &queue, &[], (600, 64));
        assert_eq!(renderer.spare_layers(), IGPU_MAX_SPARE_TARGETS);
        let parked2 = renderer.layers.spare[0].last_used;
        while renderer.layers.frame_stamp < parked2 + IGPU_EXCESS_SPARE_GRACE_FRAMES - 1 {
            renderer.tick_retained_age_and_expire_spares(&device);
        }
        assert_eq!(renderer.spare_layers(), IGPU_MAX_SPARE_TARGETS);
        renderer.tick_retained_age_and_expire_spares(&device);
        assert_eq!(
            renderer.spare_layers(),
            WARM_SPARE_TARGETS,
            "kept/pose cadence must also trim iGPU excess spares after 16 drawn frames",
        );

        // 5. Byte cap on iGPU SDR (4 B/px): 6 x 500x240 rects (+1 px pad -> 502x242 -> exact
        //    512x256 64-px bucket = 512 KiB each = 3 MiB total) trims to <= 2 MiB (4 targets).
        let mut renderer2 = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        renderer2.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
        let medium: Vec<Instance> = (0..6)
            .flat_map(|i| {
                mk_group(
                    (i % 3) as f32 * 512.0 + 4.0,
                    (i / 3) as f32 * 256.0 + 4.0,
                    500.0,
                    240.0,
                )
            })
            .collect();
        renderer2.prepare_layers(&device, &queue, &medium, (2048, 512));
        renderer2.prepare_layers(&device, &queue, &[], (2048, 512));
        assert_eq!(renderer2.spare_layers(), 4);
        assert_eq!(
            Renderer::target_bytes(&renderer2.layers.spare[0]),
            512 * 256 * 4,
            "500x240 rect + 1 px AA pad must land in the 512x256 (512 KiB) bucket",
        );
        let spare_bytes: u64 = renderer2
            .layers
            .spare
            .iter()
            .map(Renderer::target_bytes)
            .sum();
        assert_eq!(
            spare_bytes,
            SparePolicy::INTEGRATED_GPU.max_bytes_for_bpp(4),
            "iGPU SDR spare pool must cap 3 MiB down to exact 2 MiB (4 x 512 KiB)",
        );
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn trim_spare_to_warm_enforces_discrete_and_igpu_floors_immediately() {
        use bytemuck::Zeroable;

        use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let mk_group = |x: f32, y: f32, w: f32, h: f32| -> [Instance; 3] {
            let rect = Instance {
                rect: [x, y, w, h],
                fill: [0.2, 0.5, 0.8, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            };
            [
                Instance::begin_layer(
                    [x, y, w, h],
                    NO_CLIP,
                    LayerSpec {
                        opacity: 0.5,
                        ..Default::default()
                    },
                ),
                rect,
                Instance::end_layer(),
            ]
        };

        // 1. Discrete GPU policy: 6 parked small spares trim immediately to WARM_SPARE_TARGETS (4).
        let mut discrete = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        discrete.layers.spare_policy = SparePolicy::STANDARD;
        let six_small: Vec<Instance> = (0..6)
            .flat_map(|i| mk_group(i as f32 * 140.0 + 4.0, 4.0, 120.0, 60.0))
            .collect();
        discrete.prepare_layers(&device, &queue, &six_small, (1024, 128));
        discrete.prepare_layers(&device, &queue, &[], (1024, 128));
        assert_eq!(discrete.spare_layers(), 6);
        discrete.trim_spare_to_warm();
        assert_eq!(
            discrete.spare_layers(),
            WARM_SPARE_TARGETS,
            "discrete trim_spare_to_warm must trim immediately to WARM_SPARE_TARGETS",
        );

        // 2. Integrated GPU policy: 6 small spares trim immediately to IGPU_WARM_SPARE_TARGETS (2).
        let mut igpu = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        igpu.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
        igpu.prepare_layers(&device, &queue, &six_small, (1024, 128));
        igpu.prepare_layers(&device, &queue, &[], (1024, 128));
        assert_eq!(igpu.spare_layers(), 6);
        igpu.trim_spare_to_warm();
        assert_eq!(
            igpu.spare_layers(),
            IGPU_WARM_SPARE_TARGETS,
            "iGPU trim_spare_to_warm must trim immediately to <= 2 targets",
        );

        // 3. Integrated GPU SDR byte cap: 4 x 512 KiB spares (2 MiB) trim to <= 1 MiB / <= 2 targets.
        let mut igpu_bytes = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        igpu_bytes.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
        let four_med: Vec<Instance> = (0..4)
            .flat_map(|i| {
                mk_group(
                    (i % 2) as f32 * 512.0 + 4.0,
                    (i / 2) as f32 * 256.0 + 4.0,
                    500.0,
                    240.0,
                )
            })
            .collect();
        igpu_bytes.prepare_layers(&device, &queue, &four_med, (1024, 512));
        igpu_bytes.prepare_layers(&device, &queue, &[], (1024, 512));
        assert_eq!(igpu_bytes.spare_layers(), 4);
        igpu_bytes.trim_spare_to_warm();
        let bytes_after: u64 = igpu_bytes
            .layers
            .spare
            .iter()
            .map(Renderer::target_bytes)
            .sum();
        assert!(igpu_bytes.spare_layers() <= IGPU_WARM_SPARE_TARGETS);
        assert!(
            bytes_after <= warm_spare_bytes(4),
            "iGPU SDR trim_spare_to_warm must cap spares at <= 1 MiB (got {bytes_after})",
        );
    }

    #[test]
    fn mobile_tbdr_policy_selects_mobile_hardware_gpus_and_preserves_desktop_igpu_cap() {
        let info = |backend, device_type, vendor, name: &str| wgpu::AdapterInfo {
            name: name.into(),
            vendor,
            ..wgpu::AdapterInfo::new(device_type, backend)
        };

        let adreno = info(
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::IntegratedGpu,
            rune_gpu::present_policy::QUALCOMM_VENDOR_ID,
            "Adreno (TM) 740",
        );
        let mali_gles = info(
            wgpu::Backend::Gl,
            wgpu::DeviceType::Other,
            rune_gpu::present_policy::ARM_VENDOR_ID,
            "Mali-G715",
        );
        let apple_a = info(
            wgpu::Backend::Metal,
            wgpu::DeviceType::IntegratedGpu,
            0x106B,
            "Apple A18 Pro",
        );
        let swiftshader = info(
            wgpu::Backend::Vulkan,
            wgpu::DeviceType::Cpu,
            0x1AE0,
            "SwiftShader Device (LLVM 16.0.0)",
        );
        let desktop_intel = info(
            wgpu::Backend::Dx12,
            wgpu::DeviceType::IntegratedGpu,
            rune_gpu::present_policy::INTEL_VENDOR_ID,
            "Intel(R) Iris(R) Xe Graphics",
        );
        let desktop_adreno = info(
            wgpu::Backend::Dx12,
            wgpu::DeviceType::IntegratedGpu,
            rune_gpu::present_policy::QUALCOMM_VENDOR_ID,
            "Qualcomm(R) Adreno(TM) X1-85 GPU",
        );

        for mobile_hw in [&adreno, &mali_gles, &apple_a] {
            let p = SparePolicy::for_adapter_info_for_target(mobile_hw, true);
            assert_eq!(p, SparePolicy::MOBILE_TBDR, "mobile hardware {}", mobile_hw.name);
            assert_eq!(p.max_targets, MOBILE_TBDR_MAX_SPARE_TARGETS);
            assert_eq!(p.max_bytes_for_bpp(4), 16 * 1024 * 1024);
            assert_eq!(p.max_bytes_for_bpp(8), 32 * 1024 * 1024);
            assert_eq!(p.trim_grace_frames, MOBILE_TBDR_SPARE_GRACE_FRAMES);
            assert_eq!(p.excess_trim_grace_frames, None);
        }
        assert_eq!(
            SparePolicy::for_adapter_info_for_target(&swiftshader, true),
            SparePolicy::STANDARD,
            "mobile software CPU adapter must not take MOBILE_TBDR",
        );
        for desktop_igpu in [&desktop_intel, &desktop_adreno] {
            let p = SparePolicy::for_adapter_info_for_target(desktop_igpu, false);
            assert_eq!(p, SparePolicy::INTEGRATED_GPU);
            assert_eq!(p.max_bytes_for_bpp(4), 2 * 1024 * 1024);
        }
        for desktop_apple in [
            info(wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu, 0x106B, "Apple M4"),
            info(wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu, 0, "Apple M4"),
        ] {
            assert_eq!(SparePolicy::for_adapter_info_for_target(&desktop_apple, false), SparePolicy::STANDARD);
        }
        for intel_metal in [
            info(wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu, rune_gpu::present_policy::INTEL_VENDOR_ID, "Intel(R) Iris(TM) Plus Graphics 655"),
            info(wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu, 0, "Intel(R) UHD Graphics 630"),
        ] {
            assert_eq!(SparePolicy::for_adapter_info_for_target(&intel_metal, false), SparePolicy::INTEGRATED_GPU);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn mobile_tbdr_retains_fullscreen_sheet_spare_across_reopen_and_releases_on_give_back() {
        use bytemuck::Zeroable;

        use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let viewport = (1220u32, 2712u32);
        let sheet = [
            Instance::begin_layer(
                [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
                NO_CLIP,
                LayerSpec {
                    opacity: 0.9,
                    ..Default::default()
                },
            ),
            Instance {
                rect: [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
                fill: [0.1, 0.1, 0.12, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance::end_layer(),
        ];

        // 1. Mobile TBDR keeps the ~12.6 MiB (1280x2752 bucketed = 13.44 MiB) SDR target parked
        //    across sheet close, holds it past 120 frames, recycles it on reopen with zero new
        //    allocation, and drops it immediately on give_back().
        let mut mobile = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        if mobile.max_texture_dim < 2752 {
            return;
        }
        mobile.layers.spare_policy = SparePolicy::MOBILE_TBDR;
        mobile.prepare_layers(&device, &queue, &sheet, viewport);
        let allocs_after_first_open = mobile.layers.allocations;
        assert_eq!(allocs_after_first_open, 1);
        mobile.prepare_layers(&device, &queue, &[], viewport);
        assert_eq!(mobile.spare_layers(), 1, "MOBILE_TBDR must retain 1220x2712 SDR sheet spare");
        let spare_bytes = Renderer::target_bytes(&mobile.layers.spare[0]);
        assert!(spare_bytes >= u64::from(viewport.0) * u64::from(viewport.1) * 4);
        assert!(spare_bytes <= SparePolicy::MOBILE_TBDR.max_bytes_for_bpp(4));

        // Stays warm past desktop's 120-frame grace while foregrounded.
        let parked_stamp = mobile.layers.spare[0].last_used;
        while mobile.layers.frame_stamp < parked_stamp + SPARE_TRIM_GRACE_FRAMES + 32 {
            mobile.tick_retained_age_and_expire_spares(&device);
        }
        assert_eq!(
            mobile.spare_layers(),
            1,
            "MOBILE_TBDR spare must stay warm past 120 frames while foregrounded",
        );

        // Reopening the sheet recycles the parked spare with zero new texture allocation.
        mobile.prepare_layers(&device, &queue, &sheet, viewport);
        assert_eq!(mobile.spare_layers(), 0);
        assert_eq!(
            mobile.layers.allocations,
            allocs_after_first_open,
            "reopening sheet must recycle spare without allocating a new texture",
        );

        // Offscreen -> Inline -> Offscreen (e.g. sheet settles to opacity 1.0 then animates
        // again) must also park and recycle through Planner::decide_with_target_cap without
        // hitting desktop's 8 MiB SDR cap or allocating a new texture.
        let inline_sheet = [
            Instance::begin_layer(
                [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
                NO_CLIP,
                LayerSpec {
                    opacity: 1.0,
                    ..Default::default()
                },
            ),
            sheet[1],
            Instance::end_layer(),
        ];
        mobile.prepare_layers(&device, &queue, &inline_sheet, viewport);
        assert_eq!(
            mobile.spare_layers(),
            1,
            "MOBILE_TBDR must park 1220x2712 target when sheet settles inline",
        );
        mobile.prepare_layers(&device, &queue, &sheet, viewport);
        assert_eq!(mobile.spare_layers(), 0);
        assert_eq!(
            mobile.layers.allocations,
            allocs_after_first_open,
            "Offscreen -> Inline -> Offscreen must recycle parked sheet target with zero alloc",
        );

        // Closing and calling give_back() (rest / onTrimMemory / backgrounding) releases it.
        mobile.prepare_layers(&device, &queue, &[], viewport);
        assert_eq!(mobile.spare_layers(), 1);
        let mut resident = std::collections::HashMap::new();
        let images = rune_image::pixels::ImageAtlas::default();
        mobile.give_back(false, &mut resident, &images);
        assert_eq!(mobile.spare_layers(), 0, "give_back() must release parked mobile spares");

        // 2. Desktop IntegratedGpu keeps its tight 2 MiB SDR cap and drops the 1220x2712 target.
        let mut igpu = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        igpu.layers.spare_policy = SparePolicy::INTEGRATED_GPU;
        igpu.prepare_layers(&device, &queue, &sheet, viewport);
        igpu.prepare_layers(&device, &queue, &[], viewport);
        assert_eq!(
            igpu.spare_layers(),
            0,
            "desktop IntegratedGpu must keep its 2 MiB SDR cap and drop 1220x2712 targets",
        );
    }
}
