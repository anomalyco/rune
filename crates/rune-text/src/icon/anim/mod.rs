//! Monochrome SMIL SVG icon animation evaluator and double-buffered glyph-atlas tile cache.
//!
//! Only monochrome (`currentColor`) icons animate. Multi-colour icons stay static via
//! [`super::color`] (avoiding per-frame `usvg` parsing/rendering on the UI thread).
//!
//! Each live animated icon uses a pair of `(px + 2) × (px + 2)` slots in the glyph atlas
//! (`Atlas::put_bordered` / `Atlas::write_bordered`) and flips between them **only** when the
//! quantized coverage bytes actually change. That keeps colour tinting on the GPU (`KIND_GLYPH`),
//! avoids `ImageAtlas` / `Plan::All("image")` full-window redraws on Windows, and skips flat holds
//! via `AnimState::WaitingUntil`.

mod eval;
pub(crate) mod parse;
mod slot;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune_motion::{AnimPlayback, AnimRate, PlaybackClock};
use zeno::Point;

use super::Facing;
use super::dynamic::{IconCacheKey, IconData};
use crate::atlas::{ATLAS_SIZE, Atlas, GlyphQuad, InPlaceAtlas};
use eval::{LayerPool, NodeOverrides, RenderScope};
pub(super) use eval::local_ctm_is_safe;
use parse::CompiledAnim;
pub(crate) use parse::{CompileOutcome, compile, may_be_animated};
use slot::{
    EvalResult, PlanEntry, ProbedFrame, ProbedMeta, SlotEntry, SlotKey, evict_dynamic_entry,
    evict_dynamic_plans_for, make_quad, slot_key, touch_entry_slots,
};

/// Hard cap on distinct compiled animation plans retained per `TextSystem`.
const MAX_CACHED_PLANS: usize = 256;
/// Byte budget for compiled animation plans retained per `TextSystem`.
const PLAN_BYTES_BUDGET: usize = 2 * 1024 * 1024;
/// Hard cap on active double-buffered animated icon slots retained per `TextSystem`.
const MAX_SLOTS: usize = 512;
/// CPU byte budget for cached coverage buffers (`last_cov` + probed `next.cov`).
const COVERAGE_BUDGET: usize = 2 * 1024 * 1024;
/// Maximum forward probes per frame when scanning for the next quantized pixel change.
const MAX_PIXEL_PROBES: usize = 12;

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

/// Motion state of an animated icon at the sampled time.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnimState {
    /// At least one track is actively interpolating right now. Returned by `frame_quad` under
    /// [`AnimRate::DISPLAY_RATE`] so the host rides the display link; positive capped rates pace
    /// moving tracks into [`Self::WaitingUntil`] at the next quantized pixel change.
    Moving,
    /// Sleep and wake once at the returned runtime timestamp (seconds) — either for the next
    /// quantized pixel change during active motion (at the configured capped rate) or after a
    /// flat hold / `begin` wait / discrete plateau / timed `<set>`.
    WaitingUntil(f64),
    /// All finite tracks have finished (or `<set>` without `dur` has already applied), or
    /// playback is paused/seeked: stop scheduling frames and re-enable `El::cache` / `PaintKeep`.
    Finished,
}

/// Output of [`crate::TextSystem::animated_icon_quad`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct AnimatedQuad {
    pub quad: GlyphQuad,
    pub state: AnimState,
    /// True when this call wrote/flipped the atlas slot; false when quantized pixels matched the
    /// already-displayed slot (allowing `loop_step` / `is_unchanged` to skip presenting).
    pub changed: bool,
}

/// Playback sampling inputs for [`AnimatedIcons::frame_quad_controlled`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PlaybackInput {
    pub playback: AnimPlayback,
    pub clock: PlaybackClock,
    pub reduced_motion: bool,
}

impl PlaybackInput {
    #[inline]
    pub const fn auto() -> Self {
        Self { playback: AnimPlayback::AUTO, clock: PlaybackClock::new(), reduced_motion: false }
    }
}

/// Result of rendering an icon's static `t = 0` resting frame when SMIL tags are present.
pub(crate) enum RestCoverage {
    /// Compiled animated SVG rendered at `t = 0.0`.
    Rendered(Vec<u8>),
    /// Well-formed SVG within all caps with no supported SMIL tracks (safe for static parser).
    StaticFallback,
    /// Hostile/cap-exceeding or malformed SVG (caller must return empty coverage).
    Rejected,
}

#[derive(Default)]
pub(crate) struct AnimatedIcons {
    plans: FxMap<IconCacheKey, PlanEntry>,
    plan_bytes: usize,
    slots: FxMap<SlotKey, SlotEntry>,
    cov_bytes: usize,
    use_clock: u64,
    /// Reusable per-frame scratch buffers (zero heap allocation in steady state).
    scratch_cov: Vec<u8>,
    scratch_probe_cov: Vec<u8>,
    scratch_buf: Vec<u8>,
    scratch_layers: LayerPool,
    scratch_overrides: Vec<NodeOverrides>,
    scratch_scopes: Vec<RenderScope>,
    has_any: bool,
    gauge: crate::layout::cache::CacheLease,
    #[cfg(test)]
    rasterizations: usize,
}

impl AnimatedIcons {
    #[inline]
    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() { return; }
        let ov = self.scratch_overrides.capacity() * std::mem::size_of::<NodeOverrides>()
            + self.scratch_overrides.iter().map(NodeOverrides::heap_bytes).sum::<usize>();
        let sc = self.scratch_scopes.capacity() * std::mem::size_of::<RenderScope>();
        let scratch = self.scratch_cov.capacity() + self.scratch_probe_cov.capacity() + self.scratch_buf.capacity() + self.scratch_layers.bytes() + ov + sc;
        self.gauge.set(self.plan_bytes.saturating_add(self.cov_bytes).saturating_add(scratch));
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize { self.slots.len() }

    #[inline]
    pub(crate) fn has_any(&self) -> bool { self.has_any }

    #[inline]
    pub(crate) fn has_slots(&self) -> bool { !self.slots.is_empty() }

    /// Frees cached double-buffered atlas slots and coverage buffers while keeping compiled plans.
    pub(crate) fn release_slots(&mut self) {
        (self.slots, self.cov_bytes) = (FxMap::default(), 0);
        (self.scratch_cov, self.scratch_probe_cov, self.scratch_buf) = (Vec::new(), Vec::new(), Vec::new());
        self.scratch_layers.trim();
        (self.scratch_overrides, self.scratch_scopes) = (Vec::new(), Vec::new());
        self.sync_gauge();
    }

    /// Evicts unused slots (and speculative probed frames at full rest) and drops peak scratch.
    pub(crate) fn trim(&mut self, keep_held: bool) {
        self.cov_bytes = slot::trim_slots(&mut self.slots, keep_held);
        let pcap = self.plans.len().saturating_mul(2).max(16);
        if self.plans.capacity() > pcap { self.plans.shrink_to(pcap); }
        (self.scratch_cov, self.scratch_probe_cov, self.scratch_buf) = (Vec::new(), Vec::new(), Vec::new());
        self.scratch_layers.trim();
        (self.scratch_overrides, self.scratch_scopes) = (Vec::new(), Vec::new());
        self.sync_gauge();
    }

    #[inline]
    pub(crate) fn has_plan(&self, icon_key: IconCacheKey) -> bool {
        self.plans.contains_key(&icon_key)
    }

    pub(crate) fn evict_dynamic(&mut self, id: u64) {
        if evict_dynamic_entry(id, &mut self.plans, &mut self.plan_bytes, &mut self.slots, &mut self.cov_bytes) {
            self.has_any = !self.plans.is_empty();
            self.sync_gauge();
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        if !self.has_any { return; }
        if self.cov_bytes > COVERAGE_BUDGET || self.slots.len() > MAX_SLOTS {
            self.slots.retain(|_, e| e.used);
            self.cov_bytes = self.slots.values().map(SlotEntry::decoded_bytes).sum();
            self.sync_gauge();
        }
        for e in self.slots.values_mut() { e.used = false; }
    }

    /// Registers a compiled monochrome animation for `icon_key`, evicting unused dynamic plans
    /// LRU-first when needed while never evicting static catalog plans.
    pub(crate) fn insert_plan(&mut self, icon_key: IconCacheKey, plan: CompiledAnim) -> bool {
        let new_bytes = plan.estimated_bytes();
        let old_bytes = self.plans.get(&icon_key).map_or(0, |e| e.plan.estimated_bytes());
        let adding_entry = !self.plans.contains_key(&icon_key);
        let before_plans = self.plans.len();
        if (adding_entry && self.plans.len() >= MAX_CACHED_PLANS)
            || self.plan_bytes.saturating_sub(old_bytes).saturating_add(new_bytes) > PLAN_BYTES_BUDGET
        {
            evict_dynamic_plans_for(
                &mut self.plans, &mut self.plan_bytes, &mut self.slots, &mut self.cov_bytes,
                icon_key, adding_entry, old_bytes, new_bytes, MAX_CACHED_PLANS, PLAN_BYTES_BUDGET,
            );
        }
        if (adding_entry && self.plans.len() >= MAX_CACHED_PLANS)
            || self.plan_bytes.saturating_sub(old_bytes).saturating_add(new_bytes) > PLAN_BYTES_BUDGET
        {
            if self.plans.len() != before_plans {
                self.has_any = !self.plans.is_empty();
                self.sync_gauge();
            }
            return false;
        }
        let last_use = self.next_use();
        self.plan_bytes = self.plan_bytes.saturating_sub(old_bytes) + new_bytes;
        self.plans.insert(icon_key, PlanEntry { plan, last_use });
        self.has_any = true;
        self.sync_gauge();
        true
    }

    #[inline]
    pub(crate) fn is_finite(&self, icon_key: IconCacheKey) -> bool {
        self.plans.get(&icon_key).is_some_and(|e| !e.plan.has_indefinite)
    }

    /// Natural clip duration (seconds) and whether any track repeats indefinitely.
    #[inline]
    pub(crate) fn clip_info(&self, icon_key: IconCacheKey) -> Option<(f64, bool)> {
        self.plans.get(&icon_key).map(|e| (e.plan.duration(), e.plan.has_indefinite))
    }

    /// Whether the animation for `icon_key` is still live (moving or waiting for a future segment)
    /// at runtime time `t` (with `mount_t` used for finite-only icons).
    pub(crate) fn is_live_at(&self, icon_key: IconCacheKey, t: f64, mount_t: f64) -> bool {
        let Some(entry) = self.plans.get(&icon_key) else { return false };
        let plan = &entry.plan;
        let sample_t = if plan.has_indefinite { t } else { (t - mount_t).max(0.0) };
        plan.state_at(sample_t, t) != AnimState::Finished
    }

    /// Whether the animation for `icon_key` is live under `input` at runtime time `t`.
    pub(crate) fn is_live_controlled(&self, icon_key: IconCacheKey, t: f64, input: PlaybackInput) -> bool {
        let Some(entry) = self.plans.get(&icon_key) else { return false };
        let plan = &entry.plan;
        if input.playback.is_auto() {
            if input.reduced_motion {
                return false;
            }
            let sample = input.clock.peek(input.playback, plan.duration(), plan.has_indefinite, t, false);
            return plan.state_at(sample.sample_t, t) != AnimState::Finished;
        }
        input.clock.is_live(input.playback, plan.duration(), plan.has_indefinite, t, input.reduced_motion)
    }

    /// Renders `icon`'s `t = 0.0` resting frame (for reduced motion / static fallback),
    /// distinguishing hostile-cap rejection from benign SVGs with unsupported SMIL attributes.
    pub(crate) fn render_rest_coverage(icon: IconData<'_>, px: u32, size: f32, origin: Point, stroke_scale: f32) -> RestCoverage {
        let plan = match compile(icon.body, icon.view) {
            CompileOutcome::Animated(plan) => plan,
            CompileOutcome::StaticOnly => return RestCoverage::StaticFallback,
            CompileOutcome::Rejected => return RestCoverage::Rejected,
        };
        let Some(len) = (px as usize).checked_mul(px as usize) else {
            return RestCoverage::Rejected;
        };
        let mut cov = vec![0u8; len];
        let mut buf = vec![0u8; len];
        let mut layers = LayerPool::default();
        let mut ov = Vec::new();
        let mut scopes = Vec::with_capacity(parse::MAX_DEPTH);
        plan.render_into(px, size, origin, stroke_scale, 0.0, 0.0, &mut cov, &mut buf, &mut layers, &mut ov, &mut scopes);
        RestCoverage::Rendered(cov)
    }

    /// True iff `icon_ptr` already has both double-buffered atlas tiles resident on non-evicted
    /// pages, so `loop_step` can update it strictly via `write_bordered` without ever calling
    /// `Atlas::put_bordered` or evicting a glyph page.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn slots_ready(
        &self,
        atlas: &Atlas,
        icon_ptr: IconCacheKey,
        (px, size): (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        playback: AnimPlayback,
        scope_id: u64,
    ) -> bool {
        if px == 0 || px + 4 > ATLAS_SIZE {
            return false;
        }
        let Some(plan) = self.plans.get(&icon_ptr).map(|e| &e.plan) else { return false };
        let (scale_q, _) = super::stroke_scale::quantize(stroke_scale);
        let key = slot_key(icon_ptr, px, size, facing, scale_q, rate, plan.has_indefinite, playback, scope_id);
        let Some(entry) = self.slots.get(&key) else { return false };
        entry.slots.iter().all(|slot| {
            slot.is_some_and(|(s, epoch)| u32::from(s.w) == px + 2 && u32::from(s.h) == px + 2 && atlas.page_gen(u16::from(s.page)) == epoch)
        })
    }

    #[inline]
    fn next_use(&mut self) -> u64 {
        self.use_clock = self.use_clock.wrapping_add(1);
        self.use_clock
    }

    /// Evicts unused slots (LRU-first) — and, if only bytes remain tight, drops speculative
    /// `ProbedFrame` buffers on other slots — until adding `extra_entries` and `extra_bytes` fits
    /// within `MAX_SLOTS` and `COVERAGE_BUDGET`. Never evicts `exclude` or any slot with `used`.
    fn evict_for(&mut self, exclude: Option<SlotKey>, extra_entries: usize, extra_bytes: usize) -> bool {
        while self.slots.len() + extra_entries > MAX_SLOTS || self.cov_bytes + extra_bytes > COVERAGE_BUDGET {
            let victim = self
                .slots
                .iter()
                .filter(|&(&k, e)| !e.used && exclude != Some(k))
                .min_by_key(|(_, e)| e.last_use)
                .map(|(&k, _)| k);
            let Some(k) = victim else { break };
            if let Some(removed) = self.slots.remove(&k) {
                self.cov_bytes = self.cov_bytes.saturating_sub(removed.decoded_bytes());
            }
        }
        if self.slots.len() + extra_entries <= MAX_SLOTS && self.cov_bytes + extra_bytes > COVERAGE_BUDGET {
            while self.cov_bytes + extra_bytes > COVERAGE_BUDGET {
                let victim = self
                    .slots
                    .iter()
                    .filter(|&(&k, e)| exclude != Some(k) && e.next.is_some())
                    .min_by_key(|(_, e)| e.last_use)
                    .map(|(&k, _)| k);
                let Some(k) = victim else { break };
                if let Some(entry) = self.slots.get_mut(&k)
                    && let Some(old) = entry.next.take()
                {
                    self.cov_bytes = self.cov_bytes.saturating_sub(old.cov.len());
                }
            }
        }
        self.sync_gauge();
        self.slots.len() + extra_entries <= MAX_SLOTS && self.cov_bytes + extra_bytes <= COVERAGE_BUDGET
    }

    /// Commits `probed` (whose pixels sit in `self.scratch_probe_cov`) and `changes_every_tick`
    /// onto `key`, enforcing `COVERAGE_BUDGET`.
    fn store_probed(&mut self, key: SlotKey, probed: Option<ProbedMeta>, changes_every_tick: bool) {
        let old_next_bytes = self.slots.get(&key).and_then(|e| e.next.as_ref()).map_or(0, |n| n.cov.len());
        match probed {
            Some(meta) => {
                let need = self.scratch_probe_cov.len();
                let delta = need.saturating_sub(old_next_bytes);
                if delta == 0 || self.evict_for(Some(key), 0, delta) {
                    if let Some(entry) = self.slots.get_mut(&key) {
                        self.cov_bytes = self.cov_bytes.saturating_sub(old_next_bytes) + need;
                        match &mut entry.next {
                            Some(existing) => {
                                existing.t = meta.t;
                                existing.sample_t = meta.sample_t;
                                existing.hold_end = meta.hold_end;
                                existing.raw_state = meta.raw_state;
                                existing.cov.resize(need, 0);
                                existing.cov.copy_from_slice(&self.scratch_probe_cov);
                            }
                            None => {
                                entry.next = Some(ProbedFrame {
                                    t: meta.t,
                                    sample_t: meta.sample_t,
                                    hold_end: meta.hold_end,
                                    raw_state: meta.raw_state,
                                    cov: self.scratch_probe_cov.clone(),
                                });
                            }
                        }
                        entry.changes_every_tick = changes_every_tick;
                    }
                } else if let Some(entry) = self.slots.get_mut(&key) {
                    if let Some(old) = entry.next.take() {
                        self.cov_bytes = self.cov_bytes.saturating_sub(old.cov.len());
                    }
                    entry.changes_every_tick = changes_every_tick;
                }
            }
            None => {
                if let Some(entry) = self.slots.get_mut(&key) {
                    if let Some(old) = entry.next.take() {
                        self.cov_bytes = self.cov_bytes.saturating_sub(old.cov.len());
                    }
                    entry.changes_every_tick = changes_every_tick;
                }
            }
        }
        self.sync_gauge();
    }

    /// Evaluates `icon_ptr`'s compiled AST at `(t, sample_t, hold_end)` into `self.scratch_cov`,
    /// reusing a cached probed frame when matched and probing forward along the active playback
    /// direction/speed for capped sampling rates.
    #[allow(clippy::too_many_arguments)]
    fn eval_into_scratch(
        &mut self,
        key: SlotKey,
        icon_ptr: IconCacheKey,
        px: u32,
        snapped_size: f32,
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        sample_t: f64,
        hold_end: bool,
        advancing: bool,
        input: PlaybackInput,
    ) -> Option<EvalResult> {
        let needed = (px as usize).checked_mul(px as usize)?;
        if !self.plans.contains_key(&icon_ptr) {
            return None;
        }
        self.scratch_cov.resize(needed, 0);

        let (prev_fast, prev_last_t, prev_pb, hit_next) = match self.slots.get(&key) {
            Some(e) => (
                Some(e.changes_every_tick),
                Some(e.last_t),
                Some(e.last_playback),
                e.matches_next(t, sample_t, hold_end, input.playback, needed),
            ),
            None => (None, None, None, false),
        };

        let raw_state = if hit_next {
            let next = self.slots.get(&key)?.next.as_ref()?;
            self.scratch_cov.copy_from_slice(&next.cov);
            next.raw_state
        } else {
            self.scratch_buf.resize(needed, 0);
            let plan = &self.plans.get(&icon_ptr)?.plan;
            let rs = plan.render_into_at(
                px,
                snapped_size,
                Point::new(0.0, 0.0),
                stroke_scale,
                sample_t,
                t,
                hold_end,
                &mut self.scratch_cov,
                &mut self.scratch_buf,
                &mut self.scratch_layers,
                &mut self.scratch_overrides,
                &mut self.scratch_scopes,
            );
            #[cfg(test)]
            {
                self.rasterizations += 1;
            }
            if facing == Facing::Mirrored {
                self.scratch_cov.chunks_exact_mut(px as usize).for_each(<[u8]>::reverse);
            }
            if input.playback.is_auto() {
                rs
            } else if advancing {
                AnimState::Moving
            } else {
                AnimState::Finished
            }
        };

        if raw_state != AnimState::Moving {
            return Some(EvalResult { state: raw_state, probed: None, changes_every_tick: false });
        }

        // Display-rate mode: ride the display link (1 raster per vsync, zero forward probes),
        // letting callers skip atlas writes and UV flips whenever quantized pixels are unchanged.
        let Some(step) = rate.step_secs().filter(|&s| t + s > t) else {
            return Some(EvalResult { state: AnimState::Moving, probed: None, changes_every_tick: false });
        };

        // Skip speculative probing when this icon already changes on every `step` tick under the
        // same playback config and produced new quantized pixels now (1 raster instead of 2).
        let skip_probe = prev_pb == Some(input.playback)
            && if hit_next {
                prev_fast == Some(true)
            } else {
                prev_fast == Some(true)
                    && prev_last_t.is_some_and(|lt| t >= lt && (t - lt) <= step * 2.0)
                    && self.slots.get(&key).is_some_and(|e| e.last_cov.as_slice() != self.scratch_cov.as_slice())
            };
        if skip_probe {
            return Some(EvalResult {
                state: AnimState::WaitingUntil(t + step),
                probed: None,
                changes_every_tick: true,
            });
        }

        // Pace `Moving` through `WaitingUntil` at `rate`, probing ahead along the active playback
        // trajectory so the next wake lands on a timestamp where quantized coverage bytes differ.
        self.scratch_probe_cov.resize(needed, 0);
        self.scratch_buf.resize(needed, 0);
        let plan = &self.plans.get(&icon_ptr)?.plan;
        let dur = plan.duration();
        let is_indef = plan.has_indefinite;
        let mut chosen = AnimState::WaitingUntil(t + MAX_PIXEL_PROBES as f64 * step);
        let mut probed = None;
        let mut changes_every_tick = false;
        for k in 1..=MAX_PIXEL_PROBES {
            let dt = k as f64 * step;
            let rt = t + dt;
            let (pt, p_hold, p_adv) = if input.playback.is_auto() {
                (sample_t + dt, false, true)
            } else {
                let s = input.clock.peek(input.playback, dur, is_indef, rt, input.reduced_motion);
                (s.sample_t, s.hold_end, s.advancing)
            };
            let rs = plan.render_into_at(
                px,
                snapped_size,
                Point::new(0.0, 0.0),
                stroke_scale,
                pt,
                rt,
                p_hold,
                &mut self.scratch_probe_cov,
                &mut self.scratch_buf,
                &mut self.scratch_layers,
                &mut self.scratch_overrides,
                &mut self.scratch_scopes,
            );
            #[cfg(test)]
            {
                self.rasterizations += 1;
            }
            if facing == Facing::Mirrored {
                self.scratch_probe_cov.chunks_exact_mut(px as usize).for_each(<[u8]>::reverse);
            }
            let ps = if input.playback.is_auto() {
                rs
            } else if p_adv {
                AnimState::Moving
            } else {
                AnimState::Finished
            };
            if self.scratch_probe_cov.as_slice() != self.scratch_cov.as_slice() {
                chosen = AnimState::WaitingUntil(rt);
                probed = Some(ProbedMeta { t: rt, sample_t: pt, hold_end: p_hold, raw_state: ps });
                changes_every_tick = k == 1 && ps == AnimState::Moving;
                break;
            }
            match ps {
                AnimState::Finished => {
                    chosen = AnimState::Finished;
                    break;
                }
                AnimState::WaitingUntil(w) => {
                    chosen = AnimState::WaitingUntil(w);
                    break;
                }
                AnimState::Moving => {}
            }
        }
        Some(EvalResult { state: chosen, probed, changes_every_tick })
    }

    /// Legacy auto-playback wrapper around [`Self::frame_quad_controlled`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad(
        &mut self,
        atlas: &mut Atlas,
        icon_ptr: IconCacheKey,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_controlled(atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, PlaybackInput::auto(), scope_id)
    }

    /// Evaluates `icon_ptr` at runtime time `t` under `input` during a full paint, allocating its
    /// double-buffered glyph-atlas tile pair when needed and flipping between them ONLY when the
    /// quantized coverage bytes changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_controlled(
        &mut self,
        atlas: &mut Atlas,
        icon_ptr: IconCacheKey,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (key, sample_t, hold_end, advancing, snapped_size, stroke_scale) =
            self.quad_inputs(icon_ptr, px, size, facing, stroke_scale, rate, t, mount_t, input, scope_id)?;

        let use_seq = self.next_use();
        if matches!(icon_ptr, IconCacheKey::Dynamic(_)) && let Some(pe) = self.plans.get_mut(&icon_ptr) {
            pe.last_use = use_seq;
        }
        if let Some(entry) = self.slots.get_mut(&key)
            && let Some((slot, epoch)) = entry.slots[entry.cur as usize]
            && atlas.page_gen(u16::from(slot.page)) == epoch
            && entry.can_reuse(t, sample_t, input.playback, hold_end)
        {
            entry.used = true;
            entry.last_use = use_seq;
            touch_entry_slots(atlas, &entry.slots);
            let pending = entry.pending_upload(atlas.upload_gen);
            return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state: entry.last_state, changed: pending });
        }

        let needed = (px as usize).checked_mul(px as usize)?;
        if !self.slots.contains_key(&key) && !self.evict_for(Some(key), 1, needed) {
            return None;
        }

        let eval = self.eval_into_scratch(
            key, icon_ptr, px, snapped_size, facing, stroke_scale, rate, t, sample_t, hold_end, advancing, input,
        )?;
        self.sync_gauge();
        let state = eval.state;

        if self.slots.contains_key(&key) {
            let (valid_cur, same_cov, next_idx, upload_gen) = {
                let entry = self.slots.get(&key)?;
                let cur_slot = entry.slots[entry.cur as usize];
                let valid_cur = cur_slot.filter(|&(s, g)| atlas.page_gen(u16::from(s.page)) == g);
                let same_cov = valid_cur.is_some() && entry.last_cov.as_slice() == self.scratch_cov.as_slice();
                let next_idx = match valid_cur {
                    Some(_) if entry.pending_upload(atlas.upload_gen) => entry.cur as usize,
                    Some(_) => 1 - entry.cur as usize,
                    None => 0,
                };
                (valid_cur, same_cov, next_idx, atlas.upload_gen)
            };

            if let Some((slot, _)) = valid_cur
                && same_cov
            {
                let pending = {
                    let entry = self.slots.get_mut(&key)?;
                    entry.used = true;
                    entry.last_use = use_seq;
                    entry.last_t = t;
                    entry.last_sample_t = sample_t;
                    entry.last_hold_end = hold_end;
                    entry.last_playback = input.playback;
                    entry.last_state = state;
                    touch_entry_slots(atlas, &entry.slots);
                    entry.pending_upload(upload_gen)
                };
                self.store_probed(key, eval.probed, eval.changes_every_tick);
                return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state, changed: pending });
            }

            let existing_target = self.slots.get(&key)?.slots[next_idx];
            let placed = match existing_target {
                Some((slot, epoch)) if atlas.write_bordered(slot, epoch, px, &self.scratch_cov) => (slot, epoch),
                _ => {
                    let fresh = atlas.put_bordered(px, &self.scratch_cov)?;
                    self.slots.get_mut(&key)?.slots[next_idx] = Some(fresh);
                    fresh
                }
            };
            if let Some((other, epoch)) = self.slots.get(&key)?.slots[1 - next_idx]
                && atlas.page_gen(u16::from(other.page)) == epoch
            {
                atlas.touch(u16::from(other.page), other.texels());
            }
            self.record_written(key, next_idx, use_seq, t, sample_t, hold_end, input.playback, state, upload_gen)?;
            self.store_probed(key, eval.probed, eval.changes_every_tick);
            return Some(AnimatedQuad { quad: make_quad(placed.0, origin, px), state, changed: true });
        }

        let first = atlas.put_bordered(px, &self.scratch_cov)?;
        let (slots, active) = match atlas.put_bordered(px, &self.scratch_cov) {
            Some(second) if atlas.page_gen(u16::from(first.0.page)) == first.1 => ([Some(first), Some(second)], first),
            Some(second) => ([Some(second), None], second),
            None => ([Some(first), None], first),
        };
        let last_cov = self.scratch_cov.clone();
        self.cov_bytes += last_cov.len();
        self.slots.insert(
            key,
            SlotEntry {
                slots,
                cur: 0,
                last_write_gen: atlas.upload_gen,
                last_cov,
                last_t: t,
                last_sample_t: sample_t,
                last_hold_end: hold_end,
                last_playback: input.playback,
                last_state: state,
                next: None,
                changes_every_tick: eval.changes_every_tick,
                last_use: use_seq,
                used: true,
            },
        );
        self.store_probed(key, eval.probed, eval.changes_every_tick);
        Some(AnimatedQuad { quad: make_quad(active.0, origin, px), state, changed: true })
    }

    /// Legacy auto-playback wrapper around [`Self::frame_quad_in_place_controlled`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_in_place(
        &mut self,
        atlas: InPlaceAtlas<'_>,
        icon_ptr: IconCacheKey,
        sized: (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        self.frame_quad_in_place_controlled(atlas, icon_ptr, sized, origin, facing, stroke_scale, rate, t, mount_t, PlaybackInput::auto(), scope_id)
    }

    /// Loop-step variant of [`Self::frame_quad_controlled`] taking [`InPlaceAtlas`], which by
    /// construction cannot allocate in or evict from the glyph atlas or inflate `Shelf::live_texels`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_in_place_controlled(
        &mut self,
        mut atlas: InPlaceAtlas<'_>,
        icon_ptr: IconCacheKey,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (key, sample_t, hold_end, advancing, snapped_size, stroke_scale) =
            self.quad_inputs(icon_ptr, px, size, facing, stroke_scale, rate, t, mount_t, input, scope_id)?;

        let use_seq = self.next_use();
        if matches!(icon_ptr, IconCacheKey::Dynamic(_)) && let Some(pe) = self.plans.get_mut(&icon_ptr) {
            pe.last_use = use_seq;
        }
        if let Some(entry) = self.slots.get_mut(&key)
            && let Some((slot, epoch)) = entry.slots[entry.cur as usize]
            && atlas.page_gen(u16::from(slot.page)) == epoch
            && entry.can_reuse(t, sample_t, input.playback, hold_end)
        {
            entry.used = true;
            entry.last_use = use_seq;
            let pending = entry.pending_upload(atlas.upload_gen());
            return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state: entry.last_state, changed: pending });
        }

        if !self.slots.contains_key(&key) {
            return None;
        }
        let eval = self.eval_into_scratch(
            key, icon_ptr, px, snapped_size, facing, stroke_scale, rate, t, sample_t, hold_end, advancing, input,
        )?;
        self.sync_gauge();
        let state = eval.state;
        let upload_gen = atlas.upload_gen();

        let (cur_slot, same_cov, next_idx) = {
            let entry = self.slots.get(&key)?;
            let (cur_slot, _) = entry.slots[entry.cur as usize].filter(|&(s, g)| atlas.page_gen(u16::from(s.page)) == g)?;
            let same_cov = entry.last_cov.as_slice() == self.scratch_cov.as_slice();
            let next_idx = if entry.pending_upload(upload_gen) { entry.cur as usize } else { 1 - entry.cur as usize };
            (cur_slot, same_cov, next_idx)
        };
        if same_cov {
            let pending = {
                let entry = self.slots.get_mut(&key)?;
                entry.used = true;
                entry.last_use = use_seq;
                entry.last_t = t;
                entry.last_sample_t = sample_t;
                entry.last_hold_end = hold_end;
                entry.last_playback = input.playback;
                entry.last_state = state;
                entry.pending_upload(upload_gen)
            };
            self.store_probed(key, eval.probed, eval.changes_every_tick);
            return Some(AnimatedQuad { quad: make_quad(cur_slot, origin, px), state, changed: pending });
        }
        let (slot, epoch) = self.slots.get(&key)?.slots[next_idx]?;
        if !atlas.write_bordered(slot, epoch, px, &self.scratch_cov) {
            return None;
        }
        self.record_written(key, next_idx, use_seq, t, sample_t, hold_end, input.playback, state, upload_gen)?;
        self.store_probed(key, eval.probed, eval.changes_every_tick);
        Some(AnimatedQuad { quad: make_quad(slot, origin, px), state, changed: true })
    }

    #[allow(clippy::too_many_arguments)]
    fn quad_inputs(
        &self,
        icon_ptr: IconCacheKey,
        px: u32,
        size: f32,
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        input: PlaybackInput,
        scope_id: u64,
    ) -> Option<(SlotKey, f64, bool, bool, f32, f32)> {
        if px == 0 || px + 4 > ATLAS_SIZE {
            return None;
        }
        let plan = &self.plans.get(&icon_ptr)?.plan;
        let is_indefinite = plan.has_indefinite;
        let (sample_t, hold_end, advancing) = if input.playback.is_auto() {
            let st = if is_indefinite { t } else { (t - mount_t).max(0.0) };
            (st, false, true)
        } else {
            let s = input.clock.peek(input.playback, plan.duration(), is_indefinite, t, input.reduced_motion);
            (s.sample_t, s.hold_end, s.advancing)
        };
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let snapped_size = px as f32 - short as f32 / 64.0;
        let (scale_q, stroke_scale) = super::stroke_scale::quantize(stroke_scale);
        let key = slot_key(icon_ptr, px, size, facing, scale_q, rate, is_indefinite, input.playback, scope_id);
        Some((key, sample_t, hold_end, advancing, snapped_size, stroke_scale))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_written(
        &mut self,
        key: SlotKey,
        next_idx: usize,
        use_seq: u64,
        t: f64,
        sample_t: f64,
        hold_end: bool,
        playback: AnimPlayback,
        state: AnimState,
        upload_gen: u64,
    ) -> Option<()> {
        let entry = self.slots.get_mut(&key)?;
        entry.used = true;
        entry.last_use = use_seq;
        entry.last_t = t;
        entry.last_sample_t = sample_t;
        entry.last_hold_end = hold_end;
        entry.last_playback = playback;
        entry.last_state = state;
        entry.cur = next_idx as u8;
        entry.last_write_gen = upload_gen;
        if entry.last_cov.len() != self.scratch_cov.len() {
            self.cov_bytes = self.cov_bytes.saturating_sub(entry.last_cov.len()) + self.scratch_cov.len();
            entry.last_cov.resize(self.scratch_cov.len(), 0);
        }
        entry.last_cov.copy_from_slice(&self.scratch_cov);
        Some(())
    }
}
