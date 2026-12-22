//! `El::anchored_fit`: an overlay that fits on neither side of its anchor goes to the side
//! with more room and is at most that room long, so the list in it scrolls.
use super::*;
use crate::el::{Align, ScrollSpec, Side};
use crate::{Cx, El, Env, col, el};

#[derive(Clone, Copy)]
struct S {
    /// The anchor's top edge.
    top: f32,
    rows: usize,
    fit: bool,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let rows = col().key("rows").children((0..s.rows).map(|i| el().key(format!("row{i}")).w(100.0).h(20.0)));
    let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
    let menu = col().key("menu").w(100.0).child(list);
    let menu = if s.fit {
        menu.anchored_fit("target", Side::Bottom, Align::Start, 4.0)
    } else {
        menu.anchored("target", Side::Bottom, Align::Start, 4.0)
    };
    col().size(400.0, 300.0).child(el().key("target").absolute(20.0, s.top).size(100.0, 30.0)).child(menu)
}

fn menu(s: S) -> [f32; 4] {
    let mut rt = Runtime::new(s, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt.presented("menu").unwrap().0
}

#[test]
fn a_list_that_fits_below_is_left_alone() {
    let r = menu(S { top: 20.0, rows: 5, fit: true });
    assert_eq!((r[1], r[3]), (54.0, 100.0));
}

#[test]
fn a_list_that_fits_above_flips_whole() {
    let r = menu(S { top: 200.0, rows: 8, fit: true });
    assert_eq!((r[1], r[3]), (36.0, 160.0));
}

#[test]
fn a_long_list_takes_the_larger_room_and_scrolls() {
    // Below has 300 - 8 - 234 = 58 points, above 200 - 4 - 8 = 188.
    let r = menu(S { top: 200.0, rows: 40, fit: true });
    assert_eq!(r[3], 187.0, "bounded to the room above");
    assert!(r[1] >= 8.0 && r[1] + r[3] <= 196.0, "above the anchor, inside the window: {r:?}");
    // Without fit it stays below and runs off the window.
    let r = menu(S { top: 200.0, rows: 40, fit: false });
    assert_eq!((r[1], r[3]), (234.0, 800.0));
}

#[test]
fn a_long_list_with_more_room_below_stays_below() {
    // Below has 300 - 8 - 84 = 208 points, above 50 - 4 - 8 = 38.
    let r = menu(S { top: 50.0, rows: 40, fit: true });
    assert_eq!((r[1], r[3]), (84.0, 207.0));
}

#[test]
fn side_anchored_fit_clamps_cross_axis_height_and_main_axis_min_width() {
    struct SideState { rows: usize, anchor_x: f32 }
    fn side_view(s: &SideState, _: &mut Cx<SideState>) -> El {
        let rows = col().key("rows").children((0..s.rows).map(|i| el().key(format!("row{i}")).w(100.0).h(28.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let sub = col().key("sub").min_w(160.0).child(list)
            .anchored_fit("target", Side::Right, Align::Start, 0.0);
        col().size(420.0, 400.0)
            .child(el().key("target").absolute(s.anchor_x, 90.0).size(156.0, 28.0))
            .child(sub)
    }

    // 8 rows (224 pt tall) fits vertically, but neither side has 160 pt horizontally (124 pt each).
    let mut short = Runtime::new(SideState { rows: 8, anchor_x: 132.0 }, side_view, (420.0, 400.0), Env::new(true, 1.0));
    short.frame(0.0);
    let r = short.presented("sub").unwrap().0;
    assert_eq!(r[2], 123.0, "min_w(160) shrinks to horizontal room 123: {r:?}");
    assert_eq!(r[3], 224.0, "height that fits is untouched: {r:?}");
    assert!(r[0] >= 8.0 && r[0] + r[2] <= 412.0 && r[1] >= 8.0 && r[1] + r[3] <= 392.0, "inside 8pt margin: {r:?}");

    // 20 rows (560 pt tall) clamps both width (123 pt) and cross-axis height (400 - 16 = 384 pt).
    let mut tall = Runtime::new(SideState { rows: 20, anchor_x: 132.0 }, side_view, (420.0, 400.0), Env::new(true, 1.0));
    tall.frame(0.0);
    let r = tall.presented("sub").unwrap().0;
    assert_eq!(r[2], 123.0, "horizontal main axis clamped: {r:?}");
    assert_eq!(r[3], 384.0, "vertical cross axis clamped to viewport.h - 2*MARGIN: {r:?}");
    assert_eq!(r[1], 8.0, "clamped to top margin: {r:?}");
    assert!(r[0] >= 8.0 && r[0] + r[2] <= 412.0 && r[1] + r[3] <= 392.0, "inside 8pt margin: {r:?}");

    // When there is room on the right (anchor at x=20..176 -> 236 pt right), width stays 160 pt.
    let mut roomy = Runtime::new(SideState { rows: 20, anchor_x: 20.0 }, side_view, (420.0, 400.0), Env::new(true, 1.0));
    roomy.frame(0.0);
    let r = roomy.presented("sub").unwrap().0;
    assert_eq!(r[2], 160.0, "width stays 160 when side fits: {r:?}");
    assert_eq!(r[3], 384.0, "cross-axis height still clamps to 384: {r:?}");
}

#[test]
fn top_bottom_anchored_fit_clamps_overflowing_cross_axis_width_and_respects_boundary_and_zoom() {
    fn wide_view(_: &(), _: &mut Cx<()>) -> El {
        let wide = col().key("wide").min_w(500.0).h(40.0)
            .anchored_fit("target", Side::Bottom, Align::Start, 4.0);
        let narrow = col().key("narrow").w(120.0).h(40.0)
            .anchored_fit("target", Side::Bottom, Align::Start, 4.0);
        col().size(300.0, 240.0)
            .child(el().key("target").absolute(20.0, 20.0).size(80.0, 24.0))
            .child(wide)
            .child(narrow)
    }
    let mut rt = Runtime::new((), wide_view, (300.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let wr = rt.presented("wide").unwrap().0;
    assert_eq!(wr[2], 284.0, "cross-axis width clamped to 300 - 16: {wr:?}");
    assert_eq!(wr[0], 8.0, "shifted inside left margin: {wr:?}");
    let nr = rt.presented("narrow").unwrap().0;
    assert_eq!(nr, [20.0, 48.0, 120.0, 40.0], "non-overflowing overlay untouched");

    // Inside an El::anchored_in boundary [40, 30, 340, 230] -> cross height room = 200 - 16 = 184.
    fn bounded_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col().key("rows").children((0..20).map(|i| el().key(format!("r{i}")).w(80.0).h(20.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let pane = col().key("pane").absolute(40.0, 30.0).size(300.0, 200.0)
            .child(el().key("t").absolute(10.0, 40.0).size(60.0, 24.0));
        let sub = col().key("sub").w(100.0).child(list)
            .anchored_fit("t", Side::Right, Align::Start, 4.0)
            .anchored_in("pane");
        col().size(600.0, 500.0).child(pane).child(sub)
    }
    let mut bounded = Runtime::new((), bounded_view, (600.0, 500.0), Env::new(true, 1.0));
    bounded.frame(0.0);
    let br = bounded.presented("sub").unwrap().0;
    assert_eq!(br[3], 184.0, "cross-axis height clamped to boundary height - 16: {br:?}");
    assert!(br[1] >= 38.0 && br[1] + br[3] <= 222.0, "inside boundary vertical margins: {br:?}");

    // Degenerate tiny viewport (10x10) never panics and stays finite.
    let mut tiny = Runtime::new((), wide_view, (10.0, 10.0), Env::new(true, 1.0));
    tiny.frame(0.0);
    let tr = tiny.presented("wide").unwrap().0;
    assert!(tr.iter().all(|v| v.is_finite()), "tiny viewport stays finite: {tr:?}");
}

#[test]
fn anchored_margin_default_matches_explicit_eight() {
    struct MarginState {
        margin: Option<f32>,
    }
    fn margin_view(s: &MarginState, _: &mut Cx<MarginState>) -> El {
        let rows = col().key("rows").children((0..30).map(|i| el().key(format!("r{i}")).w(100.0).h(20.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let mut menu = col().key("menu").min_w(500.0).child(list)
            .anchored_fit("target", Side::Bottom, Align::Start, 4.0);
        if let Some(m) = s.margin {
            menu = menu.anchored_margin(m);
        }
        col().size(300.0, 240.0)
            .child(el().key("target").absolute(0.0, 0.0).size(40.0, 0.0))
            .child(menu)
    }

    let mut unset = Runtime::new(MarginState { margin: None }, margin_view, (300.0, 240.0), Env::new(true, 1.0));
    unset.frame(0.0);
    let mut explicit = Runtime::new(MarginState { margin: Some(8.0) }, margin_view, (300.0, 240.0), Env::new(true, 1.0));
    explicit.frame(0.0);

    let r_unset = unset.presented("menu").unwrap().0;
    let r_explicit = explicit.presented("menu").unwrap().0;
    assert_eq!(r_unset, r_explicit, "unset anchored_margin must equal explicit 8.0");
    // Pushed to x=8, y=8; cross width = 300 - 16 = 284; main height room = 240 - 8 - 4 = 228 -> 227.
    assert_eq!(r_unset, [8.0, 8.0, 284.0, 227.0]);
}

#[test]
fn anchored_margin_zero_keeps_overlay_at_anchor_near_window_edge() {
    struct EdgeCase {
        anchor: [f32; 4],
        side: Side,
        align: Align,
        gap: f32,
        expected_default: [f32; 4],
        expected_zero: [f32; 4],
    }
    let cases = [
        // Top-edge anchor (layer surface below a top panel), gap < 8: default pushes y to 8.0, margin 0 stays at y = 4.0.
        EdgeCase {
            anchor: [20.0, 0.0, 80.0, 0.0],
            side: Side::Bottom,
            align: Align::Start,
            gap: 4.0,
            expected_default: [20.0, 8.0, 100.0, 60.0],
            expected_zero: [20.0, 4.0, 100.0, 60.0],
        },
        // Flush top-left edge with gap = 0.0: margin 0 sits right at (0.0, 0.0).
        EdgeCase {
            anchor: [0.0, 0.0, 80.0, 0.0],
            side: Side::Bottom,
            align: Align::Start,
            gap: 0.0,
            expected_default: [8.0, 8.0, 100.0, 60.0],
            expected_zero: [0.0, 0.0, 100.0, 60.0],
        },
        // Left-edge anchor (layer surface beside a left panel), gap = 3.0: default pushes x to 8.0, margin 0 stays at x = 3.0.
        EdgeCase {
            anchor: [0.0, 20.0, 0.0, 40.0],
            side: Side::Right,
            align: Align::Start,
            gap: 3.0,
            expected_default: [8.0, 20.0, 100.0, 60.0],
            expected_zero: [3.0, 20.0, 100.0, 60.0],
        },
        // Bottom-edge anchor, opening Top with gap = 2.0 and align End near right edge (x = 400).
        EdgeCase {
            anchor: [320.0, 300.0, 80.0, 0.0],
            side: Side::Top,
            align: Align::End,
            gap: 2.0,
            expected_default: [292.0, 238.0, 100.0, 60.0],
            expected_zero: [300.0, 238.0, 100.0, 60.0],
        },
        // Right-edge anchor, opening Left with gap = 0.0 and align End near bottom edge (y = 300).
        EdgeCase {
            anchor: [400.0, 260.0, 0.0, 40.0],
            side: Side::Left,
            align: Align::End,
            gap: 0.0,
            expected_default: [300.0, 232.0, 100.0, 60.0],
            expected_zero: [300.0, 240.0, 100.0, 60.0],
        },
    ];

    for (idx, c) in cases.iter().enumerate() {
        struct S {
            anchor: [f32; 4],
            side: Side,
            align: Align,
            gap: f32,
            zero: bool,
        }
        fn edge_view(s: &S, _: &mut Cx<S>) -> El {
            let mut m = col().key("menu").size(100.0, 60.0)
                .anchored_fit("target", s.side, s.align, s.gap);
            if s.zero {
                m = m.anchored_margin(0.0);
            }
            col().size(400.0, 300.0)
                .child(el().key("target").absolute(s.anchor[0], s.anchor[1]).size(s.anchor[2], s.anchor[3]))
                .child(m)
        }

        let mut rt_def = Runtime::new(
            S { anchor: c.anchor, side: c.side, align: c.align, gap: c.gap, zero: false },
            edge_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_def.frame(0.0);
        assert_eq!(rt_def.presented("menu").unwrap().0, c.expected_default, "case {idx} default margin");

        let mut rt_zero = Runtime::new(
            S { anchor: c.anchor, side: c.side, align: c.align, gap: c.gap, zero: true },
            edge_view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt_zero.frame(0.0);
        assert_eq!(rt_zero.presented("menu").unwrap().0, c.expected_zero, "case {idx} zero margin");
    }
}

#[test]
fn anchored_margin_zero_and_custom_apply_to_flip_fit_bounds_and_boundary() {
    use std::cell::Cell;

    // 1. Flip threshold: trigger at y=170..190 in 300pt window, 100pt popup, gap=4 -> bottom edge 294.
    // Default (8pt, bottom_max=292) flips Top; margin 0 (bottom_max=300) stays Bottom.
    // Trigger at y=160..180 -> bottom edge 284: default (292) stays Bottom; margin 20 (bottom_max=280) flips Top.
    for (top, margin, expected_side, expected_y) in [
        (170.0, 8.0, Side::Top, 66.0),
        (170.0, 0.0, Side::Bottom, 194.0),
        (160.0, 8.0, Side::Bottom, 184.0),
        (160.0, 20.0, Side::Top, 56.0),
    ] {
        struct FlipS {
            top: f32,
            margin: f32,
            seen: Cell<Option<(Side, Align)>>,
        }
        fn flip_view(s: &FlipS, cx: &mut Cx<FlipS>) -> El {
            s.seen.set(cx.anchor_placement("pop"));
            col().size(400.0, 300.0)
                .child(el().key("t").absolute(40.0, s.top).size(60.0, 20.0))
                .child(
                    col().key("pop").size(100.0, 100.0)
                        .anchored_fit("t", Side::Bottom, Align::Start, 4.0)
                        .anchored_margin(s.margin),
                )
        }
        let mut rt = Runtime::new(FlipS { top, margin, seen: Cell::new(None) }, flip_view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.state.seen.get(), Some((expected_side, Align::Start)), "top={top} margin={margin}");
        assert_eq!(rt.presented("pop").unwrap().0[1], expected_y, "top={top} margin={margin}");
    }

    // 2. Main-axis and cross-axis fit clamps with 0.0 and 16.0 (vertical & horizontal).
    struct FitS {
        margin: f32,
    }
    fn fit_view(s: &FitS, _: &mut Cx<FitS>) -> El {
        let v_rows = col().key("vr").children((0..30).map(|i| el().key(format!("vr{i}")).w(100.0).h(20.0)));
        let v_list = col().key("vs").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(v_rows);
        let v_menu = col().key("v-menu").min_w(500.0).child(v_list)
            .anchored_fit("vt", Side::Bottom, Align::Start, 4.0)
            .anchored_margin(s.margin);

        let h_rows = col().key("hr").children((0..30).map(|i| el().key(format!("hr{i}")).w(100.0).h(20.0)));
        let h_list = col().key("hs").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(h_rows);
        let h_menu = col().key("h-menu").min_w(500.0).child(h_list)
            .anchored_fit("ht", Side::Right, Align::Start, 4.0)
            .anchored_margin(s.margin);

        col().size(400.0, 300.0)
            .child(el().key("vt").absolute(0.0, 0.0).size(40.0, 0.0))
            .child(el().key("ht").absolute(0.0, 0.0).size(0.0, 40.0))
            .child(v_menu)
            .child(h_menu)
    }

    let mut rt0 = Runtime::new(FitS { margin: 0.0 }, fit_view, (400.0, 300.0), Env::new(true, 1.0));
    rt0.frame(0.0);
    // Vertical: x=0, y=4, cross w=400, main h room = 300 - 0 - 4 = 296 -> 295.
    assert_eq!(rt0.presented("v-menu").unwrap().0, [0.0, 4.0, 400.0, 295.0]);
    // Horizontal: x=4, y=0, main w room = 400 - 0 - 4 = 396 -> 395, cross h=300.
    assert_eq!(rt0.presented("h-menu").unwrap().0, [4.0, 0.0, 395.0, 300.0]);

    let mut rt16 = Runtime::new(FitS { margin: 16.0 }, fit_view, (400.0, 300.0), Env::new(true, 1.0));
    rt16.frame(0.0);
    // Vertical: x=16, y=16 (gap 4 pushed inside margin 16), cross w=400-32=368, main h room = 300 - 16 - 4 = 280 -> 279.
    assert_eq!(rt16.presented("v-menu").unwrap().0, [16.0, 16.0, 368.0, 279.0]);
    // Horizontal: x=16, y=16, main w room = 400 - 16 - 4 = 380 -> 379, cross h=300-32=268.
    assert_eq!(rt16.presented("h-menu").unwrap().0, [16.0, 16.0, 379.0, 268.0]);

    // 3. Interaction with El::anchored_in boundary (in either builder call order).
    fn bounded_view(_: &(), _: &mut Cx<()>) -> El {
        let pane = col().key("pane").absolute(50.0, 40.0).size(300.0, 200.0)
            .child(el().key("bt").absolute(0.0, 0.0).size(40.0, 0.0));
        let m_zero = col().key("b-zero").min_w(400.0).h(40.0)
            .anchored_fit("bt", Side::Bottom, Align::Start, 2.0)
            .anchored_in("pane")
            .anchored_margin(0.0);
        let m_sixteen = col().key("b-16").min_w(400.0).h(40.0)
            .anchored_fit("bt", Side::Bottom, Align::Start, 2.0)
            .anchored_margin(16.0)
            .anchored_in("pane");
        col().size(600.0, 400.0).child(pane).child(m_zero).child(m_sixteen)
    }
    let mut rtb = Runtime::new((), bounded_view, (600.0, 400.0), Env::new(true, 1.0));
    rtb.frame(0.0);
    assert_eq!(rtb.presented("b-zero").unwrap().0, [50.0, 42.0, 300.0, 40.0]);
    assert_eq!(rtb.presented("b-16").unwrap().0, [66.0, 56.0, 268.0, 40.0]);
}

#[test]
fn anchored_margin_sanitizes_negative_non_finite_and_extreme_values() {
    struct SanS {
        margin: f32,
    }
    fn san_view(s: &SanS, _: &mut Cx<SanS>) -> El {
        col().size(300.0, 200.0)
            .child(el().key("t").absolute(0.0, 0.0).size(40.0, 0.0))
            .child(
                col().key("m").min_w(400.0).h(40.0)
                    .anchored_fit("t", Side::Bottom, Align::Start, 2.0)
                    .anchored_margin(s.margin),
            )
    }

    // Negative and -0.0 clamp to canonical +0.0.
    for neg in [-4.0, -0.0, -100.0] {
        let mut rt = Runtime::new(SanS { margin: neg }, san_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.presented("m").unwrap().0, [0.0, 2.0, 300.0, 40.0], "margin={neg}");
        let node = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("m")).unwrap();
        let stored = node.above.as_ref().unwrap().margin;
        assert_eq!(stored.to_bits(), 0.0f32.to_bits(), "margin={neg} normalizes to +0.0");
    }

    // Non-finite inputs fall back to default 8.0.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut rt = Runtime::new(SanS { margin: bad }, san_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.presented("m").unwrap().0, [8.0, 8.0, 284.0, 40.0], "margin={bad}");
        let node = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("m")).unwrap();
        assert_eq!(node.above.as_ref().unwrap().margin, 8.0, "margin={bad} stored as 8.0");
    }

    // Extreme finite margins stay finite without panic.
    for huge in [1000.0, f32::MAX] {
        let mut rt = Runtime::new(SanS { margin: huge }, san_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let r = rt.presented("m").unwrap().0;
        assert!(r.iter().all(|v| v.is_finite()), "huge margin={huge} must stay finite: {r:?}");
    }

    // Defensive read-side sanitization for a manually constructed Anchor with non-finite/negative margin.
    let mut raw = crate::el::Anchor {
        key: String::new(),
        rect: None,
        side: Side::Bottom,
        align: Align::Start,
        gap: 2.0,
        margin: f32::NAN,
        fit: true,
        unscaled: false,
        round: false,
        backdrop: false,
        flip: true,
        flip_align: true,
        shift: true,
    };
    let (x, y, _, _) = anchor::anchor_position(&raw, [0.0, 0.0, 40.0, 0.0], (100.0, 40.0), [0.0, 0.0, 300.0, 200.0]);
    assert_eq!((x, y), (8.0, 8.0));
    raw.margin = -12.0;
    let (x, y, _, _) = anchor::anchor_position(&raw, [0.0, 0.0, 40.0, 0.0], (100.0, 40.0), [0.0, 0.0, 300.0, 200.0]);
    assert_eq!((x, y), (0.0, 2.0));
}

#[test]
fn anchored_margin_builder_edges_and_abi_invariants() {
    // ABI invariants: El stays 160 bytes, Node stays <= 104 bytes, Tx <= 400, Anchor stays 64 bytes.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
    assert_eq!(std::mem::size_of::<crate::el::Anchor>(), 64);

    // Unanchored element: no-op, does not allocate ElCold.
    let plain = el().anchored_margin(0.0);
    assert!(plain.cold.get().is_none(), "anchored_margin on unanchored El must not allocate ElCold");

    // Dynamic update invalidates layout/paint cleanly, and last setter wins.
    fn dyn_view(margin: &f32, _: &mut Cx<f32>) -> El {
        col().size(400.0, 300.0)
            .child(el().key("t").absolute(0.0, 0.0).size(40.0, 0.0))
            .child(
                col().key("m").size(100.0, 40.0)
                    .anchored_fit("t", Side::Bottom, Align::Start, 2.0)
                    .anchored_margin(24.0)
                    .anchored_margin(*margin),
            )
    }
    let mut rt = Runtime::new(0.0, dyn_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.presented("m").unwrap().0, [0.0, 2.0, 100.0, 40.0]);
    rt.state = 12.0;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.presented("m").unwrap().0, [12.0, 12.0, 100.0, 40.0]);

    // Margin stays in window points under anchor zoom.
    fn zoomed_view(_: &(), _: &mut Cx<()>) -> El {
        let page = col().size(400.0, 300.0).scale(2.0).origin(0.0, 0.0)
            .child(el().key("t").absolute(0.0, 0.0).size(20.0, 0.0));
        let pop = col().key("m").size(50.0, 20.0)
            .anchored_fit("t", Side::Bottom, Align::Start, 2.0)
            .anchored_margin(0.0);
        col().size(400.0, 300.0).child(page).child(pop)
    }
    let mut rtz = Runtime::new((), zoomed_view, (400.0, 300.0), Env::new(true, 1.0));
    rtz.frame(0.0);
    // Gap zooms 2 * 2.0 = 4.0 (< default 8.0 margin), margin 0 keeps overlay at (0.0, 4.0) with drawn size 100x40.
    assert_eq!(rtz.presented("m").unwrap().0, [0.0, 4.0, 100.0, 40.0]);
}

#[test]
fn anchored_fit_clamps_to_safe_area_keyboard_inset_visible_viewport_and_zoom() {
    fn fit_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col().key("rows").children((0..40).map(|i| el().key(format!("r{i}")).w(100.0).h(20.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let menu = col()
            .key("menu")
            .w(100.0)
            .child(list)
            .anchored_fit("target", Side::Bottom, Align::Start, 4.0);
        col()
            .size(390.0, 844.0)
            .child(el().key("target").absolute(20.0, 100.0).size(80.0, 24.0))
            .child(menu)
    }

    let mut rt = Runtime::new((), fit_view, (390.0, 844.0), Env::new(true, 1.0));
    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.set_keyboard_inset(336.0);
    rt.frame(0.0);
    // Usable vertical span: [59, 508] (effective_bottom = max(34, 336) = 336).
    // Below trigger (y=124, gap=4, margin=8): room = (508 - 8) - 128 = 372 -> fitted height = 371.
    let r = rt.presented("menu").unwrap().0;
    assert_eq!((r[1], r[3]), (128.0, 371.0));

    // Updating visible_viewport relayouts anchored_fit even when the view never read window_size.
    // Visible span [80, 400] -> bottom_max = 392, room below = 392 - 128 = 264 -> fitted height = 263.
    rt.set_visible_viewport(Some([0.0, 80.0, 390.0, 320.0]));
    rt.frame(1.0 / 60.0);
    let r = rt.presented("menu").unwrap().0;
    assert_eq!((r[1], r[3]), (128.0, 263.0));

    // Clearing explicit override and setting visual_viewport_y directly also relayouts anchored_fit.
    // Band [70, 440] -> bottom_max = 432, room below = 432 - 128 = 304 -> fitted height = 303.
    rt.set_visible_viewport(None);
    rt.core_mut().set_visual_viewport_y(Some((70.0, 440.0)));
    rt.frame(2.0 / 60.0);
    let r = rt.presented("menu").unwrap().0;
    assert_eq!((r[1], r[3]), (128.0, 303.0));

    // Cx::zoom(2.0) divides safe_area and keyboard_inset once into view points.
    fn zoomed_fit_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(2.0);
        let rows = col().key("rows").children((0..40).map(|i| el().key(format!("r{i}")).w(100.0).h(20.0)));
        let list = col().key("scroll").shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
        let menu = col()
            .key("menu")
            .w(100.0)
            .child(list)
            .anchored_fit("target", Side::Bottom, Align::Start, 4.0);
        col()
            .w_full()
            .h_full()
            .child(el().key("target").absolute(20.0, 40.0).size(60.0, 20.0))
            .child(menu)
    }
    let mut rtz = Runtime::new((), zoomed_fit_view, (600.0, 800.0), Env::new(true, 1.0));
    rtz.set_safe_area([48.0, 0.0, 32.0, 0.0]);
    rtz.set_keyboard_inset(300.0);
    rtz.frame(0.0);
    // View viewport: 300x400; inset bounds: [0, 24, 300, 250] (bottom_max = 242).
    // Room below trigger (y=60, gap=4): 242 - 64 = 178 -> fitted height = 177.
    let rz = rtz.presented("menu").unwrap().0;
    assert_eq!((rz[1], rz[3]), (64.0, 177.0));
}
