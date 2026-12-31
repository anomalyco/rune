//! Headless `Runtime` layout, sanitization, size-budget, and memo/commit diff tests for
//! percentage min/max bounds (`min_w_frac`, `max_w_frac`, `min_h_frac`, `max_h_frac`) and
//! `flex_basis` / `flex_basis_frac`.

use super::{Node, Runtime};
use crate::el::{col, el, row};
use crate::{Cx, El, Env, memo};
use rune_layout::prelude::{CompactStyle, Dimension, LengthPercentageAuto, length, percent};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_close(got: f32, want: f32, label: &str) {
    assert!(
        (got - want).abs() < 0.01,
        "{label}: got {got}, want {want}"
    );
}

#[test]
fn max_w_frac_caps_width_dynamically_across_container_resizes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut in_place = el().key("in_place").w(500.0).h(40.0);
        in_place.set_max_w_frac(0.5);
        col()
            .w_full()
            .h_full()
            .child(el().key("capped").w(500.0).h(40.0).max_w_frac(0.8))
            .child(in_place)
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(rect_of(&rt, "capped")[2], 320.0, "80% of 400");
    assert_close(rect_of(&rt, "in_place")[2], 200.0, "50% of 400");

    rt.set_viewport((250.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(rect_of(&rt, "capped")[2], 200.0, "80% of 250");
    assert_close(rect_of(&rt, "in_place")[2], 125.0, "50% of 250");

    rt.set_viewport((800.0, 200.0), 1.0);
    rt.frame(2.0 / 60.0);
    assert_close(rect_of(&rt, "capped")[2], 500.0, "own width below 80% of 800");
    assert_close(rect_of(&rt, "in_place")[2], 400.0, "50% of 800");
}

#[test]
fn max_w_full_and_max_h_full_cap_to_parent_across_resizes() {
    assert_eq!(el().max_w_full().style, el().max_w_frac(1.0).style);
    assert_eq!(el().max_h_full().style, el().max_h_frac(1.0).style);
    let mut ip = el();
    ip.set_max_w_full().set_max_h_full();
    assert_eq!(ip.style, el().max_w_full().max_h_full().style);
    assert_eq!(ip.style.max_size().width, percent(1.0));
    assert_eq!(ip.style.max_size().height, percent(1.0));

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut chip_ip = el().key("chip_ip").self_start().w(300.0).h(24.0);
        chip_ip.set_max_w_full();
        let mut tall_ip = el().key("tall_ip").w(20.0).h(260.0);
        tall_ip.set_max_h_full();

        col()
            .w_full()
            .h_full()
            .child(el().key("chip").self_start().w(300.0).h(24.0).max_w_full())
            .child(chip_ip)
            .child(el().key("tall").w(20.0).h(260.0).max_h_full())
            .child(tall_ip)
    }

    let mut rt = Runtime::new((), view, (200.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(rect_of(&rt, "chip")[2], 200.0, "max_w_full caps self_start chip to 200");
    assert_close(rect_of(&rt, "chip_ip")[2], 200.0, "set_max_w_full caps self_start chip to 200");
    assert_close(rect_of(&rt, "tall")[3], 150.0, "max_h_full caps height to 150");
    assert_close(rect_of(&rt, "tall_ip")[3], 150.0, "set_max_h_full caps height to 150");

    rt.set_viewport((400.0, 320.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(rect_of(&rt, "chip")[2], 300.0, "chip returns to natural width 300 when parent is 400");
    assert_close(rect_of(&rt, "chip_ip")[2], 300.0, "chip_ip returns to natural width 300");
    assert_close(rect_of(&rt, "tall")[3], 260.0, "tall returns to natural height 260 when parent is 320");
    assert_close(rect_of(&rt, "tall_ip")[3], 260.0, "tall_ip returns to natural height 260");
}

#[test]
fn min_w_frac_min_h_frac_and_max_h_frac_clamp_across_resizes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut min_w_ip = el().key("min_w_ip").w(50.0).h(20.0);
        min_w_ip.set_min_w_frac(0.25);
        let mut min_h_ip = el().key("min_h_ip").w(20.0).h(30.0);
        min_h_ip.set_min_h_frac(0.2);
        let mut max_h_ip = el().key("max_h_ip").w(20.0).h(250.0);
        max_h_ip.set_max_h_frac(0.25);

        col()
            .w_full()
            .h_full()
            .child(el().key("min_w").w(50.0).min_w_frac(0.25).h(20.0))
            .child(min_w_ip)
            .child(el().key("min_h").w(20.0).h(30.0).min_h_frac(0.2))
            .child(min_h_ip)
            .child(el().key("max_h").w(20.0).h(250.0).max_h_frac(0.25))
            .child(max_h_ip)
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(rect_of(&rt, "min_w")[2], 100.0, "min_w 25% of 400");
    assert_close(rect_of(&rt, "min_w_ip")[2], 100.0, "set_min_w_frac 25% of 400");
    assert_close(rect_of(&rt, "min_h")[3], 80.0, "min_h 20% of 400");
    assert_close(rect_of(&rt, "min_h_ip")[3], 80.0, "set_min_h_frac 20% of 400");
    assert_close(rect_of(&rt, "max_h")[3], 100.0, "max_h 25% of 400");
    assert_close(rect_of(&rt, "max_h_ip")[3], 100.0, "set_max_h_frac 25% of 400");

    rt.set_viewport((600.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(rect_of(&rt, "min_w")[2], 150.0, "min_w 25% of 600");
    assert_close(rect_of(&rt, "min_h")[3], 40.0, "min_h 20% of 200");
    assert_close(rect_of(&rt, "max_h")[3], 50.0, "max_h 25% of 200");

    rt.set_viewport((100.0, 1200.0), 1.0);
    rt.frame(2.0 / 60.0);
    assert_close(rect_of(&rt, "min_w")[2], 50.0, "own width above 25% of 100");
    assert_close(rect_of(&rt, "min_h")[3], 240.0, "min_h 20% of 1200");
    assert_close(rect_of(&rt, "max_h")[3], 250.0, "own height below 25% of 1200");
}

#[test]
fn min_w_frac_is_preserved_by_shrink_in_either_call_order() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .w(200.0)
            .child(el().key("before").w(200.0).h(20.0).min_w_frac(0.4).shrink())
            .child(el().key("after").w(200.0).h(20.0).shrink().min_w_frac(0.4))
            .child(el().key("free").w(200.0).h(20.0).shrink())
    }

    let mut rt = Runtime::new((), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(rect_of(&rt, "before")[2], 80.0, "min_w_frac before shrink");
    assert_close(rect_of(&rt, "after")[2], 80.0, "min_w_frac after shrink");
    assert_close(rect_of(&rt, "free")[2], 40.0, "remaining sibling absorbs overflow");
}

#[test]
fn flex_basis_and_flex_basis_frac_distribute_wrapping_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut pts_ip = el().key("pts3").h(30.0);
        pts_ip.set_flex_basis(140.0);
        let pts_row = row()
            .w(300.0)
            .flex_wrap()
            .child(el().key("pts0").h(30.0).flex_basis(140.0))
            .child(el().key("pts1").h(30.0).flex_basis(140.0))
            .child(el().key("pts2").h(30.0).flex_basis(140.0))
            .child(pts_ip);

        let mut frac_ip = el().key("frac3").h(24.0);
        frac_ip.set_flex_basis_frac(0.5);
        let frac_row = row()
            .w_full()
            .flex_wrap()
            .child(el().key("frac0").h(24.0).flex_basis_frac(0.5))
            .child(el().key("frac1").h(24.0).flex_basis_frac(0.5))
            .child(el().key("frac2").h(24.0).flex_basis_frac(0.5))
            .child(frac_ip);

        let gapped_row = row()
            .w_full()
            .flex_wrap()
            .gap(12.0)
            .child(el().key("gap0").h(30.0).grow(1.0).flex_basis_frac(0.45))
            .child(el().key("gap1").h(30.0).grow(1.0).flex_basis_frac(0.45))
            .child(el().key("gap2").h(30.0).grow(1.0).flex_basis_frac(0.45))
            .child(el().key("gap3").h(30.0).grow(1.0).flex_basis_frac(0.45));

        col()
            .w_full()
            .h_full()
            .child(pts_row)
            .child(frac_row)
            .child(gapped_row)
    }

    let mut rt = Runtime::new((), view, (412.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Fixed-point flex_basis: 2 items per 300 pt line (140 + 140 <= 300; 3rd wraps).
    let p0 = rect_of(&rt, "pts0");
    let p1 = rect_of(&rt, "pts1");
    let p2 = rect_of(&rt, "pts2");
    let p3 = rect_of(&rt, "pts3");
    assert_close(p0[2], 140.0, "pts0 w");
    assert_close(p1[0], 140.0, "pts1 x");
    assert_close(p1[1], p0[1], "pts1 same row as pts0");
    assert_close(p2[0], 0.0, "pts2 wrapped x");
    assert_close(p2[1], p0[1] + 30.0, "pts2 wrapped y");
    assert_close(p3[0], 140.0, "pts3 x");
    assert_close(p3[1], p2[1], "pts3 same row as pts2");

    // Percentage flex_basis: 2 items per line at 50% of 412 pt (= 206 pt each).
    let f0 = rect_of(&rt, "frac0");
    let f1 = rect_of(&rt, "frac1");
    let f2 = rect_of(&rt, "frac2");
    let f3 = rect_of(&rt, "frac3");
    assert_close(f0[2], 206.0, "frac0 w at 412");
    assert_close(f1[0], 206.0, "frac1 x at 412");
    assert_close(f1[1], f0[1], "frac1 same row as frac0");
    assert_close(f2[0], 0.0, "frac2 wrapped x");
    assert_close(f2[1], f0[1] + 24.0, "frac2 wrapped y");
    assert_close(f3[2], 206.0, "frac3 w at 412");

    // Wrapping 2-up row with 12 pt gap + grow(1.0) + flex_basis_frac(0.45): (412 - 12) / 2 = 200.
    let g0 = rect_of(&rt, "gap0");
    let g1 = rect_of(&rt, "gap1");
    let g2 = rect_of(&rt, "gap2");
    let g3 = rect_of(&rt, "gap3");
    assert_close(g0[2], 200.0, "gap0 w at 412");
    assert_close(g1[0], 212.0, "gap1 x at 412");
    assert_close(g1[2], 200.0, "gap1 w at 412");
    assert_close(g2[0], 0.0, "gap2 wrapped x");
    assert_close(g2[1], g0[1] + 42.0, "gap2 wrapped y (30 + 12 gap)");
    assert_close(g3[0], 212.0, "gap3 x at 412");
    assert_close(g3[2], 200.0, "gap3 w at 412");

    // Resize container to 612 pt: fractional basis rows reflow cleanly to 306 pt and 300 pt.
    rt.set_viewport((612.0, 400.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(rect_of(&rt, "frac0")[2], 306.0, "frac0 w at 612");
    assert_close(rect_of(&rt, "frac1")[0], 306.0, "frac1 x at 612");
    let g0_wide = rect_of(&rt, "gap0");
    let g1_wide = rect_of(&rt, "gap1");
    let g2_wide = rect_of(&rt, "gap2");
    assert_close(g0_wide[2], 300.0, "gap0 w at 612");
    assert_close(g1_wide[0], 312.0, "gap1 x at 612");
    assert_close(g1_wide[2], 300.0, "gap1 w at 612");
    assert_close(g2_wide[1], g0_wide[1] + 42.0, "gap2 stays on row 2 at 612");
}

#[test]
fn non_finite_and_negative_inputs_sanitize_to_zero() {
    for bad in [-0.5_f32, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let e = el()
            .min_w_frac(bad)
            .max_w_frac(bad)
            .min_h_frac(bad)
            .max_h_frac(bad)
            .flex_basis(bad);
        assert_eq!(e.style.min_size().width, LengthPercentageAuto::percent(0.0));
        assert_eq!(e.style.max_size().width, LengthPercentageAuto::percent(0.0));
        assert_eq!(e.style.min_size().height, LengthPercentageAuto::percent(0.0));
        assert_eq!(e.style.max_size().height, LengthPercentageAuto::percent(0.0));
        assert_eq!(e.style.flex_basis(), Dimension::length(0.0));
        assert_eq!(
            e.style.heap_bytes(),
            0,
            "sanitized 0.0 percent bounds and 0.0 length basis must stay inline"
        );

        let fb = el().flex_basis_frac(bad);
        assert_eq!(fb.style.flex_basis(), Dimension::percent(0.0));
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .w(200.0)
            .h(100.0)
            .child(el().key("nan_max").w(100.0).h(40.0).max_w_frac(f32::NAN))
            .child(el().key("neg_basis").h(40.0).flex_basis(-20.0))
            .child(el().key("inf_basis").h(40.0).flex_basis_frac(f32::INFINITY))
    }

    let mut rt = Runtime::new((), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(rect_of(&rt, "nan_max")[2], 0.0, "NaN max_w_frac clamps to 0");
    assert_close(rect_of(&rt, "neg_basis")[2], 0.0, "negative flex_basis clamps to 0");
    assert_close(rect_of(&rt, "inf_basis")[2], 0.0, "inf flex_basis_frac clamps to 0");
}

#[test]
fn memo_and_commit_diff_percent_vs_point_transitions_and_preserve_struct_sizes() {
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<Node>() <= 104);
    assert!(std::mem::size_of::<CompactStyle>() <= 48);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
        assert_eq!(std::mem::size_of::<CompactStyle>(), 48);
    }

    // Same numeric value with different unit tags must never compare equal in CompactStyle.
    assert_ne!(el().min_w(1.0).style, el().min_w_frac(1.0).style);
    assert_ne!(el().max_w(1.0).style, el().max_w_frac(1.0).style);
    assert_ne!(el().min_h(1.0).style, el().min_h_frac(1.0).style);
    assert_ne!(el().max_h(1.0).style, el().max_h_frac(1.0).style);
    assert_ne!(el().flex_basis(0.0).style, el().flex_basis_frac(0.0).style);
    assert_ne!(el().flex_basis(1.0).style, el().flex_basis_frac(1.0).style);
    assert_eq!(el().max_w(1.0).style.max_size().width, length(1.0));
    assert_eq!(el().max_w_frac(1.0).style.max_size().width, percent(1.0));
    assert_eq!(el().flex_basis(0.0).style.flex_basis(), length(0.0));
    assert_eq!(el().flex_basis_frac(0.0).style.flex_basis(), percent(0.0));

    // Live Runtime commit + post-memo root mutation across inline, BoxModel, and Full tiers.
    #[derive(Clone, Copy)]
    enum Mode {
        MaxPtOne,
        MaxFracOne,
        MaxFracSpilled,
        MaxPtFixed,
        MaxFracInline,
    }
    #[derive(Clone, Copy)]
    enum BasisMode {
        PtOne,
        FracOne,
        PtZero,
        FracHalf,
    }
    struct S {
        max_mode: Mode,
        basis_mode: BasisMode,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let base_max = memo("max-box", 0u32, || el().w(400.0).h(30.0));
        let max_box = match s.max_mode {
            Mode::MaxPtOne => base_max.max_w(1.0),
            Mode::MaxFracOne => base_max.max_w_frac(1.0),
            Mode::MaxFracSpilled => base_max.max_w_frac(0.8),
            Mode::MaxPtFixed => base_max.max_w(120.0),
            Mode::MaxFracInline => base_max.max_w_frac(0.5),
        };
        let base_basis = memo("basis-box", 0u32, || el().h(30.0));
        let basis_box = match s.basis_mode {
            BasisMode::PtOne => base_basis.flex_basis(1.0),
            BasisMode::FracOne => base_basis.flex_basis_frac(1.0),
            BasisMode::PtZero => base_basis.flex_basis(0.0),
            BasisMode::FracHalf => base_basis.flex_basis_frac(0.5),
        };
        col()
            .w_full()
            .h_full()
            .child(max_box)
            .child(row().w_full().child(basis_box))
    }

    let mut rt = Runtime::new(
        S { max_mode: Mode::MaxPtOne, basis_mode: BasisMode::PtOne },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_close(rect_of(&rt, "max-box")[2], 1.0, "max_w(1.0)");
    assert_close(rect_of(&rt, "basis-box")[2], 1.0, "flex_basis(1.0)");

    let steps = [
        (Mode::MaxFracOne, BasisMode::FracOne, 400.0, 400.0, "1.0 pt -> 100%"),
        (Mode::MaxFracSpilled, BasisMode::PtZero, 320.0, 0.0, "inline -> Full 80% / basis 0"),
        (Mode::MaxPtFixed, BasisMode::FracHalf, 120.0, 200.0, "Full 80% -> inline 120 pt / basis 50%"),
        (Mode::MaxFracInline, BasisMode::PtOne, 200.0, 1.0, "inline 120 pt -> inline 50% / basis 1 pt"),
        (Mode::MaxPtOne, BasisMode::FracOne, 1.0, 400.0, "inline 50% -> inline 1 pt / basis 100%"),
    ];
    for (i, (max_mode, basis_mode, want_max, want_basis, label)) in steps.into_iter().enumerate() {
        rt.update(move |s, tx| {
            s.max_mode = max_mode;
            s.basis_mode = basis_mode;
            tx.instant();
        });
        rt.frame((i + 1) as f64 / 60.0);
        assert_close(rect_of(&rt, "max-box")[2], want_max, label);
        assert_close(rect_of(&rt, "basis-box")[2], want_basis, label);
    }
}

#[test]
fn content_sized_column_keeps_growing_child_width_and_stretched_row_height() {
    fn view(state: &(Option<f32>, &'static str), _: &mut Cx<(Option<f32>, &'static str)>) -> El {
        let (child_w, reply_text) = *state;
        let snippet = crate::text("Short quoted line here")
            .wrap_anywhere()
            .max_lines(2)
            .w_full();
        let mut inner = col().grow(1.0).min_w(0.0).child(snippet);
        if let Some(w) = child_w {
            inner = inner.w(w);
        }
        let quote = row().shrink().child(inner);
        let reply = crate::text(reply_text).key("reply").wrap_anywhere();
        let bubble = col().key("bubble").shrink().child(quote).child(reply);
        row().child(col().items_start().shrink().child(bubble))
    }

    let mut short_rt = Runtime::new((Some(180.0), "Ok."), view, (620.0, 400.0), Env::new(true, 2.0));
    short_rt.frame(0.0);
    assert!(!short_rt.animating());
    assert_close(short_rt.presented("bubble").unwrap().0[2], 180.0, "short reply keeps w(180)");

    for child_w in [Some(180.0), Some(60.0), None] {
        let mut wide_rt = Runtime::new(
            (child_w, "Pick the option with the crisp outer border."),
            view,
            (620.0, 400.0),
            Env::new(true, 2.0),
        );
        wide_rt.frame(0.0);
        assert!(!wide_rt.animating());
        let [_, by, _, bh] = wide_rt.presented("bubble").unwrap().0;
        let [_, ry, _, rh] = wide_rt.presented("reply").unwrap().0;
        assert_close(by + bh - (ry + rh), 0.0, "no empty space below last child");
    }
}
