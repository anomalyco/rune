//! GPU pipeline cache, keyed `R8Unorm` alpha-blur cache, pass encoding, and composite drawing
//! for alpha-cast drop shadows (`El::drop_shadow`).

use std::hash::Hasher;
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};

use super::pipelines::{DropShadowPipelines, make_accum_texture, make_r8_texture};
use super::{
    BLUR_CACHE_GRACE_FRAMES, ChildScopeBounds, DropShadowScratch, LAYER_DROP_SHADOW_PARAM,
    LayerDropShadowDraw, MAX_DROP_SHADOW_BLUR_SLOTS, MAX_DROP_SHADOWS, MAX_SPARE_R8,
    MAX_SPARE_R8_BYTES, R8SparePool, SPARE_R8_IDLE_FRAMES, StagedActive, StagedBlurPass,
    blur_dimensions, build_composite_plan, canon_bits, checked_accum_extent, checked_bucket_r8,
    checked_viewport, compute_content_bounds, push_blur_pass_uniforms, r8_dims_fit,
    should_retain_work_r8, take_pooled_blur_jobs,
};
use crate::layers::encode::TargetEncodeSync;
use crate::layers::{Disposition, LayersFxSlotExt as _, Planned};
use crate::{Blend, BlendMode, Instance, Kind, Renderer};

const MAX_CACHED_BLURS: usize = 128;
#[cfg(not(target_arch = "wasm32"))]
const MAX_CACHED_BLUR_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
const MAX_CACHED_BLUR_BYTES: u64 = 3 * 1024 * 1024;
const MAX_SPARE_ACCUM: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const MAX_SPARE_ACCUM_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(target_arch = "wasm32")]
const MAX_SPARE_ACCUM_BYTES: u64 = 3 * 1024 * 1024;

#[inline]
pub(super) fn sync_busy(sync: &TargetEncodeSync) -> bool {
    sync.has_unsubmitted() || sync.has_unsubmitted_readers()
}

#[inline]
pub(super) fn can_hit_cached_blur(
    sync: &TargetEncodeSync, entry_lost: u64, entry_err: u64, lost_gen: u64, error_gen: u64, device_lost: bool,
) -> bool {
    !device_lost && sync.is_confirmed() && entry_lost == lost_gen && entry_err == error_gen
}

#[inline]
pub(super) fn can_park_sync(sync: &TargetEncodeSync, borrowed_read: bool, allow_park: bool) -> bool {
    allow_park && !borrowed_read && !sync_busy(sync)
}

/// Content-based key for a cached `R8Unorm` blurred-alpha texture. Translation-invariant whenever
/// the sharp element is unclipped by the viewport so panning reuses cached blurs with 0 passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DropShadowBlurKey {
    content_hash: u64,
    content_size: [u32; 2],
    sigma_bits: u32,
    atlas_gen: u64,
    image_gen: u64,
    bindings: u64,
    fade_stops: [u32; 2],
    srgb_blend: bool,
    additive: bool,
}

pub(super) struct CachedAlphaBlur {
    texture: rune_staging::OwnedTexture,
    pub(super) view: rune_gpu::TextureView,
    key: Option<DropShadowBlurKey>,
    /// Submission/drop guard: cache hit requires `encode_sync.is_confirmed()` (submitted via `before_submit`).
    pub(super) encode_sync: Arc<TargetEncodeSync>,
    last_used: u64,
    lost_gen: u64,
    error_gen: u64,
    /// Cached pass-1 input bind group reading `self.view` against `blur_uniforms`.
    pub(super) out_bind: Option<(u64, rune_gpu::BindGroup)>,
    /// Cached single-blur composite `@group(1)` (`blur0 = self.view`, `blur1..3 = dummy`).
    pub(super) single_composite_bind: Option<(u64, rune_gpu::BindGroup)>,
    /// Set if sampled from a caller-owned pass without a tracked encoder: drop instead of parking on eviction.
    pub(super) borrowed_read: AtomicBool,
}

impl CachedAlphaBlur {
    fn bytes(&self) -> u64 {
        crate::residency::texture_logical_bytes(&self.texture)
    }
}

pub(super) struct WorkR8 {
    pub(super) texture: rune_staging::OwnedTexture,
    pub(super) view: rune_gpu::TextureView,
    pub(super) bind: Option<(u64, rune_gpu::BindGroup)>,
    pub(super) encode_sync: Arc<TargetEncodeSync>,
    last_used: u64,
}

impl WorkR8 {
    fn bytes(&self) -> u64 { crate::residency::texture_logical_bytes(&self.texture) }
}

/// One cache-missed alpha-blur job queued for encoding.
pub(super) struct PendingBlurJob {
    pub(super) cache_idx: usize,
    pub(super) direct: bool,
    pub(super) used: [f32; 2],
    pub(super) pass_uniforms: [usize; 3],
    pub(super) src_bind: rune_gpu::BindGroup,
}

pub(super) enum CompositeBindRef {
    /// Zero blurred slots (only crisp `sigma == 0` shadows): uses `pipelines.zero_blur_composite_bind`.
    Zero,
    /// Exactly 1 blurred slot: reuses `cache[cache_idx].single_composite_bind`.
    Single(usize),
    /// 2..=4 blurred slots (or accum final): owned bind group plus sampled blur cache indices.
    Multi { bind: rune_gpu::BindGroup, cache_indices: [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS] },
}

/// One painter-order accumulation batch (up to 4 distinct sigmas) for layers with >4 distinct sigmas.
pub(super) struct AccumBatch {
    pub(super) comp_uniform_idx: usize,
    pub(super) comp_bind: rune_gpu::BindGroup,
    pub(super) cache_indices: [Option<usize>; MAX_DROP_SHADOW_BLUR_SLOTS],
}

/// Scratch RGBA shadow-accumulation target used only when a layer has >4 distinct non-zero sigmas.
pub(super) struct DropShadowAccum {
    pub(super) texture: rune_staging::OwnedTexture,
    pub(super) view: rune_gpu::TextureView,
    pub(super) used: [f32; 2],
    pub(super) batches: Vec<AccumBatch>,
    pub(super) encode_sync: Arc<TargetEncodeSync>,
    pub(super) borrowed_read: AtomicBool,
}

pub struct ActiveDropShadow {
    pub layer_index: usize,
    pub(super) comp_uniform_idx: usize,
    pub(super) comp_bind: CompositeBindRef,
    pub(super) blur_jobs: Vec<PendingBlurJob>,
    pub(super) accum: Option<DropShadowAccum>,
}

/// Per-renderer drop-shadow pipelines, keyed `R8Unorm` blur cache, and active frame plan.
#[derive(Default)]
pub struct DropShadowState {
    pub pipelines: Option<DropShadowPipelines>,
    pub(super) cache: Vec<CachedAlphaBlur>,
    pub(super) spare_r8: R8SparePool<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    spare_accum: R8SparePool<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    pub(super) work_r8: Option<WorkR8>,
    pub active: Vec<ActiveDropShadow>,
    pub(super) scratch: DropShadowScratch,
    pub(super) borrowed_read_pending: AtomicBool,
    clock: u64,
    last_layer_stamp: u64,
    last_blur_gen: u64,
    last_comp_gen: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub blur_passes_encoded: AtomicU64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub cache_hits: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub cache_misses: u64,
}

impl DropShadowState {
    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.cache.is_empty() || !self.spare_r8.is_empty() || !self.spare_accum.is_empty()
            || self.work_r8.is_some() || self.active.iter().any(|a| a.accum.is_some())
    }

    #[inline]
    pub(super) fn advance_clock(&mut self, layer_stamp: u64, force_advance: bool) -> u64 {
        let layer_advanced = layer_stamp > self.last_layer_stamp;
        self.last_layer_stamp = self.last_layer_stamp.max(layer_stamp);
        self.clock = if force_advance || layer_advanced {
            self.clock.saturating_add(1).max(layer_stamp)
        } else {
            self.clock.max(layer_stamp)
        };
        self.clock
    }

    #[inline]
    fn has_unsubmitted_work(&self) -> bool {
        self.cache.iter().any(|e| sync_busy(&e.encode_sync))
            || self.work_r8.as_ref().is_some_and(|w| sync_busy(&w.encode_sync))
            || self.active.iter().any(|a| a.accum.as_ref().is_some_and(|acc| sync_busy(&acc.encode_sync)))
    }

    pub fn release_targets(&mut self) {
        let borrowed = self.borrowed_read_pending.swap(false, Ordering::AcqRel);
        if (self.has_unsubmitted_work() || borrowed) && let Some(p) = self.pipelines.as_mut() {
            p.mark_rotate_pending();
        }
        self.active = Vec::new();
        self.cache.clear();
        self.spare_r8.clear_and_shrink();
        self.spare_accum.clear_and_shrink();
        self.work_r8 = None;
        self.scratch.clear_and_shrink();
    }

    pub fn clear_all(&mut self) {
        self.release_targets();
        self.pipelines = None;
    }

    pub fn invalidate_render_reuse(&mut self) {
        for entry in &self.cache {
            entry.encode_sync.invalidate();
        }
    }

    pub fn get(&self, layer_index: usize) -> Option<&ActiveDropShadow> {
        self.active.iter().find(|a| a.layer_index == layer_index)
    }

    pub fn collect_residency(&self, blur_out: &mut crate::residency::OwnerResidency) {
        for entry in &self.cache {
            let b = entry.bytes();
            if entry.encode_sync.is_confirmed() { blur_out.add_evictable(b, b, 1); } else { blur_out.add_pinned(b, b, 1); }
        }
        for e in self.spare_r8.iter().chain(self.spare_accum.iter()) {
            blur_out.add_evictable(e.bytes, 0, 1);
        }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                let b = crate::residency::texture_logical_bytes(&acc.texture);
                blur_out.add_pinned(b, b, 1);
            }
        }
        if let Some(w) = &self.work_r8 { let b = w.bytes(); blur_out.add_evictable(b, b, 1); }
        if let Some(p) = &self.pipelines {
            let b = crate::residency::texture_logical_bytes(&p.dummy_r8);
            blur_out.add_pinned(b, b, 1);
        }
    }

    pub fn collect_gpu_resources(&self, out: &mut crate::residency::GpuResourceUsage) {
        use crate::residency::{GpuResourceKind as K, texture_logical_bytes};
        for entry in &self.cache { out.kind_mut(K::LayerBlurScratch).add(entry.bytes(), 1); }
        for e in self.spare_r8.iter().chain(self.spare_accum.iter()) {
            out.kind_mut(K::LayerBlurScratch).add(e.bytes, 1);
        }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                out.kind_mut(K::LayerBlurScratch).add(texture_logical_bytes(&acc.texture), 1);
            }
        }
        if let Some(w) = &self.work_r8 { out.kind_mut(K::LayerBlurScratch).add(w.bytes(), 1); }
        if let Some(p) = &self.pipelines {
            out.kind_mut(K::LayerBlurScratch).add(texture_logical_bytes(&p.dummy_r8), 1);
            out.kind_mut(K::UniformBuffers).add(p.uniform_bytes(), 2);
        }
    }

    pub fn add_layer_stats(&self, stats: &mut crate::LayerStats) {
        for entry in &self.cache { stats.bytes += entry.bytes(); }
        if let Some(w) = &self.work_r8 { stats.bytes += w.bytes(); }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                stats.bytes += crate::residency::texture_logical_bytes(&acc.texture);
                stats.extra_passes += acc.batches.len();
            }
            for job in &a.blur_jobs { stats.extra_passes += if job.direct { 2 } else { 3 }; }
        }
    }

    fn alloc_r8(&mut self, device: &rune_gpu::Device, want: [u32; 2], allow_spare: bool) -> (rune_staging::OwnedTexture, rune_gpu::TextureView) {
        if allow_spare && let Some(hit) = self.spare_r8.take_fit(want) { return hit; }
        make_r8_texture(device, "drop shadow alpha blur", want)
    }

    fn park_r8(&mut self, tex: rune_staging::OwnedTexture, view: rune_gpu::TextureView, stamp: u64) {
        let (dims, bytes) = ([tex.width(), tex.height()], crate::residency::texture_logical_bytes(&tex));
        let _ = self.spare_r8.park(dims, bytes, stamp, MAX_SPARE_R8, MAX_SPARE_R8_BYTES, (tex, view));
    }

    fn alloc_accum(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, want: [u32; 2], allow_spare: bool) -> (rune_staging::OwnedTexture, rune_gpu::TextureView) {
        if allow_spare && let Some(hit) = self.spare_accum.take_fit_where(want, |(t, _)| t.format() == format) { return hit; }
        make_accum_texture(device, format, want)
    }

    fn park_accum(&mut self, tex: rune_staging::OwnedTexture, view: rune_gpu::TextureView, stamp: u64) {
        let (dims, bytes) = ([tex.width(), tex.height()], crate::residency::texture_logical_bytes(&tex));
        let _ = self.spare_accum.park(dims, bytes, stamp, MAX_SPARE_ACCUM, MAX_SPARE_ACCUM_BYTES, (tex, view));
    }

    fn trim_cache(&mut self, current_stamp: u64, allow_park: bool) {
        let mut i = 0;
        while i < self.cache.len() {
            let e = &self.cache[i];
            let dead_unconfirmed = !e.encode_sync.is_confirmed() && !sync_busy(&e.encode_sync);
            let expired = e.last_used < current_stamp
                && (dead_unconfirmed || current_stamp.saturating_sub(e.last_used) > BLUR_CACHE_GRACE_FRAMES);
            if expired {
                let old = self.cache.swap_remove(i);
                if can_park_sync(&old.encode_sync, old.borrowed_read.load(Ordering::Acquire), allow_park) {
                    self.park_r8(old.texture, old.view, current_stamp);
                }
            } else {
                i += 1;
            }
        }
        let mut total_bytes: u64 = self.cache.iter().map(CachedAlphaBlur::bytes).sum();
        while self.cache.len() > MAX_CACHED_BLURS || total_bytes > MAX_CACHED_BLUR_BYTES {
            let Some((victim, _)) = self.cache.iter().enumerate()
                .filter(|(_, e)| e.last_used < current_stamp)
                .min_by_key(|(_, e)| e.last_used)
            else { break; };
            let old = self.cache.swap_remove(victim);
            total_bytes = total_bytes.saturating_sub(old.bytes());
            if can_park_sync(&old.encode_sync, old.borrowed_read.load(Ordering::Acquire), allow_park) {
                self.park_r8(old.texture, old.view, current_stamp);
            }
        }
    }

    fn trim_idle_work(&mut self, stamp: u64, rotate_in_flight: bool) {
        let drop_work = self.work_r8.as_ref().is_some_and(|w| {
            !should_retain_work_r8(w.bytes(), w.last_used, stamp, rotate_in_flight || sync_busy(&w.encode_sync))
        });
        if drop_work { self.work_r8 = None; }
    }

    fn drop_stale_binds(&mut self, blur_gen: u64, comp_gen: u64, drop_blur: bool, drop_comp: bool) {
        if drop_blur {
            if let Some(w) = self.work_r8.as_mut() && w.bind.as_ref().is_some_and(|(g, _)| *g != blur_gen) {
                w.bind = None;
            }
            for e in &mut self.cache {
                if e.out_bind.as_ref().is_some_and(|(g, _)| *g != blur_gen) { e.out_bind = None; }
            }
        }
        if drop_comp {
            for e in &mut self.cache {
                if e.single_composite_bind.as_ref().is_some_and(|(g, _)| *g != comp_gen) { e.single_composite_bind = None; }
            }
        }
    }
}

/// Computes `(content_origin, content_size, cacheable_content_hash, image_mask)` for a
/// drop-shadow layer's sharp contents (`instances[begin + 1 .. end]`).
fn analyze_drop_shadow_content(
    renderer: &Renderer, layer_index: usize, layer_rect: [f32; 4],
    draw: &LayerDropShadowDraw, instances: &[Instance], bounds_stack: &mut Vec<ChildScopeBounds>,
) -> ([f32; 2], [u32; 2], Option<u64>, u64) {
    let fx = renderer.layers.fx.layers_ref().expect("active layers FX state");
    let l = fx.plan[layer_index];
    let start = (l.begin as usize).saturating_add(1);
    let end = (l.end as usize).min(instances.len());
    let raw = compute_content_bounds(&fx.plan, &renderer.layers.pending_drop_shadows, layer_index, draw, instances, bounds_stack);
    let raw_ok = raw.iter().all(|v| v.is_finite()) && raw[2] > raw[0] && raw[3] > raw[1];
    let clipped = !raw_ok
        || layer_rect[0] > raw[0] + 0.5 || layer_rect[1] > raw[1] + 0.5
        || layer_rect[0] + layer_rect[2] < raw[2] - 0.5 || layer_rect[1] + layer_rect[3] < raw[3] - 0.5;
    let (content_origin, content_size) = if !clipped {
        (
            [raw[0], raw[1]],
            [
                (raw[2] - raw[0]).ceil().max(1.0) as u32,
                (raw[3] - raw[1]).ceil().max(1.0) as u32,
            ],
        )
    } else {
        (
            [layer_rect[0], layer_rect[1]],
            [
                layer_rect[2].ceil().max(1.0) as u32,
                layer_rect[3].ceil().max(1.0) as u32,
            ],
        )
    };

    // Uncacheable if an Effect slot or native surface sits inside this layer.
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return (content_origin, content_size, None, 0);
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return (content_origin, content_size, None, 0);
    }

    let mut image_mask = 0u64;
    let mut h = rune_motion::Fx::default();
    h.write_u8(u8::from(clipped));
    h.write_usize(end.saturating_sub(start));
    if start < end {
        for (off, inst) in instances[start..end].iter().enumerate() {
            if inst.kind() == Some(Kind::Image) {
                image_mask |= 1u64 << (inst.params[0] as usize).min(63);
            }
            if inst.kind() == Some(Kind::LayerEnd) {
                inst.hash_relative([0.0, 0.0], &mut h);
            } else {
                inst.hash_relative(content_origin, &mut h);
                if inst.kind() == Some(Kind::Layer) && inst.params[3] == LAYER_DROP_SHADOW_PARAM {
                    let idx = (start + off) as u32;
                    if let Ok(ds_idx) = renderer
                        .layers
                        .pending_drop_shadows
                        .binary_search_by_key(&idx, |d| d.layer_instance)
                    {
                        renderer.layers.pending_drop_shadows[ds_idx]
                            .hash_relative(content_origin, &mut h);
                    }
                }
            }
        }
    }
    (content_origin, content_size, Some(h.finish()), image_mask)
}

#[derive(Clone, Copy, Default)]
struct ValidBlurSlot { sigma: f32, pad: f32, padded: [f32; 2], reduced: [f32; 2], scale: [f32; 2], want: [u32; 2] }

#[inline]
fn merge_work(acc: Option<[u32; 2]>, want: [u32; 2]) -> Option<[u32; 2]> {
    Some(match acc { Some(p) => [p[0].max(want[0]), p[1].max(want[1])], None => want })
}

impl LayersDropShadowGpuFxExt for crate::Renderer {
    /// Ensures lazy drop-shadow pipelines exist for every active target format when the frame
    /// contains at least one visible drop-shadow layer.
    fn ensure_drop_shadow_layer_pipelines(&mut self, device: &rune_gpu::Device, plus_lighter: bool) {
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 0;
        let mut has_ds = false;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
            if l.planned != Planned::Hidden && l.drop_shadow.is_some() {
                has_ds = true;
                if !modes[..len].contains(&l.blend_mode) {
                    modes[len] = l.blend_mode;
                    len += 1;
                }
            }
        }
        if !has_ds {
            return;
        }
        if !modes[..len].contains(&BlendMode::Normal) {
            modes[len] = BlendMode::Normal;
            len += 1;
        }
        if plus_lighter && !modes[..len].contains(&BlendMode::PlusLighter) {
            modes[len] = BlendMode::PlusLighter;
            len += 1;
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let pipes = self
            .layers
            .fx
            .layers_or_init()
            .drop_shadow
            .pipelines
            .get_or_insert_with(|| DropShadowPipelines::new_with_key(device, &self.bind_layout, Some(self.uber_key)));
        pipes.ensure_blur_pipeline(device);
        for &mode in &modes[..len] {
            pipes.ensure_composite(device, main_fmt, mode);
            pipes.ensure_composite(device, layer_fmt, mode);
            for fmt in self
                .layers
                .explicit_formats
                .iter()
                .copied()
                .chain(self.extra.iter().map(|&(f, _)| f))
            {
                pipes.ensure_composite(device, fmt, mode);
            }
        }
    }

    /// Prepares cached/fresh `R8Unorm` blur targets and uploads dynamic uniform blocks for all
    /// visible `LAYER_DROP_SHADOW_PARAM` layers in the current frame.
    fn prepare_drop_shadows(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging, instances: &[Instance]) {
        self.layers.encode_tracker.prune_finished();
        let rotate_in_flight = self.take_drop_shadow_in_flight();
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let stamp = fx.drop_shadow.advance_clock(fx.frame_stamp, false);
        let allow_spare = !rotate_in_flight;
        let mut active = std::mem::take(&mut fx.drop_shadow.active);
        for mut a in active.drain(..) {
            if let Some(acc) = a.accum.take()
                && can_park_sync(&acc.encode_sync, acc.borrowed_read.load(Ordering::Acquire), allow_spare)
            {
                fx.drop_shadow.park_accum(acc.texture, acc.view, stamp);
            }
            fx.drop_shadow.scratch.recycle_blur_jobs(a.blur_jobs);
        }
        fx.drop_shadow.active = active;
        let has_any = fx.plan.iter().enumerate().any(|(i, l)| {
            l.drop_shadow.is_some()
                && matches!(fx.planner.dispositions.get(i), Some(Disposition::Render { .. } | Disposition::Cached { .. }))
        });
        fx.drop_shadow.trim_cache(stamp, allow_spare && has_any);
        let _ = fx.drop_shadow.spare_r8.expire_idle(stamp, SPARE_R8_IDLE_FRAMES);
        if !has_any || self.max_texture_dim == 0 || fx.drop_shadow.pipelines.is_none() {
            let ds = &mut fx.drop_shadow;
            ds.spare_accum.clear();
            ds.trim_idle_work(stamp, rotate_in_flight);
            if rotate_in_flight && let Some(p) = ds.pipelines.as_mut() { p.mark_rotate_pending(); }
            if !has_any && !ds.has_targets() { ds.scratch.clear_and_shrink(); }
            return;
        }
        let (lost_gen, error_gen, device_lost) = (
            staging.lost(),
            self.host_hooks.as_ref().map_or(0, |h| h.error_gen()),
            self.host_hooks.as_ref().is_some_and(|h| h.is_lost()),
        );
        let (max_dim, srgb_blend) = (self.max_texture_dim, self.srgb_blend);
        let fade_stops = [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()];
        let (bindings, atlas_gen, image_content_gen) = (self.layers.bindings, self.layers.atlas_content_gen, self.layers.image_content_gen);
        let mut scratch = std::mem::take(&mut fx.drop_shadow.scratch);
        scratch.begin_frame();
        let mut max_work: Option<[u32; 2]> = None;
        let plan_len = fx.plan.len();

        for layer_index in 0..plan_len {
            let (l, rect) = {
                let fx = self.layers.fx.layers_ref().unwrap();
                let l = fx.plan[layer_index];
                if l.drop_shadow.is_none() { continue; }
                let Some(Disposition::Render { rect, .. } | Disposition::Cached { rect, .. }) = fx.planner.dispositions.get(layer_index).copied() else { continue };
                if fx.targets.get(layer_index).and_then(Option::as_ref).is_none() || !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 { continue; }
                (l, rect)
            };
            let Some(ds_idx) = l.drop_shadow else { continue };
            let Some(draw) = self.layers.pending_drop_shadows.get(ds_idx).cloned() else { continue };
            if !draw.reach_px.iter().all(|v| v.is_finite()) { continue; }
            let (content_origin, content_size, content_hash_opt, image_mask) =
                analyze_drop_shadow_content(self, layer_index, rect, &draw, instances, &mut scratch.bounds_stack);
            let fx = self.layers.fx.layers_mut().unwrap();
            if !content_origin.iter().all(|v| v.is_finite()) || content_size[0] == 0 || content_size[1] == 0 { continue; }
            let image_gen = self.layers.page_bindings.image_content_hash(image_mask, image_content_gen);
            let additive = l.blend == Blend::PlusLighter;
            let (sigmas, distinct_count, shadow_map) = draw.resolve_sigma_slots();
            if distinct_count > MAX_DROP_SHADOW_BLUR_SLOTS && checked_accum_extent(rect, draw.reach_px, max_dim).is_none() {
                continue;
            }
            let (mut all_blur_map, mut all_blur_size, mut all_cache_indices) = ([[0.0f32; 4]; MAX_DROP_SHADOWS], [[0.0f32; 4]; MAX_DROP_SHADOWS], [None; MAX_DROP_SHADOWS]);
            let mut valid_slots = [ValidBlurSlot::default(); MAX_DROP_SHADOWS];
            let mut layer_valid = true;
            for slot in 0..distinct_count {
                let sigma = sigmas[slot];
                if !sigma.is_finite() || sigma <= 0.0 { layer_valid = false; break; }
                let (pad, padded, reduced) = blur_dimensions(content_size, sigma);
                if !(pad.is_finite() && padded[0].is_finite() && padded[1].is_finite() && padded[0] > 0.0 && padded[1] > 0.0) {
                    layer_valid = false; break;
                }
                let Some(want) = checked_bucket_r8(reduced, max_dim) else { layer_valid = false; break; };
                if checked_viewport(reduced, want).is_none() { layer_valid = false; break; }
                let scale = [padded[0] / reduced[0], padded[1] / reduced[1]];
                if !(scale[0].is_finite() && scale[1].is_finite() && scale[0] > 0.0 && scale[1] > 0.0) {
                    layer_valid = false; break;
                }
                all_blur_map[slot] = [pad, 1.0 / scale[0], 1.0 / scale[1], 0.0];
                all_blur_size[slot] = [reduced[0], reduced[1], 0.0, 0.0];
                valid_slots[slot] = ValidBlurSlot { sigma, pad, padded, reduced, scale, want };
            }
            if !layer_valid { continue; }
            let pass_start = scratch.blur_passes.len();
            let (blur_u_start, cache_start) = (scratch.blur_uniforms.len(), fx.drop_shadow.cache.len());
            let mut layer_work = None;
            for (slot, vs) in valid_slots[..distinct_count].iter().copied().enumerate() {
                let key = content_hash_opt.map(|content_hash| DropShadowBlurKey {
                    content_hash, content_size, sigma_bits: canon_bits(vs.sigma),
                    atlas_gen, image_gen, bindings, fade_stops, srgb_blend, additive,
                });
                let ds = &mut fx.drop_shadow;
                if let Some(cache_idx) = key.and_then(|k| ds.cache.iter().position(|e| {
                    e.key == Some(k) && can_hit_cached_blur(&e.encode_sync, e.lost_gen, e.error_gen, lost_gen, error_gen, device_lost)
                })) {
                    ds.cache[cache_idx].last_used = stamp;
                    all_cache_indices[slot] = Some(cache_idx);
                    #[cfg(any(test, feature = "test-hooks"))] { ds.cache_hits += 1; }
                    continue;
                }
                #[cfg(any(test, feature = "test-hooks"))] { ds.cache_misses += 1; }
                let (texture, view) = ds.alloc_r8(device, vs.want, allow_spare);
                let cache_idx = ds.cache.len();
                ds.cache.push(CachedAlphaBlur {
                    texture, view, key, encode_sync: Arc::new(TargetEncodeSync::default()),
                    last_used: stamp, lost_gen, error_gen, out_bind: None, single_composite_bind: None,
                    borrowed_read: AtomicBool::new(false),
                });
                all_cache_indices[slot] = Some(cache_idx);
                layer_work = merge_work(layer_work, vs.want);
                let src_info = [content_origin[0] - rect[0], content_origin[1] - rect[1], rect[2], rect[3]];
                let (direct, uniform_indices) = push_blur_pass_uniforms(
                    &mut scratch.blur_uniforms, vs.sigma, vs.pad, vs.padded, vs.reduced, vs.scale, src_info, additive,
                );
                scratch.blur_passes.push(StagedBlurPass { cache_idx, layer_index, direct, used: vs.reduced, uniform_indices });
            }
            let Some((u_comp, blur_cache_indices, accum)) = build_composite_plan(
                &draw, rect, content_origin, max_dim, distinct_count, &shadow_map,
                &all_blur_map, &all_blur_size, &all_cache_indices,
                &mut scratch.comp_uniforms, &mut scratch.accum_batches,
            ) else {
                scratch.blur_passes.truncate(pass_start);
                scratch.blur_uniforms.truncate(blur_u_start);
                fx.drop_shadow.cache.truncate(cache_start);
                continue;
            };
            if let Some(w) = layer_work { max_work = merge_work(max_work, w); }
            let comp_uniform_idx = scratch.comp_uniforms.len();
            scratch.comp_uniforms.push(u_comp);
            scratch.staged.push(StagedActive {
                layer_index, comp_uniform_idx, distinct_count, blur_cache_indices,
                blur_passes: pass_start..scratch.blur_passes.len(), accum,
            });
        }

        // Phase 2: grow/rotate slabs once, batch-upload uniforms, and prepare/reclaim `work_r8`.
        let layer_fmt = self.layer_format();
        let fx = self.layers.fx.layers_mut().unwrap();
        let ds = &mut fx.drop_shadow;
        let pipes = ds.pipelines.as_mut().expect("drop shadow pipelines checked above");
        let (blur_cap, blur_replaced) = pipes.ensure_blur_capacity_or_recreate(device, scratch.blur_uniforms.len(), rotate_in_flight);
        let (comp_cap, comp_replaced) = pipes.ensure_comp_capacity_or_recreate(device, scratch.comp_uniforms.len(), rotate_in_flight);
        let (blur_gen, comp_gen) = (pipes.blur_slab_gen, pipes.comp_slab_gen);
        let (blur_write_len, comp_write_len) = (scratch.blur_uniforms.len().min(blur_cap), scratch.comp_uniforms.len().min(comp_cap));
        if blur_write_len > 0 || comp_write_len > 0 {
            let mut batch = staging.write_batch();
            for (idx, u) in scratch.blur_uniforms[..blur_write_len].iter().enumerate() {
                batch.write_buffer(&pipes.blur_uniforms, u64::from(pipes.blur_stride) * (idx as u64), bytemuck::bytes_of(u));
            }
            for (idx, u) in scratch.comp_uniforms[..comp_write_len].iter().enumerate() {
                batch.write_buffer(&pipes.comp_uniforms, u64::from(pipes.comp_stride) * (idx as u64), bytemuck::bytes_of(u));
            }
        }
        let (blur_changed, comp_changed) = (blur_replaced || ds.last_blur_gen != blur_gen, comp_replaced || ds.last_comp_gen != comp_gen);
        ds.last_blur_gen = blur_gen; ds.last_comp_gen = comp_gen;
        if blur_changed || comp_changed { ds.drop_stale_binds(blur_gen, comp_gen, blur_changed, comp_changed); }

        if let Some(want_work) = max_work.filter(|_| blur_write_len > 0) {
            let force_new = rotate_in_flight || ds.work_r8.as_ref().is_some_and(|w| sync_busy(&w.encode_sync));
            let fits = ds.work_r8.as_ref().is_some_and(|w| r8_dims_fit([w.texture.width(), w.texture.height()], want_work));
            if force_new || !fits {
                if let Some(old) = ds.work_r8.take() && can_park_sync(&old.encode_sync, false, allow_spare) {
                    ds.park_r8(old.texture, old.view, stamp);
                }
                let (texture, view) = ds.alloc_r8(device, want_work, allow_spare);
                ds.work_r8 = Some(WorkR8 { texture, view, bind: None, encode_sync: Arc::new(TargetEncodeSync::default()), last_used: stamp });
            } else if let Some(w) = ds.work_r8.as_mut() {
                w.last_used = stamp;
            }
            if let Some(w) = ds.work_r8.as_mut() && w.bind.as_ref().is_none_or(|(g, _)| *g != blur_gen) {
                let pipes = ds.pipelines.as_ref().unwrap();
                w.bind = Some((blur_gen, pipes.make_blur_bind(device, "drop shadow work bind", &w.view)));
            }
        } else {
            ds.trim_idle_work(stamp, rotate_in_flight);
        }

        // Phase 3: materialize bind groups against final rotated slabs.
        let mut any_accum = false;
        let (staged, blur_passes, accum_batches, jobs_pool) = (
            &mut scratch.staged, &scratch.blur_passes, &scratch.accum_batches, &mut scratch.blur_jobs_pool,
        );
        for item in staged.drain(..) {
            if item.comp_uniform_idx >= comp_cap { continue; }
            let passes_slice = &blur_passes[item.blur_passes];
            let passes_ok = passes_slice.iter().all(|bp| {
                let n = if bp.direct { 2 } else { 3 };
                fx.targets.get(bp.layer_index).and_then(Option::as_ref).is_some()
                    && bp.uniform_indices[..n].iter().all(|&u| u < blur_cap)
            });
            if !passes_ok { continue; }
            let (comp_bind, accum) = if let Some(acc_spec) = item.accum {
                let Some(want) = checked_bucket_r8(acc_spec.used, max_dim) else { continue };
                let batch_slice = &accum_batches[acc_spec.batches];
                if batch_slice.iter().any(|b| b.comp_uniform_idx >= comp_cap) { continue; }
                any_accum = true;
                let (texture, view) = fx.drop_shadow.alloc_accum(device, layer_fmt, want, allow_spare);
                let pipes = fx.drop_shadow.pipelines.as_ref().unwrap();
                let cache = &fx.drop_shadow.cache;
                let batches = batch_slice.iter().map(|b| {
                    let views = std::array::from_fn(|slot| b.cache_indices[slot].map_or(&pipes.dummy_view, |ci| &cache[ci].view));
                    AccumBatch { comp_uniform_idx: b.comp_uniform_idx, comp_bind: pipes.make_composite_bind(device, views), cache_indices: b.cache_indices }
                }).collect();
                let comp_bind = CompositeBindRef::Multi {
                    bind: pipes.make_composite_bind(device, [&view, &pipes.dummy_view, &pipes.dummy_view, &pipes.dummy_view]),
                    cache_indices: [None; MAX_DROP_SHADOW_BLUR_SLOTS],
                };
                (comp_bind, Some(DropShadowAccum { texture, view, used: acc_spec.used, batches, encode_sync: Arc::new(TargetEncodeSync::default()), borrowed_read: AtomicBool::new(false) }))
            } else {
                let comp_bind = match item.distinct_count {
                    0 => {
                        let pipes = fx.drop_shadow.pipelines.as_mut().unwrap();
                        if pipes.zero_blur_composite_bind.as_ref().is_none_or(|(g, _)| *g != comp_gen) {
                            let views = [&pipes.dummy_view; MAX_DROP_SHADOW_BLUR_SLOTS];
                            pipes.zero_blur_composite_bind = Some((comp_gen, pipes.make_composite_bind(device, views)));
                        }
                        CompositeBindRef::Zero
                    }
                    1 => {
                        let Some(c_idx) = item.blur_cache_indices[0] else { continue };
                        let entry = &mut fx.drop_shadow.cache[c_idx];
                        if entry.single_composite_bind.as_ref().is_none_or(|(g, _)| *g != comp_gen) {
                            let pipes = fx.drop_shadow.pipelines.as_ref().unwrap();
                            let views = [&entry.view, &pipes.dummy_view, &pipes.dummy_view, &pipes.dummy_view];
                            entry.single_composite_bind = Some((comp_gen, pipes.make_composite_bind(device, views)));
                        }
                        CompositeBindRef::Single(c_idx)
                    }
                    _ => {
                        let pipes = fx.drop_shadow.pipelines.as_ref().unwrap();
                        let cache = &fx.drop_shadow.cache;
                        let views = std::array::from_fn(|slot| item.blur_cache_indices[slot].map_or(&pipes.dummy_view, |ci| &cache[ci].view));
                        CompositeBindRef::Multi { bind: pipes.make_composite_bind(device, views), cache_indices: item.blur_cache_indices }
                    }
                };
                (comp_bind, None)
            };
            let mut blur_jobs = take_pooled_blur_jobs(jobs_pool, passes_slice.len());
            for bp in passes_slice {
                let target_view = &fx.targets[bp.layer_index].as_ref().unwrap().view;
                let pipes = fx.drop_shadow.pipelines.as_ref().unwrap();
                let src_bind = pipes.make_blur_bind(device, "drop shadow src bind", target_view);
                if !bp.direct {
                    let entry = &mut fx.drop_shadow.cache[bp.cache_idx];
                    if entry.out_bind.as_ref().is_none_or(|(g, _)| *g != blur_gen) {
                        entry.out_bind = Some((blur_gen, pipes.make_blur_bind(device, "drop shadow out bind", &entry.view)));
                    }
                }
                blur_jobs.push(PendingBlurJob { cache_idx: bp.cache_idx, direct: bp.direct, used: bp.used, pass_uniforms: bp.uniform_indices, src_bind });
            }
            fx.drop_shadow.active.push(ActiveDropShadow {
                layer_index: item.layer_index, comp_uniform_idx: item.comp_uniform_idx, comp_bind, blur_jobs, accum,
            });
        }
        if !any_accum { fx.drop_shadow.spare_accum.clear(); }
        fx.drop_shadow.scratch = scratch;
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersDropShadowGpuFxExt {
    fn ensure_drop_shadow_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
    fn prepare_drop_shadows(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance]);
}

impl LayersDropShadowGpuLayerFxExt for crate::Renderer {

    /// Advances idle reclamation on kept non-shadow frames that bypass `prepare_drop_shadows`.
    #[inline]
    fn tick_drop_shadow_idle(&mut self) {
        if self.layers.fx.layers_ref().is_none_or(|fx| {
            !fx.drop_shadow.has_targets() || !fx.drop_shadow.active.is_empty()
        }) || !self.layers.pending_drop_shadows.is_empty()
        {
            return;
        }
        self.tick_drop_shadow_idle_cold();
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(in crate::layers) trait LayersDropShadowGpuLayerFxExt {
    fn tick_drop_shadow_idle(&mut self);
}

impl LayersDropShadowGpuPrivFxExt for crate::Renderer {

    #[cold]
    #[inline(never)]
    fn tick_drop_shadow_idle_cold(&mut self) {
        self.layers.encode_tracker.prune_finished();
        let rotate_in_flight = self.take_drop_shadow_in_flight();
        let Some(fx) = self.layers.fx.layers_mut() else { return };
        let layer_stamp = fx.frame_stamp;
        let ds = &mut fx.drop_shadow;
        let stamp = ds.advance_clock(layer_stamp, true);
        ds.trim_cache(stamp, false);
        let _ = ds.spare_r8.expire_idle(stamp, SPARE_R8_IDLE_FRAMES);
        ds.spare_accum.clear();
        ds.trim_idle_work(stamp, rotate_in_flight);
        if rotate_in_flight && let Some(p) = ds.pipelines.as_mut() { p.mark_rotate_pending(); }
        if !ds.has_targets() { ds.scratch.clear_and_shrink(); }
    }

    #[inline]
    fn take_drop_shadow_in_flight(&self) -> bool {
        let fx = self.layers.fx.layers_ref();
        fx.is_some_and(|fx| fx.drop_shadow.borrowed_read_pending.swap(false, Ordering::AcqRel))
            || self.uploads.unsubmitted_flush.load(Ordering::Acquire)
            || self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0
            || fx.is_some_and(|fx| fx.drop_shadow.has_unsubmitted_work())
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersDropShadowGpuPrivFxExt {
    fn tick_drop_shadow_idle_cold(&mut self);
    fn take_drop_shadow_in_flight(&self) -> bool;
}
