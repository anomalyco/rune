//! Regression tests verifying full `f64` precision and finite/non-negative bounds handling for
//! AccessKit scroll actions (`SetScrollOffset`, vertical/horizontal `ScrollUnit::Item`, and
//! `ScrollUnit::Page`) past `2^24` pt (`16_777_216.0` pt).

use rune_a11y::{Action as Ak, ActionData, Point, ScrollUnit};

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
            assert!(!core.run_a11y(
                &mut app,
                path.to_string(),
                A11yAct::ScrollTo { x: p.x, y: p.y, set_x: true, set_y: true },
                &mut Tx::default(),
            ));
        }
        assert!(!core.run_a11y(
            &mut app,
            path.to_string(),
            A11yAct::ScrollTo { x: f64::NAN, y: 0.0, set_x: true, set_y: false },
            &mut Tx::default(),
        ));
        assert!(!core.run_a11y(
            &mut app,
            path.to_string(),
            A11yAct::ScrollTo { x: 0.0, y: f64::INFINITY, set_x: false, set_y: true },
            &mut Tx::default(),
        ));
        assert!(!core.run_a11y(
            &mut app,
            path.to_string(),
            A11yAct::ScrollTo { x: 0.0, y: 0.0, set_x: false, set_y: false },
            &mut Tx::default(),
        ));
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

fn multi_viewport_runtime() -> Runtime<()> {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(1200.0, 200.0)
            .child(
                col()
                    .key("pane")
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(200.0, 800.0).min_h(800.0)),
            )
            .child(
                row()
                    .key("strip")
                    .size(200.0, 160.0)
                    .scroll_x()
                    .child(el().size(700.0, 160.0).min_w(700.0)),
            )
            .child(
                col()
                    .key("board")
                    .size(200.0, 160.0)
                    .scroll_xy()
                    .child(el().size(700.0, 800.0).min_w(700.0).min_h(800.0)),
            )
            .child(
                col()
                    .key("fits")
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(100.0, 80.0)),
            )
            .child(
                col()
                    .key("plain")
                    .role("group")
                    .label("Plain")
                    .size(200.0, 160.0)
                    .child(el().size(100.0, 80.0)),
            )
    }
    let mut rt = Runtime::new((), view, (1200.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt
}

#[test]
fn scroll_viewports_expose_scroll_bounds_actions_and_non_scrollable_omits_them() {
    use rune_a11y::Role;

    let rt = multi_viewport_runtime();
    let tree = rt.accessibility_tree();
    let by_key = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
    };

    // Vertical-only viewport: y bounds + vertical scroll actions, no horizontal bounds/actions.
    let pane = by_key("pane");
    assert_eq!(pane.role(), Role::ScrollView);
    assert!(pane.clips_children());
    assert!(pane.bounds().is_some());
    assert_eq!((pane.scroll_y(), pane.scroll_y_min(), pane.scroll_y_max()), (Some(0.0), Some(0.0), Some(640.0)));
    assert_eq!((pane.scroll_x(), pane.scroll_x_min(), pane.scroll_x_max()), (None, None, None));
    assert!(pane.supports_action(Ak::ScrollUp));
    assert!(pane.supports_action(Ak::ScrollDown));
    assert!(pane.supports_action(Ak::SetScrollOffset));
    assert!(!pane.supports_action(Ak::ScrollLeft));
    assert!(!pane.supports_action(Ak::ScrollRight));

    // Horizontal-only viewport: x bounds + horizontal scroll actions, y max is 0.0.
    let strip = by_key("strip");
    assert_eq!(strip.role(), Role::ScrollView);
    assert!(strip.clips_children());
    assert_eq!((strip.scroll_x(), strip.scroll_x_min(), strip.scroll_x_max()), (Some(0.0), Some(0.0), Some(500.0)));
    assert_eq!((strip.scroll_y(), strip.scroll_y_min(), strip.scroll_y_max()), (Some(0.0), Some(0.0), Some(0.0)));
    assert!(strip.supports_action(Ak::ScrollLeft));
    assert!(strip.supports_action(Ak::ScrollRight));
    assert!(strip.supports_action(Ak::SetScrollOffset));

    // Dual-axis viewport: both x and y bounds and all four scroll actions.
    let board = by_key("board");
    assert_eq!(board.role(), Role::ScrollView);
    assert!(board.clips_children());
    assert_eq!((board.scroll_x(), board.scroll_x_min(), board.scroll_x_max()), (Some(0.0), Some(0.0), Some(500.0)));
    assert_eq!((board.scroll_y(), board.scroll_y_min(), board.scroll_y_max()), (Some(0.0), Some(0.0), Some(640.0)));
    for action in [Ak::ScrollUp, Ak::ScrollDown, Ak::ScrollLeft, Ak::ScrollRight, Ak::SetScrollOffset] {
        assert!(board.supports_action(action), "board must support {action:?}");
    }

    // Non-overflowing ScrollView reports zero travel on y and no horizontal scroll range.
    let fits = by_key("fits");
    assert_eq!(fits.role(), Role::ScrollView);
    assert_eq!((fits.scroll_y(), fits.scroll_y_min(), fits.scroll_y_max()), (Some(0.0), Some(0.0), Some(0.0)));
    assert_eq!((fits.scroll_x(), fits.scroll_x_min(), fits.scroll_x_max()), (None, None, None));

    // Non-scrollable group omits scroll ranges and every scroll action.
    let plain = by_key("plain");
    assert_eq!(plain.role(), Role::Group);
    assert_eq!((plain.scroll_x(), plain.scroll_x_min(), plain.scroll_x_max()), (None, None, None));
    assert_eq!((plain.scroll_y(), plain.scroll_y_min(), plain.scroll_y_max()), (None, None, None));
    for action in [Ak::ScrollUp, Ak::ScrollDown, Ak::ScrollLeft, Ak::ScrollRight, Ak::SetScrollOffset] {
        assert!(!plain.supports_action(action), "plain group must not support {action:?}");
    }
}

#[test]
fn runtime_a11y_scroll_actions_and_set_scroll_offset_clamp_and_emit_deltas() {
    use rune_a11y::{ActionRequest, TreeId};

    let mut rt = multi_viewport_runtime();
    rt.a11y_activate("Scroll");
    let initial = rt.a11y_update().expect("initial AccessKit tree");
    let id_of = |key: &str| {
        initial
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
    };
    let pane_id = id_of("pane");
    let strip_id = id_of("strip");
    let board_id = id_of("board");
    let plain_id = id_of("plain");

    let req = |target_node, action, data| ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data,
    };

    // Vertical page scroll on pane updates offset and emits an incremental scroll_y delta.
    assert!(rt.a11y_action(&req(pane_id, Ak::ScrollDown, Some(ActionData::ScrollUnit(ScrollUnit::Page)))));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("pane"), Some((0.0, 144.0)));
    let delta = rt.a11y_update().expect("pane scroll delta");
    assert!(delta.nodes.iter().any(|(id, n)| *id == pane_id && n.scroll_y() == Some(144.0)));

    // Horizontal page then item scroll on strip updates offset and emits scroll_x deltas.
    assert!(rt.a11y_action(&req(strip_id, Ak::ScrollRight, Some(ActionData::ScrollUnit(ScrollUnit::Page)))));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("strip"), Some((180.0, 0.0)));
    let delta = rt.a11y_update().expect("strip page scroll delta");
    assert!(delta.nodes.iter().any(|(id, n)| *id == strip_id && n.scroll_x() == Some(180.0)));

    assert!(rt.a11y_action(&req(strip_id, Ak::ScrollLeft, Some(ActionData::ScrollUnit(ScrollUnit::Item)))));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("strip"), Some((140.0, 0.0)));

    // Unsupported axis (vertical on strip) and non-scrollable plain group are rejected.
    assert!(!rt.a11y_action(&req(strip_id, Ak::ScrollDown, Some(ActionData::ScrollUnit(ScrollUnit::Page)))));
    assert!(!rt.a11y_action(&req(plain_id, Ak::ScrollDown, Some(ActionData::ScrollUnit(ScrollUnit::Page)))));
    assert!(!rt.a11y_action(&req(
        plain_id,
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 50.0 })),
    )));

    // SetScrollOffset beyond content bounds clamps cleanly to (max_x, max_y) and emits a delta.
    assert!(rt.a11y_action(&req(
        board_id,
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: 9_999.0, y: 9_999.0 })),
    )));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((500.0, 640.0)));
    let delta = rt.a11y_update().expect("board clamp delta");
    assert!(delta.nodes.iter().any(|(id, n)| *id == board_id && n.scroll_x() == Some(500.0) && n.scroll_y() == Some(640.0)));
}

#[test]
fn batched_two_axis_scroll_applies_both_axes_in_one_frame() {
    use rune_a11y::{ActionRequest, TreeId};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let mut rt = multi_viewport_runtime();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let mut link = crate::a11y::AccessibilityLink::with_wake(Arc::new(move || { wakes_cb.fetch_add(1, Ordering::Relaxed); }));
    link.activate();
    let initial = link.service(&mut rt, "Scroll").expect("initial AccessKit tree");
    let board_id = initial.nodes.iter().find(|(_, n)| n.author_id() == Some("board")).map(|(id, _)| *id).expect("board node");
    let req = |action, data| ActionRequest { action, target_tree: TreeId::ROOT, target_node: board_id, data };
    let item = || Some(ActionData::ScrollUnit(ScrollUnit::Item));
    let page = || Some(ActionData::ScrollUnit(ScrollUnit::Page));

    link.queue_action(req(Ak::SetScrollOffset, Some(ActionData::SetScrollOffset(Point { x: 200.0, y: 300.0 }))));
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((200.0, 300.0)));
    let _ = link.service(&mut rt, "Scroll");

    // Two-axis UIA Scroll enqueues both axes under one lock with a single host wake, and two
    // sequential same-axis Scroll calls in one frame accumulate both increments (not overwrite).
    for (first, second, expected) in [
        (req(Ak::ScrollLeft, item()), req(Ak::ScrollDown, page()), (160.0, 444.0)),
        (req(Ak::ScrollRight, page()), req(Ak::ScrollUp, item()), (340.0, 404.0)),
        (req(Ak::ScrollLeft, item()), req(Ak::ScrollDown, item()), (300.0, 444.0)),
        (req(Ak::ScrollLeft, page()), req(Ak::ScrollUp, page()), (120.0, 300.0)),
        (req(Ak::ScrollRight, item()), req(Ak::ScrollRight, item()), (200.0, 300.0)),
        (req(Ak::ScrollDown, item()), req(Ak::ScrollDown, item()), (200.0, 380.0)),
        (req(Ak::ScrollLeft, item()), req(Ak::ScrollLeft, item()), (120.0, 380.0)),
        (req(Ak::ScrollRight, page()), req(Ak::ScrollRight, page()), (480.0, 380.0)),
    ] {
        let before_wakes = wakes.load(Ordering::Relaxed);
        link.queue_actions([first, second]);
        assert_eq!(wakes.load(Ordering::Relaxed), before_wakes + 1, "scroll batch must wake host once");
        assert!(link.receive_core(rt.core_mut(), "Scroll"));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.scroll_offset_f64("board"), Some(expected));
        let _ = link.service(&mut rt, "Scroll");
    }

    // Two separate sequential Scroll calls before the next frame accumulate both increments.
    link.queue_action(req(Ak::ScrollUp, item()));
    link.queue_action(req(Ak::ScrollUp, item()));
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((480.0, 300.0)));
    let _ = link.service(&mut rt, "Scroll");

    // Incremental Scroll mid-glide starts from the animated target (100, 200), not the drawn offset.
    rt.update(|_, tx| tx.scroll_to("board", 100.0, 200.0));
    assert!(rt.frame(1.0 / 60.0));
    let (mid_x, mid_y) = rt.scroll_offset_f64("board").expect("mid-glide offset");
    assert!(mid_x > 100.0 && mid_y > 200.0, "glide still in flight: ({mid_x}, {mid_y})");
    let _ = link.service(&mut rt, "Scroll");
    link.queue_actions([req(Ak::ScrollRight, item()), req(Ak::ScrollDown, item())]);
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((140.0, 240.0)));

    // Vertical page Scroll mid-glide accumulates from the animated target (not pre-frame offset).
    let _ = link.service(&mut rt, "Scroll");
    rt.update(|_, tx| tx.scroll_to("board", 140.0, 500.0));
    assert!(rt.frame(1.0 / 60.0));
    let (_, mid_y) = rt.scroll_offset_f64("board").expect("mid-glide page up offset");
    assert!(mid_y < 500.0, "vertical glide still in flight: {mid_y}");
    let _ = link.service(&mut rt, "Scroll");
    link.queue_action(req(Ak::ScrollUp, page()));
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((140.0, 356.0)));

    let _ = link.service(&mut rt, "Scroll");
    rt.update(|_, tx| tx.scroll_to("board", 140.0, 100.0));
    assert!(rt.frame(1.0 / 60.0));
    let (_, mid_y) = rt.scroll_offset_f64("board").expect("mid-glide page down offset");
    assert!(mid_y > 100.0, "vertical glide still in flight: {mid_y}");
    let _ = link.service(&mut rt, "Scroll");
    link.queue_actions([req(Ak::ScrollDown, page()), req(Ak::ScrollDown, page())]);
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((140.0, 388.0)));
}

#[test]
fn back_to_back_partial_set_scroll_offset_preserves_untouched_axis() {
    use rune_a11y::{ActionRequest, TreeId};

    let mut rt = multi_viewport_runtime();
    let mut link = crate::a11y::AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Scroll").expect("initial AccessKit tree");
    let id_of = |key: &str| initial.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(id, _)| *id).unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"));
    let (pane_id, strip_id, board_id, fits_id, plain_id) = (id_of("pane"), id_of("strip"), id_of("board"), id_of("fits"), id_of("plain"));

    // Seed board at (50.0, 100.0) and publish the snapshot.
    link.queue_action(ActionRequest { action: Ak::SetScrollOffset, target_tree: TreeId::ROOT, target_node: board_id, data: Some(ActionData::SetScrollOffset(Point { x: 50.0, y: 100.0 })) });
    let _ = link.service(&mut rt, "Scroll");
    settle(&mut rt);
    let _ = link.service(&mut rt, "Scroll");
    assert_eq!(rt.scroll_offset_f64("board"), Some((50.0, 100.0)));

    // Simulate Windows UIA SetScrollPercent(50, -1) followed by SetScrollPercent(-1, 50)
    // before the next frame renders: neither partial update may overwrite the sibling axis,
    // and one single frame updates both axes.
    link.queue_partial_scroll_offset(TreeId::ROOT, board_id, Some(250.0), None);
    link.queue_partial_scroll_offset(TreeId::ROOT, board_id, None, Some(320.0));
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((250.0, 320.0)));
    let _ = link.service(&mut rt, "Scroll");

    // Combine an in-frame vertical page scroll with a horizontal-only SetScrollPercent(-1 on Y):
    // both axes apply in one single frame without clobbering the updated Y offset.
    link.queue_action(ActionRequest { action: Ak::ScrollDown, target_tree: TreeId::ROOT, target_node: board_id, data: Some(ActionData::ScrollUnit(ScrollUnit::Page)) });
    link.queue_partial_scroll_offset(TreeId::ROOT, board_id, Some(100.0), None);
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_offset_f64("board"), Some((100.0, 464.0)));
    let _ = link.service(&mut rt, "Scroll");

    // Unsupported-axis, zero-range, non-scrollable, non-finite, and empty partial updates reject.
    for (target, x, y) in [
        (pane_id, Some(10.0), None),
        (strip_id, None, Some(10.0)),
        (fits_id, None, Some(10.0)),
        (plain_id, Some(10.0), None),
        (board_id, Some(f64::NAN), None),
        (board_id, None, Some(f64::INFINITY)),
        (board_id, None, None),
    ] {
        link.queue_partial_scroll_offset(TreeId::ROOT, target, x, y);
        assert!(!link.receive_core(rt.core_mut(), "Scroll"), "partial scroll offset ({x:?}, {y:?}) on {target:?} must be rejected");
    }
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("board"), Some((100.0, 464.0)));
}

#[test]
fn read_only_scroll_proxy_and_zero_range_scroll_view_do_not_accept_scroll_actions() {
    use rune_a11y::{ActionRequest, Role, TreeId};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(400.0, 200.0)
            .child(
                col()
                    .key("fits")
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(100.0, 80.0)),
            )
            .child(
                col()
                    .key("ro_proxy")
                    .role("group")
                    .label("Read-only scroll proxy")
                    .size(200.0, 160.0)
                    .a11y_scroll_y(25.0, 0.0, 400.0)
                    .child(el().size(100.0, 80.0)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_tree();
    let find = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(id, n)| (*id, n))
            .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
    };

    // Zero-range ScrollView has max == min == 0.0 (no travel).
    let (fits_id, fits) = find("fits");
    assert_eq!(fits.role(), Role::ScrollView);
    assert_eq!((fits.scroll_y(), fits.scroll_y_min(), fits.scroll_y_max()), (Some(0.0), Some(0.0), Some(0.0)));
    assert!(!rt.a11y_action(&ActionRequest {
        action: Ak::ScrollDown,
        target_tree: TreeId::ROOT,
        target_node: fits_id,
        data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
    }));

    // Read-only a11y_scroll_y proxy reports scroll_y bounds without advertising or accepting scroll actions.
    let (ro_id, ro) = find("ro_proxy");
    assert_eq!((ro.scroll_y(), ro.scroll_y_min(), ro.scroll_y_max()), (Some(25.0), Some(0.0), Some(400.0)));
    for action in [Ak::ScrollUp, Ak::ScrollDown, Ak::ScrollLeft, Ak::ScrollRight, Ak::SetScrollOffset] {
        assert!(!ro.supports_action(action), "read-only proxy must not advertise {action:?}");
    }
    assert!(!rt.a11y_action(&ActionRequest {
        action: Ak::ScrollDown,
        target_tree: TreeId::ROOT,
        target_node: ro_id,
        data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
    }));
    assert!(!rt.a11y_action(&ActionRequest {
        action: Ak::SetScrollOffset,
        target_tree: TreeId::ROOT,
        target_node: ro_id,
        data: Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 100.0 })),
    }));
}

#[test]
fn vendored_macos_and_windows_adapters_expose_scroll_actions_and_pattern_with_patch_parity() {
    let macos_roles = include_str!("../../../rune-a11y/src/macos/roles.rs").replace("\r\n", "\n");
    let macos_actions = include_str!("../../../rune-a11y/src/macos/node/actions.rs").replace("\r\n", "\n");
    let macos_text_tests = include_str!("../../../rune-a11y/src/macos/text_tests.rs").replace("\r\n", "\n");
    for needle in [
        "const SCROLL_UP_BY_PAGE_ACTION: &str = \"AXScrollUpByPage\";",
        "const SCROLL_DOWN_BY_PAGE_ACTION: &str = \"AXScrollDownByPage\";",
        "const SCROLL_LEFT_BY_PAGE_ACTION: &str = \"AXScrollLeftByPage\";",
        "const SCROLL_RIGHT_BY_PAGE_ACTION: &str = \"AXScrollRightByPage\";",
        "fn supports_scroll_page_action(",
        "min.is_none_or(f64::is_finite)",
        "max.is_none_or(f64::is_finite)",
    ] {
        assert!(macos_roles.contains(needle), "crates/rune-a11y/src/macos/roles.rs missing `{needle}`");
    }
    assert!(macos_actions.contains("ActionData::ScrollUnit(ScrollUnit::Page)"), "crates/rune-a11y/src/macos/node/actions.rs missing page scroll action");
    assert!(macos_text_tests.contains("scroll_page_actions_reject_single_non_finite_bound"), "crates/rune-a11y/src/macos/text_tests.rs missing non-finite bound test");

    let win_node = include_str!("../../../rune-a11y/src/windows/node.rs").replace("\r\n", "\n");
    let win_table_scroll = include_str!("../../../rune-a11y/src/windows/table_scroll.rs").replace("\r\n", "\n");
    let win_scroll_tests = include_str!("../../../rune-a11y/src/windows/scroll_tests.rs").replace("\r\n", "\n");
    let win_patterns = include_str!("../../../rune-a11y/src/windows/patterns.rs").replace("\r\n", "\n");
    let win_com = include_str!("../../../rune-a11y/src/windows/com.rs").replace("\r\n", "\n");
    let win_context = include_str!("../../../rune-a11y/src/windows/context.rs").replace("\r\n", "\n");
    let win_adapter = include_str!("../../../rune-a11y/src/windows/adapter.rs").replace("\r\n", "\n");
    let win_scroll = format!("{win_node}\n{win_table_scroll}\n{win_scroll_tests}\n{win_patterns}\n{win_com}");
    for needle in [
        "IScrollProvider",
        "UIA_ScrollPatternId",
        "UIA_ScrollHorizontalScrollPercentPropertyId",
        "UIA_ScrollVerticalScrollPercentPropertyId",
        "UIA_ScrollHorizontalViewSizePropertyId",
        "UIA_ScrollVerticalViewSizePropertyId",
        "UIA_ScrollHorizontallyScrollablePropertyId",
        "UIA_ScrollVerticallyScrollablePropertyId",
        "UIA_ScrollPatternNoScroll",
        "fn supports_horizontal_scroll_action(&self) -> bool",
        "fn supports_vertical_scroll_action(&self) -> bool",
        "let scale = view.max(span);",
        "context.submit_actions(tree, requests);",
        "two_axis_scroll_dispatches_single_atomic_batch_via_batch_handler",
        "scroll_view_size_avoids_finite_overflow",
        "set_scroll_percent_partial_handler_leaves_noscroll_axis_untouched",
        "IScrollProviderVtbl",
        "Scroll: unsafe extern \"system\" fn(*mut c_void, ScrollAmount, ScrollAmount) -> HResult,",
        "SetScrollPercent: unsafe extern \"system\" fn(*mut c_void, f64, f64) -> HResult,",
        "pub(crate) static VTBL_SCROLL: IScrollProviderVtbl = IScrollProviderVtbl {",
        "Scroll: scroll_scroll,",
        "SetScrollPercent: scroll_set_scroll_percent,",
        "unsafe extern \"system\" fn scroll_scroll(\n    this: *mut c_void,\n    h: ScrollAmount,\n    v: ScrollAmount,\n) -> HResult {",
        "unsafe extern \"system\" fn scroll_set_scroll_percent(this: *mut c_void, h: f64, v: f64) -> HResult {",
        "pub(crate) fn scroll(\n        &self,\n        horizontal_amount: ScrollAmount,\n        vertical_amount: ScrollAmount,\n    ) -> ComResult<()> {",
        "pub(crate) fn set_scroll_percent(\n        &self,\n        horizontal_percent: f64,\n        vertical_percent: f64,\n    ) -> ComResult<()> {",
    ] {
        assert!(win_scroll.contains(needle), "crates/rune-a11y/src/windows missing `{needle}`");
    }
    for needle in [
        "pub struct PartialScrollOffset",
        "pub(crate) fn submit_actions(&self, tree: RwLockReadGuard<'_, A11yTree>, requests: Vec<ActionRequest>)",
        "fn do_actions(&self, requests: Vec<ActionRequest>)",
    ] {
        assert!(win_context.contains(needle), "crates/rune-a11y/src/windows/context.rs missing `{needle}`");
    }
    for needle in [
        "pub fn with_scroll_offset_handler(",
        "pub fn with_action_batch_handler(",
    ] {
        assert!(win_adapter.contains(needle), "crates/rune-a11y/src/windows/adapter.rs missing `{needle}`");
    }
}
