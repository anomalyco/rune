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

mod settle;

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

/// Pending post-wheel snap intent for direct (non-notched) wheel deltas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum PendingSnap {
    #[default]
    None,
    /// Unphased 1:1 wheel deltas accumulated since `origin`; resolved once per frame step.
    From(f64),
    /// Snap nearest to the current offset (after a phased gesture ends).
    Nearest,
    /// A phased trackpad gesture is active on this axis; wait for `wheel_ended`.
    Phased,
    /// A continuous direct scroll gesture (`autoscroll`, `drag_edge`, selection `edge_scroll`)
    /// is active on this axis; settle once it stops holding the viewport.
    Held,
}

/// Per-axis target and deferred wheel snap state (`0 = Y`, `1 = X` via `usize::from(h)`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AxisSnap {
    pub(super) target: Option<NodeId>,
    pub(super) settled: Option<f64>,
    pub(super) pending: PendingSnap,
}

/// Per-viewport retained CSS Scroll Snap state stored inline on [`ScrollState`].
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct SnapState {
    pub(super) axes: [AxisSnap; 2],
    pub(super) last_commit: u64,
    pub(super) last_view: [f32; 2],
    pub(super) last_max: [f64; 2],
    pub(super) initialized: bool,
    pub(super) was_coasting: [bool; 2],
    pub(super) last_axis_x: bool,
    /// `None` before the first settled report; `Some(key)` holds the last reported child key.
    pub(super) reported: Option<Option<Rc<str>>>,
}

const _: () = assert!(
    std::mem::size_of::<AxisSnap>()
        == std::mem::size_of::<Option<NodeId>>() + std::mem::size_of::<Option<f64>>() + std::mem::size_of::<PendingSnap>()
);

impl SnapState {
    #[inline]
    fn clear_targets(&mut self) {
        self.axes = [AxisSnap::default(); 2];
        self.was_coasting = [false; 2];
    }

    #[inline]
    fn target(&self, h: bool) -> Option<NodeId> { self.axes[usize::from(h)].target }

    #[inline]
    fn settled(&self, h: bool) -> Option<f64> { self.axes[usize::from(h)].settled }

    #[inline]
    pub(super) fn clear_axis(&mut self, h: bool) {
        self.axes[usize::from(h)] = AxisSnap::default();
        self.was_coasting[usize::from(h)] = false;
    }

    #[inline]
    pub(super) fn set_target(&mut self, h: bool, id: Option<NodeId>, settled: Option<f64>) {
        let a = &mut self.axes[usize::from(h)];
        (a.target, a.settled) = (id, settled);
        if id.is_some() { self.last_axis_x = h; }
    }

    #[inline]
    fn pending(&self, h: bool) -> PendingSnap { self.axes[usize::from(h)].pending }

    #[inline]
    pub(super) fn set_pending(&mut self, h: bool, p: PendingSnap) {
        self.axes[usize::from(h)].pending = p;
    }

    #[inline]
    pub(in crate::runtime::scroll) fn record_hit(&mut self, h: bool, hit: Option<SnapHit>) {
        self.set_pending(h, PendingSnap::None);
        self.set_target(h, hit.map(|x| x.id), hit.map(|x| x.offset));
    }

    #[inline]
    fn was_coasting(&self, h: bool) -> bool { self.was_coasting[usize::from(h)] }

    #[inline]
    fn set_was_coasting(&mut self, h: bool, v: bool) { self.was_coasting[usize::from(h)] = v; }
}

/// How a scroll operation selects among eligible snap points on one axis.
#[derive(Clone, Copy, Debug)]
pub(super) enum SnapStrategy {
    /// Nearest eligible snap point to `intended`.
    Nearest { intended: f64 },
    /// Nearest eligible snap point to `intended` strictly in `dir` (`+1.0` / `-1.0`) from `start`,
    /// stopping at the first `ScrollSnapStop::Always` candidate crossed along the way.
    EndAndDirection { start: f64, intended: f64, dir: f64 },
}

/// Selected snap candidate on one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SnapHit {
    pub(super) id: NodeId,
    pub(super) offset: f64,
}

/// Computes `(port_start, port_end)` in scroll-offset coordinates along one axis, collapsing to
/// their midpoint when `scroll_padding` exceeds the viewport extent.
#[inline]
pub(super) fn axis_snapport(view_rect: [f32; 4], pad: [f32; 4], flow: Flow, h: bool) -> (f64, f64) {
    let (extent, pad_start, pad_end) = if h {
        let w = f64::from((view_rect[2] - view_rect[0]).max(0.0));
        match flow {
            Flow::Ltr => (w, f64::from(pad[3]), f64::from(pad[1])),
            Flow::Rtl => (w, f64::from(pad[1]), f64::from(pad[3])),
        }
    } else {
        (f64::from((view_rect[3] - view_rect[1]).max(0.0)), f64::from(pad[0]), f64::from(pad[2]))
    };
    let end = extent - pad_end;
    if end < pad_start { let mid = 0.5 * (pad_start + end); (mid, mid) } else { (pad_start, end) }
}

/// Computes `(area_start, area_end)` of `item_rect` outset by `margin` (`[top, right, bottom, left]`)
/// in `view_rect`'s scroll-offset coordinates along one axis.
#[inline]
pub(super) fn axis_snap_area(view_rect: [f32; 4], item_rect: [f32; 4], m: [f32; 4], flow: Flow, h: bool) -> (f64, f64) {
    let (start, end) = if h {
        match flow {
            Flow::Ltr => (f64::from(item_rect[0] - view_rect[0]) - f64::from(m[3]), f64::from(item_rect[2] - view_rect[0]) + f64::from(m[1])),
            Flow::Rtl => (f64::from(view_rect[2] - item_rect[2]) - f64::from(m[1]), f64::from(view_rect[2] - item_rect[0]) + f64::from(m[3])),
        }
    } else {
        (f64::from(item_rect[1] - view_rect[1]) - f64::from(m[0]), f64::from(item_rect[3] - view_rect[1]) + f64::from(m[2]))
    };
    if end < start { let mid = 0.5 * (start + end); (mid, mid) } else { (start, end) }
}

#[inline]
fn axis_snap_area_shifted(view_rect: [f32; 4], item_rect: [f32; 4], m: [f32; 4], flow: Flow, h: bool, v_origin: f64) -> (f64, f64) {
    let (a0, a1) = axis_snap_area(view_rect, item_rect, m, flow, h);
    if h { (a0, a1) } else { (a0 + v_origin, a1 + v_origin) }
}

/// Whether snap area `area` overlaps snapport `port` shifted by scroll `offset` along the cross
/// axis (ignoring mere shared-edge contact within `TIE_EPS` between adjacent grid lanes, per CSS
/// Scroll Snap Level 1 §4.2).
#[inline]
pub(super) fn cross_overlaps(port: (f64, f64), offset: f64, area: (f64, f64)) -> bool {
    let (ps, pe) = (offset + port.0, offset + port.1);
    if pe - ps > TIE_EPS && area.1 - area.0 > TIE_EPS {
        area.1 > ps + TIE_EPS && area.0 < pe - TIE_EPS
    } else if pe - ps > TIE_EPS {
        area.0 > ps + TIE_EPS && area.1 < pe - TIE_EPS
    } else {
        area.0 <= ps + TIE_EPS && area.1 >= pe - TIE_EPS
    }
}

/// Target scroll offset (clamped to `[0.0, max]`) that aligns `area` inside `port` per `align`.
#[inline]
pub(super) fn align_offset(port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64) -> Option<f64> {
    let raw = match align {
        ScrollSnapAlign::None => return None,
        ScrollSnapAlign::Start => area.0 - port.0,
        ScrollSnapAlign::Center => 0.5 * (area.0 + area.1) - 0.5 * (port.0 + port.1),
        ScrollSnapAlign::End => area.1 - port.1,
    };
    Some(if raw.is_finite() { raw.clamp(0.0, max.max(0.0)) } else { 0.0 })
}

/// Valid covering scroll-offset range `(lo, hi)` in `[0.0, max]` when `area` exceeds `port`
/// along one axis (CSS Scroll Snap Level 1 §5.3).
#[inline]
pub(super) fn covering_range(port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64) -> Option<(f64, f64)> {
    if align == ScrollSnapAlign::None { return None; }
    let (port_len, area_len) = (port.1 - port.0, area.1 - area.0);
    if !port_len.is_finite() || !area_len.is_finite() || port_len <= TIE_EPS || area_len <= port_len + TIE_EPS { return None; }
    let max = max.max(0.0);
    let (lo, hi) = ((area.0 - port.0).clamp(0.0, max), (area.1 - port.1).clamp(0.0, max));
    (lo.is_finite() && hi.is_finite() && hi > lo + TIE_EPS).then_some((lo, hi))
}

/// Resolves `(offset, covering)` for `intended`: inside `[lo, hi]` snaps in place for both
/// `Mandatory` and `Proximity`; outside clamps to `[lo, hi]` for `Mandatory` or uses `align`.
#[inline]
pub(super) fn snap_target_offset(
    port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64, intended: f64, mandatory: bool,
) -> Option<(f64, Option<(f64, f64)>)> {
    let cov = covering_range(port, area, align, max);
    if let Some((lo, hi)) = cov && intended.is_finite() && (mandatory || (intended >= lo - TIE_EPS && intended <= hi + TIE_EPS)) {
        return Some((intended.clamp(lo, hi), cov));
    }
    Some((align_offset(port, area, align, max)?, cov))
}

/// Proximity capture distance (points) for a snapport extent, or `INFINITY` for mandatory.
#[inline]
pub(super) fn proximity_threshold(snap_type: ScrollSnapType, port: (f64, f64)) -> f64 {
    match snap_type {
        ScrollSnapType::None => 0.0,
        ScrollSnapType::Mandatory(_) => f64::INFINITY,
        ScrollSnapType::Proximity(_) => ((port.1 - port.0).max(0.0) * PROXIMITY_RATIO).min(MAX_PROXIMITY),
    }
}

/// Exact natural coast distance (points) of Rune's exponential decay (`SCROLL_DECAY`, stopping at
/// `|v| <= 1.0`) for an initial offset velocity `v` (points/sec).
#[inline]
pub(super) fn fling_distance(v: f32) -> f64 {
    if !v.is_finite() || v.abs() <= 1.0 { 0.0 } else { f64::from(v - v.signum()) / f64::from(SCROLL_DECAY) }
}

#[inline]
fn axis_cur_max(st: &ScrollState, h: bool) -> (f64, f64) {
    if h { (st.x.offset, st.x.max) } else { (st.offset, st.max) }
}

#[inline]
fn land_axis_snap(st: &mut ScrollState, h: bool, offset: f64, stick: bool) {
    if h { st.x.offset = offset; st.x.motion = XMotion::Rest; } else { st.offset = offset; st.land(stick); }
}

#[inline]
fn glide_axis_snap(st: &mut ScrollState, h: bool, v0: f32, aim: f64) {
    st.spring = Some(crate::tok::motion::GLIDE);
    if h {
        st.x.motion = XMotion::Glide { v: v0, aim, direct: false, snap: true };
    } else {
        st.mode = st.mode.to_glide_with(v0, GlideTo::Snap(aim), false);
    }
}

fn is_better(dist: f64, cross: f64, pref: bool, best: Option<(SnapHit, f64, f64, bool)>) -> bool {
    let Some((_, bd, bc, bp)) = best else { return true };
    if dist + TIE_EPS < bd { return true; }
    if (dist - bd).abs() > TIE_EPS { return false; }
    if cross + TIE_EPS < bc { return true; }
    (cross - bc).abs() <= TIE_EPS && pref && !bp
}

impl RuntimeCore {
    #[inline]
    fn snap_spec(&self, i: usize) -> Option<&ScrollSnapSpec> {
        self.tree.nodes.get(i)?.cold.get()?.scroll_snap.as_deref()
    }

    #[inline]
    pub(in crate::runtime) fn snap_axis_active(&self, i: usize, h: bool) -> bool {
        self.tree.nodes.get(i).is_some_and(|n| {
            n.scroll.is_some() && n.scroll_axes.has(h)
                && n.cold.get().and_then(|c| c.scroll_snap.as_deref()).is_some_and(|s| s.snap_type.snaps(h))
        })
    }

    /// Visits every live mounted descendant of scroll viewport `v` owned by `v`, stopping descent
    /// at nested scroll containers (`n.scroll.is_some()`, after visiting `n` itself per CSS Scroll
    /// Snap Level 1 §5.1). Zero allocations.
    fn visit_snap_candidates(&self, v: usize, mut f: impl FnMut(usize, &ScrollSnapSpec)) {
        let mut skip_under: Option<usize> = None;
        for j in v + 1..self.tree.nodes.len() {
            let n = &self.tree.nodes[j];
            if n.parent() < Some(v) { break; }
            if let Some(su) = skip_under {
                if std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == su) {
                    continue;
                }
                skip_under = None;
            }
            if self.is_exiting(n.id) || !self.scene.contains(n.id) {
                skip_under = Some(j);
                continue;
            }
            if let Some(spec) = n.cold.get().and_then(|c| c.scroll_snap.as_deref()) {
                f(j, spec);
            }
            if n.scroll.is_some() {
                skip_under = Some(j);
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
        let &j = self.tree.node_index.get(&node_id)?;
        if j <= v || self.is_exiting(node_id) || !self.scene.contains(node_id) { return None; }
        let mut cur = self.tree.nodes[j].parent();
        loop {
            let p = cur?;
            if p == v { break; }
            if p < v || self.is_exiting(self.tree.nodes[p].id) || self.tree.nodes[p].scroll.is_some() {
                return None;
            }
            cur = self.tree.nodes[p].parent();
        }
        let (vspec, cspec) = (self.snap_spec(v)?, self.snap_spec(j)?);
        let (vn, cn) = (&self.tree.nodes[v], &self.tree.nodes[j]);
        let pad = vspec.effective_padding(vn.scroll_edges.margin);
        let port = axis_snapport(vn.target, pad, vn.flow(), h);
        let v_origin = self.virtual_layout_origin_between(j, v);
        if let Some((cx, _)) = cross_state {
            let cport = axis_snapport(vn.target, pad, vn.flow(), !h);
            let carea = axis_snap_area_shifted(vn.target, cn.target, cspec.margin, vn.flow(), !h, v_origin);
            if !cross_overlaps(cport, cx, carea) { return None; }
        }
        let area = axis_snap_area_shifted(vn.target, cn.target, cspec.margin, vn.flow(), h, v_origin);
        let (offset, _) = snap_target_offset(port, area, cspec.align(h), max, intended, true)?;
        Some(SnapHit { id: node_id, offset })
    }

    /// Selects the winning snap target along axis `h` for viewport `v` with zero allocations.
    pub(super) fn resolve_snap_axis(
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
        let vn = &self.tree.nodes[v];
        let pad = vspec.effective_padding(vn.scroll_edges.margin);
        let port = axis_snapport(vn.target, pad, vn.flow(), h);
        let threshold = proximity_threshold(vspec.snap_type, port);
        let cross_port = cross_state.map(|_| axis_snapport(vn.target, pad, vn.flow(), !h));
        let mandatory = vspec.snap_type.is_mandatory();
        let (intended, dir_filter) = match strategy {
            SnapStrategy::Nearest { intended } => (intended.clamp(0.0, max.max(0.0)), None),
            SnapStrategy::EndAndDirection { start, intended, dir } => {
                (intended.clamp(0.0, max.max(0.0)), (dir != 0.0).then_some((start, dir)))
            }
        };

        let (mut best_dir, mut best_any, mut first_always) = (None, None, None::<(SnapHit, f64, bool)>);
        self.visit_snap_candidates(v, |j, cspec| {
            let align = cspec.align(h);
            if align == ScrollSnapAlign::None { return; }
            let cn = &self.tree.nodes[j];
            let v_origin = self.virtual_layout_origin_between(j, v);
            let cross = match (cross_state, cross_port) {
                (Some((cx, cmax)), Some(cport)) => {
                    let carea = axis_snap_area_shifted(vn.target, cn.target, cspec.margin, vn.flow(), !h, v_origin);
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
            let area = axis_snap_area_shifted(vn.target, cn.target, cspec.margin, vn.flow(), h, v_origin);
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
        self.tree.nodes.get(i)?.scroll_axes.has(!h).then(|| {
            let (raw, max) = axis_cur_max(st, !h);
            let max = max.max(0.0);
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
        let id = self.tree.nodes[i].id;
        let (preferred, cross) = self.preferred_and_cross(i, id, h);
        let hit = self.resolve_snap_axis(i, h, max, strategy, preferred, cross);
        self.record_snap_hit(id, h, hit);
        hit.map_or(raw, |x| x.offset)
    }

    /// Snaps a programmatic target offset (`Tx::scroll_to*`) on viewport `i`.
    pub(in crate::runtime) fn snap_offset_target(&mut self, i: usize, h: bool, raw: f64, max: f64) -> f64 {
        if !self.snap_axis_active(i, h) { return raw; }
        self.resolve_and_record(i, h, max, SnapStrategy::Nearest { intended: raw }, raw)
    }

    /// Resolves a reveal destination on viewport `i` along axis `h` without mutating state.
    /// Starts from `Nearest { intended: raw }`; if snapping would pull the revealed span
    /// `vis = (vis_lo, vis_hi)` back out of view, retries from the opposite edge of `vis` and
    /// keeps that snapped offset when it actually lands in range.
    pub(in crate::runtime::scroll) fn resolve_snap_reveal_hit(
        &self, i: usize, h: bool, raw: f64, vis: (f64, f64), max: f64,
    ) -> (f64, Option<SnapHit>) {
        let id = self.tree.nodes[i].id;
        let (preferred, cross) = self.preferred_and_cross(i, id, h);
        let hit = self.resolve_snap_axis(i, h, max, SnapStrategy::Nearest { intended: raw }, preferred, cross);
        let snapped = hit.map_or(raw, |hit| hit.offset);
        if vis.0 <= vis.1 {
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
    pub(in crate::runtime) fn snap_reveal_target(
        &mut self, i: usize, h: bool, raw: f64, vis: (f64, f64), max: f64,
    ) -> f64 {
        if !self.snap_axis_active(i, h) { return raw; }
        let (offset, hit) = self.resolve_snap_reveal_hit(i, h, raw, vis, max);
        self.record_snap_hit(self.tree.nodes[i].id, h, hit);
        offset
    }

    /// Snaps a discrete scroll step (notched wheel, keyboard scroll, `Tx::scroll_page`).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn snap_step_target(
        &mut self, i: usize, h: bool, start: f64, raw: f64, max: f64, dir: f64, directional: bool,
    ) -> f64 {
        if !self.snap_axis_active(i, h) { return raw; }
        let strategy = if directional && dir != 0.0 {
            SnapStrategy::EndAndDirection { start, intended: raw, dir }
        } else {
            SnapStrategy::Nearest { intended: raw }
        };
        self.resolve_and_record(i, h, max, strategy, raw)
    }

    /// Predicts a momentum fling's natural coast destination (`offset_vel` in scroll-offset
    /// points/sec, positive increasing offset) and launches a single critically damped analytic
    /// spring glide (`tok::motion::GLIDE`, zero overshoot / double-bounce) directly onto the
    /// chosen snap target. Returns `true` when snapping handled the fling.
    pub(in crate::runtime) fn start_snap_fling(&mut self, id: NodeId, h: bool, offset_vel: f32) -> bool {
        let Some(&i) = self.tree.node_index.get(&id) else { return false };
        if !self.snap_axis_active(i, h) { return false; }
        let v = if offset_vel.is_finite() { offset_vel } else { 0.0 };
        let Some((cur, max, preferred, cross)) = self.scroll.scrolls.get(&id).map(|st| {
            let (cur, max) = axis_cur_max(st, h);
            (cur, max, st.snap.target(h), self.cross_axis_state(i, h, st))
        }) else { return false };
        if cur < -1e-4 || cur > max + 1e-4 { return false; }
        let intended = (cur + fling_distance(v)).clamp(0.0, max);
        let strategy = if v.abs() >= MIN_DIRECTIONAL_FLING {
            SnapStrategy::EndAndDirection { start: cur, intended, dir: f64::from(v.signum()) }
        } else {
            SnapStrategy::Nearest { intended }
        };
        let hit = self.resolve_snap_axis(i, h, max, strategy, preferred, cross);
        let instant = self.reduced_motion || self.settled;
        let stick = self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return false };
        st.snap.set_pending(h, PendingSnap::None);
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
    pub(in crate::runtime) fn snap_at_rest(&mut self, id: NodeId, h: bool) {
        self.start_snap_fling(id, h, 0.0);
    }

    /// Records a direct (non-notched) 1:1 wheel delta on viewport `id`.
    pub(in crate::runtime) fn note_wheel_direct_snap(&mut self, id: NodeId, h: bool, before: f64, delta: f64, phased: bool) {
        let Some(&i) = self.tree.node_index.get(&id) else { return };
        if !self.snap_axis_active(i, h) { return; }
        if phased {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.snap.set_pending(h, PendingSnap::Phased); }
            return;
        }
        if !self.wheel_glides() {
            let Some((cur, max)) = self.scroll.scrolls.get(&id).map(|st| axis_cur_max(st, h)) else { return };
            let snapped = self.snap_step_target(i, h, before, cur, max, delta.signum(), delta != 0.0);
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if h { st.x.offset = snapped; } else { st.offset = snapped; st.land(self.tree.nodes[i].scroll.is_some_and(|s| s.stick_bottom)); }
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
    pub(in crate::runtime) fn finish_phased_wheel_snaps(&mut self) {
        for st in self.scroll.scrolls.values_mut() {
            for a in &mut st.snap.axes {
                if a.pending == PendingSnap::Phased { a.pending = PendingSnap::Nearest; }
            }
        }
    }

    /// Records a continuous direct scroll step (`autoscroll`, `drag_edge`, selection `edge_scroll`)
    /// on viewport `id`, clearing any stale snap target while holding off settlement until the
    /// gesture ends.
    pub(in crate::runtime) fn note_continuous_scroll_snap(&mut self, id: NodeId, h: bool) {
        let Some(&i) = self.tree.node_index.get(&id) else { return };
        if !self.snap_axis_active(i, h) { return; }
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.snap.set_target(h, None, None);
            st.snap.set_pending(h, PendingSnap::Held);
        }
    }
}

#[cfg(test)]
#[path = "snap_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "snap_covering_tests.rs"]
mod covering_tests;