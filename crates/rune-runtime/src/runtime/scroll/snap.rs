//! CSS Scroll Snap target calculation, fling projection, layout/resize re-snapping, and
//! `El::on_scroll_snap` settle reporting.
//!
//! Subtree scans walk mounted descendants in preorder directly over `TreeState::nodes`, stopping
//! at nested scroll containers (`n.scroll.is_some()` after evaluating `n` itself, per CSS Scroll
//! Snap Level 1 §5.1) with zero heap allocations. Ordinary scroll viewports without an active
//! `scroll_snap_type` bypass this module completely via an empty `NodeLists::scroll_snaps`.

use super::*;
use crate::el::{Flow, ScrollSnapAlign, ScrollSnapSpec, ScrollSnapStop, ScrollSnapType};
use crate::runtime::scroll_touch::{TouchHold, TouchScroll};

#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod settle;
#[doc(hidden)] pub mod state;

#[doc(hidden)] pub use geometry::*;
#[doc(hidden)] pub use state::*;

/// Chromium's proximity threshold ratio (`kProximityRatio = 1/3`), capped at `MAX_PROXIMITY`.
const PROXIMITY_RATIO: f64 = 1.0 / 3.0;
/// Maximum proximity capture distance in points (Chromium standard `200px`).
const MAX_PROXIMITY: f64 = 200.0;
/// Strict directional separation epsilon (points) so a candidate at the starting offset does not
/// trap a forward or backward scroll step.
const DIR_EPS: f64 = 0.25;
/// Minimum fling release speed (points/sec) treated as a directional flick rather than lift jitter
/// (matches `trackpad::MIN_COAST_VELOCITY`).
const MIN_DIRECTIONAL_FLING: f32 = 40.0;
/// Distance tolerance (points) within which a settled offset is treated as already aligned.
const LAND_EPS: f64 = 0.1;
/// Tie-break tolerance (points) when comparing two snap candidates' distances.
const TIE_EPS: f64 = 1e-3;
/// Tolerance (points) for matching a settled offset to a snap child for `on_scroll_snap` and
/// proximity re-snapping across layout changes.
const SETTLE_EPS: f64 = 0.75;

#[inline]
#[doc(hidden)] pub fn clamp_max(max: f64) -> f64 {
    if max.is_finite() && max > 0.0 { max } else { 0.0 }
}

#[inline]
#[doc(hidden)] pub fn clean_intended(v: f64, max: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, max) } else { 0.0 }
}

impl RuntimeCore {
    #[inline]
    fn snap_spec(&self, i: usize) -> Option<&ScrollSnapSpec> {
        self.tree.get_node(i)?.cold.get()?.scroll_snap.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn snap_axis_active(&self, i: usize, h: bool) -> bool {
        self.tree.get_node(i).is_some_and(|n| {
            n.scroll.is_some() && n.scroll_axes.has(h)
                && n.cold.get().and_then(|c| c.scroll_snap.as_deref()).is_some_and(|s| s.snap_type.snaps(h))
        })
    }

    #[inline]
    fn snap_axis_mandatory(&self, i: usize, h: bool) -> bool {
        self.snap_axis_active(i, h) && self.snap_spec(i).is_some_and(|s| s.snap_type.is_mandatory())
    }

    /// Visits every live mounted descendant of scroll viewport `v` owned by `v`, stopping descent
    /// at nested scroll containers (`n.scroll.is_some()`, after visiting `n` itself per CSS Scroll
    /// Snap Level 1 §5.1). Zero allocations.
    fn visit_snap_candidates(&self, v: usize, mut f: impl FnMut(usize, &ScrollSnapSpec)) {
        let v_present = self.tree.is_present(v);
        let mut cur = self.tree.walk_preorder_skip(v);
        cur.next();
        while let Some(j) = cur.next() {
            let n = self.tree.node(j);
            if (v_present && self.tree.is_exiting(j)) || self.is_exiting(n.id) || !self.scene_contains_at(j, n.id) {
                cur.skip_subtree(j);
                continue;
            }
            if let Some(spec) = n.cold.get().and_then(|c| c.scroll_snap.as_deref()) {
                f(j, spec);
            }
            if n.scroll.is_some() {
                cur.skip_subtree(j);
            }
        }
    }

    /// Computes a specific mounted child node's snap offset inside viewport `v` on axis `h`,
    /// verifying `v` is still its nearest ancestor scroll container. When `cross_state` is `Some`,
    /// also verifies that the child's cross-axis snap area overlaps the cross-axis snapport.
    fn candidate_for_node(
        &self,
        v: usize,
        node_id: NodeId,
        h: bool,
        max: f64,
        intended: f64,
        cross_state: Option<(f64, f64)>,
    ) -> Option<SnapHit> {
        let j = self.tree.slot_of_id(node_id)?;
        if j == v || self.is_exiting(node_id) || !self.scene_contains_at(j, node_id) { return None; }
        let mut cur = self.tree.parent_of(j);
        loop {
            let p = cur?;
            if p == v { break; }
            if self.is_exiting(self.tree.node(p).id) || self.tree.node(p).scroll.is_some() {
                return None;
            }
            cur = self.tree.parent_of(p);
        }
        let (vspec, cspec) = (self.snap_spec(v)?, self.snap_spec(j)?);
        let vn = self.tree.node(v);
        let (vt, ct) = (self.node_target(v), self.node_target(j));
        let pad = vspec.effective_padding(vn.scroll_edges.margin);
        let port = axis_snapport(vt, pad, vn.flow(), h);
        let v_origin = self.virtual_layout_origin_between(j, v);
        if let Some((cx, _)) = cross_state {
            let cport = axis_snapport(vt, pad, vn.flow(), !h);
            let carea = axis_snap_area_shifted(vt, ct, cspec.margin, vn.flow(), !h, v_origin);
            if !cross_overlaps(cport, cx, carea) { return None; }
        }
        let area = axis_snap_area_shifted(vt, ct, cspec.margin, vn.flow(), h, v_origin);
        let (offset, _) = snap_target_offset(port, area, cspec.align(h), max, intended, true)?;
        Some(SnapHit { id: node_id, offset })
    }

    /// Selects the winning snap target along axis `h` for viewport `v` with zero allocations.
    #[doc(hidden)] pub fn resolve_snap_axis(
        &self,
        v: usize,
        h: bool,
        max: f64,
        strategy: SnapStrategy,
        preferred: Option<NodeId>,
        cross_state: Option<(f64, f64)>,
    ) -> Option<SnapHit> {
        let vspec = self.snap_spec(v)?;
        if !vspec.snap_type.snaps(h) { return None; }
        let max = clamp_max(max);
        let vn = self.tree.node(v);
        let vt = self.node_target(v);
        let pad = vspec.effective_padding(vn.scroll_edges.margin);
        let port = axis_snapport(vt, pad, vn.flow(), h);
        let threshold = proximity_threshold(vspec.snap_type, port);
        let cross_port = cross_state.map(|_| axis_snapport(vt, pad, vn.flow(), !h));
        let mandatory = vspec.snap_type.is_mandatory();
        let (intended, dir_filter) = match strategy {
            SnapStrategy::Nearest { intended } => (clean_intended(intended, max), None),
            SnapStrategy::EndAndDirection { start, intended, dir } => (
                clean_intended(intended, max),
                (start.is_finite() && dir.is_finite() && dir != 0.0).then_some((start, dir)),
            ),
        };

        let (mut best_dir, mut best_any, mut first_always) = (None, None, None::<(SnapHit, f64, bool)>);
        self.visit_snap_candidates(v, |j, cspec| {
            let align = cspec.align(h);
            if align == ScrollSnapAlign::None { return; }
            let cn = self.tree.node(j);
            let v_origin = self.virtual_layout_origin_between(j, v);
            let cross = match (cross_state, cross_port) {
                (Some((cx, cmax)), Some(cport)) => {
                    let carea = axis_snap_area_shifted(vt, self.node_target(j), cspec.margin, vn.flow(), !h, v_origin);
                    if !cross_overlaps(cport, cx, carea) { return; }
                    if vspec.snap_type.snaps(!h)
                        && let Some((co, _)) = snap_target_offset(cport, carea, cspec.align(!h), cmax, cx, mandatory)
                    {
                        (co - cx).abs()
                    } else {
                        (0.5 * (carea.0 + carea.1) - (cx + 0.5 * (cport.0 + cport.1))).abs()
                    }
                }
                _ => 0.0,
            };
            let area = axis_snap_area_shifted(vt, self.node_target(j), cspec.margin, vn.flow(), h, v_origin);
            let Some((offset, cov)) = snap_target_offset(port, area, align, max, intended, mandatory) else { return };
            let hit = SnapHit { id: cn.id, offset };
            let dist = (offset - intended).abs();
            let pref = preferred == Some(cn.id);
            if dist <= threshold + TIE_EPS && is_better(dist, cross, pref, best_any) {
                best_any = Some((hit, dist, cross, pref));
            }
            if let Some((start, dir)) = dir_filter {
                let in_cov = cov.is_some_and(|(lo, hi)| {
                    intended >= lo - TIE_EPS && intended <= hi + TIE_EPS
                        && if dir > 0.0 { intended >= start && hi > start + DIR_EPS } else { intended <= start && lo < start - DIR_EPS }
                });
                let in_dir = in_cov || if dir > 0.0 { offset > start + DIR_EPS } else { offset < start - DIR_EPS };
                if in_dir && dist <= threshold + TIE_EPS && is_better(dist, cross, pref, best_dir) {
                    best_dir = Some((hit, dist, cross, pref));
                }
                if cspec.stop == ScrollSnapStop::Always {
                    let stop_off = cov.map_or(offset, |(lo, hi)| if dir > 0.0 { lo } else { hi });
                    if (if dir > 0.0 { stop_off > start + DIR_EPS } else { stop_off < start - DIR_EPS })
                        && first_always.is_none_or(|(p, pc, pp)| {
                            let nearer = if dir > 0.0 { stop_off + TIE_EPS < p.offset } else { stop_off > p.offset + TIE_EPS };
                            nearer
                                || ((stop_off - p.offset).abs() <= TIE_EPS
                                    && (cross + TIE_EPS < pc || ((cross - pc).abs() <= TIE_EPS && pref && !pp)))
                        })
                    {
                        first_always = Some((SnapHit { id: cn.id, offset: stop_off }, cross, pref));
                    }
                }
            }
        });

        let Some((_, dir)) = dir_filter else { return best_any.map(|(h, ..)| h); };
        let chosen = best_dir.or(if mandatory { best_any } else { None }).map(|(h, ..)| h);
        if let Some((stop_hit, ..)) = first_always {
            let take_stop = match chosen {
                Some(best) => if dir > 0.0 { stop_hit.offset + TIE_EPS < best.offset } else { stop_hit.offset > best.offset + TIE_EPS },
                None => if dir > 0.0 { stop_hit.offset <= intended + TIE_EPS } else { stop_hit.offset >= intended - TIE_EPS },
            };
            if take_stop { return Some(stop_hit); }
        }
        chosen
    }

    fn cross_axis_state(&self, i: usize, h: bool, st: &ScrollState) -> Option<(f64, f64)> {
        self.tree.get_node(i)?.scroll_axes.has(!h).then(|| {
            let (raw, max) = axis_cur_max(st, !h);
            let max = clamp_max(max);
            (if raw.is_finite() { raw.clamp(0.0, max) } else { 0.0 }, max)
        })
    }

    #[inline]
    fn preferred_and_cross(&self, i: usize, id: NodeId, h: bool) -> (Option<NodeId>, Option<(f64, f64)>) {
        self.scroll.scrolls.get(&id).map_or((None, None), |st| (st.snap.target(h), self.cross_axis_state(i, h, st)))
    }

    fn record_snap_hit(&mut self, id: NodeId, h: bool, hit: Option<SnapHit>) {
        if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.record_hit(h, hit); }
    }

    fn resolve_and_record(&mut self, i: usize, h: bool, max: f64, strategy: SnapStrategy, raw: f64) -> f64 {
        let id = self.tree.node(i).id;
        let (preferred, cross) = self.preferred_and_cross(i, id, h);
        let hit = self.resolve_snap_axis(i, h, max, strategy, preferred, cross);
        self.record_snap_hit(id, h, hit);
        hit.map_or(raw, |x| x.offset)
    }

    /// Snaps a programmatic target offset (`Tx::scroll_to*`) on viewport `i`.
    #[doc(hidden)] pub fn snap_offset_target(&mut self, i: usize, h: bool, raw: f64, max: f64) -> f64 {
        if !self.snap_axis_active(i, h) { return if raw.is_finite() { raw } else { 0.0 }; }
        let max = clamp_max(max);
        let raw = clean_intended(raw, max);
        self.resolve_and_record(i, h, max, SnapStrategy::Nearest { intended: raw }, raw)
    }

    /// Resolves a reveal destination on viewport `i` along axis `h` without mutating state.
    /// Starts from `Nearest { intended: raw }`; if snapping would pull the revealed span
    /// `vis = (vis_lo, vis_hi)` back out of view, retries from the opposite edge of `vis` and
    /// keeps that snapped offset when it actually lands in range.
    #[doc(hidden)] pub fn resolve_snap_reveal_hit(
        &self, i: usize, h: bool, raw: f64, vis: (f64, f64), max: f64,
    ) -> (f64, Option<SnapHit>) {
        let max = clamp_max(max);
        let raw = clean_intended(raw, max);
        let id = self.tree.node(i).id;
        let (preferred, cross) = self.preferred_and_cross(i, id, h);
        let hit = self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended: raw }, preferred, cross);
        let snapped = hit.map_or(raw, |hit| hit.offset);
        if vis.0.is_finite() && vis.1.is_finite() && vis.0 <= vis.1 {
            let (lo, hi) = (vis.0.clamp(0.0, max), vis.1.clamp(0.0, max));
            let alt_in = if snapped < lo - 0.5 && hi > raw + 0.5 {
                Some(hi)
            } else if snapped > hi + 0.5 && lo < raw - 0.5 {
                Some(lo)
            } else {
                None
            };
            if let Some(intended) = alt_in
                && let Some(alt) = self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended }, None, cross)
                && alt.offset >= lo - 0.5
                && alt.offset <= hi + 0.5
            {
                return (alt.offset, Some(alt));
            }
        }
        (snapped, hit)
    }

    /// Snaps a programmatic reveal destination (`reveal_row`, `reveal_row_x`, `follow_caret`) on
    /// viewport `i` along axis `h`, updating its active snap target and clearing pending state.
    #[doc(hidden)] pub fn snap_reveal_target(
        &mut self, i: usize, h: bool, raw: f64, vis: (f64, f64), max: f64,
    ) -> f64 {
        if !self.snap_axis_active(i, h) { return if raw.is_finite() { raw } else { 0.0 }; }
        let (offset, hit) = self.resolve_snap_reveal_hit(i, h, raw, vis, max);
        self.record_snap_hit(self.tree.node(i).id, h, hit);
        offset
    }

    /// Snaps a discrete scroll step (notched wheel, keyboard scroll, `Tx::scroll_page`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn snap_step_target(
        &mut self, i: usize, h: bool, start: f64, raw: f64, max: f64, dir: f64, directional: bool,
    ) -> f64 {
        if !self.snap_axis_active(i, h) { return if raw.is_finite() { raw } else { 0.0 }; }
        let max = clamp_max(max);
        let raw = clean_intended(raw, max);
        let strategy = if directional && start.is_finite() && dir.is_finite() && dir != 0.0 {
            SnapStrategy::EndAndDirection { start, intended: raw, dir }
        } else {
            SnapStrategy::Nearest { intended: raw }
        };
        self.resolve_and_record(i, h, max, strategy, raw)
    }

    /// Like [`Self::snap_step_target`], accumulating fractional sub-detent wheel packets
    /// (`0 < |ticks| < 1`) until a full logical detent only on `Mandatory` snap axes.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn snap_wheel_notch_target(
        &mut self, vi: usize, id: NodeId, h: bool, base: f64, delta: f64, max: f64, ticks: Option<f32>, now: f64,
    ) -> f64 {
        const EMPTY_REM: (f64, f64, f64) = (0.0, 0.0, f64::NEG_INFINITY);
        let max = clamp_max(max);
        let base = clean_intended(base, max);
        if !self.snap_axis_active(vi, h) {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.clear_wheel_accum(h); }
            return if (base + delta).is_finite() { (base + delta).clamp(0.0, max) } else { base };
        }
        let (step_d, rem) = if self.snap_axis_mandatory(vi, h) {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return base };
            if (delta < 0.0 && base <= 0.0) || (delta > 0.0 && base >= max) {
                st.snap.clear_wheel_accum_if_opposite(h, delta);
                return base;
            }
            let Some(out) = st.snap.consume_wheel_delta(h, delta, ticks, now) else { return base };
            out
        } else {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.clear_wheel_accum(h); }
            (delta, EMPTY_REM)
        };
        let raw_to = if (base + step_d).is_finite() { (base + step_d).clamp(0.0, max) } else { base };
        let snapped = self.snap_step_target(vi, h, base, raw_to, max, step_d.signum(), step_d != 0.0);
        self.restore_wheel_snap_accum(id, h, rem);
        snapped
    }

    /// Applies fractional sub-detent wheel accumulation for non-gliding notched scrolls
    /// (`wheel_glide(false)` / reduced motion) on `Mandatory` snap axes only.
    #[doc(hidden)] pub fn consume_wheel_snap_delta(
        &mut self, id: NodeId, h: bool, delta: f64, ticks: Option<f32>, now: f64,
    ) -> Option<(f64, (f64, f64, f64))> {
        const EMPTY_REM: (f64, f64, f64) = (0.0, 0.0, f64::NEG_INFINITY);
        if !self.tree.slot_of_id(id).is_some_and(|vi| self.snap_axis_mandatory(vi, h)) {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.clear_wheel_accum(h); }
            return Some((delta, EMPTY_REM));
        }
        let st = self.scroll.scrolls.get_mut(&id)?;
        let (cur, raw_max) = axis_cur_max(st, h);
        let max = clamp_max(raw_max);
        if (delta < 0.0 && cur <= 0.0) || (delta > 0.0 && cur >= max) {
            st.snap.clear_wheel_accum_if_opposite(h, delta);
            return None;
        }
        st.snap.consume_wheel_delta(h, delta, ticks, now)
    }

    /// Restores leftover fractional wheel-detent accumulation after a snap step records its hit.
    #[inline]
    #[doc(hidden)] pub fn restore_wheel_snap_accum(&mut self, id: NodeId, h: bool, rem: (f64, f64, f64)) {
        if (rem.0 != 0.0 || rem.1 != 0.0) && let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.snap.set_wheel_accum(h, rem.0, rem.1, rem.2);
        }
    }

    /// Clears stale opposite-direction fractional wheel-detent accumulation on viewports skipped
    /// along the scroll chain before `stop_id` (or all viewports when `stop_id` is `None`) when
    /// blocked in `raw_delta`'s direction.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn clear_blocked_wheel_snaps(
        &mut self, x: f32, y: f32, horizontal: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
        stop_id: Option<NodeId>, raw_delta: f64, require_x_wheel: bool,
    ) {
        if !raw_delta.is_finite() || raw_delta == 0.0 { return; }
        let mut at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        let stay_in_modal = at.is_some_and(|s| self.modal_member(s));
        let mut handed = false;
        while let Some(i) = at {
            let id = self.tree.node(i).id;
            if Some(id) == stop_id { break; }
            let vp = if stay_in_modal { self.is_scroll_viewport(i, horizontal) } else { self.is_wheel_scroll_viewport(i, horizontal) };
            if vp {
                let n = self.tree.node(i);
                let eligible = !require_x_wheel || (n.scroll_axes == crate::el::ScrollAxes::X && n.scroll_edges.x_wheel);
                if eligible && let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    let off_delta = if horizontal && !require_x_wheel { st.x.toward(raw_delta) } else { -raw_delta };
                    st.snap.clear_wheel_accum_if_opposite(horizontal, off_delta);
                }
                if eligible && self.node_overscroll(i, horizontal).stops_chaining() { break; }
            }
            let hand = (!handed)
                .then(|| self.tree.node(i).wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            if hand.is_none() && self.tree.node(i).handlers.get().is_some_and(|h| h.modal.is_some()) { break; }
            at = hand.or_else(|| self.tree.node(i).parent());
        }
    }

    /// Predicts a momentum fling's natural coast destination (`offset_vel` in scroll-offset
    /// points/sec, positive increasing offset) and launches a single critically damped analytic
    /// spring glide (`tok::motion::GLIDE`, zero overshoot / double-bounce) directly onto the
    /// chosen snap target. Returns `true` when snapping handled the fling.
    #[doc(hidden)] pub fn start_snap_fling(&mut self, id: NodeId, h: bool, offset_vel: f32) -> bool {
        self.start_snap_fling_with_stop(
            id,
            h,
            offset_vel,
            crate::runtime::scroll_touch::DEFAULT_END_COAST_VEL,
            false,
        )
    }

    /// Like [`Self::start_snap_fling`], projecting natural coast distance to `stop_vel` so
    /// touchscreen flings (`TOUCH_END_COAST_VEL`) and programmatic/trackpad flings
    /// (`DEFAULT_END_COAST_VEL`) match their respective coast stop thresholds.
    #[doc(hidden)] pub fn start_snap_fling_with_stop(
        &mut self,
        id: NodeId,
        h: bool,
        offset_vel: f32,
        stop_vel: f32,
        keep_reduced: bool,
    ) -> bool {
        let v = if offset_vel.is_finite() { offset_vel } else { 0.0 };
        self.start_snap_fling_projected(id, h, v, fling_distance_to(v, stop_vel), keep_reduced)
    }

    /// Like [`Self::start_snap_fling`], projecting exact natural coast distance under constant
    /// linear deceleration `decel` (`pt/s²`) to rest (`v * |v| / (2 * decel)`).
    #[doc(hidden)] pub fn start_snap_fling_with_decel(
        &mut self,
        id: NodeId,
        h: bool,
        offset_vel: f32,
        decel: f32,
        keep_reduced: bool,
    ) -> bool {
        let v = if offset_vel.is_finite() { offset_vel } else { 0.0 };
        self.start_snap_fling_projected(id, h, v, fling_distance_decel(v, decel), keep_reduced)
    }

    #[doc(hidden)] pub fn start_snap_fling_projected(
        &mut self,
        id: NodeId,
        h: bool,
        v: f32,
        natural_distance: f64,
        keep_reduced: bool,
    ) -> bool {
        let Some(i) = self.tree.slot_of_id(id) else { return false };
        if !self.snap_axis_active(i, h) { return false; }
        let Some((cur, max, preferred, cross)) = self.scroll.scrolls.get(&id).map(|st| {
            let (cur, max) = axis_cur_max(st, h);
            (cur, clamp_max(max), st.snap.target(h), self.cross_axis_state(i, h, st))
        }) else { return false };
        if !cur.is_finite() || cur < -1e-4 || cur > max + 1e-4 { return false; }
        let v = if v.is_finite() { v } else { 0.0 };
        let dist = if natural_distance.is_finite() { natural_distance } else { 0.0 };
        let intended = clean_intended(cur + dist, max);
        let strategy = if v.abs() >= MIN_DIRECTIONAL_FLING {
            SnapStrategy::EndAndDirection { start: cur, intended, dir: f64::from(v.signum()) }
        } else {
            SnapStrategy::Nearest { intended }
        };
        let hit = self.resolve_snap_axis(i, h, max, strategy, preferred, cross);
        let instant = (self.reduced_motion && !keep_reduced) || self.settled;
        let stick = self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
        st.snap.set_pending(h, PendingSnap::None);
        st.snap.clear_wheel_accum(h);
        let Some(hit) = hit else { st.snap.set_target(h, None, None); return false; };
        st.snap.set_target(h, Some(hit.id), Some(hit.offset));
        let delta = (hit.offset - cur).abs();
        if instant || delta <= LAND_EPS {
            land_axis_snap(st, h, hit.offset, stick);
            if delta > 1e-6 {
                st.note_source(if v.abs() > 1.0 { crate::ScrollSource::Momentum } else { crate::ScrollSource::Programmatic });
            }
        } else {
            let v0 = scroll_offset::retarget_v(crate::tok::motion::GLIDE, cur, v, hit.offset);
            glide_axis_snap(st, h, v0, hit.offset);
        }
        true
    }

    /// Snaps viewport `id` on axis `h` from rest (`velocity == 0.0`) when active.
    #[inline]
    #[doc(hidden)] pub fn snap_at_rest(&mut self, id: NodeId, h: bool) {
        self.start_snap_fling(id, h, 0.0);
    }

    /// Records a direct (non-notched) 1:1 wheel delta on viewport `id`.
    #[doc(hidden)] pub fn note_wheel_direct_snap(&mut self, id: NodeId, h: bool, before: f64, delta: f64, phased: bool) {
        let Some(i) = self.tree.slot_of_id(id) else { return };
        if !self.snap_axis_active(i, h) { return; }
        if phased {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.set_pending(h, PendingSnap::Phased); }
            return;
        }
        if !self.wheel_glides() {
            let Some((cur, max)) = self.scroll.scrolls.get(&id).map(|st| axis_cur_max(st, h)) else { return };
            let snapped = self.snap_step_target(i, h, before, cur, max, delta.signum(), delta != 0.0);
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if h { st.x.offset = snapped; } else { st.offset = snapped; st.land(self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom)); }
            }
            return;
        }
        if let Some(st) = self.scroll.scrolls.get_mut(&id)
            && matches!(st.snap.pending(h), PendingSnap::None | PendingSnap::Nearest)
        {
            st.snap.set_pending(h, PendingSnap::From(before));
        }
    }

    /// Transitions any phased trackpad snap wait into `PendingSnap::Nearest` when the gesture ends.
    #[doc(hidden)] pub fn finish_phased_wheel_snaps(&mut self) {
        for st in self.scroll.scrolls.values_mut() {
            for a in &mut st.snap.axes {
                if a.pending == PendingSnap::Phased { a.pending = PendingSnap::Nearest; }
            }
        }
    }

    /// Records a continuous direct scroll step (`autoscroll`, `drag_edge`, selection `edge_scroll`)
    /// on viewport `id`, clearing any stale snap target while holding off settlement until the
    /// gesture ends.
    #[doc(hidden)] pub fn note_continuous_scroll_snap(&mut self, id: NodeId, h: bool) {
        let Some(i) = self.tree.slot_of_id(id) else { return };
        if !self.snap_axis_active(i, h) { return; }
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.snap.set_target(h, None, None);
            st.snap.set_pending(h, PendingSnap::Held);
        }
    }
}
