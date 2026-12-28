//! Active soft-trim expiration, warm-cap policy, high-slot compaction for [`Layers::spare`],
//! and per-renderer CPU-heap breakdown leases for [`Layers`] and [`rune_staging::Staging`].

use super::LayersRestSuperFxExt as _;
use super::super::fx_ext::LayersBindingsRebindFxExt as _;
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

pub use crate::layers_core::{LAYERS_CPU_GAUGE, SPARE_TRIM_GRACE_FRAMES, STAGING_CPU_GAUGE};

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
fn sync_busy(sync: &encode::TargetEncodeSync) -> bool {
    sync.has_unsubmitted() || sync.has_unsubmitted_readers()
}

/// Whether `fx.plan` is active with an invalidated `plan_guard` and at least one planned offscreen
/// or effect layer is missing its GPU target after visible idle reclamation.
pub(super) fn has_released_plan_target(fx: &Layers) -> bool {
    fx.plan_guard.is_none()
        && !fx.plan.is_empty()
        && fx.planner.dispositions.iter().take(fx.plan.len()).enumerate().any(|(i, d)| match d {
            Disposition::Render { .. } | Disposition::Cached { .. } => {
                fx.targets.get(i).is_none_or(Option::is_none)
            }
            Disposition::BlurAtlas { .. } => !fx.blur_atlas.has_active(),
            Disposition::ScrollFadeBlur { .. } => !fx.scroll_fade_blur.has_targets(),
            _ => false,
        })
}

/// Releases ephemeral uncached layer targets and effect scratch textures at visible idle rest
/// while preserving active monolithic/tiled `El::cache` targets, borrowed over-budget elided
/// `Disposition::Cached { cache: None }` targets, and targets referenced by an unsubmitted
/// command buffer. Returns `true` when any GPU target or blur-pool texture dropped.
fn release_ephemeral_targets_at_rest(fx: &mut Layers) -> bool {
    let mut dropped = false;
    let mut any_busy_target = false;
    let plan_len = fx.plan.len();
    for (index, slot) in fx.targets.iter_mut().enumerate() {
        let Some(t) = slot.as_ref() else { continue };
        if sync_busy(&t.encode_sync) {
            any_busy_target = true;
            continue;
        }
        // `fx.planner.dispositions` is indexed 1:1 with `fx.plan` and `fx.targets` (only `Render`
        // and `Cached` hold targets); `give_back_layers_post_impl` drops any leftover `t.blur` /
        // `t.shader` scratch on `Disposition::Cached` without invalidating the plan.
        let disp = fx.planner.dispositions.get(index).filter(|_| index < plan_len).copied();
        let keep_cached = matches!(disp, Some(Disposition::Cached { .. } | Disposition::Tiled { .. }));
        if t.cache.is_none() && !keep_cached {
            *slot = None;
            dropped = true;
        } else if t.blur.is_some()
            && matches!(disp, Some(Disposition::Render { .. }))
            && let Some(t) = slot.as_mut()
        {
            t.blur = None;
            dropped = true;
        }
    }
    let sfb_busy = fx
        .scroll_fade_blur
        .active
        .iter()
        .flat_map(|a| a.strips.iter().flatten())
        .any(|st| sync_busy(&st.src.encode_sync));
    if !sfb_busy && fx.scroll_fade_blur.has_targets() {
        fx.scroll_fade_blur.release_targets();
        dropped = true;
    }
    if fx.drop_shadow.has_targets() {
        fx.drop_shadow.release_targets();
        dropped = true;
    }
    let ba_busy = fx.blur_atlas.pages.iter().any(|p| sync_busy(&p.encode_sync));
    if !ba_busy && fx.blur_atlas.has_targets() {
        fx.blur_atlas.release_targets();
        dropped = true;
    }
    if !any_busy_target && !ba_busy && !fx.blur_pool.is_empty() {
        fx.release_blur_pool();
        dropped = true;
    }
    dropped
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
        .saturating_add(vec_cap_bytes(&t.cached_image_rects))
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
        self.expire_excess_spares_within(stamp, grace_frames, keep_targets, u64::MAX)
    }

    /// Evicts aged spare layer targets (`stamp.saturating_sub(t.last_used) >= grace_frames`)
    /// least-recently-used first (breaking ties by highest slab slot so surviving warm spares stay
    /// packed near slot 0) until both `spare.len() <= keep_targets` and total spare bytes
    /// `<= keep_bytes` (or no remaining spare has reached `grace_frames`). Returns the number
    /// evicted.
    pub(crate) fn expire_excess_spares_within(
        &mut self,
        stamp: u64,
        grace_frames: u64,
        keep_targets: usize,
        keep_bytes: u64,
    ) -> usize {
        if self.spare.is_empty() {
            return 0;
        }
        let mut bytes = if keep_bytes == u64::MAX {
            0
        } else {
            self.spare
                .iter()
                .map(<Renderer as crate::layers::LayersFxExt>::target_bytes)
                .fold(0u64, u64::saturating_add)
        };
        let mut evicted = 0;
        while self.spare.len() > keep_targets || bytes > keep_bytes {
            let Some((oldest, _)) = self
                .spare
                .iter()
                .enumerate()
                .filter(|(_, t)| stamp.saturating_sub(t.last_used) >= grace_frames)
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
            else {
                break;
            };
            let removed = self.spare.swap_remove(oldest);
            if keep_bytes != u64::MAX {
                bytes = bytes
                    .saturating_sub(<Renderer as crate::layers::LayersFxExt>::target_bytes(&removed));
            }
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
            let b = <Renderer as crate::layers::LayersFxExt>::target_bytes(t);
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
            bytes -= <Renderer as crate::layers::LayersFxExt>::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    /// Immediately evicts spare layer targets individually exceeding `max_bytes` and then drops
    /// least-recently-used spares (breaking ties by highest slab slot index) until
    /// `spare.len() <= max_targets` and total spare bytes `<= max_bytes`, without waiting for
    /// `SPARE_TRIM_GRACE_FRAMES`.
    pub fn trim_spare_to(&mut self, max_targets: usize, max_bytes: u64) {
        let mut bytes: u64 = 0;
        self.spare.retain(|t| {
            let b = <Renderer as crate::layers::LayersFxExt>::target_bytes(t);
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
            bytes -= <Renderer as crate::layers::LayersFxExt>::target_bytes(&self.spare.swap_remove(oldest));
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
            .saturating_add(vec_cap_bytes(&self.tiled.active))
            .saturating_add(vec_cap_bytes(&self.tiled.retained))
            .saturating_add(vec_cap_bytes(&self.tiled.by_layer))
            .saturating_add(self.tiled.resize_heap_bytes())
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
    pub fn sync_cpu_gauge(&mut self, core_bytes: usize) {
        if let Some(h) = super::super::hooks::get() {
            (h.sync_layers_cpu_gauge)(self, core_bytes);
        }
    }

    pub(crate) fn sync_cpu_gauge_impl(&mut self, core_bytes: usize) {
        if procwatch::gauges_enabled() {
            let bytes = self.cpu_heap_bytes().saturating_add(core_bytes);
            self.layers_cpu_gauge.set(bytes);
        }
    }
}

impl LayersRestSpareFxExt for crate::Renderer {
    /// Sweeps aged spares (`>= trim_grace_frames`) on `(stamp & 15) == 0` cadence, trims aged
    /// spares exceeding `WARM_SPARE_TARGETS` or `warm_spare_bytes` once they pass
    /// `excess_trim_grace_frames`, compacts any surviving high-slot spares, and clears empty
    /// `LayerSlabs`. Returns `true` when at least one spare was evicted.
    fn maybe_expire_aged_spares(&mut self, device: &rune_gpu::Device) -> bool {
        if self.layers.fx.layers_ref().is_none_or(|fx| fx.spare.is_empty()) {
            return false;
        }
        let policy = self.layers.spare_policy;
        let format = self.layer_format();
        let Some(fx) = self.layers.fx.layers_mut() else {
            return false;
        };
        let stamp = fx.frame_stamp;
        let sweep_due = (stamp & 15) == 0;
        let mut evicted = if sweep_due {
            fx.expire_aged_spares(stamp, policy.trim_grace_frames)
        } else {
            0
        };
        if let Some(excess_grace) = policy.excess_trim_grace_frames {
            let bpp = format.block_copy_size(None).map_or(4, u64::from);
            evicted += fx.expire_excess_spares_within(
                stamp,
                excess_grace,
                WARM_SPARE_TARGETS,
                warm_spare_bytes(bpp),
            );
        }
        if (sweep_due || evicted > 0) && fx.compact_spare_slots() {
            self.rebind_stale_slab_targets(device);
        }
        if evicted > 0 && !self.layers.has_any_targets()
            && let Some(fx) = self.layers.fx.layers_mut()
        {
            fx.slabs.clear();
        }
        evicted > 0
    }

    /// Advances retained/spare age on kept-layer and pose-only frames, running the same
    /// `(stamp & 15) == 0` spare-expiry sweep and resyncing CPU leases when spares evict.
    fn tick_retained_age_and_expire_spares(&mut self, device: &rune_gpu::Device) {
        self.layers.tick_retained_age();
        let frame_seq = self.layers.frame_seq;
        if let Some(next_seq) = self.layers.fx.layers_mut().map(|fx| fx.tiled.tick_kept_frame(frame_seq)) {
            self.layers.frame_seq = next_seq;
        }
        if self.maybe_expire_aged_spares(device) {
            self.sync_layers_and_staging_gauges();
        }
    }

    /// Post-close cold trim (`Tx::request_cold_trim`): immediately trims parked `Layers::spare`
    /// targets down to the warm floor (`<= 1 MiB` SDR / `<= 2 MiB` HDR, `<= 4` targets on discrete
    /// GPUs or `<= 2` targets on integrated GPUs) without waiting for `SPARE_TRIM_GRACE_FRAMES` or
    /// `REST_AFTER`, compacts surviving slab slots, and updates layer/staging CPU gauges.
    #[inline]
    fn trim_spare_to_warm(&mut self) {
        if let Some(h) = super::super::hooks::get() {
            (h.trim_spare_to_warm)(self);
        }
    }

    fn trim_spare_to_warm_impl(&mut self) {
        let bpp = self.layer_format().block_copy_size(None).map_or(4, u64::from);
        let max_targets = if self.layers.spare_policy == SparePolicy::INTEGRATED_GPU {
            IGPU_WARM_SPARE_TARGETS
        } else {
            WARM_SPARE_TARGETS
        };
        let max_bytes = warm_spare_bytes(bpp);
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.trim_spare_to(max_targets, max_bytes);
        }
        self.trim_layer_slabs();
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.forget_descriptors();
        }
        self.sync_layers_and_staging_gauges();
    }

    /// Syncs this renderer's per-owner `rune.render.staging_cpu` lease from `&self`.
    #[inline]
    fn sync_staging_cpu_gauge(&self) {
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
    fn sync_layers_and_staging_gauges(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        self.layers.sync_cpu_gauge();
        self.sync_staging_cpu_gauge();
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersRestSpareFxExt {
    fn maybe_expire_aged_spares(&mut self, p0: &rune_gpu::Device) -> bool;
    fn tick_retained_age_and_expire_spares(&mut self, p0: &rune_gpu::Device);
    fn trim_spare_to_warm(&mut self);
    fn trim_spare_to_warm_impl(&mut self);
    fn sync_staging_cpu_gauge(&self);
    fn sync_layers_and_staging_gauges(&mut self);
}

impl LayersRestSpare2FxExt for crate::Renderer {
    fn invalidate_layer_format_layers_impl(&mut self) {
        self.layers.plan.clear();
        self.layers.target_binds.clear();
        self.layers.hazards.clear();
        self.layers.top_scopes = Vec::new();
        self.layers.additive = None;
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.plan.clear();
            fx.inline_cutouts.clear();
            fx.planner.dispositions.clear();
            fx.targets.clear();
            fx.retained.clear();
            fx.tiled.clear();
            fx.scroll_fade_blur.clear_all();
            fx.drop_shadow.clear_all();
            fx.render_effect = None;
            fx.blur_atlas.clear_all();
            fx.spare.clear();
            fx.slabs.clear();
            fx.plan_guard = None;
            fx.pipelines.clear();
            fx.blend_pipelines.clear();
            fx.blur = None;
            fx.release_blur_pool();
            fx.mask = None;
            fx.cutout = None;
            fx.motion_blur = None;
            fx.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
            fx.has_invalidated_image_cache = false;
        }
    }

    fn give_back_layers_pre_impl(
        &mut self,
        all: bool,
        evict_active_caches: bool,
        resident: &mut rune_core::HashMap<u64, u64>,
    ) {
        if all && evict_active_caches {
            self.layers.plan.clear();
            self.layers.target_binds.clear();
            self.layers.hazards.clear();
            self.layers.top_scopes = Vec::new();
        }
        if !all {
            self.layers.encode_tracker.prune_finished();
        }
        let max_targets = self.layers.spare_policy.max_targets;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        for t in fx.retained.drain(..) {
            if let Some((node, _)) = t.cache {
                resident.remove(&node);
            }
        }
        for rt in fx.tiled.retained.drain(..) {
            resident.remove(&rt.key.node);
        }
        fx.trim_spare_impl(0, max_targets);
        if all {
            if evict_active_caches {
                for slot in fx.targets.drain(..) {
                    if let Some((node, _)) = slot.and_then(|t| t.cache) {
                        resident.remove(&node);
                    }
                }
                for al in fx.tiled.active.drain(..) {
                    resident.remove(&al.node);
                }
                fx.tiled.by_layer.clear();
                fx.tiled.clear_resize_flight();
                fx.plan.clear();
                fx.inline_cutouts.clear();
                fx.planner.dispositions.clear();
                fx.plan_guard = None;
                fx.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
                fx.has_invalidated_image_cache = false;
            } else {
                for slot in &mut fx.targets {
                    if slot.as_ref().is_some_and(|t| t.cache.is_none()) {
                        *slot = None;
                    } else if let Some(t) = slot.as_mut() {
                        if !t.cached_images.is_empty() {
                            if let Some((node, _)) = t.cache.take() {
                                resident.remove(&node);
                            }
                            *slot = None;
                        } else {
                            t.blur = None;
                        }
                    }
                }
                let _ = fx.tiled.evict_image_backed_active(Some(resident));
            }
            fx.scroll_fade_blur.release_targets();
            fx.drop_shadow.release_targets();
            if let Some(re) = fx.render_effect.as_mut() { re.release(); }
            fx.blur_atlas.release_targets();
            fx.release_blur_pool();
        } else {
            let has_unsubmitted =
                self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
                    || self.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0;
            if !has_unsubmitted && release_ephemeral_targets_at_rest(fx) {
                fx.plan_guard = None;
                self.uploads.invalidate_ui_baseline();
            }
        }
    }

    fn give_back_layers_post_impl(&mut self, all: bool) {
        if !all && let Some(fx) = self.layers.fx.layers_mut() {
            fx.blur_atlas.scratch.clear_and_shrink();
        }
        self.trim_layer_slabs_impl();
        self.drop_cached_hit_scratches();
        if let Some(d) = self.layers.fx.layers_mut().and_then(|fx| fx.difference.as_mut()) {
            d.give_back();
        }
        if let Some(fx) = self.layers.fx.layers_mut()
            && !fx.has_active_render_blur()
        {
            fx.release_blur_pool();
        }
    }

    fn trim_unused_layers_pre_impl(
        &mut self,
        resident: &mut rune_core::HashMap<u64, u64>,
    ) {
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let stamp = fx.frame_stamp;
        fx.retained.retain(|t| {
            let keep = stamp.saturating_sub(t.last_used) < super::RETAINED_TRIM_GRACE_FRAMES;
            if !keep && let Some((node, _)) = t.cache {
                resident.remove(&node);
            }
            keep
        });
        fx.tiled.retained.retain(|rt| {
            let keep = stamp.saturating_sub(rt.target.last_used) < super::RETAINED_TRIM_GRACE_FRAMES;
            if !keep {
                resident.remove(&rt.key.node);
            }
            keep
        });
        for t in fx.retained.iter_mut().chain(&mut fx.spare) {
            t.blur = None;
            t.shader = None;
        }
        self.drop_cached_hit_scratches();
        if let Some(fx) = self.layers.fx.layers_mut() {
            if !fx.blur_atlas.has_active() {
                fx.blur_atlas.release_targets();
            }
            if !fx.has_active_render_blur() {
                fx.release_blur_pool();
            }
        }
    }

    fn trim_unused_layers_post_impl(&mut self, bpp: u64, trimmed_unfocused: bool) {
        let grace = self.layers.spare_policy.trim_grace_frames;
        if !trimmed_unfocused
            && let Some(fx) = self.layers.fx.layers_mut()
        {
            let stamp = fx.frame_stamp;
            fx.trim_spare_aged(
                stamp,
                grace,
                WARM_SPARE_TARGETS,
                warm_spare_bytes(bpp),
            );
        }
        self.trim_layer_slabs_impl();
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersRestSpare2FxExt {
    fn invalidate_layer_format_layers_impl(&mut self);
    fn give_back_layers_pre_impl(&mut self, p0: bool, p1: bool, p2: &mut rune_core::HashMap<u64, u64>);
    fn give_back_layers_post_impl(&mut self, p0: bool);
    fn trim_unused_layers_pre_impl(&mut self, p0: &mut rune_core::HashMap<u64, u64>);
    fn trim_unused_layers_post_impl(&mut self, p0: u64, p1: bool);
}

#[cfg(test)]
#[path = "spare_tests.rs"]
mod tests;
