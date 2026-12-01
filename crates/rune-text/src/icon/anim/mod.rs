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
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use rune_motion::AnimRate;
use swash::zeno::Point;

use super::{Facing, Icon};
use crate::atlas::{ATLAS_SIZE, Atlas, AtlasGlyph, GlyphQuad, InPlaceAtlas};
use eval::{LayerPool, NodeOverrides, RenderScope};
pub(super) use eval::local_ctm_is_safe;
use parse::CompiledAnim;
pub(crate) use parse::{CompileOutcome, compile, may_be_animated};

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
    /// All finite tracks have finished (or `<set>` without `dur` has already applied): stop
    /// scheduling frames and re-enable `El::cache` / `PaintKeep`.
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

/// Result of rendering an icon's static `t = 0` resting frame when SMIL tags are present.
pub(crate) enum RestCoverage {
    /// Compiled animated SVG rendered at `t = 0.0`.
    Rendered(Vec<u8>),
    /// Well-formed SVG within all caps with no supported SMIL tracks (safe for static parser).
    StaticFallback,
    /// Hostile/cap-exceeding or malformed SVG (caller must return empty coverage).
    Rejected,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SlotKey {
    icon_ptr: usize,
    px_packed: u32,
    stroke_scale: u16,
    /// Canonical [`AnimRate::fps`] bit pattern so instances with distinct rates never alias.
    rate_bits: u32,
    /// `0` for indefinite lockstep icons (shared across all instances); node id for finite icons.
    scope: u64,
}

/// Speculatively rasterized next frame discovered while probing ahead for a pixel change.
struct ProbedFrame {
    t: f64,
    sample_t: f64,
    raw_state: AnimState,
    cov: Vec<u8>,
}

#[derive(Clone, Copy)]
struct ProbedMeta {
    t: f64,
    sample_t: f64,
    raw_state: AnimState,
}

struct EvalResult {
    state: AnimState,
    /// When forward probing found a differing frame, its pixels sit in `self.scratch_probe_cov`.
    probed: Option<ProbedMeta>,
    /// True when the icon changed on the very next capped step tick (`k == 1`).
    changes_every_tick: bool,
}

struct SlotEntry {
    slots: [Option<(AtlasGlyph, u64)>; 2],
    cur: u8,
    /// `Atlas::upload_gen` at the time `slots[cur]` was last written, so missed drawables are
    /// detected per-slot without horizontal shelf aliasing.
    last_write_gen: u64,
    last_cov: Vec<u8>,
    last_t: f64,
    last_sample_t: f64,
    last_state: AnimState,
    /// Cached next frame found during forward probing so waking at `next.t` reuses `next.cov`
    /// with zero re-rasterization.
    next: Option<ProbedFrame>,
    /// True when the icon changed on the immediate next `1/30 s` tick so steady-state active
    /// ticks skip speculative probing until pixels stop changing every tick.
    changes_every_tick: bool,
    last_use: u64,
    used: bool,
}

impl SlotEntry {
    #[inline]
    fn decoded_bytes(&self) -> usize {
        self.last_cov.len() + self.next.as_ref().map_or(0, |n| n.cov.len())
    }

    #[inline]
    fn pending_upload(&self, upload_gen: u64) -> bool {
        upload_gen > 0 && self.last_write_gen == upload_gen
    }

    #[inline]
    fn matches_next(&self, t: f64, sample_t: f64, needed: usize) -> bool {
        self.next.as_ref().is_some_and(|n| {
            (n.t - t).abs() <= 1e-9 && (n.sample_t - sample_t).abs() <= 1e-9 && n.cov.len() == needed
        })
    }

    #[inline]
    fn can_reuse(&self, t: f64, sample_t: f64) -> bool {
        let same_ts = (self.last_sample_t - sample_t).abs() <= 1e-9;
        let still_waiting = sample_t >= self.last_sample_t
            && t >= self.last_t
            && match self.last_state {
                AnimState::Finished => true,
                AnimState::WaitingUntil(wake) => t + 1e-6 < wake,
                AnimState::Moving => false,
            };
        same_ts || still_waiting
    }
}

#[derive(Default)]
pub(crate) struct AnimatedIcons {
    plans: FxMap<usize, CompiledAnim>,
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
    #[cfg(test)]
    rasterizations: usize,
}

impl AnimatedIcons {
    #[inline]
    pub(crate) fn has_any(&self) -> bool {
        self.has_any
    }

    pub(crate) fn begin_frame(&mut self) {
        if !self.has_any {
            return;
        }
        if self.cov_bytes > COVERAGE_BUDGET || self.slots.len() > MAX_SLOTS {
            self.slots.retain(|_, e| e.used);
            self.cov_bytes = self.slots.values().map(SlotEntry::decoded_bytes).sum();
        }
        for e in self.slots.values_mut() {
            e.used = false;
        }
    }

    /// Registers a compiled monochrome animation for `icon_ptr`, returning `true` if accepted
    /// within both `MAX_CACHED_PLANS` and `PLAN_BYTES_BUDGET`.
    pub(crate) fn insert_plan(&mut self, icon_ptr: usize, plan: CompiledAnim) -> bool {
        let new_bytes = plan.estimated_bytes();
        let old_bytes = self.plans.get(&icon_ptr).map_or(0, CompiledAnim::estimated_bytes);
        let adding_entry = !self.plans.contains_key(&icon_ptr);
        if (adding_entry && self.plans.len() >= MAX_CACHED_PLANS)
            || self.plan_bytes.saturating_sub(old_bytes).saturating_add(new_bytes) > PLAN_BYTES_BUDGET
        {
            return false;
        }
        self.plan_bytes = self.plan_bytes.saturating_sub(old_bytes) + new_bytes;
        self.plans.insert(icon_ptr, plan);
        self.has_any = true;
        true
    }

    #[inline]
    pub(crate) fn is_finite(&self, icon_ptr: usize) -> bool {
        self.plans.get(&icon_ptr).is_some_and(|p| !p.has_indefinite)
    }

    /// Whether the animation for `icon_ptr` is still live (moving or waiting for a future segment)
    /// at runtime time `t` (with `mount_t` used for finite-only icons).
    pub(crate) fn is_live_at(&self, icon_ptr: usize, t: f64, mount_t: f64) -> bool {
        let Some(plan) = self.plans.get(&icon_ptr) else { return false };
        let sample_t = if plan.has_indefinite { t } else { (t - mount_t).max(0.0) };
        plan.state_at(sample_t, t) != AnimState::Finished
    }

    /// Renders `icon_ptr`'s `t = 0.0` resting frame (for reduced motion / static fallback),
    /// distinguishing hostile-cap rejection from benign SVGs with unsupported SMIL attributes.
    pub(crate) fn render_rest_coverage(icon: &Icon, px: u32, size: f32, origin: Point, stroke_scale: f32) -> RestCoverage {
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
        icon_ptr: usize,
        (px, size): (u32, f32),
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        scope_id: u64,
    ) -> bool {
        if px == 0 || px + 4 > ATLAS_SIZE {
            return false;
        }
        let Some(plan) = self.plans.get(&icon_ptr) else { return false };
        let (scale_q, _) = super::stroke_scale::quantize(stroke_scale);
        let key = slot_key(icon_ptr, px, size, facing, scale_q, rate, plan.has_indefinite, scope_id);
        let Some(entry) = self.slots.get(&key) else { return false };
        entry.slots.iter().all(|slot| {
            slot.is_some_and(|(s, epoch)| s.w == px + 2 && s.h == px + 2 && atlas.page_gen(s.page) == epoch)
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
                                existing.raw_state = meta.raw_state;
                                existing.cov.resize(need, 0);
                                existing.cov.copy_from_slice(&self.scratch_probe_cov);
                            }
                            None => {
                                entry.next = Some(ProbedFrame {
                                    t: meta.t,
                                    sample_t: meta.sample_t,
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
    }

    /// Evaluates `icon_ptr`'s compiled AST at `(t, sample_t)` into `self.scratch_cov`, reusing a
    /// cached probed frame when `(t, sample_t)` matches `entry.next`, skipping speculative lookahead
    /// for icons that change on every `1/30 s` tick, and otherwise probing forward for the next
    /// quantized pixel change (caching that probed frame in `self.scratch_probe_cov`).
    #[allow(clippy::too_many_arguments)]
    fn eval_into_scratch(
        &mut self,
        key: SlotKey,
        icon_ptr: usize,
        px: u32,
        snapped_size: f32,
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        sample_t: f64,
    ) -> Option<EvalResult> {
        let needed = (px as usize).checked_mul(px as usize)?;
        if !self.plans.contains_key(&icon_ptr) {
            return None;
        }
        self.scratch_cov.resize(needed, 0);

        let (prev_fast, prev_last_t, hit_next) = match self.slots.get(&key) {
            Some(e) => (Some(e.changes_every_tick), Some(e.last_t), e.matches_next(t, sample_t, needed)),
            None => (None, None, false),
        };

        let raw_state = if hit_next {
            let next = self.slots.get(&key)?.next.as_ref()?;
            self.scratch_cov.copy_from_slice(&next.cov);
            next.raw_state
        } else {
            self.scratch_buf.resize(needed, 0);
            let plan = self.plans.get(&icon_ptr)?;
            let rs = plan.render_into(
                px,
                snapped_size,
                Point::new(0.0, 0.0),
                stroke_scale,
                sample_t,
                t,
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
            rs
        };

        if raw_state != AnimState::Moving {
            return Some(EvalResult { state: raw_state, probed: None, changes_every_tick: false });
        }

        // Display-rate mode: ride the display link (1 raster per vsync, zero forward probes),
        // letting callers skip atlas writes and UV flips whenever quantized pixels are unchanged.
        let Some(step) = rate.step_secs().filter(|&s| t + s > t) else {
            return Some(EvalResult { state: AnimState::Moving, probed: None, changes_every_tick: false });
        };

        // Skip speculative probing when this icon already changes on every `step` tick and
        // produced new quantized pixels now (1 raster per frame instead of 2).
        let skip_probe = if hit_next {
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

        // Pace `Moving` through `WaitingUntil` at `rate`, probing ahead so the next wake lands
        // on a timestamp where quantized coverage bytes actually differ from `scratch_cov`.
        self.scratch_probe_cov.resize(needed, 0);
        self.scratch_buf.resize(needed, 0);
        let plan = self.plans.get(&icon_ptr)?;
        let mut chosen = AnimState::WaitingUntil(t + MAX_PIXEL_PROBES as f64 * step);
        let mut probed = None;
        let mut changes_every_tick = false;
        for k in 1..=MAX_PIXEL_PROBES {
            let dt = k as f64 * step;
            let pt = sample_t + dt;
            let rt = t + dt;
            let ps = plan.render_into(
                px,
                snapped_size,
                Point::new(0.0, 0.0),
                stroke_scale,
                pt,
                rt,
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
            if self.scratch_probe_cov.as_slice() != self.scratch_cov.as_slice() {
                chosen = AnimState::WaitingUntil(rt);
                probed = Some(ProbedMeta { t: rt, sample_t: pt, raw_state: ps });
                changes_every_tick = k == 1;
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

    /// Evaluates `icon_ptr` at runtime time `t` (using `mount_t` when finite-only) during a full
    /// paint, allocating its double-buffered glyph-atlas tile pair when needed and flipping
    /// between them ONLY when the quantized coverage bytes changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad(
        &mut self,
        atlas: &mut Atlas,
        icon_ptr: usize,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (key, sample_t, snapped_size, stroke_scale) =
            self.quad_inputs(icon_ptr, px, size, facing, stroke_scale, rate, t, mount_t, scope_id)?;

        // Same timestamp, active hold/paced interval, or finished finite animation: reuse the
        // current atlas slot with zero re-rasterization or probing.
        let use_seq = self.next_use();
        if let Some(entry) = self.slots.get_mut(&key)
            && let Some((slot, epoch)) = entry.slots[entry.cur as usize]
            && atlas.page_gen(slot.page) == epoch
            && entry.can_reuse(t, sample_t)
        {
            entry.used = true;
            entry.last_use = use_seq;
            touch_entry_slots(atlas, &entry.slots);
            let pending = entry.pending_upload(atlas.upload_gen);
            return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state: entry.last_state, changed: pending });
        }

        // For a brand-new slot, verify slot/byte capacity BEFORE spending CPU rasterizations or
        // allocating glyph-atlas tiles.
        let needed = (px as usize).checked_mul(px as usize)?;
        if !self.slots.contains_key(&key) && !self.evict_for(Some(key), 1, needed) {
            return None;
        }

        let eval = self.eval_into_scratch(key, icon_ptr, px, snapped_size, facing, stroke_scale, rate, t, sample_t)?;
        let state = eval.state;

        if self.slots.contains_key(&key) {
            let (valid_cur, same_cov, next_idx, upload_gen) = {
                let entry = self.slots.get(&key)?;
                let cur_slot = entry.slots[entry.cur as usize];
                let valid_cur = cur_slot.filter(|&(s, g)| atlas.page_gen(s.page) == g);
                let same_cov = valid_cur.is_some() && entry.last_cov.as_slice() == self.scratch_cov.as_slice();
                let next_idx = match valid_cur {
                    Some(_) if entry.pending_upload(atlas.upload_gen) => entry.cur as usize,
                    Some(_) => 1 - entry.cur as usize,
                    None => 0,
                };
                (valid_cur, same_cov, next_idx, atlas.upload_gen)
            };

            // If pixels are identical to what the active slot already holds, skip atlas write and
            // skip UV flip (zero upload, zero GPU/DWM damage).
            if let Some((slot, _)) = valid_cur
                && same_cov
            {
                let pending = {
                    let entry = self.slots.get_mut(&key)?;
                    entry.used = true;
                    entry.last_use = use_seq;
                    entry.last_t = t;
                    entry.last_sample_t = sample_t;
                    entry.last_state = state;
                    touch_entry_slots(atlas, &entry.slots);
                    entry.pending_upload(upload_gen)
                };
                self.store_probed(key, eval.probed, eval.changes_every_tick);
                return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state, changed: pending });
            }

            // Write into the OTHER slot of the double-buffered pair so UV flips and Windows
            // `Damage::plan` / `arm_loop` sees ONLY this icon's `KIND_GLYPH` instance change.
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
                && atlas.page_gen(other.page) == epoch
            {
                atlas.touch(other.page, other.w * other.h);
            }
            self.record_written(key, next_idx, use_seq, t, sample_t, state, upload_gen)?;
            self.store_probed(key, eval.probed, eval.changes_every_tick);
            return Some(AnimatedQuad { quad: make_quad(placed.0, origin, px), state, changed: true });
        }

        // First allocation for this (icon, size, facing, scope): pre-allocate both double-buffer
        // slots during full paint so steady `loop_step` ticks never allocate or evict any live
        // glyph page. Only commit budget after placement succeeds.
        let first = atlas.put_bordered(px, &self.scratch_cov)?;
        let (slots, active) = match atlas.put_bordered(px, &self.scratch_cov) {
            Some(second) if atlas.page_gen(first.0.page) == first.1 => ([Some(first), Some(second)], first),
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

    /// Loop-step variant of [`Self::frame_quad`] taking [`InPlaceAtlas`], which by construction
    /// cannot allocate in or evict from the glyph atlas or inflate `Shelf::live_texels`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn frame_quad_in_place(
        &mut self,
        mut atlas: InPlaceAtlas<'_>,
        icon_ptr: usize,
        (px, size): (u32, f32),
        origin: [f32; 2],
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<AnimatedQuad> {
        let (key, sample_t, snapped_size, stroke_scale) =
            self.quad_inputs(icon_ptr, px, size, facing, stroke_scale, rate, t, mount_t, scope_id)?;

        let use_seq = self.next_use();
        if let Some(entry) = self.slots.get_mut(&key)
            && let Some((slot, epoch)) = entry.slots[entry.cur as usize]
            && atlas.page_gen(slot.page) == epoch
            && entry.can_reuse(t, sample_t)
        {
            entry.used = true;
            entry.last_use = use_seq;
            let pending = entry.pending_upload(atlas.upload_gen());
            return Some(AnimatedQuad { quad: make_quad(slot, origin, px), state: entry.last_state, changed: pending });
        }

        if !self.slots.contains_key(&key) {
            return None;
        }
        let eval = self.eval_into_scratch(key, icon_ptr, px, snapped_size, facing, stroke_scale, rate, t, sample_t)?;
        let state = eval.state;
        let upload_gen = atlas.upload_gen();

        let (cur_slot, same_cov, next_idx) = {
            let entry = self.slots.get(&key)?;
            let (cur_slot, _) = entry.slots[entry.cur as usize].filter(|&(s, g)| atlas.page_gen(s.page) == g)?;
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
        self.record_written(key, next_idx, use_seq, t, sample_t, state, upload_gen)?;
        self.store_probed(key, eval.probed, eval.changes_every_tick);
        Some(AnimatedQuad { quad: make_quad(slot, origin, px), state, changed: true })
    }

    #[allow(clippy::too_many_arguments)]
    fn quad_inputs(
        &self,
        icon_ptr: usize,
        px: u32,
        size: f32,
        facing: Facing,
        stroke_scale: f32,
        rate: AnimRate,
        t: f64,
        mount_t: f64,
        scope_id: u64,
    ) -> Option<(SlotKey, f64, f32, f32)> {
        if px == 0 || px + 4 > ATLAS_SIZE {
            return None;
        }
        let is_indefinite = self.plans.get(&icon_ptr)?.has_indefinite;
        let sample_t = if is_indefinite { t } else { (t - mount_t).max(0.0) };
        let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
        let snapped_size = px as f32 - short as f32 / 64.0;
        let (scale_q, stroke_scale) = super::stroke_scale::quantize(stroke_scale);
        let key = slot_key(icon_ptr, px, size, facing, scale_q, rate, is_indefinite, scope_id);
        Some((key, sample_t, snapped_size, stroke_scale))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_written(
        &mut self,
        key: SlotKey,
        next_idx: usize,
        use_seq: u64,
        t: f64,
        sample_t: f64,
        state: AnimState,
        upload_gen: u64,
    ) -> Option<()> {
        let entry = self.slots.get_mut(&key)?;
        entry.used = true;
        entry.last_use = use_seq;
        entry.last_t = t;
        entry.last_sample_t = sample_t;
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

fn touch_entry_slots(atlas: &mut Atlas, slots: &[Option<(AtlasGlyph, u64)>; 2]) {
    for &(slot, epoch) in slots.iter().flatten() {
        if atlas.page_gen(slot.page) == epoch {
            atlas.touch(slot.page, slot.w * slot.h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn slot_key(icon_ptr: usize, px: u32, size: f32, facing: Facing, stroke_scale: u16, rate: AnimRate, is_indefinite: bool, scope_id: u64) -> SlotKey {
    let short = ((px as f32 - size) * 64.0).round().clamp(0.0, 63.0) as u32;
    let px_packed = px | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31);
    let scope = if is_indefinite { 0 } else { scope_id };
    SlotKey { icon_ptr, px_packed, stroke_scale, rate_bits: rate.fps().to_bits(), scope }
}

fn make_quad(a: AtlasGlyph, origin: [f32; 2], px: u32) -> GlyphQuad {
    GlyphQuad {
        rect: [origin[0], origin[1], px as f32, px as f32],
        uv: [(a.x + 1) as f32, (a.page as u32 * ATLAS_SIZE + a.y + 1) as f32],
        ink: 0,
        byte: 0,
        color: 0,
        outline: None,
        lcd: false,
    }
}
