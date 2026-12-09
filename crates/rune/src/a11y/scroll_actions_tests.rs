//! Regression tests verifying full `f64` precision and finite/non-negative bounds handling for
//! AccessKit scroll actions (`SetScrollOffset`, vertical/horizontal `ScrollUnit::Item`, and
//! `ScrollUnit::Page`) past `2^24` pt (`16_777_216.0` pt).

use accesskit::{Action as Ak, ActionData, Point, ScrollUnit};

use super::{A11yAct, clamp_scroll_offset};
use crate::el::Tx;
use crate::{Cx, Direction, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

const WIDE_SPAN: f32 = 67_108_864.0; // 2^26 pt, exact in f32

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn ak_scroll_offsets<S: 'static>(rt: &Runtime<S>, key: &str) -> (Option<f64>, Option<f64>) {
    let tree = rt.accessibility_tree();
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"));
    (node.scroll_x(), node.scroll_y())
}

fn xy_runtime() -> Runtime<()> {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(240.0, 200.0).child(
            col()
                .key("board")
                .size(200.0, 160.0)
                .scroll_xy()
                .child(el().size(WIDE_SPAN, WIDE_SPAN).min_w(WIDE_SPAN).min_h(WIDE_SPAN)),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt
}

#[test]
fn clamp_scroll_offset_folds_negative_and_negative_zero_to_positive_zero() {
    assert_eq!(clamp_scroll_offset(-100.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(clamp_scroll_offset(-0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(clamp_scroll_offset(0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(clamp_scroll_offset(20_000_001.25), 20_000_001.25);
    assert_eq!(clamp_scroll_offset(33_554_433.0), 33_554_433.0);
}

#[test]
fn rebased_virtual_list_set_scroll_offset_and_item_scroll_preserve_f64_past_2_pow_24() {
    // 20,000 * 65,536 pt = 1,310,720,000 pt (> 2^30 = 1,073,741,824 pt, where f32 ULP is 128 pt
    // and `offset as f32 + 40.0 == offset as f32` completely stalls item scrolling).
    const ROWS: usize = 20_000;
    const ROW_H: f32 = 65_536.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(240.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        ROWS,
                        ROW_H,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), _| el().w_full().h(ROW_H),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    let targets = [
        16_777_217.0_f64,     // 2^24 + 1 (f32 ULP 2.0)
        20_000_001.0_f64,     // rounds to 20_000_000.0 in f32
        20_000_001.25_f64,    // sub-point past 2^24
        33_554_433.0_f64,     // 2^25 + 1 (f32 ULP 4.0)
        320_000_001.0_f64,    // > 2^28 (f32 ULP 32.0)
        1_073_741_824.0_f64,  // 2^30 (f32 ULP 128.0: +40.0 stalls in f32)
    ];

    for target in targets {
        assert!(rt.accessibility_action(
            "scroll",
            Ak::SetScrollOffset,
            Some(ActionData::SetScrollOffset(Point { x: 0.0, y: target })),
        ));
        settle(&mut rt);
        assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, target)), "SetScrollOffset({target})");
        assert_eq!(ak_scroll_offsets(&rt, "scroll").1, Some(target), "AccessKit scroll_y at {target}");
    }

    let item = || Some(ActionData::ScrollUnit(ScrollUnit::Item));
    for base in [20_000_001.0_f64, 33_554_433.0_f64, 1_073_741_824.0_f64] {
        assert!(rt.accessibility_action(
            "scroll",
            Ak::SetScrollOffset,
            Some(ActionData::SetScrollOffset(Point { x: 0.0, y: base })),
        ));
        settle(&mut rt);

        assert!(rt.accessibility_action("scroll", Ak::ScrollDown, item()));
        settle(&mut rt);
        assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, base + 40.0)), "ScrollDown Item from {base}");

        assert!(rt.accessibility_action("scroll", Ak::ScrollUp, item()));
        settle(&mut rt);
        assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, base)), "ScrollUp Item back to {base}");
    }

    // Page scroll past 2^25 preserves exact f64 precision (120 * 0.9 = 108 pt).
    let page_base = 33_554_433.0_f64;
    assert!(rt.accessibility_action(
        "scroll",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: 0.0, y: page_base })),
    ));
    settle(&mut rt);
    assert!(rt.accessibility_action("scroll", Ak::ScrollDown, Some(ActionData::ScrollUnit(ScrollUnit::Page))));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, page_base + 108.0)));
    assert!(rt.accessibility_action("scroll", Ak::ScrollUp, Some(ActionData::ScrollUnit(ScrollUnit::Page))));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroll"), Some((0.0, page_base)));
}

#[test]
fn horizontal_and_xy_scroll_actions_preserve_both_f64_axes_past_2_pow_24() {
    let mut rt = xy_runtime();
    let base_x = 20_000_001.0_f64;
    let base_y = 33_554_433.0_f64;

    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: base_x, y: base_y })),
    ));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y)));
    assert_eq!(ak_scroll_offsets(&rt, "board"), (Some(base_x), Some(base_y)));

    let item = || Some(ActionData::ScrollUnit(ScrollUnit::Item));
    let page = || Some(ActionData::ScrollUnit(ScrollUnit::Page));

    // Horizontal item steps preserve exact f64 X and leave wide f64 Y untruncated.
    assert!(rt.accessibility_action("board", Ak::ScrollRight, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x + 40.0, base_y)));
    assert!(rt.accessibility_action("board", Ak::ScrollLeft, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y)));

    // Horizontal page steps (200 * 0.9 = 180 pt; `None` defaults to Page).
    assert!(rt.accessibility_action("board", Ak::ScrollRight, page()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x + 180.0, base_y)));
    assert!(rt.accessibility_action("board", Ak::ScrollLeft, None));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y)));

    // Vertical item steps preserve exact f64 Y and leave wide f64 X untruncated.
    assert!(rt.accessibility_action("board", Ak::ScrollDown, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y + 40.0)));
    assert!(rt.accessibility_action("board", Ak::ScrollUp, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y)));

    // Vertical page steps (160 * 0.9 = 144 pt) preserve both axes in f64.
    assert!(rt.accessibility_action("board", Ak::ScrollDown, page()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y + 144.0)));
    assert!(rt.accessibility_action("board", Ak::ScrollUp, page()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((base_x, base_y)));
}

#[test]
fn rtl_horizontal_scroll_actions_preserve_f64_past_2_pow_24() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 60.0).child(
            row()
                .key("rtl_x")
                .dir(Direction::Rtl)
                .size(200.0, 60.0)
                .scroll_x()
                .child(el().size(WIDE_SPAN, 60.0).min_w(WIDE_SPAN)),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);

    let base_x = 33_554_433.0_f64;
    assert!(rt.accessibility_action(
        "rtl_x",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: base_x, y: 0.0 })),
    ));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("rtl_x"), Some((base_x, 0.0)));

    let item = || Some(ActionData::ScrollUnit(ScrollUnit::Item));
    let page = || Some(ActionData::ScrollUnit(ScrollUnit::Page));

    // In RTL, ScrollLeft increases offset toward content on the left; ScrollRight decreases it.
    assert!(rt.accessibility_action("rtl_x", Ak::ScrollLeft, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("rtl_x"), Some((base_x + 40.0, 0.0)));
    assert!(rt.accessibility_action("rtl_x", Ak::ScrollRight, item()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("rtl_x"), Some((base_x, 0.0)));

    assert!(rt.accessibility_action("rtl_x", Ak::ScrollLeft, page()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("rtl_x"), Some((base_x + 180.0, 0.0)));
    assert!(rt.accessibility_action("rtl_x", Ak::ScrollRight, page()));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("rtl_x"), Some((base_x, 0.0)));
}

#[test]
fn set_scroll_offset_rejects_non_finite_and_clamps_negative_offsets() {
    let mut rt = xy_runtime();
    let start = (20_000_001.0_f64, 33_554_433.0_f64);
    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: start.0, y: start.1 })),
    ));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some(start));

    let bad_points = [
        Point { x: f64::NAN, y: 0.0 },
        Point { x: 0.0, y: f64::NAN },
        Point { x: f64::NAN, y: f64::NAN },
        Point { x: f64::INFINITY, y: 100.0 },
        Point { x: f64::NEG_INFINITY, y: 100.0 },
        Point { x: 100.0, y: f64::INFINITY },
        Point { x: 100.0, y: f64::NEG_INFINITY },
    ];
    for p in bad_points {
        assert!(
            !rt.accessibility_action("board", Ak::SetScrollOffset, Some(ActionData::SetScrollOffset(p))),
            "non-finite SetScrollOffset({p:?}) must be rejected"
        );
    }
    assert!(!rt.accessibility_action("board", Ak::SetScrollOffset, None));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some(start));

    // Direct `run_a11y` execution also rejects non-finite `A11yAct::ScrollTo`.
    {
        let (core, mut app) = rt.split_mut();
        let path = core
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("board"))
            .expect("board node")
            .path
            .clone();
        for p in bad_points {
            assert!(!core.run_a11y(&mut app, path.to_string(), A11yAct::ScrollTo(p.x, p.y), &mut Tx::default()));
        }
    }

    // Negative finite coordinates clamp to +0.0 while keeping the sibling axis exact in f64.
    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: -25.0, y: start.1 })),
    ));
    settle(&mut rt);
    let (x, y) = rt.scroll_offset_f64("board").expect("board offset");
    assert_eq!(x.to_bits(), 0.0_f64.to_bits());
    assert_eq!(y, start.1);

    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: start.0, y: -100.0 })),
    ));
    settle(&mut rt);
    let (x, y) = rt.scroll_offset_f64("board").expect("board offset");
    assert_eq!(x, start.0);
    assert_eq!(y.to_bits(), 0.0_f64.to_bits());

    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: -0.0, y: -0.0 })),
    ));
    settle(&mut rt);
    let (x, y) = rt.scroll_offset_f64("board").expect("board offset");
    assert_eq!((x.to_bits(), y.to_bits()), (0.0_f64.to_bits(), 0.0_f64.to_bits()));

    // Item scrolling past the start edge clamps cleanly to +0.0 without producing negative offsets.
    assert!(rt.accessibility_action(
        "board",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: 10.0, y: 15.0 })),
    ));
    settle(&mut rt);
    let item = || Some(ActionData::ScrollUnit(ScrollUnit::Item));
    assert!(rt.accessibility_action("board", Ak::ScrollLeft, item()));
    settle(&mut rt);
    let (x, y) = rt.scroll_offset_f64("board").expect("board offset");
    assert_eq!((x.to_bits(), y), (0.0_f64.to_bits(), 15.0));
    assert!(rt.accessibility_action("board", Ak::ScrollUp, item()));
    settle(&mut rt);
    let (x, y) = rt.scroll_offset_f64("board").expect("board offset");
    assert_eq!((x.to_bits(), y.to_bits()), (0.0_f64.to_bits(), 0.0_f64.to_bits()));
}
