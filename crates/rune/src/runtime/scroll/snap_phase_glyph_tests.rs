use std::{cell::Cell, rc::Rc};

use super::{combine_phase_px, pair_phase_px, wrap_phase_px};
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
        rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect[1]).collect();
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

/// Exact `1.8×` tail-identity reproduction from anomalyco/rune#4516 (reported by `@wanwanhhh`).
#[test]
fn pinned_reflow_preserves_glyphs_when_the_tail_changes() {
    const REFLOW: f32 = 8.375;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Tail { Same, Replaced, Appended, GrownInPlace }

    struct TailState {
        open: bool,
        tail: Tail,
        scroll: Rc<Cell<Option<ScrollPos>>>,
    }

    fn tail_view(s: &TailState, _: &mut Cx<TailState>) -> El {
        let scroll = s.scroll.clone();
        let mut rows = col().w_full().pb(43.90625)
            .growth(GrowthSpec::default()).instant_changes()
            .child(el().key("spacer").h(if s.open { 300.0 + REFLOW } else { 300.0 }))
            .child(col().key("title").w_full().h(28.0)
                .child(text("Fixed title").absolute(0.0, 3.90625)))
            .child(el().key(if matches!(s.tail, Tail::Replaced) { "new-footer" } else { "footer" })
                .h(if matches!(s.tail, Tail::GrownInPlace) { 29.25 } else { 18.0 }));
        if matches!(s.tail, Tail::Appended) {
            rows = rows.child(el().key("appended").h(11.25));
        }
        col().size(300.0, 420.0).pt(40.25).child(
            col().key("viewport").size(300.0, 310.0)
                .scroll(ScrollSpec::stick_bottom())
                .on_scroll_offset(move |p| scroll.set(Some(p)))
                .child(rows),
        )
    }

    let make = || {
        let mut rt = Runtime::new(
            TailState { open: false, tail: Tail::Same, scroll: Rc::default() },
            tail_view, (300.0, 420.0), Env::new(true, 1.8),
        );
        rt.frame(0.0);
        rt
    };
    let sample = |rt: &Runtime<TailState>| -> (f32, f32, Vec<f32>) {
        assert_eq!(rt.scroll_pinned("viewport"), Some(true));
        let p = rt.state.scroll.get().unwrap();
        assert!(p.max[1] > 0.0 && (p.offset[1] - p.max[1]).abs() < 0.001);
        let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("title")).unwrap();
        assert!(title.visible[3] > 27.0);
        let glyph_y: Vec<_> = rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph))
            .map(|q| q.rect[1]).collect();
        assert_eq!(glyph_y.len(), 10);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        (p.offset[1], title.rect[1], glyph_y)
    };

    let mut failures = Vec::new();
    for tail in [Tail::Same, Tail::Replaced, Tail::Appended, Tail::GrownInPlace] {
        let (mut control, mut reflow) = (make(), make());
        let before = sample(&control);
        assert_eq!(before.2, sample(&reflow).2);
        control.update(move |s, _| s.tail = tail);
        reflow.update(move |s, _| { s.tail = tail; s.open = true; });
        control.frame(0.0);
        reflow.frame(0.0);
        let (a, b) = (sample(&control), sample(&reflow));
        let expected_tail_delta = match tail {
            Tail::Same | Tail::Replaced => 0.0,
            Tail::Appended | Tail::GrownInPlace => 11.25,
        };
        assert!((a.0 - before.0 - expected_tail_delta).abs() < 0.001);
        assert!((b.0 - a.0 - REFLOW).abs() < 0.001);
        assert!((b.1 - a.1).abs() < 0.01);
        assert_eq!(a.2 != before.2, expected_tail_delta != 0.0);
        let dy: Vec<_> = b.2.iter().zip(&a.2).map(|(b, a)| b - a).collect();
        if a.2 != b.2 { failures.push((tail, a.2[0], b.2[0], dy)); }
    }
    assert!(failures.is_empty(), "old reflow added device-pixel glyph motion: {failures:?}");
}

/// Sweeps fractional scales across tail replacement (same height, taller, shorter, exact-cancel
/// net zero scroll delta, multi-row replace), single/multi append, removal, grown-in-place +
/// append, multi-step open/close cycles, and tail row reorder (no false absorption).
#[test]
fn pinned_tail_mutations_preserve_glyphs_across_scales_and_cycles() {
    #[derive(Clone, Copy, Debug)]
    enum Mut {
        ReplaceSame,
        ReplaceTaller,
        ReplaceShorter,
        ReplaceCancelsReflow,
        ReplaceTwoRows,
        AppendOne,
        AppendThree,
        RemoveFooter,
        GrowAndAppend,
        SwapLastTwo,
        PlainColReplace,
    }

    struct St {
        open: bool,
        rev: u32,
        mut_kind: Mut,
        use_growth: bool,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let mut rows = col().w_full().pb(43.90625).instant_changes();
        if s.use_growth {
            rows = rows.growth(GrowthSpec::default());
        }
        rows = rows
            .child(el().key("spacer").h(if s.open { 300.0 + 8.375 } else { 300.0 }))
            .child(
                col().key("title").w_full().h(28.0).child(text("Fixed title").absolute(0.0, 3.90625)),
            );
        if s.rev == 0 {
            rows = rows.child(el().key("f0").h(18.0));
            if matches!(s.mut_kind, Mut::ReplaceTwoRows | Mut::SwapLastTwo) {
                rows = rows.child(el().key("f1").h(12.375));
            }
        } else {
            let r = s.rev;
            match s.mut_kind {
                Mut::ReplaceSame | Mut::PlainColReplace => {
                    rows = rows.child(el().key(format!("f-same-{r}")).h(18.0));
                }
                Mut::ReplaceTaller => {
                    rows = rows.child(el().key(format!("f-tall-{r}")).h(29.25));
                }
                Mut::ReplaceShorter => {
                    rows = rows.child(el().key(format!("f-short-{r}")).h(6.75));
                }
                Mut::ReplaceCancelsReflow => {
                    rows = rows.child(el().key(format!("f-cancel-{r}")).h(18.0 - 8.375));
                }
                Mut::ReplaceTwoRows => {
                    rows = rows
                        .child(el().key(format!("f0-{r}")).h(18.0))
                        .child(el().key(format!("f1-{r}")).h(12.375));
                }
                Mut::AppendOne => {
                    rows = rows
                        .child(el().key("f0").h(18.0))
                        .child(el().key(format!("a-{r}")).h(11.25));
                }
                Mut::AppendThree => {
                    rows = rows
                        .child(el().key("f0").h(18.0))
                        .child(el().key(format!("a1-{r}")).h(4.25))
                        .child(el().key(format!("a2-{r}")).h(3.5))
                        .child(el().key(format!("a3-{r}")).h(6.125));
                }
                Mut::RemoveFooter => {}
                Mut::GrowAndAppend => {
                    rows = rows
                        .child(el().key("f0").h(24.0))
                        .child(el().key(format!("ga-{r}")).h(11.25));
                }
                Mut::SwapLastTwo => {
                    if r % 2 == 1 {
                        rows = rows.child(el().key("f1").h(12.375)).child(el().key("f0").h(18.0));
                    } else {
                        rows = rows.child(el().key("f0").h(18.0)).child(el().key("f1").h(12.375));
                    }
                }
            }
        }
        col().size(300.0, 420.0).pt(40.25).child(
            col().key("viewport").size(300.0, 310.0).scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    let glyph_y = |rt: &Runtime<St>| -> Vec<f32> {
        assert_eq!(rt.scroll_pinned("viewport"), Some(true));
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let ys: Vec<f32> =
            rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect[1]).collect();
        assert_eq!(ys.len(), 10);
        ys
    };

    let kinds = [
        Mut::ReplaceSame,
        Mut::ReplaceTaller,
        Mut::ReplaceShorter,
        Mut::ReplaceCancelsReflow,
        Mut::ReplaceTwoRows,
        Mut::AppendOne,
        Mut::AppendThree,
        Mut::RemoveFooter,
        Mut::GrowAndAppend,
        Mut::SwapLastTwo,
        Mut::PlainColReplace,
    ];
    for scale in [1.25f32, 1.5, 1.6, 1.75, 1.8, 1.98, 2.25] {
        for kind in kinds {
            let use_growth = !matches!(kind, Mut::PlainColReplace);
            let mut ctrl = Runtime::new(
                St { open: false, rev: 0, mut_kind: kind, use_growth },
                view, (300.0, 420.0), Env::new(true, scale),
            );
            let mut refl = Runtime::new(
                St { open: false, rev: 0, mut_kind: kind, use_growth },
                view, (300.0, 420.0), Env::new(true, scale),
            );
            ctrl.frame(0.0);
            refl.frame(0.0);
            let base = glyph_y(&ctrl);
            assert_eq!(base, glyph_y(&refl));
            for (rev, open) in [(1, true), (2, false), (3, true), (4, true), (5, false)] {
                ctrl.update(move |s, _| s.rev = rev);
                refl.update(move |s, _| {
                    s.rev = rev;
                    s.open = open;
                });
                ctrl.frame(0.0);
                refl.frame(0.0);
                let (cg, rg) = (glyph_y(&ctrl), glyph_y(&refl));
                if matches!(kind, Mut::ReplaceSame | Mut::ReplaceTwoRows | Mut::SwapLastTwo | Mut::PlainColReplace) {
                    assert_eq!(cg, base, "scale={scale} kind={kind:?} rev={rev}: control shifted on same-height tail change");
                }
                assert_eq!(rg, cg, "scale={scale} kind={kind:?} rev={rev} open={open}: reflow shifted glyphs");
            }
        }
    }
}

/// Ensures shrinking above by the exact amount the last row grows in place (`de == 0`, Case W)
/// stays anchored to the tail's bottom edge instead of falling back to an earlier rigid row.
#[test]
fn pinned_tail_grow_cancelled_by_shrink_above_matches_control() {
    struct St { shrink: bool, grow: bool }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let rows = col().w_full().pb(43.90625).growth(GrowthSpec::default()).instant_changes()
            .child(el().key("spacer").h(if s.shrink { 300.0 - 11.25 } else { 300.0 }))
            .child(col().key("title").w_full().h(28.0).child(text("Fixed title").absolute(0.0, 3.90625)))
            .child(el().key("footer").h(if s.grow { 18.0 + 11.25 } else { 18.0 }));
        col().size(300.0, 420.0).pt(40.25).child(
            col().key("viewport").size(300.0, 310.0).scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    for scale in [1.25f32, 1.6, 1.8, 1.98] {
        let mut ctrl = Runtime::new(St { shrink: false, grow: false }, view, (300.0, 420.0), Env::new(true, scale));
        let mut refl = Runtime::new(St { shrink: false, grow: false }, view, (300.0, 420.0), Env::new(true, scale));
        ctrl.frame(0.0);
        refl.frame(0.0);
        ctrl.update(|s, _| s.grow = true);
        refl.update(|s, _| { s.grow = true; s.shrink = true; });
        ctrl.frame(0.0);
        refl.frame(0.0);
        let ys = |rt: &Runtime<St>| -> Vec<f32> {
            assert_eq!(rt.paint_keep_mismatches(), 0);
            rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect[1]).collect()
        };
        assert_eq!(ys(&refl), ys(&ctrl), "scale={scale}: exact shrink/grow cancellation drifted");
    }
}

/// Verifies bottom-pinned virtual growth lists preserve glyph Y across tail replacement and append.
#[test]
fn pinned_virtual_tail_replace_and_append_preserve_glyphs() {
    #[derive(Clone, Copy, Debug)]
    enum VTail { Same, Replaced, Appended }

    struct St { open: bool, tail: VTail }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        let count = if matches!(s.tail, VTail::Appended) { 38 } else { 37 };
        let version = (u64::from(s.open) << 8) | (s.tail as u64);
        let rows = col().key("rows").w_full()
            .growth(GrowthSpec::default()).virtual_rows_append_only().instant_changes()
            .virtual_rows_version(version)
            .virtual_rows(
                count,
                44.0,
                |s: &St, i| {
                    if i == 36 && matches!(s.tail, VTail::Replaced) {
                        "item-36-replaced".into()
                    } else {
                        format!("item-{i}").into()
                    }
                },
                |s: &St, i| match i {
                    0..=33 => el().h(44.0),
                    34 => el().h(if s.open { 44.0 + 8.375 } else { 44.0 }),
                    35 => col().key("title").w_full().h(28.0).child(text("Fixed title").absolute(0.0, 3.90625)),
                    36 => el().h(18.0),
                    _ => el().h(11.25),
                },
            );
        col().size(300.0, 420.0).pt(40.25).child(
            col().key("viewport").size(300.0, 310.0).scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }

    for tail in [VTail::Same, VTail::Replaced, VTail::Appended] {
        let make = || {
            let mut rt = Runtime::new(St { open: false, tail: VTail::Same }, view, (300.0, 420.0), Env::new(true, 1.8));
            rt.frame(0.0);
            rt.update(|_, tx| tx.scroll_to_bottom_instant("viewport"));
            for _ in 0..4 { rt.frame(1.0 / 120.0); }
            rt
        };
        let (mut ctrl, mut refl) = (make(), make());
        ctrl.update(move |s, _| s.tail = tail);
        refl.update(move |s, _| { s.tail = tail; s.open = true; });
        ctrl.frame(0.0);
        refl.frame(0.0);
        let ys = |rt: &Runtime<St>| -> Vec<f32> {
            assert_eq!(rt.scroll_pinned("viewport"), Some(true));
            assert_eq!(rt.paint_keep_mismatches(), 0);
            rt.instances.iter().filter(|q| q.kind() == Some(crate::render::Kind::Glyph)).map(|q| q.rect[1]).collect()
        };
        assert_eq!(ys(&refl), ys(&ctrl), "virtual tail={tail:?}: reflow shifted glyphs");
    }
}
