//! Headless `Runtime` layout, resize, edge-composition, boundary, sanitization, and commit-diff
//! tests for fractional absolute insets (`absolute_frac`, `pin_frac`, `left_frac`, `top_frac`,
//! `right_frac`, `bottom_frac` and their in-place `set_*` counterparts).

use super::Runtime;
use crate::el::{col, el};
use crate::{Cx, El, Env, memo};
use rune_layout::prelude::{LayoutAuto, LengthPercentageAuto, Position, Rect, auto, length, percent};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_rect_close(got: [f32; 4], want: [f32; 4], label: &str) {
    for k in 0..4 {
        assert!(
            (got[k] - want[k]).abs() < 0.01,
            "{label}: lane {k} got {got:?}, want {want:?}"
        );
    }
}

#[test]
fn absolute_frac_positions_and_tracks_container_resize() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut in_place = el().key("in_place").size(10.0, 20.0);
        in_place.set_absolute_frac(0.5, 0.1);

        col()
            .w_full()
            .h_full()
            .child(
                // Padding does not shift absolute fractional insets: they resolve against the
                // parent's padding box (`w_full() x 100.0`).
                col()
                    .w_full()
                    .h(100.0)
                    .padding(16.0)
                    .child(el().key("padded_mark").absolute_frac(0.25, 0.5).size(4.0, 10.0)),
            )
            .child(el().key("marker").absolute_frac(0.375, 0.25).size(2.0, 40.0))
            .child(in_place)
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_close(rect_of(&rt, "marker"), [150.0, 50.0, 2.0, 40.0], "marker at 400x200");
    assert_rect_close(rect_of(&rt, "in_place"), [200.0, 20.0, 10.0, 20.0], "in_place at 400x200");
    assert_rect_close(rect_of(&rt, "padded_mark"), [100.0, 50.0, 4.0, 10.0], "padded_mark at 400x200");

    rt.set_viewport((800.0, 320.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_rect_close(rect_of(&rt, "marker"), [300.0, 80.0, 2.0, 40.0], "marker at 800x320");
    assert_rect_close(rect_of(&rt, "in_place"), [400.0, 32.0, 10.0, 20.0], "in_place at 800x320");
    assert_rect_close(rect_of(&rt, "padded_mark"), [200.0, 50.0, 4.0, 10.0], "padded_mark at 800x320");

    rt.set_viewport((200.0, 100.0), 1.0);
    rt.frame(2.0 / 60.0);
    assert_rect_close(rect_of(&rt, "marker"), [75.0, 25.0, 2.0, 40.0], "marker at 200x100");
    assert_rect_close(rect_of(&rt, "in_place"), [100.0, 10.0, 10.0, 20.0], "in_place at 200x100");
    assert_rect_close(rect_of(&rt, "padded_mark"), [50.0, 50.0, 4.0, 10.0], "padded_mark at 200x100");
}

#[test]
fn pin_frac_stretches_between_opposite_edges_and_resizes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut ip = el().key("ip");
        ip.set_pin_frac(Some(0.25), Some(0.0), Some(0.25), Some(0.5));

        col()
            .w_full()
            .h_full()
            .child(el().key("stretch").pin_frac(Some(0.1), Some(0.2), Some(0.25), Some(0.3)))
            .child(el().key("rb").pin_frac(None, None, Some(0.1), Some(0.2)).size(20.0, 10.0))
            .child(ip)
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_close(rect_of(&rt, "stretch"), [40.0, 40.0, 260.0, 100.0], "stretch at 400x200");
    assert_rect_close(rect_of(&rt, "rb"), [340.0, 150.0, 20.0, 10.0], "rb at 400x200");
    assert_rect_close(rect_of(&rt, "ip"), [100.0, 0.0, 200.0, 100.0], "ip at 400x200");

    rt.set_viewport((600.0, 300.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_rect_close(rect_of(&rt, "stretch"), [60.0, 60.0, 390.0, 150.0], "stretch at 600x300");
    assert_rect_close(rect_of(&rt, "rb"), [520.0, 230.0, 20.0, 10.0], "rb at 600x300");
    assert_rect_close(rect_of(&rt, "ip"), [150.0, 0.0, 300.0, 150.0], "ip at 600x300");

    // All-`None` `pin_frac` sets `Position::Absolute` with `Rect::auto()` and stays inline.
    let free = el().pin_frac(None, None, None, None);
    assert_eq!(free.style.position(), Position::Absolute);
    assert_eq!(free.style.inset(), Rect::auto());
    assert_eq!(free.style.heap_bytes(), 0);
}

#[test]
fn mixed_fixed_and_fractional_insets_compose_across_resizes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut ip_edges = el().key("ip_edges").size(20.0, 10.0);
        ip_edges.set_right_frac(0.2).set_bottom_frac(0.25);

        let mut lt_edges = el().key("lt_edges").size(16.0, 8.0);
        lt_edges.set_left_frac(0.1).set_top_frac(0.4);

        col()
            .w_full()
            .h_full()
            .child(el().key("v_line").pin(None, Some(8.0), None, Some(12.0)).left_frac(0.375).w(2.0))
            .child(
                el().key("mixed_band")
                    .pin(Some(10.0), None, None, Some(6.0))
                    .right_frac(0.25)
                    .top_frac(0.1),
            )
            .child(el().key("abs_override").absolute(12.0, 16.0).top_frac(0.5).size(20.0, 10.0))
            .child(ip_edges)
            .child(lt_edges)
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_close(rect_of(&rt, "v_line"), [150.0, 8.0, 2.0, 180.0], "v_line at 400x200");
    assert_rect_close(rect_of(&rt, "mixed_band"), [10.0, 20.0, 290.0, 174.0], "mixed_band at 400x200");
    assert_rect_close(rect_of(&rt, "abs_override"), [12.0, 100.0, 20.0, 10.0], "abs_override at 400x200");
    assert_rect_close(rect_of(&rt, "ip_edges"), [300.0, 140.0, 20.0, 10.0], "ip_edges at 400x200");
    assert_rect_close(rect_of(&rt, "lt_edges"), [40.0, 80.0, 16.0, 8.0], "lt_edges at 400x200");

    rt.set_viewport((800.0, 120.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_rect_close(rect_of(&rt, "v_line"), [300.0, 8.0, 2.0, 100.0], "v_line at 800x120");
    assert_rect_close(rect_of(&rt, "mixed_band"), [10.0, 12.0, 590.0, 102.0], "mixed_band at 800x120");
    assert_rect_close(rect_of(&rt, "abs_override"), [12.0, 60.0, 20.0, 10.0], "abs_override at 800x120");
    assert_rect_close(rect_of(&rt, "ip_edges"), [620.0, 80.0, 20.0, 10.0], "ip_edges at 800x120");
    assert_rect_close(rect_of(&rt, "lt_edges"), [80.0, 48.0, 16.0, 8.0], "lt_edges at 800x120");
}

#[test]
fn zero_negative_and_one_fractions_resolve_accurately() {
    // `-0.0` normalizes to `+0.0` so style comparisons stay canonical.
    assert_eq!(el().absolute_frac(-0.0, -0.0).style, el().absolute_frac(0.0, 0.0).style);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("zero").absolute_frac(0.0, 0.0).size(10.0, 10.0))
            .child(el().key("neg_zero").absolute_frac(-0.0, -0.0).size(10.0, 10.0))
            .child(el().key("one").absolute_frac(1.0, 1.0).size(10.0, 10.0))
            .child(el().key("neg_abs").absolute_frac(-0.1, -0.25).size(20.0, 10.0))
            .child(el().key("neg_pin").pin_frac(Some(-0.1), Some(0.0), Some(-0.1), Some(0.0)))
            .child(el().key("right_one").pin_frac(None, Some(0.0), Some(1.0), None).size(20.0, 10.0))
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_close(rect_of(&rt, "zero"), [0.0, 0.0, 10.0, 10.0], "0.0 fraction");
    assert_rect_close(rect_of(&rt, "neg_zero"), [0.0, 0.0, 10.0, 10.0], "-0.0 fraction");
    assert_rect_close(rect_of(&rt, "one"), [400.0, 200.0, 10.0, 10.0], "1.0 fraction");
    assert_rect_close(rect_of(&rt, "neg_abs"), [-40.0, -50.0, 20.0, 10.0], "negative absolute_frac");
    assert_rect_close(rect_of(&rt, "neg_pin"), [-40.0, 0.0, 480.0, 200.0], "negative overhang pin_frac");
    assert_rect_close(rect_of(&rt, "right_one"), [-20.0, 0.0, 20.0, 10.0], "right 1.0 fraction");
}

#[test]
fn non_finite_fractional_insets_sanitize_to_zero_percent() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let abs = el().absolute_frac(bad, bad);
        assert_eq!(abs.style.position(), Position::Absolute);
        assert_eq!(
            abs.style.inset(),
            Rect {
                left: LengthPercentageAuto::percent(0.0),
                top: LengthPercentageAuto::percent(0.0),
                right: auto(),
                bottom: auto(),
            }
        );

        let pinned = el().pin_frac(Some(bad), Some(bad), Some(bad), Some(bad));
        assert_eq!(pinned.style.position(), Position::Absolute);
        assert_eq!(
            pinned.style.inset(),
            Rect {
                left: LengthPercentageAuto::percent(0.0),
                top: LengthPercentageAuto::percent(0.0),
                right: LengthPercentageAuto::percent(0.0),
                bottom: LengthPercentageAuto::percent(0.0),
            }
        );

        let edges = el().left_frac(bad).top_frac(bad).right_frac(bad).bottom_frac(bad);
        assert_eq!(edges.style.position(), Position::Absolute);
        assert_eq!(edges.style.inset(), pinned.style.inset());
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("nan_abs").absolute_frac(f32::NAN, f32::INFINITY).size(20.0, 10.0))
            .child(el().key("inf_pin").pin_frac(
                Some(f32::NEG_INFINITY),
                Some(f32::NAN),
                Some(f32::INFINITY),
                Some(f32::NEG_INFINITY),
            ))
            .child(
                el().key("nan_edge")
                    .pin(None, Some(10.0), None, None)
                    .left_frac(f32::NAN)
                    .right_frac(f32::INFINITY)
                    .h(20.0),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for (key, want) in [
        ("nan_abs", [0.0, 0.0, 20.0, 10.0]),
        ("inf_pin", [0.0, 0.0, 400.0, 200.0]),
        ("nan_edge", [0.0, 10.0, 400.0, 20.0]),
    ] {
        let r = rect_of(&rt, key);
        assert!(r.iter().all(|v| v.is_finite()), "{key} must produce finite rect: {r:?}");
        assert_rect_close(r, want, key);
    }
}

#[test]
fn percent_vs_point_inset_equality_and_live_commit_transitions() {
    assert_ne!(el().absolute(0.0, 0.0).style, el().absolute_frac(0.0, 0.0).style);
    assert_ne!(el().absolute(0.5, 0.0).style, el().absolute_frac(0.5, 0.0).style);
    assert_ne!(
        el().pin(Some(1.0), None, None, None).style,
        el().pin_frac(Some(1.0), None, None, None).style
    );
    assert_eq!(el().left_frac(0.25).top_frac(0.5).style, el().absolute_frac(0.25, 0.5).style);
    assert_eq!(
        el().pin(Some(10.0), None, None, None).right_frac(0.25).style.inset(),
        Rect { left: length(10.0), top: auto(), right: percent(0.25), bottom: auto() }
    );

    #[derive(Clone, Copy)]
    enum Mode {
        AbsPt,
        AbsFrac,
        PinFracRB,
        MixedEdge,
    }

    fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
        let base = memo("pos-box", 0u32, || el().size(20.0, 10.0));
        let placed = match *mode {
            Mode::AbsPt => base.absolute(0.5, 0.0),
            Mode::AbsFrac => base.absolute_frac(0.5, 0.0),
            Mode::PinFracRB => base.pin_frac(None, None, Some(0.25), Some(0.5)),
            Mode::MixedEdge => base.pin(None, Some(10.0), None, None).left_frac(0.25),
        };
        col().w_full().h_full().child(placed)
    }

    let mut rt = Runtime::new(Mode::AbsPt, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_close(rect_of(&rt, "pos-box"), [0.5, 0.0, 20.0, 10.0], "initial 0.5 pt");

    for (i, (next, want, label)) in [
        (Mode::AbsFrac, [200.0, 0.0, 20.0, 10.0], "0.5 pt -> 50%"),
        (Mode::PinFracRB, [280.0, 90.0, 20.0, 10.0], "50% -> right 25% bottom 50%"),
        (Mode::MixedEdge, [100.0, 10.0, 20.0, 10.0], "right/bottom -> top 10pt left 25%"),
        (Mode::AbsPt, [0.5, 0.0, 20.0, 10.0], "mixed -> 0.5 pt"),
    ]
    .into_iter()
    .enumerate()
    {
        rt.update(move |m, tx| {
            *m = next;
            tx.instant();
        });
        rt.frame((i + 1) as f64 / 60.0);
        assert_rect_close(rect_of(&rt, "pos-box"), want, label);
    }
}
