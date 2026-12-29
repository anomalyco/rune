//! Bottom-pinned fold causal stability tests (#7147):
//! 1. Minimal 7-row tail-fold matrix (`1.98x, 1.8125x, 1.8x, 1.5x, 1.25x, 2.0x` x `60/120 Hz` x
//!    Windfoil & `FontSmoothing::On`): 0.000 px `dt = 0` jump, strictly monotone upper glyphs with
//!    0.000 px inter-line spacing delta on every frame including landing, repeatable resting
//!    positions, and 0 `PaintKeep` mismatches under `set_paint_keep_strict(true)`.
//! 2. Upper + fixed-footer simultaneous invariance & mid-flight `dt = 0` reversal.
//! 3. Nested + windowed `virtual_rows` bottom-pinned folds (`v.before_f64 != 0`).
//! 4. Two-fold middle cohort `[A, F_1, M, F_2, B]` + mid-fold `rt.wheel(...)` detach handoff.

use std::borrow::Cow;

use rune::render::{Instance, Kind};
use rune::{Color, Cx, El, Env, FontSmoothing, GrowthSpec, Runtime, ScrollSpec, Spring, col, el, row, text};

const UPPER_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const MIDDLE_COLOR: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const FOOTER_COLOR: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const FOLD_COLOR: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };

fn is_upper(f: [f32; 4]) -> bool { f[0] > 0.95 && f[1] < 0.05 && f[2] < 0.05 }
fn is_middle(f: [f32; 4]) -> bool { f[1] > 0.95 && f[0] < 0.05 && f[2] < 0.05 }
fn is_footer(f: [f32; 4]) -> bool { f[2] > 0.95 && f[0] < 0.05 && f[1] < 0.05 }

fn glyph_y<S: 'static>(rt: &Runtime<S>, i: &Instance) -> f32 {
    let sid = usize::from(i.spatial_id());
    let oy = if sid != 0 { rt.spatial_nodes().get(sid).map_or(0.0, |n| n.offset[1]) } else { 0.0 };
    i.rect[1] + oy
}

fn glyph_ys<S: 'static>(rt: &Runtime<S>, pred: fn([f32; 4]) -> bool) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(Kind::Glyph) && pred(i.fill))
        .map(|i| glyph_y(rt, i))
        .collect()
}

fn assert_spacing_invariant(ys: &[f32], base: &[f32], ctx: &str) {
    assert_eq!(ys.len(), base.len(), "{ctx}: glyph count changed ({} vs {})", ys.len(), base.len());
    assert!(!ys.is_empty(), "{ctx}: expected visible glyphs");
    let shift0 = ys[0] - base[0];
    for (k, (&y, &b)) in ys.iter().zip(base).enumerate() {
        let delta = (y - b) - shift0;
        assert!(
            delta.abs() <= 1e-3,
            "{ctx}: glyph {k} spacing drifted by {delta} px (y={y}, b={b}, shift0={shift0})"
        );
    }
}

fn assert_monotone_step(ys: &[f32], prev: &[f32], dir: f32, ctx: &str) {
    assert_eq!(ys.len(), prev.len(), "{ctx}: glyph count changed");
    for (k, (&y, &p)) in ys.iter().zip(prev).enumerate() {
        let signed = (y - p) * dir;
        assert!(
            signed >= -1e-3,
            "{ctx}: glyph {k} reversed direction ({p} -> {y}, dir={dir})"
        );
    }
}

fn assert_exact_eq(ys: &[f32], expected: &[f32], tol: f32, ctx: &str) {
    assert_eq!(ys.len(), expected.len(), "{ctx}: glyph count mismatch");
    for (k, (&a, &b)) in ys.iter().zip(expected).enumerate() {
        assert!(
            (a - b).abs() <= tol,
            "{ctx}: glyph {k} drifted {b} -> {a} (diff={})",
            a - b
        );
    }
}

fn make_runtime<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    scale: f32,
    smoothing: FontSmoothing,
) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(smoothing);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

// ---------------------------------------------------------------------------
// 1. Minimal 7-row tail-fold matrix
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TailFoldState {
    open: bool,
}

fn tail_fold_view(s: &TailFoldState, _: &mut Cx<TailFoldState>) -> El {
    let mut fold = col()
        .key("tail-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(
            row()
                .key("fold-hdr")
                .w_full()
                .h(32.0)
                .center_y()
                .child(text("Fold header").color(FOLD_COLOR)),
        );
    if s.open {
        fold = fold.child(el().key("fold-body").w_full().h(56.0));
    }
    let mut stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(400.0));
    for i in 0..6 {
        stack = stack.child(
            row()
                .key(format!("u-{i}"))
                .w_full()
                .h(40.0)
                .center_y()
                .child(text(format!("Upper row {i} text")).color(UPPER_COLOR)),
        );
    }
    stack = stack.child(fold);
    col()
        .key("vp")
        .size(400.0, 420.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

#[test]
fn minimal_seven_row_tail_fold_upper_glyphs_stay_monotone_and_jump_free() {
    let scales = [1.98_f32, 1.8125, 1.8, 1.5, 1.25, 2.0];
    let rates = [60.0_f64, 120.0];
    let modes = [FontSmoothing::WindfoilChromium, FontSmoothing::On];
    for scale in scales {
        for hz in rates {
            let dt = 1.0 / hz;
            let max_frames = (hz * 1.4).round() as usize;
            for smoothing in modes {
                let mut rt = make_runtime(TailFoldState { open: false }, tail_fold_view, (400.0, 420.0), scale, smoothing);
                assert_eq!(rt.scroll_pinned("vp"), Some(true));
                let rest_closed_0 = glyph_ys(&rt, is_upper);
                assert!(!rest_closed_0.is_empty());
                let mut rest_open_0: Option<Vec<f32>> = None;

                for (cycle, target_open) in [true, false, true, false].into_iter().enumerate() {
                    let before = glyph_ys(&rt, is_upper);
                    let dir = if target_open { -1.0_f32 } else { 1.0_f32 };
                    rt.update(move |s, tx| {
                        s.open = target_open;
                        tx.animated();
                    });
                    let mut prev = before.clone();
                    let mut settled_at = None;
                    for f in 0..max_frames {
                        rt.frame(if f == 0 { 0.0 } else { dt });
                        let tag = format!("scale={scale} hz={hz} mode={smoothing:?} cycle={cycle} f={f}");
                        assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
                        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin");
                        let ys = glyph_ys(&rt, is_upper);
                        if f == 0 {
                            assert_exact_eq(&ys, &before, 1e-4, &format!("{tag} dt=0 jump"));
                        }
                        assert_spacing_invariant(&ys, &before, &tag);
                        assert_monotone_step(&ys, &prev, dir, &tag);
                        prev = ys;
                        if !rt.animating && f > 4 {
                            settled_at = Some(f);
                            break;
                        }
                    }
                    assert!(settled_at.is_some(), "scale={scale} hz={hz} cycle={cycle}: did not settle");
                    // Step 6 trailing idle frames to verify zero post-settle drift.
                    for extra in 0..6 {
                        rt.frame(dt);
                        let tag = format!("scale={scale} hz={hz} mode={smoothing:?} cycle={cycle} idle={extra}");
                        assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
                        assert_exact_eq(&glyph_ys(&rt, is_upper), &prev, 1e-4, &tag);
                    }
                    if target_open {
                        match &rest_open_0 {
                            Some(expected) => assert_exact_eq(&prev, expected, 1e-4, "repeatable open rest"),
                            None => rest_open_0 = Some(prev),
                        }
                    } else {
                        assert_exact_eq(&prev, &rest_closed_0, 1e-4, "repeatable closed rest");
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Upper + fixed-footer simultaneous invariance & mid-flight dt = 0 reversal
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct FooterFoldState {
    open: bool,
}

fn footer_fold_view(s: &FooterFoldState, _: &mut Cx<FooterFoldState>) -> El {
    let mut fold = col()
        .key("fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(row().key("fh").w_full().h(32.0).center_y().child(text("Details").color(FOLD_COLOR)));
    if s.open {
        fold = fold.child(el().key("fb").w_full().h(56.0));
    }
    let mut stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(400.0));
    for i in 0..5 {
        stack = stack.child(
            row()
                .key(format!("u-{i}"))
                .w_full()
                .h(40.0)
                .center_y()
                .child(text(format!("Upper message {i}")).color(UPPER_COLOR)),
        );
    }
    stack = stack
        .child(fold)
        .child(row().key("footer").w_full().h(44.0).center_y().child(text("Fixed footer").color(FOOTER_COLOR)));
    col()
        .key("vp")
        .size(400.0, 440.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

#[test]
fn upper_and_fixed_footer_simultaneous_invariance_and_midflight_reversal() {
    for scale in [1.98_f32, 1.8125, 1.5, 1.25] {
        for smoothing in [FontSmoothing::WindfoilChromium, FontSmoothing::On] {
            let mut rt = make_runtime(FooterFoldState { open: false }, footer_fold_view, (400.0, 440.0), scale, smoothing);
            let base_upper = glyph_ys(&rt, is_upper);
            let base_footer = glyph_ys(&rt, is_footer);
            assert!(!base_upper.is_empty() && !base_footer.is_empty());

            // Open fold for 8 frames, then reverse mid-flight at dt = 0 and settle back closed.
            rt.update(|s, tx| {
                s.open = true;
                tx.animated();
            });
            let mut prev_u = base_upper.clone();
            for f in 0..8 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
                let tag = format!("scale={scale} mode={smoothing:?} open f={f}");
                assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
                let u = glyph_ys(&rt, is_upper);
                let ft = glyph_ys(&rt, is_footer);
                if f == 0 {
                    assert_exact_eq(&u, &base_upper, 1e-4, &format!("{tag} upper dt=0"));
                }
                assert_spacing_invariant(&u, &base_upper, &tag);
                assert_monotone_step(&u, &prev_u, -1.0, &tag);
                assert_exact_eq(&ft, &base_footer, 1e-4, &format!("{tag} footer"));
                prev_u = u;
            }

            // Mid-flight reversal: cancels row_phase_pt -> 0.0 while row_dy is still active;
            // dt = 0 and every settling frame (specifically including 1.8125x Windfoil) must hold
            // footer 0.000 px invariant without inheriting viewport rigid_corr.
            rt.update(|s, tx| {
                s.open = false;
                tx.animated();
            });
            let mut saw_reversal_frames = 0usize;
            for f in 0..160 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
                let tag = format!("scale={scale} mode={smoothing:?} rev f={f}");
                assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
                let u = glyph_ys(&rt, is_upper);
                let ft = glyph_ys(&rt, is_footer);
                if f == 0 {
                    assert_exact_eq(&u, &prev_u, 1e-4, &format!("{tag} upper rev dt=0"));
                }
                assert_spacing_invariant(&u, &base_upper, &tag);
                assert_exact_eq(&ft, &base_footer, 1e-4, &format!("{tag} footer rev"));
                if f > 0 && rt.animating {
                    saw_reversal_frames += 1;
                }
                prev_u = u;
                if !rt.animating && f > 6 {
                    break;
                }
            }
            assert!(saw_reversal_frames >= 5, "scale={scale}: expected active mid-flight reversal frames");
            assert_exact_eq(&prev_u, &base_upper, 1e-4, "closed rest matches initial baseline");
            assert_exact_eq(&glyph_ys(&rt, is_footer), &base_footer, 1e-4, "footer rest matches baseline");
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Nested + windowed virtual_rows bottom-pinned folds (v.before_f64 != 0)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct VirtualNestedState {
    open: bool,
}

fn virtual_nested_view(s: &VirtualNestedState, _: &mut Cx<VirtualNestedState>) -> El {
    let open = s.open;
    let total = 40usize;
    let rows = col()
        .key("vrows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_version(u32::from(open))
        .virtual_rows(
            total,
            40.0,
            |_: &VirtualNestedState, i| Cow::Owned(format!("vr-{i}")),
            move |_: &VirtualNestedState, i| match i {
                0..=32 => el().w_full().h(40.0),
                33..=37 => row()
                    .w_full()
                    .h(40.0)
                    .center_y()
                    .child(text(format!("Virtual upper {i}")).color(UPPER_COLOR)),
                38 => {
                    let mut inner_fold = col()
                        .key("inner-fold")
                        .w_full()
                        .fold_glide(Spring::new(0.20, 0.0))
                        .child(row().w_full().h(28.0).center_y().child(text("Inner").color(FOLD_COLOR)));
                    if open {
                        inner_fold = inner_fold.child(el().w_full().h(56.0));
                    }
                    let inner_stack = col()
                        .key("inner-stack")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .child(inner_fold)
                        .child(row().key("inner-suffix").w_full().h(32.0).center_y().child(text("Suffix").color(MIDDLE_COLOR)));
                    col()
                        .key("outer-group")
                        .w_full()
                        .fold_glide(Spring::new(0.20, 0.0))
                        .child(inner_stack)
                }
                _ => row().w_full().h(40.0).center_y().child(text("Virtual footer").color(FOOTER_COLOR)),
            },
        );
    col()
        .key("vp")
        .size(400.0, 420.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(rows)
}

#[test]
fn nested_and_windowed_virtual_rows_bottom_pinned_folds_stay_stable() {
    for scale in [1.8125_f32, 1.5, 1.25] {
        let mut rt = make_runtime(
            VirtualNestedState { open: false },
            virtual_nested_view,
            (400.0, 420.0),
            scale,
            FontSmoothing::WindfoilChromium,
        );
        // Confirm virtual windowing actually omitted leading rows (`v.before_f64 > 0`).
        let mounted_vr = rt
            .elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("vr-")))
            .count();
        assert!(mounted_vr < 40, "scale={scale}: expected windowed virtual_rows (<40), got {mounted_vr}");

        let base_upper = glyph_ys(&rt, is_upper);
        let base_suffix = glyph_ys(&rt, is_middle);
        let base_footer = glyph_ys(&rt, is_footer);
        assert!(!base_upper.is_empty() && !base_suffix.is_empty() && !base_footer.is_empty());

        for target_open in [true, false] {
            let before_u = glyph_ys(&rt, is_upper);
            let dir = if target_open { -1.0_f32 } else { 1.0_f32 };
            rt.update(move |s, tx| {
                s.open = target_open;
                tx.animated();
            });
            let mut prev_u = before_u.clone();
            for f in 0..160 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
                let tag = format!("scale={scale} open={target_open} f={f}");
                assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
                let u = glyph_ys(&rt, is_upper);
                if f == 0 {
                    assert_exact_eq(&u, &before_u, 1e-4, &format!("{tag} dt=0"));
                }
                assert_spacing_invariant(&u, &before_u, &tag);
                assert_monotone_step(&u, &prev_u, dir, &tag);
                assert_exact_eq(&glyph_ys(&rt, is_middle), &base_suffix, 1e-4, &format!("{tag} inner suffix"));
                assert_exact_eq(&glyph_ys(&rt, is_footer), &base_footer, 1e-4, &format!("{tag} outer footer"));
                prev_u = u;
                if !rt.animating && f > 6 {
                    break;
                }
            }
        }
        assert_exact_eq(&glyph_ys(&rt, is_upper), &base_upper, 1e-4, "virtual_rows closed rest");
    }
}

// ---------------------------------------------------------------------------
// 4. Two-fold middle cohort [A, F_1, M, F_2, B] + mid-fold rt.wheel detach
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TwoFoldState {
    open1: bool,
    open2: bool,
}

fn two_fold_view(s: &TwoFoldState, _: &mut Cx<TwoFoldState>) -> El {
    let mut f1 = col()
        .key("f1")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(el().w_full().h(24.0));
    if s.open1 {
        f1 = f1.child(el().w_full().h(40.0));
    }
    let mut f2 = col()
        .key("f2")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(el().w_full().h(24.0));
    if s.open2 {
        f2 = f2.child(el().w_full().h(56.0));
    }
    let stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(400.0))
        .child(row().key("a0").w_full().h(36.0).center_y().child(text("Cohort A line 0").color(UPPER_COLOR)))
        .child(row().key("a1").w_full().h(36.0).center_y().child(text("Cohort A line 1").color(UPPER_COLOR)))
        .child(f1)
        .child(row().key("m0").w_full().h(36.0).center_y().child(text("Middle M line 0").color(MIDDLE_COLOR)))
        .child(row().key("m1").w_full().h(36.0).center_y().child(text("Middle M line 1").color(MIDDLE_COLOR)))
        .child(f2)
        .child(row().key("b0").w_full().h(40.0).center_y().child(text("Bottom B footer").color(FOOTER_COLOR)));
    col()
        .key("vp")
        .size(400.0, 440.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

#[test]
fn two_fold_middle_cohort_and_mid_fold_wheel_detach_handoff() {
    for scale in [1.8125_f32, 1.5, 1.98] {
        let mut rt = make_runtime(
            TwoFoldState { open1: false, open2: false },
            two_fold_view,
            (400.0, 440.0),
            scale,
            FontSmoothing::WindfoilChromium,
        );
        let base_m = glyph_ys(&rt, is_middle);
        let base_b = glyph_ys(&rt, is_footer);
        assert!(!base_m.is_empty() && !base_b.is_empty());

        // Phase 1: open F_1 and settle -> M and B stay 0.000 px invariant while A glides up.
        let before_a1 = glyph_ys(&rt, is_upper);
        rt.update(|s, tx| {
            s.open1 = true;
            tx.animated();
        });
        let mut prev_a = before_a1.clone();
        for f in 0..160 {
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
            let tag = format!("scale={scale} f1 f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
            let a = glyph_ys(&rt, is_upper);
            if f == 0 {
                assert_exact_eq(&a, &before_a1, 1e-4, &format!("{tag} A dt=0"));
            }
            assert_spacing_invariant(&a, &before_a1, &tag);
            assert_monotone_step(&a, &prev_a, -1.0, &tag);
            assert_exact_eq(&glyph_ys(&rt, is_middle), &base_m, 1e-4, &format!("{tag} M stationary"));
            assert_exact_eq(&glyph_ys(&rt, is_footer), &base_b, 1e-4, &format!("{tag} B stationary"));
            prev_a = a;
            if !rt.animating && f > 6 {
                break;
            }
        }

        // Phase 2: with F_1 settled open (M carries non-zero row_phase_pt), open F_2 ->
        // both A and M must start with 0.000 px dt=0 jump, glide monotonically with constant
        // spacing and land cleanly at Rest, while B remains 0.000 px stationary.
        let before_a2 = glyph_ys(&rt, is_upper);
        let before_m2 = glyph_ys(&rt, is_middle);
        rt.update(|s, tx| {
            s.open2 = true;
            tx.animated();
        });
        let mut prev_a = before_a2.clone();
        let mut prev_m = before_m2.clone();
        for f in 0..160 {
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
            let tag = format!("scale={scale} f2 f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
            let a = glyph_ys(&rt, is_upper);
            let m = glyph_ys(&rt, is_middle);
            if f == 0 {
                assert_exact_eq(&a, &before_a2, 1e-4, &format!("{tag} A dt=0"));
                assert_exact_eq(&m, &before_m2, 1e-4, &format!("{tag} M dt=0"));
            }
            assert_spacing_invariant(&a, &before_a2, &format!("{tag} A"));
            assert_spacing_invariant(&m, &before_m2, &format!("{tag} M"));
            assert_monotone_step(&a, &prev_a, -1.0, &format!("{tag} A"));
            assert_monotone_step(&m, &prev_m, -1.0, &format!("{tag} M"));
            assert_exact_eq(&glyph_ys(&rt, is_footer), &base_b, 1e-4, &format!("{tag} B stationary"));
            prev_a = a;
            prev_m = m;
            if !rt.animating && f > 6 {
                break;
            }
        }
        // Verify zero post-settle drift on both A and M.
        for extra in 0..6 {
            rt.frame(1.0 / 120.0);
            assert_exact_eq(&glyph_ys(&rt, is_upper), &prev_a, 1e-4, &format!("scale={scale} A idle {extra}"));
            assert_exact_eq(&glyph_ys(&rt, is_middle), &prev_m, 1e-4, &format!("scale={scale} M idle {extra}"));
            assert_exact_eq(&glyph_ys(&rt, is_footer), &base_b, 1e-4, &format!("scale={scale} B idle {extra}"));
        }

        // Phase 3: close F_2 and detach mid-fold via `rt.wheel(...)` -> strict per-glyph delta
        // continuity across the detach frame (matching wheel step with zero uniform unpin pop)
        // and 0 PaintKeep mismatches.
        let wheel_dy = 36.0_f32;
        let expected_wheel_px = wheel_dy * scale;
        rt.update(|s, tx| {
            s.open2 = false;
            tx.animated();
        });
        let mut prev_a_detach = glyph_ys(&rt, is_upper);
        let mut prev_m_detach = glyph_ys(&rt, is_middle);
        for f in 0..80 {
            if matches!(f, 6 | 7) {
                rt.wheel(200.0, 220.0, wheel_dy);
            }
            rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
            let tag = format!("scale={scale} wheel-detach f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
            let a = glyph_ys(&rt, is_upper);
            let m = glyph_ys(&rt, is_middle);
            if matches!(f, 6 | 7) {
                assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: wheel must detach pin");
                let max_abs_delta_a = a.iter().zip(&prev_a_detach)
                    .map(|(&y, &p)| ((y - p) - expected_wheel_px).abs())
                    .fold(0.0_f32, f32::max);
                let max_abs_delta_m = m.iter().zip(&prev_m_detach)
                    .map(|(&y, &p)| ((y - p) - expected_wheel_px).abs())
                    .fold(0.0_f32, f32::max);
                assert!(
                    max_abs_delta_a <= 0.05,
                    "{tag}: Cohort A detach delta err {max_abs_delta_a} px exceeded wheel step {expected_wheel_px}"
                );
                assert!(
                    max_abs_delta_m <= 0.05,
                    "{tag}: Cohort M detach delta err {max_abs_delta_m} px exceeded wheel step {expected_wheel_px}"
                );
                let cohort_diff = ((m[0] - prev_m_detach[0]) - (a[0] - prev_a_detach[0])).abs();
                assert!(cohort_diff <= 0.05, "{tag}: Cohort M vs A detach pop {cohort_diff} px");
            } else if f > 7 {
                assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag}: wheel must stay detached");
            }
            assert_spacing_invariant(&a, &before_a2, &format!("{tag} A spacing"));
            assert_spacing_invariant(&m, &before_m2, &format!("{tag} M spacing"));
            assert!(m.iter().all(|y| y.is_finite()), "{tag}: non-finite glyph y");
            prev_a_detach = a;
            prev_m_detach = m;
            if !rt.animating && f > 12 {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Fractional `.40625` viewport heights & 1.8125x / 60 Hz cycle=1 f=0 check
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct FracVpFoldState {
    open: bool,
    vp_h: f32,
    wrapped: bool,
}

fn frac_vp_fold_view(s: &FracVpFoldState, _: &mut Cx<FracVpFoldState>) -> El {
    let mut fold = col()
        .key("tail-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(
            row()
                .key("fold-hdr")
                .w_full()
                .h(32.0)
                .center_y()
                .child(text("Fold header").color(FOLD_COLOR)),
        );
    if s.open {
        fold = fold.child(el().key("fold-body").w_full().h(56.0));
    }
    let mut stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(400.0));
    for i in 0..4 {
        stack = stack.child(
            row()
                .key(format!("u-{i}"))
                .w_full()
                .h(40.0)
                .center_y()
                .child(text(format!("Upper row {i} text")).color(UPPER_COLOR)),
        );
    }
    stack = stack.child(fold);
    let vp = col()
        .key("vp")
        .size(400.0, s.vp_h)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack);
    if s.wrapped {
        el().w_full().h_full().child(vp)
    } else {
        vp
    }
}

#[test]
fn fractional_viewport_heights_tail_fold_stay_jump_free_at_dt0() {
    let cases = [
        (1.98_f32, 280.40625_f32, 60.0_f64),
        (1.98_f32, 380.40625_f32, 60.0_f64),
        (1.98_f32, 420.40625_f32, 60.0_f64),
        (1.8125_f32, 420.0_f32, 60.0_f64),
        (1.8125_f32, 380.40625_f32, 60.0_f64),
    ];
    for wrapped in [false, true] {
        for (scale, vp_h, hz) in cases {
            let dt = 1.0 / hz;
            let mut rt = make_runtime(
                FracVpFoldState { open: false, vp_h, wrapped },
                frac_vp_fold_view,
                (400.0, vp_h.ceil() + 20.0),
                scale,
                FontSmoothing::WindfoilChromium,
            );
            assert_eq!(rt.scroll_pinned("vp"), Some(true));
            let rest_closed = glyph_ys(&rt, is_upper);
            assert!(!rest_closed.is_empty());

            for (cycle, target_open) in [true, false, true, false].into_iter().enumerate() {
                let before = glyph_ys(&rt, is_upper);
                let dir = if target_open { -1.0_f32 } else { 1.0_f32 };
                rt.update(move |s, tx| {
                    s.open = target_open;
                    tx.animated();
                });
                let mut prev = before.clone();
                for f in 0..90 {
                    rt.frame(if f == 0 { 0.0 } else { dt });
                    let tag = format!("scale={scale} vp_h={vp_h} wrapped={wrapped} cycle={cycle} f={f}");
                    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
                    assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin");
                    let ys = glyph_ys(&rt, is_upper);
                    if f == 0 {
                        assert_exact_eq(&ys, &before, 1e-4, &format!("{tag} dt=0 jump"));
                    }
                    assert_spacing_invariant(&ys, &before, &tag);
                    assert_monotone_step(&ys, &prev, dir, &tag);
                    prev = ys;
                    if !rt.animating && f > 4 {
                        break;
                    }
                }
            }
            assert_exact_eq(
                &glyph_ys(&rt, is_upper),
                &rest_closed,
                1e-4,
                &format!("scale={scale} vp_h={vp_h} wrapped={wrapped} closed rest matches baseline"),
            );
        }
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}")).rect
}

fn crossover_view(open: bool, height: f32, wrapped: bool, nested: Option<f32>) -> El {
    let mut fold = col().key("fold").w_full().fold_glide(Spring::new(0.20, 0.0))
        .child(el().key("heading").w_full().h(39.0).fill(UPPER_COLOR));
    if open {
        fold = fold.child(el().key("details").w_full().h(288.0));
    }
    if let Some(h) = nested {
        fold = fold.child(col().key("inner").w_full().growth(GrowthSpec::default())
            .child(el().key("inner-row").w_full().h(h)));
    }
    let stack = col().key("stack").w_full().growth(GrowthSpec::default())
        .child(el().key("before").w_full().h(230.0))
        .child(fold)
        .child(el().key("between").w_full().h(75.0))
        .child(el().key("reply").w_full().h(54.375).fill(FOOTER_COLOR))
        .child(el().key("end").w_full().h(99.0));
    let content = if wrapped { col().key("wrapper").w_full().child(stack) } else { stack };
    col().size(400.0, 700.0).pt(24.0).child(col().key("vp").size(400.0, height)
        .scroll(ScrollSpec::stick_bottom()).child(content))
}

fn crossing_fold() -> Runtime<bool> {
    let mut rt = make_runtime(true, |open, _| crossover_view(*open, 651.0, false, None), (400.0, 700.0), 2.0, FontSmoothing::WindfoilChromium);
    let header = rect_of(&rt, "heading");
    let reply = rect_of(&rt, "reply");
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 134.375)));
    rt.update(|open, tx| { *open = false; tx.animated(); });
    rt.frame(0.0);
    assert_exact_eq(&rect_of(&rt, "heading"), &header, 1e-4, "initial heading");
    assert_exact_eq(&rect_of(&rt, "reply"), &reply, 1e-4, "initial reply");
    rt
}

#[test]
fn pinned_fold_crosses_zero_overflow_in_one_move() {
    // Collapse 288 pt, from 134.375 pt of overflow to 153.625 pt of spare room.
    // The heading and reply should cover the same fraction of their trips every frame.
    for hz in [60.0, 120.0] {
        let mut rt = crossing_fold();
        let mut previous = 0.0;
        for frame in 0..120 {
            let header = rect_of(&rt, "heading")[1];
            let reply = rect_of(&rt, "reply")[1];
            let down = (header - 119.625) / 134.375;
            let up = (521.625 - reply) / 153.625;
            assert!(down >= previous - 0.001 && down <= 1.001);
            previous = down;
            assert!((down - up).abs() < 0.001, "{hz}Hz frame {frame}: {header}, {reply}");
            for (key, y) in [("heading", header), ("reply", reply)] {
                assert_eq!(rt.element_at(200.0, y + 10.0).unwrap().key(), Some(key));
            }
            assert_eq!(rt.paint_keep_mismatches(), 0);
            assert_eq!(rt.scroll_pinned("vp"), Some(true));
            if !rt.animating { break; }
            rt.frame(1.0 / hz);
        }
        assert!(!rt.animating);
        assert_eq!(rt.scroll_max_f64("vp"), Some((0.0, 0.0)));
        assert_eq!(rect_of(&rt, "reply")[1], 368.0);
    }
}

#[test]
fn pinned_fold_crossover_hands_off_at_the_presented_position() {
    for frame in [3, 8] {
        let mut rt = crossing_fold();
        for _ in 0..frame { rt.frame(1.0 / 120.0); }
        let header = rect_of(&rt, "heading");
        let reply = rect_of(&rt, "reply");
        for open in [true, false] {
            rt.update(move |s, tx| { *s = open; tx.animated(); });
            rt.frame(0.0);
            assert_exact_eq(&rect_of(&rt, "heading"), &header, 0.01, "reverse heading");
            assert_exact_eq(&rect_of(&rt, "reply"), &reply, 0.01, "reverse reply");
        }
        rt.wheel(200.0, 240.0, 12.0);
        rt.frame(0.0);
        assert_eq!(rt.scroll_pinned("vp"), Some(false));
        assert!((rect_of(&rt, "heading")[1] - header[1] - 12.0).abs() < 0.05);
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }

    let mut rt = crossing_fold();
    rt.frame(1.0 / 30.0);
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    assert_eq!(rt.scroll_max_f64("vp"), Some((0.0, 0.0)));
    assert_eq!(rect_of(&rt, "reply")[1], 368.0);
}

#[test]
fn pinned_wrapped_fold_keeps_its_place_when_the_composer_grows() {
    let view = |s: &(bool, f32), _: &mut Cx<(bool, f32)>| crossover_view(s.0, s.1, true, None);
    let mut rt = make_runtime((true, 651.0), view, (400.0, 700.0), 2.0, FontSmoothing::WindfoilChromium);
    let start = rect_of(&rt, "reply");
    rt.update(|s, tx| { s.0 = false; tx.animated(); });
    for _ in 0..8 { rt.frame(1.0 / 120.0); }
    let header = rect_of(&rt, "heading");
    let reply = rect_of(&rt, "reply");
    assert!(header[1] < 254.0 && reply[1] < start[1]);
    rt.update(|s, tx| { s.1 -= 20.0; tx.animated(); });
    rt.frame(0.0);
    assert_exact_eq(&rect_of(&rt, "heading"), &header, 0.01, "resize heading");
    assert_exact_eq(&rect_of(&rt, "reply"), &reply, 0.01, "resize reply");
}

#[test]
fn pinned_fold_keeps_its_progress_when_a_nested_stack_grows() {
    let view = |s: &(bool, f32), _: &mut Cx<(bool, f32)>| crossover_view(s.0, 651.0, false, Some(s.1));
    let mut rt = make_runtime((true, 50.0), view, (400.0, 700.0), 2.0, FontSmoothing::WindfoilChromium);
    assert_eq!(rt.scroll_offset_f64("vp"), Some((0.0, 184.375)));
    rt.update(|s, tx| { s.0 = false; tx.animated(); });
    for _ in 0..6 { rt.frame(1.0 / 120.0); }
    let offset = rt.scroll_offset_f64("vp").unwrap().1;
    assert!(offset > 0.0 && offset < 184.375);
    let heading = rect_of(&rt, "heading");
    let reply = rect_of(&rt, "reply");
    rt.update(|s, tx| { s.1 += 100.0; tx.animated(); });
    rt.frame(0.0);
    assert_exact_eq(&rect_of(&rt, "heading"), &heading, 0.01, "nested growth heading");
    assert_exact_eq(&rect_of(&rt, "reply"), &reply, 0.01, "nested growth reply");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
