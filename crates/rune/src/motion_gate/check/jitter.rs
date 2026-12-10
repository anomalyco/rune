//! `pixel-jitter`: device-pixel stability check for stationary elements.
//!
//! Catches ±1 device-pixel text, icon, and box jitter that logical-point rules (`jiggle`,
//! `jump`, `excursion`) and coarse pixel-grid checks miss: whenever a visible, non-looping
//! element's unsnapped screen-space edges (`exact_px`) hold still between consecutive frames,
//! its painted device-pixel box edges (`box_px`) and emitted `KIND_GLYPH` quads (`glyph_px`)
//! must also hold still within the rule's threshold.

use std::collections::HashSet;
use std::sync::Arc;

use super::{EXITING, Finding, LIVE, Recording, Track, VIRTUAL, paint, painted, rule, seen, short};

/// Maximum unsnapped device-pixel edge change still considered mathematically stationary
/// (tight enough that slow `.motion_snaps()` springs crossing a 0.5 px boundary never trip it).
const STATIONARY_EXACT_PX: f32 = 1e-4;

#[inline]
fn max_edge_delta(a: [f32; 4], b: [f32; 4]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max)
}

#[inline]
fn max_delta_axis(a: [f32; 4], b: [f32; 4]) -> (&'static str, f32) {
    const NAMES: [&str; 4] = ["x0", "y0", "x1", "y1"];
    let mut best = (NAMES[0], 0.0f32);
    for ((x, y), name) in a.into_iter().zip(b).zip(NAMES) {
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

/// Checks every track for device-pixel box or glyph movement while unsnapped screen geometry
/// (`exact_px`) is stationary.
pub(super) fn check(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<Finding>) {
    let thresh = rule("pixel-jitter");
    let size = rec.size;
    for (i, t) in rec.tracks.iter().enumerate() {
        if loops.contains(&i) || t.paint.is_empty() || t.role == "textbox" {
            continue;
        }
        let mut first: Option<(usize, String)> = None;
        let mut extra = 0usize;
        for w in t.frames.windows(2) {
            let (k0, s0) = (w[0].0, &w[0].1);
            let (k1, s1) = (w[1].0, &w[1].1);
            if k1 != k0 + 1 || k1 <= rec.start {
                continue;
            }
            if rec.instant.get(k1) == Some(&true) || rec.loads.iter().any(|&l| k1 >= l && k1 <= l + 2) {
                continue;
            }
            if (s0.flags | s1.flags) & (EXITING | LIVE | VIRTUAL) != 0 {
                continue;
            }
            if !seen(s0, size) || !seen(s1, size) || s0.op.min(s1.op) < rule("faint") {
                continue;
            }
            if (s0.scale - s1.scale).abs() > 1e-5 || ancestor_scaling(rec, t, k0, k1) {
                continue;
            }
            if t.words.iter().any(|(kf, _)| *kf == k1) || t.edits.iter().any(|(kf, _)| *kf == k1) {
                continue;
            }
            let (Some(p0), Some(p1)) = (t.paint_at(k0), t.paint_at(k1)) else {
                continue;
            };
            if p0.instant || p1.instant || painted::marked(t, k1, "pixel-jitter") {
                continue;
            }
            let (Some(e0), Some(e1)) = (p0.exact_px, p1.exact_px) else {
                continue;
            };
            if max_edge_delta(e0, e1) >= STATIONARY_EXACT_PX {
                continue;
            }
            // Check emitted glyph quads (when visible glyph count is unchanged so clipping or
            // truncation changes never false-positive); checking both outer bounds and every
            // individual glyph origin against `thresh` catches interior ±1 px shifts while
            // ignoring sub-threshold float or scale-tail drift (< 0.25 px).
            let glyph_hit = match (&p0.glyph_px, &p1.glyph_px) {
                (Some(g0), Some(g1)) if !g0.origins.is_empty() && g0.origins.len() == g1.origins.len() => {
                    let (axis, d) = max_delta_axis(g0.bounds, g1.bounds);
                    if d.abs() >= thresh {
                        Some(format!("glyph {axis} shifted {d:+.2} px while exact rect held still"))
                    } else if Arc::ptr_eq(&g0.origins, &g1.origins) {
                        None
                    } else {
                        let (axis, d) = max_glyph_origin_delta(&g0.origins, &g1.origins);
                        (d.abs() >= thresh)
                            .then(|| format!("interior glyph {axis} shifted {d:+.2} px while exact rect held still"))
                    }
                }
                _ => None,
            };
            let paints_surface = p0.paints_box()
                || p1.paints_box()
                || p0.colors[paint::C_TEXT].a > 0.02
                || p1.colors[paint::C_TEXT].a > 0.02;
            let box_hit = if glyph_hit.is_none() && paints_surface {
                match (p0.box_px, p1.box_px) {
                    (Some(b0), Some(b1)) => {
                        let (axis, d) = max_delta_axis(b0, b1);
                        (d.abs() >= thresh).then(|| format!("box {axis} shifted {d:+.2} px while exact rect held still"))
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some(detail) = glyph_hit.or(box_hit) {
                if first.is_none() {
                    first = Some((k1, detail));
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

    use crate::motion_gate::{self, Run};
    use crate::{Color, Curve, Cx, Easing, El, Env, Runtime, col, el, row, text};

    #[test]
    fn motion_gate_pixel_jitter_rule_catches_stationary_glyph_and_box_shifts() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            col().size(400.0, 200.0)
                .child(text("Steady").key("label").color(Color::WHITE))
                .child(el().key("card").size(80.0, 24.0).fill(Color::WHITE))
        }
        let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.5));
        rt.core_mut().enable_paint_rank();
        rt.frame(0.0);
        let els = rt.elements();
        let label_path = els.iter().find(|e| e.key.as_deref() == Some("label")).unwrap().path.clone();
        let card_path = els.iter().find(|e| e.key.as_deref() == Some("card")).unwrap().path.clone();
        let base_paints = rt.core().paints();

        // 1. Glyph bounds shift and box shift (each >= 0.25 px).
        let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec.start = 0;
        for step in 0..4usize {
            rec.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                g.bounds[1] += 1.0;
                g.bounds[3] += 1.0;
                let origins: Vec<[f32; 2]> = g.origins.iter().map(|&[x, y]| [x, y + 1.0]).collect();
                g.origins = Arc::from(origins);
            }
            if step == 2
                && let Some(p) = paints.get_mut(&(card_path.clone(), false))
                && let Some(ref mut b) = p.box_px
            {
                b[1] += 1.0;
                b[3] += 1.0;
            }
            rec.sample_with(&els, Some(&paints));
        }
        let findings: Vec<_> = motion_gate::check(&rec)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert_eq!(findings.len(), 2, "expected glyph + box pixel-jitter findings, got {findings:?}");
        assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("glyph")), "{findings:?}");
        assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("box")), "{findings:?}");

        // 2. Interior glyph shift >= 0.25 px (same outer bounds, middle glyph moved by +1.0 px).
        let mut rec_h = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_h.start = 0;
        for step in 0..3usize {
            rec_h.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 1
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some(ref mut g) = p.glyph_px
            {
                assert!(g.origins.len() >= 3, "label must have an interior glyph");
                let mid = g.origins.len() / 2;
                let mut origins = g.origins.to_vec();
                origins[mid][0] += 1.0;
                g.origins = Arc::from(origins);
            }
            rec_h.sample_with(&els, Some(&paints));
        }
        let interior: Vec<_> = motion_gate::check(&rec_h)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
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
        let sub_findings: Vec<_> = motion_gate::check(&rec_sub)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert!(sub_findings.is_empty(), "sub-threshold drift must not trigger pixel-jitter: {sub_findings:?}");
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
        let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.5));
        rt.core_mut().enable_paint_rank();
        rt.frame(0.0);
        let els = rt.elements();
        let label_path = els.iter().find(|e| e.key.as_deref() == Some("label")).unwrap().path.clone();
        let base_paints = rt.core().paints();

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
                g.bounds[1] += 1.0;
                g.bounds[3] += 1.0;
                let origins: Vec<[f32; 2]> = g.origins.iter().map(|&[x, y]| [x, y + 1.0]).collect();
                g.origins = Arc::from(origins);
            }
            rec.sample_with(&frame_els, Some(&paints));
        }
        let findings: Vec<_> = motion_gate::check(&rec)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert_eq!(findings.len(), 1, "expected jitter only when ancestor scale holds still: {findings:?}");
        assert_eq!(findings[0].frame, 3, "frame 1/2 skipped while ancestor scaled; frame 3 caught: {findings:?}");
    }
}
