use std::{cell::Cell, rc::Rc};

use super::{combine_phase_px, pair_phase_px, wrap_phase_px};
use crate::render::KIND_GLYPH;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollPos, ScrollSpec, col, el, text};

struct ReproState {
    open: bool,
    delta: f32,
    pb: f32,
    inset_y: f32,
    scroll: Rc<Cell<Option<ScrollPos>>>,
}

fn repro_view(s: &ReproState, _: &mut Cx<ReproState>) -> El {
    let scroll = s.scroll.clone();
    col().size(300.0, 420.0).pt(40.25).child(
        col()
            .key("viewport")
            .size(300.0, 310.0)
            .scroll(ScrollSpec::stick_bottom())
            .on_scroll_offset(move |pos| scroll.set(Some(pos)))
            .child(
                col()
                    .w_full()
                    .pb(s.pb)
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .child(el().h(if s.open { 300.0 + s.delta } else { 300.0 }))
                    .child(
                        col()
                            .key("title")
                            .w_full()
                            .h(28.0)
                            .child(text("Fixed title").absolute(0.0, s.inset_y)),
                    ),
            ),
    )
}

fn make_runtime(scale: f32, pb: f32, inset_y: f32) -> Runtime<ReproState> {
    let mut rt = Runtime::new(
        ReproState { open: false, delta: 8.375, pb, inset_y, scroll: Rc::default() },
        repro_view,
        (300.0, 420.0),
        Env::new(true, scale),
    );
    rt.frame(0.0);
    rt
}

fn sample_glyphs(rt: &Runtime<ReproState>) -> (f32, Vec<f32>) {
    assert_eq!(rt.scroll_pinned("viewport"), Some(true));
    let pos = rt.state.scroll.get().expect("scroll offset callback fired");
    assert!(pos.max[1] > 0.0 && (pos.offset[1] - pos.max[1]).abs() < 0.001);
    let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("title")).unwrap();
    assert!(title.visible[3] > 27.0);
    let glyph_y: Vec<f32> =
        rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).map(|q| q.rect[1]).collect();
    assert_eq!(glyph_y.len(), 10, "expected all 10 non-space glyphs of \"Fixed title\"");
    assert_eq!(rt.paint_keep_mismatches(), 0, "PaintKeep mismatch during pinned reflow");
    (title.rect[1], glyph_y)
}

/// Exact `1.8×` pure-reflow reproduction from anomalyco/rune#4510 (reported by `@wanwanhhh`).
#[test]
fn pinned_reflow_must_not_move_unchanged_glyphs() {
    let scale = 1.8f32;
    let (mut control, mut changed) = (
        make_runtime(scale, 43.90625, 3.90625),
        make_runtime(scale, 43.90625, 3.90625),
    );
    let mut mismatches = Vec::new();
    for open in [false, true, false, true] {
        changed.update(move |s, _| s.open = open);
        control.frame(0.0);
        changed.frame(0.0);
        let (cy, cg) = sample_glyphs(&control);
        let (fy, fg) = sample_glyphs(&changed);
        assert!((cy - fy).abs() * scale < 0.02, "not a paint-only counterexample");
        let a = control.state.scroll.get().unwrap();
        let b = changed.state.scroll.get().unwrap();
        let expected = if open { 8.375 } else { 0.0 };
        assert!(((b.offset[1] - a.offset[1]) - expected).abs() < 0.001);
        assert_eq!(cg.len(), fg.len());
        if cg != fg {
            mismatches.push((open, fg[0] - cg[0]));
        }
    }
    assert!(mismatches.is_empty(), "(open, first glyph delta in px): {mismatches:?}");
}

/// Sweeps fractional scales (`1.25×`..`2.25×`), 64 sub-pixel starting label Y positions across
/// one device pixel (covering both sides of every baseline rounding boundary), and multiple box
/// height deltas (both dyadic and non-dyadic, plus partitioned multi-step reflow).
#[test]
fn pinned_pure_reflow_fractional_scales_and_subpixel_sweep() {
    for scale in [1.25f32, 1.5, 1.6, 1.75, 1.8, 1.98, 2.0, 2.25] {
        for delta in [8.375f32, 0.375, 1.7, 13.125] {
            for step in 0..64 {
                let inset_y = 3.90625 + step as f32 / (64.0 * scale);
                let mut control = make_runtime(scale, 43.90625, inset_y);
                let mut changed = make_runtime(scale, 43.90625, inset_y);
                for open in [true, false, true] {
                    changed.update(move |s, _| {
                        s.delta = delta;
                        s.open = open;
                    });
                    control.frame(0.0);
                    changed.frame(0.0);
                    let (_, cg) = sample_glyphs(&control);
                    let (_, fg) = sample_glyphs(&changed);
                    assert_eq!(
                        cg, fg,
                        "scale={scale} delta={delta} step={step} open={open}: glyph Y jumped"
                    );
                }
            }
        }
        // Partitioned incremental reflow summing to +8.375 pt and closing back to 0.
        let mut control = make_runtime(scale, 43.90625, 3.90625);
        let mut changed = make_runtime(scale, 43.90625, 3.90625);
        for d in [1.0f32, 2.375, 4.125, 6.5, 8.375, 5.25, 2.0, 0.0, 8.375] {
            changed.update(move |s, _| {
                s.delta = d;
                s.open = d > 0.0;
            });
            control.frame(0.0);
            changed.frame(0.0);
            let (_, cg) = sample_glyphs(&control);
            let (_, fg) = sample_glyphs(&changed);
            assert_eq!(cg, fg, "scale={scale} partitioned delta={d}: glyph Y jumped");
        }
    }
}

/// Mixed motion: both runtimes undergo identical real tail-padding motion (so the control's
/// glyphs genuinely move), while only `changed` applies compensated reflow above. Sweeps bottom
/// padding across scroll-rounding half-pixel boundaries at fractional scales.
#[test]
fn pinned_mixed_reflow_matches_moving_control_across_scales() {
    for scale in [1.25f32, 1.5, 1.6, 1.75, 1.8, 1.98, 2.25] {
        let mut saw_real_motion = false;
        for pstep in 0..32 {
            let pb0 = 43.90625 + pstep as f32 / (32.0 * scale);
            let mut control = make_runtime(scale, pb0, 3.90625);
            let mut changed = make_runtime(scale, pb0, 3.90625);
            let (_, base_g) = sample_glyphs(&control);
            for (tail, open) in [(1.5f32, true), (2.75, true), (0.5, false), (3.25, true)] {
                control.update(move |s, _| s.pb = pb0 + tail);
                changed.update(move |s, _| {
                    s.pb = pb0 + tail;
                    s.delta = 8.375;
                    s.open = open;
                });
                control.frame(0.0);
                changed.frame(0.0);
                let (_, cg) = sample_glyphs(&control);
                let (_, fg) = sample_glyphs(&changed);
                if cg != base_g {
                    saw_real_motion = true;
                }
                assert_eq!(
                    cg, fg,
                    "scale={scale} pstep={pstep} tail={tail} open={open}: reflow added glyph delta"
                );
            }
        }
        assert!(saw_real_motion, "scale={scale}: control must actually move during tail changes");
    }
}

/// Verifies `pair_phase_px` and `combine_phase_px` never wrap the quantized rigid phase and exact
/// layout-reflow phase onto opposite integer branches across the `±0.5` seam.
#[test]
fn pair_and_combine_phase_keep_matching_wrap_branch() {
    for (phase, quant) in [
        (0.0, 0.0),
        (0.075, -0.0125),
        (0.495, 0.0125),
        (0.499, 0.0),
        (0.5, -0.0125),
        (0.501, -0.015),
        (1.0 - 1e-12, 0.0),
        (1e-12, 0.0),
    ] {
        let (rigid, exact) = pair_phase_px(phase, quant);
        assert_eq!(rigid, wrap_phase_px(phase + quant));
        assert!((-0.5..0.5).contains(&rigid), "rigid out of [-0.5, 0.5): {rigid}");
        let diff = f64::from(rigid) - exact;
        assert!(
            (diff - quant).abs() <= 1.0 / 128.0 + 1e-9,
            "phase={phase} quant={quant}: wrap seam mismatch rigid={rigid} exact={exact} diff={diff}"
        );
    }
    let a = pair_phase_px(0.25, 0.006);
    let b = pair_phase_px(0.245, 0.0065);
    let (cr, ce) = combine_phase_px(a, b);
    assert_eq!(cr, wrap_phase_px(f64::from(a.0) + f64::from(b.0)));
    let expected_q = (f64::from(a.0) - a.1) + (f64::from(b.0) - b.1);
    assert!(((f64::from(cr) - ce) - expected_q).abs() <= 1.0 / 128.0 + 1e-9);
}
