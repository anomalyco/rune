//! `pixel-jitter`: device-pixel stability check for stationary elements.
//!
//! Catches ±1 device-pixel text, icon, and box jitter that logical-point rules (`jiggle`,
//! `jump`, `excursion`) and coarse pixel-grid checks miss: whenever a visible, non-looping
//! element's unsnapped screen-space edges (`exact_px`) hold still between consecutive frames,
//! its painted device-pixel box edges (`box_px`) and emitted `KIND_GLYPH` quads (`glyph_px`)
//! must also hold still.

use std::collections::HashSet;

use super::{EXITING, Finding, LIVE, Recording, VIRTUAL, paint, painted, rule, seen, short};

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
            if (s0.scale - s1.scale).abs() > 1e-5 {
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
            // truncation changes never false-positive); checking both bounds and the per-glyph
            // hash catches interior glyph shifts even when outer extrema stay fixed.
            let glyph_hit = match (p0.glyph_px, p1.glyph_px) {
                (Some((g0, c0, h0)), Some((g1, c1, h1))) if c0 == c1 && c0 > 0 => {
                    let (axis, d) = max_delta_axis(g0, g1);
                    if d.abs() >= thresh {
                        Some(format!("glyph {axis} shifted {d:+.2} px while exact rect held still"))
                    } else if h0 != h1 {
                        Some("interior glyph shifted while exact rect held still".to_owned())
                    } else {
                        None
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
    use crate::motion_gate;
    use crate::{Color, Cx, El, Env, Runtime, col, el, text};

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

        // 1. Glyph bounds shift, 2. interior glyph hash shift (same outer bounds), 3. box shift.
        let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec.start = 0;
        for step in 0..4usize {
            rec.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 2
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some((ref mut g, _, ref mut h)) = p.glyph_px
            {
                g[1] += 1.0;
                g[3] += 1.0;
                *h ^= 0x55AA;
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

        // Interior glyph shift (same outer bounds, different per-glyph hash).
        let mut rec_h = motion_gate::Recording::new((400.0, 200.0), 60.0);
        rec_h.start = 0;
        for step in 0..3usize {
            rec_h.commits(false, 0);
            let mut paints = base_paints.clone();
            if step == 1
                && let Some(p) = paints.get_mut(&(label_path.clone(), false))
                && let Some((_, _, ref mut h)) = p.glyph_px
            {
                *h ^= 0xDEAD_BEEF;
            }
            rec_h.sample_with(&els, Some(&paints));
        }
        let interior: Vec<_> = motion_gate::check(&rec_h)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert_eq!(interior.len(), 1, "expected interior glyph hash finding, got {interior:?}");
        assert!(interior[0].detail.contains("interior glyph"), "{}", interior[0].detail);
    }
}
