//! CPU heap accounting (`rune.render.damage`) and 2×-hysteresis soft trimming for partial-damage
//! culling scratch and retained hazard snapshots.

#![forbid(unsafe_code)]

use super::cull::{CullScratch, Runs, UnitBlock};
#[cfg(not(target_arch = "wasm32"))]
use super::cull::{LoopUnitsState, PresentBaseline};
use super::hazards::{BlurHazard, LayerHazard, RetainedHazards};
use super::retained::{
    ClearQuadCache, Retained, RetainedDamagePolicy, RetainedEvent, RetainedState,
};
use super::{DamageState, Instance, MAX_RECTS, Renderer, Slots, lock};

/// Rust-heap breakdown gauge tracking partial-damage CPU scratch (`CullScratch`, `HazardScratch`,
/// `RetainedHazards`, cached `cycle` / `loop_units`, and armed rect/run buffers).
pub static DAMAGE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.damage");

#[inline]
pub(super) fn runs_heap_bytes(runs: &Runs) -> usize {
    let outer = runs
        .capacity()
        .saturating_mul(std::mem::size_of::<Vec<std::ops::Range<u32>>>());
    let inner: usize = runs
        .iter()
        .map(|r| {
            r.capacity()
                .saturating_mul(std::mem::size_of::<std::ops::Range<u32>>())
        })
        .sum();
    outer.saturating_add(inner)
}

#[inline]
pub(super) fn shrink_vec_hysteresis<T>(v: &mut Vec<T>, floor: usize) {
    if v.is_empty() {
        if v.capacity() > 0 {
            *v = Vec::new();
        }
        return;
    }
    let target = v.len().max(floor);
    if v.capacity() > target.saturating_mul(2) {
        v.shrink_to(target);
    }
}

impl CullScratch {
    /// Retained CPU heap bytes across `units`, `unit_blocks`, uniquely stashed `runs`, and `spare`.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let units = self
            .units
            .capacity()
            .saturating_mul(std::mem::size_of::<(std::ops::Range<u32>, [i32; 4])>());
        let blocks = self
            .unit_blocks
            .capacity()
            .saturating_mul(std::mem::size_of::<UnitBlock>());
        let runs = self.runs.as_deref().map_or(0, runs_heap_bytes);
        let spare = runs_heap_bytes(&self.spare);
        units
            .saturating_add(blocks)
            .saturating_add(runs)
            .saturating_add(spare)
    }

    /// Shrinks oversized culling scratch buffers with 2× hysteresis during periodic soft trims
    /// (`Renderer::trim_unused`) while keeping live cached `units` / `unit_blocks` intact.
    pub fn trim_unused(&mut self) {
        shrink_vec_hysteresis(&mut self.units, 1024);
        shrink_vec_hysteresis(&mut self.unit_blocks, 16);
        if let Some(arc) = self.runs.as_mut()
            && let Some(runs) = std::sync::Arc::get_mut(arc)
        {
            shrink_vec_hysteresis(runs, MAX_RECTS);
            for r in runs.iter_mut() {
                shrink_vec_hysteresis(r, 32);
            }
        }
        // A non-empty `Vec` of a non-zero-sized type always has capacity.
        if self.spare.capacity() > 0 {
            self.spare = Vec::new();
        }
    }
}

impl RetainedHazards {
    /// Retained CPU heap bytes across `blurs`, `layers`, and `prefix` snapshots.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let blurs = self
            .blurs
            .capacity()
            .saturating_mul(std::mem::size_of::<BlurHazard>());
        let layers = self
            .layers
            .capacity()
            .saturating_mul(std::mem::size_of::<LayerHazard>());
        let prefix = self
            .prefix
            .capacity()
            .saturating_mul(std::mem::size_of::<Instance>());
        blurs.saturating_add(layers).saturating_add(prefix)
    }

    /// Shrinks oversized retained hazard snapshot vectors with 2× hysteresis while preserving live
    /// entries.
    pub fn trim_unused(&mut self) {
        shrink_vec_hysteresis(&mut self.blurs, 16);
        shrink_vec_hysteresis(&mut self.layers, 16);
        shrink_vec_hysteresis(&mut self.prefix, 64);
    }
}

impl Default for DamageState {
    fn default() -> Self {
        Self {
            retained: RetainedState::default(),
            policy: RetainedDamagePolicy::platform_default(),
            blit: None,
            offset_blit: None,
            clear_transparent: None,
            armed: Vec::new(),
            runs: None,
            scratch: CullScratch::default(),
            hazard_scratch: Default::default(),
            cycle: None,
            #[cfg(not(target_arch = "wasm32"))]
            loop_units: LoopUnitsState::Unsynced,
            layers_reached: false,
            loop_armed: false,
            use_copy: false,
            clear: [0.0; 4],
            drawn: None,
            last_restore: Default::default(),
            copy_ring: super::CopyRing::default(),
            copy_ring_target: super::CopyRingTarget::NonPreserving,
            last_copy_plan: Default::default(),
            scroll_blit: None,
            last_scroll_blit: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            looped: false,
            #[cfg(not(target_arch = "wasm32"))]
            pixel: None,
            slots: Slots::Off,
            #[cfg(not(target_arch = "wasm32"))]
            present_baseline: PresentBaseline::default(),
            clear_quad_cache: ClearQuadCache::default(),
            #[cfg(not(target_arch = "wasm32"))]
            filtered_patched: Vec::new(),
            gauge: procwatch::Lease::empty(&DAMAGE_GAUGE),
        }
    }
}

impl DamageState {
    /// Retained CPU heap bytes across `CullScratch`, `HazardScratch`, `RetainedHazards`,
    /// `cycle`, `loop_units`, `runs` (deduplicated by `Arc` pointer), and `armed` buffers.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let retained_hazards = self
            .retained
            .as_allocated()
            .map_or(0, |r| r.hazards.heap_bytes());
        let armed = self
            .armed
            .capacity()
            .saturating_mul(std::mem::size_of::<[u32; 4]>());
        let scratch_runs_ptr = self.scratch.runs.as_ref().map(std::sync::Arc::as_ptr);
        // `Option<&_>` is `Copy`: resolve the cycle's cull once for both readings below.
        let cycle_cull = self.cycle.as_ref().and_then(|(_, res)| res.as_ref().ok());
        let cycle_runs_ptr = cycle_cull.map(|cull| std::sync::Arc::as_ptr(&cull.1));
        let cycle_bytes = cycle_cull.map_or(0, |cull| {
            let rects = cull
                .0
                .capacity()
                .saturating_mul(std::mem::size_of::<[u32; 4]>());
            let runs = if Some(std::sync::Arc::as_ptr(&cull.1)) == scratch_runs_ptr {
                0
            } else {
                runs_heap_bytes(&cull.1)
            };
            rects.saturating_add(runs)
        });
        let active_runs = self.runs.as_ref().map_or(0, |arc| {
            let ptr = std::sync::Arc::as_ptr(arc);
            if Some(ptr) == scratch_runs_ptr || Some(ptr) == cycle_runs_ptr {
                0
            } else {
                runs_heap_bytes(arc)
            }
        });
        #[cfg(not(target_arch = "wasm32"))]
        let loop_units_bytes = self.loop_units.heap_bytes().saturating_add(
            self.filtered_patched
                .capacity()
                .saturating_mul(std::mem::size_of::<u32>()),
        );
        #[cfg(target_arch = "wasm32")]
        let loop_units_bytes = 0;
        self.scratch
            .heap_bytes()
            .saturating_add(self.hazard_scratch.heap_bytes())
            .saturating_add(retained_hazards)
            .saturating_add(armed)
            .saturating_add(cycle_bytes)
            .saturating_add(active_runs)
            .saturating_add(loop_units_bytes)
    }

    /// Syncs `rune.render.damage` with [`Self::heap_bytes`].
    #[inline]
    pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.heap_bytes());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    /// Periodic soft trim (`Renderer::trim_unused`): shrinks `CullScratch`, `HazardScratch`,
    /// `RetainedHazards`, and `armed` with 2× hysteresis while preserving live cached units and
    /// retained damage state, then syncs `rune.render.damage`.
    pub fn trim_unused(&mut self) {
        self.scratch.trim_unused();
        self.hazard_scratch.trim_unused();
        if let Some((r, _)) = self.retained.as_allocated_mut() {
            r.hazards.trim_unused();
        }
        if self.armed.is_empty() && self.armed.capacity() > MAX_RECTS {
            self.armed.shrink_to(MAX_RECTS);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            shrink_vec_hysteresis(&mut self.filtered_patched, 64);
            self.loop_units.trim_unused();
        }
        self.sync_gauge();
    }

    pub(super) fn clear_retained(&mut self) -> Option<Retained> {
        self.clear_retained_with(RetainedEvent::Release)
    }

    pub(super) fn clear_retained_with(&mut self, event: RetainedEvent) -> Option<Retained> {
        let policy = self.policy;
        let (_, retired) = self.retained.step_with_policy(event, policy);
        (self.runs, self.drawn, self.cycle) = (None, None, None);
        self.armed.clear();
        self.armed.shrink_to_fit();
        self.scratch.clear_and_shrink();
        self.hazard_scratch.clear_and_shrink();
        (
            self.layers_reached,
            self.loop_armed,
            self.slots,
            self.use_copy,
            self.last_restore,
        ) = (false, false, Slots::Off, false, Default::default());
        self.copy_ring.reset();
        self.copy_ring_target = super::CopyRingTarget::NonPreserving;
        self.last_copy_plan = Default::default();
        self.scroll_blit = None;
        self.last_scroll_blit = Default::default();
        self.clear_quad_cache.invalidate();
        #[cfg(not(target_arch = "wasm32"))]
        {
            (
                self.loop_units,
                self.pixel,
                self.looped,
                self.present_baseline,
            ) = (
                LoopUnitsState::Unsynced,
                None,
                false,
                PresentBaseline::Stale,
            );
            self.filtered_patched.clear();
            self.filtered_patched.shrink_to_fit();
        }
        self.sync_gauge();
        retired
    }
}

impl Renderer {
    /// Drops the retained frame and blit pipeline after the renderer's target format changed
    /// (`Renderer::try_set_format`) so the next armed frame rebuilds them for the new format.
    pub fn invalidate_damage(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        drop(d.clear_retained());
        d.blit = None;
        d.offset_blit = None;
        d.clear_transparent = None;
    }

    /// Drops the retained full-window partial-damage `"last frame"` texture without rebuilding the
    /// renderer or its blit/clear pipelines. The next eligible partial-damage sequence recreates
    /// only the texture lazily on demand.
    pub fn release_damage_copy(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        drop(d.clear_retained());
    }

    /// Drops the retained full-window damage texture at hidden/parked rest (`give_back(true)`,
    /// `clear_for_park`), returning `true` if an allocated texture was released. Keeps blit/clear
    /// pipelines so the next armed frame recreates only the texture (`KeptDraw::Whole`).
    pub fn release_damage_retained(&mut self) -> bool {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        let retired = d.clear_retained_with(RetainedEvent::Release);
        let dropped = retired.is_some();
        drop(retired);
        dropped
    }

    /// Drops the retained full-window damage texture at visible idle rest (`give_back(false)`)
    /// across all platforms without blocking on GPU work, returning `true` if an allocated
    /// texture was released. Keeps blit/clear pipelines warm.
    pub fn trim_damage_idle(&mut self) -> bool {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        let retired = d.clear_retained_with(RetainedEvent::IdleTrim);
        let dropped = retired.is_some();
        drop(retired);
        dropped
    }

    /// Records native window focus transitions on retained partial damage (`false` arms the
    /// `2 s` sustained-unfocus release timer; `true` clears it and resumes normal priming).
    pub fn set_window_focused(&mut self, focused: bool) -> bool {
        self.set_window_focused_at(focused, rune_core::time::now())
    }

    /// Deterministic clock-injected variant of [`Self::set_window_focused`].
    pub fn set_window_focused_at(&mut self, focused: bool, now: rune_core::time::Instant) -> bool {
        let dropped = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            let policy = d.policy;
            let (_, retired) = d
                .retained
                .step_with_clock(RetainedEvent::WindowFocus { focused }, policy, || now);
            let dropped = retired.is_some();
            if dropped {
                d.copy_ring.reset();
                d.sync_gauge();
            }
            drop(retired);
            dropped
        };
        if !focused && !dropped {
            let _ = self.mark_damage_retained_volatile();
        }
        dropped
    }

    /// Whether the window has been unfocused for at least `UNFOCUSED_RETAINED_RELEASE_AFTER` (`2 s`),
    /// avoiding `time::now()` while the window is focused.
    #[inline]
    pub fn is_damage_sustained_unfocused(&self) -> bool {
        lock(&self.damage)
            .retained
            .unfocused_since()
            .is_some_and(|since| {
                rune_core::time::now().saturating_duration_since(since)
                    >= super::retained::UNFOCUSED_RETAINED_RELEASE_AFTER
            })
    }

    /// Whether the window has been unfocused for at least `UNFOCUSED_RETAINED_RELEASE_AFTER` (`2 s`).
    #[inline]
    pub fn is_damage_sustained_unfocused_at(&self, now: rune_core::time::Instant) -> bool {
        lock(&self.damage).retained.is_sustained_unfocused(now)
    }

    /// Records native window focus changes on the renderer and immediately reclaims retained
    /// damage and spare layers if the window has already been unfocused for `>= 2 s`.
    pub fn on_window_focus(&mut self, focused: bool) -> bool {
        let now = rune_core::time::now();
        let dropped = self.set_window_focused_at(focused, now);
        if !focused && (dropped || self.is_damage_sustained_unfocused_at(now)) {
            return self.trim_unfocused_resources(now) || dropped;
        }
        dropped
    }

    /// Fast per-frame production check: once an unfocused window crosses the `2 s` threshold and
    /// still holds `retained_damage` or spare layers, releases both immediately (zero `time::now`
    /// cost while focused).
    #[inline]
    pub(crate) fn maybe_trim_unfocused_resources(&mut self) -> bool {
        let now = {
            let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
            let Some(since) = d.retained.unfocused_since() else {
                return false;
            };
            let has_spares = self.layers.has_spares();
            if d.retained.as_allocated().is_none() && !has_spares {
                return false;
            }
            let now = rune_core::time::now();
            if now.saturating_duration_since(since)
                < super::retained::UNFOCUSED_RETAINED_RELEASE_AFTER
            {
                return false;
            }
            if !has_spares && !d.retained.is_retained_unfocused_expired(now) {
                return false;
            }
            now
        };
        self.trim_unfocused_resources(now)
    }

    /// Releases retained partial damage and all spare layer targets once the window has been
    /// unfocused for at least `UNFOCUSED_RETAINED_RELEASE_AFTER` (`2 s`).
    pub fn trim_unfocused_resources(&mut self, now: rune_core::time::Instant) -> bool {
        if !self.is_damage_sustained_unfocused_at(now) {
            return false;
        }
        let dropped_damage = self.trim_damage_active_at(now);
        let had_spares = self.layers.has_spares();
        self.layers.trim_spare(0);
        self.trim_layer_slabs();
        self.sync_layers_and_staging_gauges();
        dropped_damage || had_spares
    }

    /// Marks any allocated retained partial-damage texture `Volatile` on Apple Metal backends
    /// **only** after a non-blocking zero-timeout device poll confirms the GPU queue is completely
    /// idle (zero in-flight command buffers referencing the texture). Returns `true` if marked.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn mark_damage_retained_volatile(&mut self) -> bool {
        if self
            .damage
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .retained
            .as_allocated()
            .is_none()
        {
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let gpu_idle = self.live_device_for_trim().is_some_and(|device| {
            matches!(
                rune_gpu::health::poll(
                    &device,
                    rune_gpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(std::time::Duration::ZERO),
                    },
                ),
                Ok(rune_gpu::PollStatus::QueueEmpty)
            )
        });
        #[cfg(target_arch = "wasm32")]
        let gpu_idle = false;
        self.mark_damage_retained_volatile_if_confirmed_idle(gpu_idle)
    }

    /// Marks any allocated retained partial-damage texture `Volatile` when the caller has already
    /// confirmed via a zero-timeout device poll that the GPU queue is completely idle.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn mark_damage_retained_volatile_if_confirmed_idle(&mut self, gpu_idle: bool) -> bool {
        if !gpu_idle {
            return false;
        }
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = d.retained.as_allocated() {
            super::retained::purge::mark_volatile(r);
            true
        } else {
            false
        }
    }

    /// Re-promotes any allocated retained partial-damage texture back to `NonVolatile` via
    /// `promote`; if the OS reclaimed its pages (`PurgeableState::Empty`), drops it and resets
    /// retained damage to `Cold` (returning `true` when invalidated so callers never draw garbage).
    pub fn promote_damage_retained_with(
        &mut self,
        promote: impl FnMut(&rune_gpu::Texture) -> Option<rune_gpu::PurgeableState>,
    ) -> bool {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        let retired = d.retained.promote_or_invalidate_with(promote);
        let invalidated = retired.is_some();
        if invalidated {
            d.copy_ring.reset();
            d.sync_gauge();
        }
        drop(retired);
        invalidated
    }

    /// Releases stale damage and resets the copy ring after `16` non-partial draws,
    /// `2 s` behind or current without a partial draw, or `2 s` of window unfocus.
    /// Blit/clear pipelines stay warm.
    pub fn trim_damage_active(&mut self) -> bool {
        self.trim_damage_active_at(rune_core::time::now())
    }

    /// Deterministic clock-injected variant of [`Self::trim_damage_active`].
    pub fn trim_damage_active_at(&mut self, now: rune_core::time::Instant) -> bool {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        let policy = d.policy;
        let (_, retired) = d
            .retained
            .step_with_clock(RetainedEvent::ActiveTrim, policy, || now);
        let dropped = retired.is_some();
        let retired_scroll = if dropped {
            d.copy_ring.reset();
            d.sync_gauge();
            None
        } else {
            d.retained.take_scroll_back()
        };
        drop(retired);
        drop(retired_scroll);
        dropped
    }

    /// Clears cached culling units when visible rest drops the UI instance shadow.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn clear_damage_loop_units(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        d.loop_units.invalidate();
        d.scratch.clear_units_cache();
        d.sync_gauge();
    }

    /// Synchronizes `DamageState::loop_units` with `Uploads::baseline` after `write_instances`:
    /// promotes a pending `arm_loop` cache to `Synced` only when `uploaded_patched && d.loop_armed`;
    /// every non-loop upload invalidates synchronization while retaining uniquely owned capacity in
    /// `Recycled`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn sync_damage_loop_units_after_prepare(&mut self, uploaded_patched: bool) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        if d.loop_units.is_none() {
            return;
        }
        let prev_bytes = d.loop_units.heap_bytes();
        d.loop_units.on_prepare(uploaded_patched && d.loop_armed);
        if d.loop_units.heap_bytes() != prev_bytes {
            d.sync_gauge();
        }
    }

    /// Periodic soft trim for partial-damage CPU scratch (`DamageState::trim_unused`), invoked
    /// during `Renderer::trim_unused` and `Renderer::give_back`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn trim_damage_unused(&mut self) {
        let d = self.damage.get_mut().unwrap_or_else(|e| e.into_inner());
        d.trim_unused();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_damage_loop_units(&self) -> bool {
        lock(&self.damage).loop_units.is_some()
    }

    /// Logical bytes, distinct GPU texture count (`1`, or `2` while `scroll_back` is allocated),
    /// and `current` validity of the retained partial-damage textures (`None` while deferred).
    pub fn retained_damage_residency_with_count(&self) -> Option<(u64, u32, bool)> {
        let d = lock(&self.damage);
        let r = d.retained.as_allocated()?;
        let base = crate::residency::texture_logical_bytes(&r.texture);
        let (scroll, count) = match &r.scroll_back {
            Some(b) => (crate::residency::texture_logical_bytes(&b.texture), 2u32),
            None => (0, 1u32),
        };
        Some((
            base.saturating_add(scroll),
            count,
            d.retained.as_current().is_some(),
        ))
    }

    /// Logical bytes and `current` validity of the retained damage texture (`None` while deferred).
    pub fn retained_damage_residency(&self) -> Option<(u64, bool)> {
        self.retained_damage_residency_with_count()
            .map(|(bytes, _, current)| (bytes, current))
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn has_retained_damage(&self) -> bool {
        lock(&self.damage).retained.is_allocated()
    }
}

#[cfg(test)]
#[path = "trim_tests.rs"]
mod trim_tests;
