//! `pixel-jitter`: device-pixel stability check for stationary elements and exact-rect jitter.
//!
//! Catches device-pixel text, icon, box, and exact-rect jitter that logical-point rules (`jiggle`,
//! `jump`, `excursion`) and coarse pixel-grid checks miss:
//! - Whenever a visible, non-looping element's unsnapped screen-space edges (`exact_px`) hold
//!   still between consecutive frames, its painted device-pixel box edges (`box_px`) and emitted
//!   `KIND_GLYPH` quads (`glyph_px`) must also hold still within the rule's threshold — except
//!   for `<= 1.00 px` glyph rasterization snaps on stationary text labels whose exact rect,
//!   scale, and painted box held still (macOS / CoreText integer-pixel glyph snapping across
//!   frames during nearby disclosure, mode, or menu transitions).
//! - Whenever a painted element's unsnapped `exact_px` rect itself jitters out and back by at
//!   least the rule's threshold (even by `1.00 px`) with no user input asking for the return,
//!   `pixel-jitter` catches that real layout/transform jitter too — while allowing smooth
//!   post-input spring retarget turnarounds that decelerate through zero velocity and continue
//!   monotonically toward the new target.

use std::collections::HashSet;
use std::sync::Arc;

use super::paint::{GlyphProbe, Paint};
use super::{
    EXITING, Finding, LIVE, Recording, SCROLLING, Snap, TEXT, Track, VIRTUAL, paint, painted, rule,
    seen, short, user_input_between,
};

/// Maximum unsnapped device-pixel edge change still considered mathematically stationary
/// (tight enough that slow `.motion_snaps()` springs crossing a 0.5 px boundary never trip it).
const STATIONARY_EXACT_PX: f32 = 1e-4;

/// Maximum glyph rasterization snap (in device px) ignored on a stationary text label whose exact
/// layout/presented rect, scale, and painted box all held still. Covers `<= 1.00 px` macOS /
/// CoreText integer-pixel glyph snapping plus `f32` ULP slack across power-of-two coordinates,
/// while still catching real `> 1.00 px` pixel regressions.
const STATIONARY_TEXT_GLYPH_SNAP_PX: f32 = 1.0 + 1e-3;

/// Maximum consecutive stationary frames an exact-rect jitter spike may hold before snapping back.
const EXACT_JITTER_MAX_HOLD_FRAMES: usize = 3;

const EDGE_NAMES: [&str; 4] = ["x0", "y0", "x1", "y1"];

#[inline]
fn max_edge_delta(a: [f32; 4], b: [f32; 4]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max)
}

#[inline]
fn max_delta_axis(a: [f32; 4], b: [f32; 4]) -> (&'static str, f32) {
    let mut best = (EDGE_NAMES[0], 0.0f32);
    for ((x, y), name) in a.into_iter().zip(b).zip(EDGE_NAMES) {
        let d = y - x;
        if d.abs() > best.1.abs() {
            best = (name, d);
        }
    }
    best
}

#[inline]
fn max_glyph_origin_delta(a: &[[f32; 2]], b: &[[f32; 2]]) -> (&'static str, f32) {
    let mut best = ("x", 0.0f32);
    for (&p0, &p1) in a.iter().zip(b.iter()) {
        let dx = p1[0] - p0[0];
        if dx.abs() > best.1.abs() {
            best = ("x", dx);
        }
        let dy = p1[1] - p0[1];
        if dy.abs() > best.1.abs() {
            best = ("y", dy);
        }
    }
    best
}

#[inline]
fn is_text_label(t: &Track, s0: &Snap, s1: &Snap) -> bool {
    t.role != "icon" && (t.text.is_some() || ((s0.flags | s1.flags) & TEXT) != 0)
}

/// True when any ancestor of `t` changed its presented scale between `k0` and `k1`.
fn ancestor_scaling(rec: &Recording, t: &Track, k0: usize, k1: usize) -> bool {
    let mut parent = t.parent;
    while let Some(pi) = parent {
        let p = &rec.tracks[pi];
        if let (Some(a0), Some(a1)) = (p.at(k0), p.at(k1))
            && (a0.scale - a1.scale).abs() > 1e-5
        {
            return true;
        }
        parent = p.parent;
    }
    false
}

/// Checks whether consecutive frame pair `(k0, s0) -> (k1, s1)` is eligible for `pixel-jitter`
/// evaluation, returning its pair of `Paint` snapshots and unsnapped `exact_px` rects.
fn pair_eligible<'a>(
    rec: &Recording,
    t: &'a Track,
    k0: usize,
    s0: &Snap,
    k1: usize,
    s1: &Snap,
) -> Option<(&'a Paint, &'a Paint, [f32; 4], [f32; 4])> {
    if k1 != k0 + 1 || k1 <= rec.start {
        return None;
    }
    if rec.instant.get(k1) == Some(&true) || rec.loads.iter().any(|&l| k1 >= l && k1 <= l + 2) {
        return None;
    }
    if (s0.flags | s1.flags) & (EXITING | LIVE | VIRTUAL) != 0 {
        return None;
    }
    if !seen(s0, rec.size) || !seen(s1, rec.size) || s0.op.min(s1.op) < rule("faint") {
        return None;
    }
    if (s0.scale - s1.scale).abs() > 1e-5 || ancestor_scaling(rec, t, k0, k1) {
        return None;
    }
    if t.words.iter().any(|(kf, _)| *kf == k1) || t.edits.iter().any(|(kf, _)| *kf == k1) {
        return None;
    }
    let (p0, p1) = (t.paint_at(k0)?, t.paint_at(k1)?);
    if p0.instant || p1.instant || painted::marked(t, k1, "pixel-jitter") {
        return None;
    }
    let (e0, e1) = (p0.exact_px?, p1.exact_px?);
    Some((p0, p1, e0, e1))
}

/// Tracks glyph bounds and per-glyph origin extrema across a contiguous stationary span of a text
/// label so a `<= 1.00 px` rasterization snap oscillating between two adjacent integer pixels
/// passes while cumulative drift or single-frame shifts exceeding `1.00 px` are still caught.
struct StationaryGlyphSpan {
    min_bounds: [f32; 4],
    max_bounds: [f32; 4],
    anchor: Arc<[[f32; 2]]>,
    origin_extrema: Option<(Vec<[f32; 2]>, Vec<[f32; 2]>)>,
}

impl StationaryGlyphSpan {
    fn new(g: &GlyphProbe) -> Self {
        Self {
            min_bounds: g.bounds,
            max_bounds: g.bounds,
            anchor: Arc::clone(&g.origins),
            origin_extrema: None,
        }
    }

    fn update_and_check(&mut self, g0: &GlyphProbe, g1: &GlyphProbe) -> Option<String> {
        if self.anchor.len() != g1.origins.len() {
            *self = Self::new(g0);
        }
        let (axis, d) = max_delta_axis(g0.bounds, g1.bounds);
        if d.abs() > STATIONARY_TEXT_GLYPH_SNAP_PX {
            return Some(format!("glyph {axis} shifted {d:+.2} px while exact rect held still"));
        }
        let mut best_span = (EDGE_NAMES[0], 0.0f32);
        for (a, &name) in EDGE_NAMES.iter().enumerate() {
            self.min_bounds[a] = self.min_bounds[a].min(g1.bounds[a]);
            self.max_bounds[a] = self.max_bounds[a].max(g1.bounds[a]);
            let span = self.max_bounds[a] - self.min_bounds[a];
            if span > best_span.1 {
                best_span = (name, span);
            }
        }
        if best_span.1 > STATIONARY_TEXT_GLYPH_SNAP_PX {
            return Some(format!(
                "glyph {} drifted {:.2} px while exact rect held still",
                best_span.0, best_span.1
            ));
        }
        if Arc::ptr_eq(&g0.origins, &g1.origins) {
            return None;
        }
        let (axis, d) = max_glyph_origin_delta(&g0.origins, &g1.origins);
        if d.abs() > STATIONARY_TEXT_GLYPH_SNAP_PX {
            return Some(format!(
                "interior glyph {axis} shifted {d:+.2} px while exact rect held still"
            ));
        }
        if Arc::ptr_eq(&self.anchor, &g1.origins) {
            return None;
        }
        let (mins, maxs) = self
            .origin_extrema
            .get_or_insert_with(|| (self.anchor.to_vec(), self.anchor.to_vec()));
        let mut best_origin_span = ("x", 0.0f32);
        for ((lo, hi), &[x, y]) in mins.iter_mut().zip(maxs.iter_mut()).zip(g1.origins.iter()) {
            lo[0] = lo[0].min(x);
            hi[0] = hi[0].max(x);
            lo[1] = lo[1].min(y);
            hi[1] = hi[1].max(y);
            let sx = hi[0] - lo[0];
            if sx > best_origin_span.1 {
                best_origin_span = ("x", sx);
            }
            let sy = hi[1] - lo[1];
            if sy > best_origin_span.1 {
                best_origin_span = ("y", sy);
            }
        }
        (best_origin_span.1 > STATIONARY_TEXT_GLYPH_SNAP_PX).then(|| {
            format!(
                "interior glyph {} drifted {:.2} px while exact rect held still",
                best_origin_span.0, best_origin_span.1
            )
        })
    }
}

#[inline]
fn is_exact_eligible(s0: &Snap, s1: &Snap, p0: &Paint, p1: &Paint) -> bool {
    if (s0.flags | s1.flags) & SCROLLING != 0 {
        return false;
    }
    p0.paints_box()
        || p1.paints_box()
        || p0.colors[paint::C_TEXT].a > 0.02
        || p1.colors[paint::C_TEXT].a > 0.02
        || p0.glyph_px.is_some()
        || p1.glyph_px.is_some()
}

/// Returns `(k1, e1 - e0)` for frame pair `idx -> idx + 1` when it is eligible for exact-rect
/// jitter evaluation.
fn exact_delta_at(rec: &Recording, t: &Track, idx: usize) -> Option<(usize, [f32; 4])> {
    let (k0, s0) = t.frames.get(idx).map(|(k, s)| (*k, s))?;
    let (k1, s1) = t.frames.get(idx + 1).map(|(k, s)| (*k, s))?;
    let (p0, p1, e0, e1) = pair_eligible(rec, t, k0, s0, k1, s1)?;
    is_exact_eligible(s0, s1, p0, p1).then(|| (k1, std::array::from_fn(|ax| e1[ax] - e0[ax])))
}

#[derive(Clone, Copy)]
struct PendingExactStep {
    frame: usize,
    delta: f32,
    hold_frames: usize,
    retargeted: bool,
    from_rest: bool,
}

/// Detects out-and-back exact-rect jitter (stepping out by `>= thresh` from rest or reversal and
/// snapping back by `>= thresh` within a few frames with no intervening user input) without
/// flagging smooth monotonic animations, bouncy-spring peaks, or smooth post-input spring
/// retarget turnarounds.
#[derive(Default)]
struct ExactJitterState {
    prev_delta: [Option<f32>; 4],
    pending: [Option<PendingExactStep>; 4],
    retarget_budget: [bool; 4],
    still_frames: [usize; 4],
}

impl ExactJitterState {
    fn reset(&mut self, keep_retarget: bool, had_input: bool) {
        self.prev_delta = [None; 4];
        self.pending = [None; 4];
        self.still_frames = [0; 4];
        if had_input {
            self.retarget_budget = [true; 4];
        } else if !keep_retarget {
            self.retarget_budget = [false; 4];
        }
    }

    fn step(
        &mut self,
        rec: &Recording,
        t: &Track,
        idx: usize,
        deltas: [f32; 4],
        thresh: f32,
    ) -> Option<(usize, String)> {
        let mut best: Option<(usize, &'static str, f32, f32)> = None;
        let k1 = t.frames[idx + 1].0;
        let had_input_here = user_input_between(rec, k1, k1);
        let mut next_delta: Option<Option<(usize, [f32; 4])>> = None;
        for (ax, &name) in EDGE_NAMES.iter().enumerate() {
            let d = deltas[ax];
            if d.abs() < STATIONARY_EXACT_PX {
                if let Some(p) = &mut self.pending[ax] {
                    p.hold_frames += 1;
                    if p.hold_frames > EXACT_JITTER_MAX_HOLD_FRAMES {
                        self.pending[ax] = None;
                    }
                }
                self.prev_delta[ax] = Some(0.0);
                self.still_frames[ax] = self.still_frames[ax].saturating_add(1);
                if had_input_here {
                    self.retarget_budget[ax] = true;
                } else if self.still_frames[ax] >= 2 {
                    self.retarget_budget[ax] = false;
                }
                continue;
            }
            self.still_frames[ax] = 0;
            if had_input_here {
                self.retarget_budget[ax] = true;
            }
            if d.abs() < thresh {
                self.pending[ax] = None;
                self.prev_delta[ax] = Some(d);
                continue;
            }
            if let Some(p) = self.pending[ax]
                && p.delta * d < 0.0
            {
                let input_between = user_input_between(rec, p.frame.saturating_add(1), k1);
                let smooth_retarget_turnaround = if !input_between
                    && p.hold_frames == 0
                    && p.retargeted
                {
                    match *next_delta.get_or_insert_with(|| exact_delta_at(rec, t, idx + 1)) {
                        Some((k2, nd)) => {
                            nd[ax].abs() >= STATIONARY_EXACT_PX
                                && (nd[ax] * d > 0.0
                                    || (!p.from_rest && user_input_between(rec, k2, k2)))
                        }
                        None => !p.from_rest,
                    }
                } else {
                    false
                };
                if !input_between && !smooth_retarget_turnaround {
                    let mag = p.delta.abs().max(d.abs());
                    if best.is_none_or(|(_, _, bd1, bd2)| mag > bd1.abs().max(bd2.abs())) {
                        best = Some((p.frame, name, p.delta, d));
                    }
                }
                self.pending[ax] = None;
                if smooth_retarget_turnaround {
                    self.retarget_budget[ax] = false;
                }
                self.prev_delta[ax] = Some(d);
                continue;
            }
            let from_rest = match self.prev_delta[ax] {
                None => k1 == rec.start.saturating_add(1),
                Some(prev) => prev.abs() < thresh * 0.5,
            };
            let reversing = self.prev_delta[ax].is_some_and(|prev| prev * d < 0.0);
            if from_rest || reversing {
                let retargeted = self.retarget_budget[ax];
                if !had_input_here {
                    self.retarget_budget[ax] = false;
                }
                self.pending[ax] = Some(PendingExactStep {
                    frame: k1,
                    delta: d,
                    hold_frames: 0,
                    retargeted,
                    from_rest,
                });
            } else {
                self.pending[ax] = None;
            }
            self.prev_delta[ax] = Some(d);
        }
        best.map(|(frame, axis, d1, d2)| {
            (frame, format!("exact rect {axis} jittered {d1:+.2} px then {d2:+.2} px"))
        })
    }
}

/// Checks every track for device-pixel box or glyph movement while unsnapped screen geometry
/// (`exact_px`) is stationary, and for out-and-back `exact_px` layout jitter.
pub(super) fn check(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<Finding>) {
    let thresh = rule("pixel-jitter");
    for (i, t) in rec.tracks.iter().enumerate() {
        if loops.contains(&i) || t.paint.is_empty() || t.role == "textbox" {
            continue;
        }
        let mut first: Option<(usize, String)> = None;
        let mut extra = 0usize;
        let mut glyph_span: Option<StationaryGlyphSpan> = None;
        let mut exact_jitter = ExactJitterState::default();
        for idx in 0..t.frames.len().saturating_sub(1) {
            let (k0, s0) = (t.frames[idx].0, &t.frames[idx].1);
            let (k1, s1) = (t.frames[idx + 1].0, &t.frames[idx + 1].1);
            let Some((p0, p1, e0, e1)) = pair_eligible(rec, t, k0, s0, k1, s1) else {
                glyph_span = None;
                let contiguous = k1 == k0 + 1
                    && (s0.flags | s1.flags) & SCROLLING == 0
                    && seen(s0, rec.size)
                    && seen(s1, rec.size);
                exact_jitter.reset(contiguous, contiguous && user_input_between(rec, k1, k1));
                continue;
            };
            let paints_surface = p0.paints_box()
                || p1.paints_box()
                || p0.colors[paint::C_TEXT].a > 0.02
                || p1.colors[paint::C_TEXT].a > 0.02;
            let exact_hit = if !is_exact_eligible(s0, s1, p0, p1) {
                exact_jitter.reset(false, false);
                None
            } else {
                let deltas = std::array::from_fn(|ax| e1[ax] - e0[ax]);
                exact_jitter.step(rec, t, idx, deltas, thresh)
            };
            let stationary_hit = if max_edge_delta(e0, e1) < STATIONARY_EXACT_PX {
                let text_label = is_text_label(t, s0, s1);
                // Check emitted glyph quads (when visible glyph count is unchanged so clipping or
                // truncation changes never false-positive). Stationary text labels allow <= 1.00 px
                // integer-pixel glyph rasterization snaps (macOS/CoreText) while still catching
                // > 1.00 px shifts or cumulative drift; non-text glyph leaves (icons) stay strict.
                let glyph_hit = match (&p0.glyph_px, &p1.glyph_px) {
                    (Some(g0), Some(g1))
                        if !g0.origins.is_empty() && g0.origins.len() == g1.origins.len() =>
                    {
                        if text_label {
                            glyph_span
                                .get_or_insert_with(|| StationaryGlyphSpan::new(g0))
                                .update_and_check(g0, g1)
                        } else {
                            glyph_span = None;
                            let (axis, d) = max_delta_axis(g0.bounds, g1.bounds);
                            if d.abs() >= thresh {
                                Some(format!("glyph {axis} shifted {d:+.2} px while exact rect held still"))
                            } else if Arc::ptr_eq(&g0.origins, &g1.origins) {
                                None
                            } else {
                                let (axis, d) = max_glyph_origin_delta(&g0.origins, &g1.origins);
                                (d.abs() >= thresh).then(|| {
                                    format!("interior glyph {axis} shifted {d:+.2} px while exact rect held still")
                                })
                            }
                        }
                    }
                    _ => {
                        glyph_span = None;
                        None
                    }
                };
                let box_hit = if glyph_hit.is_none() && paints_surface {
                    match (p0.box_px, p1.box_px) {
                        (Some(b0), Some(b1)) => {
                            let (axis, d) = max_delta_axis(b0, b1);
                            (d.abs() >= thresh).then(|| {
                                format!("box {axis} shifted {d:+.2} px while exact rect held still")
                            })
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                glyph_hit.or(box_hit).map(|detail| (k1, detail))
            } else {
                glyph_span = None;
                None
            };
            if let Some((frame, detail)) = stationary_hit.or(exact_hit) {
                if first.is_none() {
                    first = Some((frame, detail));
                } else {
                    extra += 1;
                }
            }
        }
        if let Some((frame, detail)) = first {
            let detail = if extra > 0 {
                format!("{detail} (and {extra} later frames)")
            } else {
                detail
            };
            out.push(Finding { kind: "pixel-jitter", element: short(&t.path), frame, detail });
        }
    }
}

#[cfg(test)]
#[path = "jitter_tests.rs"]
mod tests;
