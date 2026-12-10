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
//!   `pixel-jitter` catches that real layout/transform jitter too.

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

#[derive(Clone, Copy)]
struct PendingExactStep {
    frame: usize,
    delta: f32,
    hold_frames: usize,
}

/// Detects out-and-back exact-rect jitter (stepping out by `>= thresh` from rest or reversal and
/// snapping back by `>= thresh` within a few frames with no intervening user input) without
/// flagging smooth monotonic animations or smooth bouncy-spring peaks.
#[derive(Default)]
struct ExactJitterState {
    prev_delta: [Option<f32>; 4],
    pending: [Option<PendingExactStep>; 4],
}

impl ExactJitterState {
    fn reset(&mut self) {
        self.prev_delta = [None; 4];
        self.pending = [None; 4];
    }

    fn step(
        &mut self,
        rec: &Recording,
        k1: usize,
        e0: [f32; 4],
        e1: [f32; 4],
        thresh: f32,
    ) -> Option<(usize, String)> {
        let mut best: Option<(usize, &'static str, f32, f32)> = None;
        for (ax, &name) in EDGE_NAMES.iter().enumerate() {
            let d = e1[ax] - e0[ax];
            if d.abs() < STATIONARY_EXACT_PX {
                if let Some(p) = &mut self.pending[ax] {
                    p.hold_frames += 1;
                    if p.hold_frames > EXACT_JITTER_MAX_HOLD_FRAMES {
                        self.pending[ax] = None;
                    }
                }
                self.prev_delta[ax] = Some(0.0);
                continue;
            }
            if d.abs() < thresh {
                self.pending[ax] = None;
                self.prev_delta[ax] = Some(d);
                continue;
            }
            if let Some(p) = self.pending[ax]
                && p.delta * d < 0.0
                && !user_input_between(rec, p.frame.saturating_add(1), k1)
            {
                let mag = p.delta.abs().max(d.abs());
                if best.is_none_or(|(_, _, bd1, bd2)| mag > bd1.abs().max(bd2.abs())) {
                    best = Some((p.frame, name, p.delta, d));
                }
                self.pending[ax] = None;
                self.prev_delta[ax] = Some(d);
                continue;
            }
            let before_still_or_reversing = match self.prev_delta[ax] {
                None => true,
                Some(prev) => prev.abs() < thresh * 0.5 || prev * d < 0.0,
            };
            self.pending[ax] = before_still_or_reversing.then_some(PendingExactStep {
                frame: k1,
                delta: d,
                hold_frames: 0,
            });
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
        for w in t.frames.windows(2) {
            let (k0, s0) = (w[0].0, &w[0].1);
            let (k1, s1) = (w[1].0, &w[1].1);
            let Some((p0, p1, e0, e1)) = pair_eligible(rec, t, k0, s0, k1, s1) else {
                glyph_span = None;
                exact_jitter.reset();
                continue;
            };
            let paints_surface = p0.paints_box()
                || p1.paints_box()
                || p0.colors[paint::C_TEXT].a > 0.02
                || p1.colors[paint::C_TEXT].a > 0.02;
            let exact_hit = if (s0.flags | s1.flags) & SCROLLING != 0
                || (!paints_surface && p0.glyph_px.is_none() && p1.glyph_px.is_none())
            {
                exact_jitter.reset();
                None
            } else {
                exact_jitter.step(rec, k1, e0, e1, thresh)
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
mod tests {
    use std::sync::Arc;

    use super::{GlyphProbe, Paint};
    use crate::motion_gate::{self, Finding, Run};
    use crate::runtime::HashMap;
    use crate::{Color, Curve, Cx, Easing, El, ElementInfo, Env, Runtime, col, el, row, text};

    fn sample_scene(
        view: fn(&(), &mut Cx<()>) -> El,
        scale: f32,
    ) -> (Vec<ElementInfo>, HashMap<(String, bool), Paint>) {
        let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, scale));
        rt.core_mut().enable_paint_rank();
        rt.frame(0.0);
        (rt.elements(), rt.core().paints())
    }

    fn path_of(els: &[ElementInfo], key: &str) -> String {
        els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().path.clone()
    }

    fn shift_glyph_y(g: &mut GlyphProbe, dy: f32) {
        g.bounds[1] += dy;
        g.bounds[3] += dy;
        g.origins = Arc::from(g.origins.iter().map(|&[x, y]| [x, y + dy]).collect::<Vec<_>>());
    }

    fn shift_mid_glyph_x(g: &mut GlyphProbe, dx: f32) {
        assert!(g.origins.len() >= 3, "label must have an interior glyph");
        let mid = g.origins.len() / 2;
        let mut origins = g.origins.to_vec();
        origins[mid][0] += dx;
        g.origins = Arc::from(origins);
    }

    fn pixel_jitter_findings(rec: &motion_gate::Recording) -> Vec<Finding> {
        motion_gate::check(rec).into_iter().filter(|f| f.kind == "pixel-jitter").collect()
    }

    fn label_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0).child(text("Steady label").key("label").color(Color::WHITE))
    }

    #[test]
    fn motion_gate_pixel_jitter_rule_catches_stationary_glyph_and_box_shifts() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(400.0, 200.0)
                .child(text("Steady").key("label").color(Color::WHITE))
                .child(el().key("card").size(80.0, 24.0).fill(Color::WHITE))
        }
        let (els, base_paints) = sample_scene(view, 1.5);
        let (label_path, card_path) = (path_of(&els, "label"), path_of(&els, "card"));

        // 1. Stationary text glyph shift (> 1.00 px) and box shift (>= 0.25 px).
        let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec.start = 0;
        for step in 0..4usize {
            rec.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2 {
                if let Some(p) = paints.get_mut(&(label_path.clone(), false))
                    && let Some(ref mut g) = p.glyph_px
                {
                    shift_glyph_y(g, 2.0);
                }
                if let Some(p) = paints.get_mut(&(card_path.clone(), false))
                    && let Some(ref mut b) = p.box_px
                {
                    b[1] += 1.0;
                    b[3] += 1.0;
                }
            }
            rec.sample_with(&els, Some(&paints));
        }
        let findings = pixel_jitter_findings(&rec);
        assert_eq!(findings.len(), 2, "expected glyph + box pixel-jitter findings, got {findings:?}");
        assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("glyph")), "{findings:?}");
        assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("box")), "{findings:?}");

        // 2. Interior glyph shift > 1.00 px (same outer bounds, middle glyph moved by +2.0 px).
        let mut rec_h = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_h.start = 0;
        for step in 0..3usize {
            rec_h.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 1
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_mid_glyph_x(g, 2.0);
            }
            rec_h.sample_with(&els, Some(&paints));
        }
        let interior = pixel_jitter_findings(&rec_h);
        assert_eq!(interior.len(), 1, "expected interior glyph finding, got {interior:?}");
        assert!(interior[0].detail.contains("interior glyph"), "{}", interior[0].detail);

        // 3. Sub-threshold interior glyph drift (< 0.25 px, including crossing a 0.125 px boundary)
        // must not trigger a false positive.
        let mut rec_sub = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_sub.start = 0;
        for step in 0..3usize {
            rec_sub.commits(false, 0);
            let mut paints = base_paints.clone();
            if let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                let mid = g.origins.len() / 2;
                let mut origins = g.origins.to_vec();
                let base_x = origins[mid][0].floor() + 0.1249;
                origins[mid][0] = match step {
                    0 => base_x,
                    1 => base_x + 0.0002,
                    _ => base_x + 0.001,
                };
                g.origins = Arc::from(origins);
            }
            rec_sub.sample_with(&els, Some(&paints));
        }
        let sub_findings = pixel_jitter_findings(&rec_sub);
        assert!(sub_findings.is_empty(), "sub-threshold drift must not trigger pixel-jitter: {sub_findings:?}");
    }

    #[test]
    fn stationary_text_label_1px_glyph_snap_passes_pixel_jitter() {
        for scale in [1.0f32, 1.5, 2.0] {
            let (els, base_paints) = sample_scene(label_view, scale);
            let label_path = path_of(&els, "label");

            // Exact rect, painted box, and scale all hold still while glyph quads snap by 1.00 px
            // across frames (outer y snap on frame 2, back on frame 3; interior x snap on frame 4,
            // back on frame 5), matching macOS/CoreText integer-pixel rasterization snaps.
            let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
            rec.start = 0;
            for step in 0..6usize {
                rec.commits(false, 0);
                let mut paints = base_paints.clone();
                if let Some(p) = paints.get_mut(&(label_path.clone(), false))
                    && let Some(ref mut g) = p.glyph_px
                {
                    if step == 2 {
                        shift_glyph_y(g, 1.0);
                    } else if step == 4 {
                        shift_mid_glyph_x(g, 1.0);
                    }
                }
                rec.sample_with(&els, Some(&paints));
            }
            let findings = pixel_jitter_findings(&rec);
            assert!(
                findings.is_empty(),
                "scale={scale}: 1.00 px glyph snap on stationary text label must pass pixel-jitter: {findings:?}"
            );
        }
    }

    #[test]
    fn exact_layout_rect_1px_jitter_still_triggers_pixel_jitter() {
        let scale = 1.5f32;
        let (els, base_paints) = sample_scene(label_view, scale);
        let label_path = path_of(&els, "label");
        let shift_label_frame = |dy_px: f32| {
            let mut frame_els = els.clone();
            let mut paints = base_paints.clone();
            if dy_px != 0.0 {
                let e = frame_els.iter_mut().find(|e| e.key.as_deref() == Some("label")).unwrap();
                e.rect[1] += dy_px / scale;
                e.visible[1] += dy_px / scale;
                if let Some(p) = paints.get_mut(&(label_path.clone(), false)) {
                    if let Some(ref mut ex) = p.exact_px {
                        ex[1] += dy_px;
                        ex[3] += dy_px;
                    }
                    if let Some(ref mut b) = p.box_px {
                        b[1] += dy_px;
                        b[3] += dy_px;
                    }
                    if let Some(ref mut g) = p.glyph_px {
                        shift_glyph_y(g, dy_px);
                    }
                }
            }
            (frame_els, paints)
        };

        // 1. Exact layout rect jitters +1.0 px on frame 2 and snaps back on frame 3: caught.
        let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec.start = 0;
        for step in 0..4usize {
            rec.commits(false, 0);
            let (frame_els, paints) = shift_label_frame(if step == 2 { 1.0 } else { 0.0 });
            rec.sample_with(&frame_els, Some(&paints));
        }
        let findings = pixel_jitter_findings(&rec);
        assert_eq!(findings.len(), 1, "1.0 px exact layout rect jitter must trigger pixel-jitter: {findings:?}");
        assert_eq!(findings[0].frame, 2, "{findings:?}");
        assert!(findings[0].detail.contains("exact rect"), "{findings:?}");

        // 2. Smooth monotonic exact-rect motion (+1.0 px per frame, no reversal) must NOT trigger.
        let mut rec_smooth = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_smooth.start = 0;
        for step in 0..6usize {
            rec_smooth.commits(false, 0);
            let (frame_els, paints) = shift_label_frame(step as f32);
            rec_smooth.sample_with(&frame_els, Some(&paints));
        }
        let smooth_findings = pixel_jitter_findings(&rec_smooth);
        assert!(smooth_findings.is_empty(), "monotonic motion must not trigger pixel-jitter: {smooth_findings:?}");
    }

    #[test]
    fn stationary_text_label_over_1px_pixel_shift_still_triggers_pixel_jitter() {
        let (els, base_paints) = sample_scene(label_view, 2.0);
        let label_path = path_of(&els, "label");

        // 1. Single-frame 2.0 px glyph shift on stationary label: caught.
        let mut rec_jump = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_jump.start = 0;
        for step in 0..4usize {
            rec_jump.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, 2.0);
            }
            rec_jump.sample_with(&els, Some(&paints));
        }
        let jump_findings = pixel_jitter_findings(&rec_jump);
        assert_eq!(jump_findings.len(), 1, "2.0 px stationary glyph shift must trigger pixel-jitter: {jump_findings:?}");
        assert_eq!(jump_findings[0].frame, 2, "{jump_findings:?}");
        assert!(jump_findings[0].detail.contains("glyph"), "{jump_findings:?}");

        // 2. Cumulative +1.0 px then +1.0 px stationary glyph drift (2.0 px total): caught.
        let mut rec_creep = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_creep.start = 0;
        for step in 0..4usize {
            rec_creep.commits(false, 0);
            let mut paints = base_paints.clone();
            let shift = match step {
                0 | 1 => 0.0,
                2 => 1.0,
                _ => 2.0,
            };
            if shift > 0.0
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, shift);
            }
            rec_creep.sample_with(&els, Some(&paints));
        }
        let creep_findings = pixel_jitter_findings(&rec_creep);
        assert_eq!(creep_findings.len(), 1, "2.0 px cumulative stationary glyph drift must trigger pixel-jitter: {creep_findings:?}");
        assert_eq!(creep_findings[0].frame, 3, "{creep_findings:?}");

        // 3. Stationary label whose painted box_px shifts by 1.0 px while exact_px holds still: caught.
        let mut rec_box = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_box.start = 0;
        for step in 0..4usize {
            rec_box.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut b) = p.box_px
            {
                b[1] += 1.0;
                b[3] += 1.0;
            }
            rec_box.sample_with(&els, Some(&paints));
        }
        let box_findings = pixel_jitter_findings(&rec_box);
        assert_eq!(box_findings.len(), 1, "1.0 px stationary box_px shift on text label must trigger pixel-jitter: {box_findings:?}");
        assert_eq!(box_findings[0].frame, 2, "{box_findings:?}");
        assert!(box_findings[0].detail.contains("box"), "{box_findings:?}");
    }

    #[test]
    fn press_scale_release_settling_produces_zero_pixel_jitter() {
        fn view(_: &u8, _: &mut Cx<u8>) -> El {
            col().w_full().h_full().child(
                row()
                    .key("btn")
                    .h(32.0)
                    .px(12.0)
                    .center()
                    .press_scale(0.98)
                    .on_press(|_: &mut u8| {})
                    .child(text("Save")),
            )
        }

        for scale in [1.0f32, 1.5, 2.0] {
            let mut run = Run::new(Runtime::new(0u8, view, (400.0, 200.0), Env::new(false, scale)), 120.0);
            run.step();
            run.act("press", |rt| {
                let (x, y) = rt.find("btn").unwrap();
                rt.pointer_down(x, y);
            });
            run.play(0.4);
            run.act("release", |rt| {
                let (x, y) = rt.find("btn").unwrap();
                rt.pointer_up(x, y);
            });
            run.play(1.0);
            assert!(
                run.rec.tracks.iter().any(|t| t.paint.iter().flatten().any(|p| p.glyph_px.is_some())),
                "scale={scale}: label must record glyph pixel probes"
            );
            let findings = run.finish();
            assert!(findings.is_empty(), "scale={scale}: unexpected findings on press_scale settle: {findings:#?}");
        }

        // Also cover a slow ease-in press curve whose initial frame stays within |sc - 1| <= 1e-5
        // while actively scaling away from 1.0 on a fractional origin.
        fn ease_in_view(_: &u8, _: &mut Cx<u8>) -> El {
            col().w_full().h_full().child(
                row()
                    .key("btn")
                    .absolute(80.4, 104.5)
                    .h(32.0)
                    .px(12.0)
                    .center()
                    .press_scale(0.98)
                    .press_motion(Curve::tween(0.2, Easing::EASE_IN), Curve::tween(0.16, Easing::EASE_OUT))
                    .on_press(|_: &mut u8| {})
                    .child(text("Save").color(Color::WHITE)),
            )
        }
        for scale in [1.0f32, 1.5] {
            let mut run = Run::new(Runtime::new(0u8, ease_in_view, (400.0, 200.0), Env::new(true, scale)), 120.0);
            run.step();
            run.act("press", |rt| {
                let (x, y) = rt.find("btn").unwrap();
                rt.pointer_down(x, y);
            });
            run.play(0.3);
            run.act("release", |rt| {
                let (x, y) = rt.find("btn").unwrap();
                rt.pointer_up(x, y);
            });
            run.play(0.5);
            let jitter: Vec<_> = run.finish().into_iter().filter(|f| f.kind == "pixel-jitter").collect();
            assert!(jitter.is_empty(), "scale={scale}: ease-in press_scale triggered pixel-jitter: {jitter:#?}");
        }
    }

    #[test]
    fn ancestor_scale_change_skips_descendant_pixel_jitter() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(400.0, 200.0).child(
                row()
                    .key("wrap")
                    .h(32.0)
                    .px(12.0)
                    .center()
                    .child(text("Steady").key("label").color(Color::WHITE)),
            )
        }
        let (els, base_paints) = sample_scene(view, 1.5);
        let label_path = path_of(&els, "label");

        let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec.start = 0;
        for step in 0..4usize {
            rec.commits(false, 0);
            let mut frame_els = els.clone();
            if step == 1 {
                // Ancestor scales while descendant keeps composed scale 1.0 (e.g. screen_text).
                frame_els.iter_mut().find(|e| e.key.as_deref() == Some("wrap")).unwrap().scale = 0.98;
            }
            let mut paints = base_paints.clone();
            if (step == 1 || step == 3)
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                shift_glyph_y(g, 2.0);
            }
            rec.sample_with(&frame_els, Some(&paints));
        }
        let findings = pixel_jitter_findings(&rec);
        assert_eq!(findings.len(), 1, "expected jitter only when ancestor scale holds still: {findings:?}");
        assert_eq!(findings[0].frame, 3, "frame 1/2 skipped while ancestor scaled; frame 3 caught: {findings:?}");
    }
}
