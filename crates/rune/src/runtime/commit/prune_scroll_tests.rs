//! Regression tests verifying scroll state is pruned and mid-commit layout/sticky reads stop
//! applying stale offsets when a retained keyed element drops its scroll modifier.

use std::cell::Cell;

use super::*;
use crate::runtime::ElementInfo;
use crate::{Cx, El, Env, ScrollSpec, col, el};

const DT: f64 = 1.0 / 60.0;

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn node_idx<S>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..4 {
        rt.frame(DT);
    }
}

fn scroll_to<S: 'static>(rt: &mut Runtime<S>, key: &'static str, x: f32, y: f32) {
    rt.update(move |_, tx| tx.scroll_to_instant(key, x, y));
    settle(rt);
}

#[test]
fn dropping_vertical_scroll_prunes_state_and_resets_same_commit() {
    struct S {
        scrollable: bool,
        action_layout: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.action_layout.set(cx.window_layout("action"));
        let mut panel = col()
            .key("panel")
            .size(200.0, 100.0)
            .child(el().key("action").size(160.0, 30.0).focusable(true))
            .child(el().key("spacer").size(160.0, 400.0));
        if s.scrollable {
            panel = panel.scroll(ScrollSpec { stick_bottom: false });
        }
        col().key("root").size(300.0, 200.0).child(panel)
    }

    let mut rt = Runtime::new(
        S { scrollable: true, action_layout: Cell::new(None) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    rt.update(|_, tx| tx.focus("action", false));
    settle(&mut rt);
    scroll_to(&mut rt, "panel", 0.0, 180.0);

    let panel_id = rt.tree.nodes[node_idx(&rt, "panel")].id;
    assert_eq!(rt.scroll.scrolls[&panel_id].offset, 180.0);
    assert_eq!(rt.state.action_layout.get(), Some([0.0, -180.0, 160.0, 30.0]));
    let before = find(&rt, "action");
    assert_eq!(before.scrolled, [0.0, 180.0]);
    assert_eq!(before.rect, [0.0, -180.0, 160.0, 30.0]);
    assert_eq!(rt.focused_key().as_deref(), Some("action"));

    rt.state.scrollable = false;
    rt.commit(&Tx::default());

    assert_eq!(rt.tree.nodes[node_idx(&rt, "panel")].id, panel_id, "keyed node keeps identity");
    assert!(
        !rt.scroll.scrolls.contains_key(&panel_id),
        "scroll state must be pruned on the commit that drops .scroll(..)",
    );
    assert_eq!(
        rt.state.action_layout.get(),
        Some([0.0, 0.0, 160.0, 30.0]),
        "Cx::window_layout must drop the stale scroll offset on the same commit",
    );
    assert_eq!(find(&rt, "action").scrolled, [0.0, 0.0]);
    assert_eq!(rt.focused_key().as_deref(), Some("action"), "child focus stays intact");

    rt.frame(DT);
    assert!(!rt.scroll.scrolls.contains_key(&panel_id));
    assert_eq!(rt.state.action_layout.get(), Some([0.0, 0.0, 160.0, 30.0]));
    let after = find(&rt, "action");
    assert_eq!(after.scrolled, [0.0, 0.0]);
    assert_eq!(after.rect, [0.0, 0.0, 160.0, 30.0]);
    assert_eq!(rt.focused_key().as_deref(), Some("action"));

    rt.state.scrollable = true;
    rt.commit(&Tx::default());
    assert_eq!(rt.tree.nodes[node_idx(&rt, "panel")].id, panel_id);
    assert_eq!(rt.scroll.scrolls[&panel_id].offset, 0.0, "re-enabled scroll starts at 0");
    rt.frame(DT);
    let resumed = find(&rt, "action");
    assert_eq!(resumed.scrolled, [0.0, 0.0]);
    assert_eq!(resumed.rect, [0.0, 0.0, 160.0, 30.0]);
}

#[test]
fn dropping_inner_scroll_keeps_outer_offset_and_updates_sticky() {
    struct S {
        inner_scrollable: bool,
        action_layout: Cell<Option<[f32; 4]>>,
        sticky_layout: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.action_layout.set(cx.window_layout("action"));
        s.sticky_layout.set(cx.window_layout("sticky-hdr"));
        let mut panel = col()
            .key("panel")
            .w_full()
            .h(300.0)
            .child(el().key("action").size(120.0, 20.0))
            .child(el().key("sticky-hdr").w_full().h(20.0).sticky_top(0.0))
            .child(el().key("spacer").w_full().h(560.0));
        if s.inner_scrollable {
            panel = panel.scroll(ScrollSpec { stick_bottom: false });
        }
        let outer = col()
            .key("outer")
            .size(240.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(panel);
        col().key("root").size(300.0, 200.0).child(outer)
    }

    let mut rt = Runtime::new(
        S {
            inner_scrollable: true,
            action_layout: Cell::new(None),
            sticky_layout: Cell::new(None),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    scroll_to(&mut rt, "outer", 0.0, 50.0);
    scroll_to(&mut rt, "panel", 0.0, 192.0);

    let outer_id = rt.tree.nodes[node_idx(&rt, "outer")].id;
    let panel_id = rt.tree.nodes[node_idx(&rt, "panel")].id;
    assert_eq!(rt.scroll.scrolls[&outer_id].offset, 50.0);
    assert_eq!(rt.scroll.scrolls[&panel_id].offset, 192.0);
    assert_eq!(find(&rt, "action").scrolled, [0.0, 242.0]);
    assert_eq!(rt.state.action_layout.get().map(|r| r[1]), Some(-242.0));

    rt.state.inner_scrollable = false;
    rt.commit(&Tx::default());

    assert!(rt.scroll.scrolls.contains_key(&outer_id), "outer scroll state stays intact");
    assert_eq!(rt.scroll.scrolls[&outer_id].offset, 50.0);
    assert!(!rt.scroll.scrolls.contains_key(&panel_id), "inner scroll state is pruned");
    assert_eq!(find(&rt, "action").scrolled, [0.0, 50.0]);
    assert_eq!(rt.state.action_layout.get().map(|r| r[1]), Some(-50.0));
    assert_eq!(
        rt.state.sticky_layout.get().map(|r| r[1]),
        Some(0.0),
        "sticky child must resolve against outer viewport only on the same commit",
    );

    rt.frame(DT);
    let after_action = find(&rt, "action");
    assert_eq!(after_action.scrolled, [0.0, 50.0]);
    assert_eq!(after_action.rect[1], -50.0);
    assert_eq!(find(&rt, "sticky-hdr").rect[1], 0.0);
}

#[test]
fn dropping_horizontal_and_xy_scroll_prunes_state_and_resets() {
    struct S {
        scrollable: bool,
        two_axis: bool,
        action_layout: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.action_layout.set(cx.window_layout("action"));
        let mut panel = col()
            .key("panel")
            .size(160.0, 100.0)
            .items_start()
            .child(el().key("action").size(600.0, 400.0));
        if s.scrollable {
            panel = if s.two_axis { panel.scroll_xy() } else { panel.scroll_x() };
        }
        col().key("root").size(300.0, 200.0).child(panel)
    }

    for (two_axis, target_y) in [(false, 0.0_f32), (true, 110.0_f32)] {
        let mut rt = Runtime::new(
            S { scrollable: true, two_axis, action_layout: Cell::new(None) },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        settle(&mut rt);

        scroll_to(&mut rt, "panel", 140.0, target_y);
        let panel_id = rt.tree.nodes[node_idx(&rt, "panel")].id;
        assert_eq!(find(&rt, "action").scrolled, [140.0, target_y], "two_axis={two_axis}");
        assert_eq!(
            rt.state.action_layout.get(),
            Some([-140.0, -target_y, 600.0, 400.0]),
            "two_axis={two_axis}",
        );

        rt.state.scrollable = false;
        rt.commit(&Tx::default());
        assert!(!rt.scroll.scrolls.contains_key(&panel_id), "two_axis={two_axis}");
        assert_eq!(find(&rt, "action").scrolled, [0.0, 0.0], "two_axis={two_axis}");
        assert_eq!(
            rt.state.action_layout.get(),
            Some([0.0, 0.0, 600.0, 400.0]),
            "two_axis={two_axis}",
        );

        rt.frame(DT);
        let after = find(&rt, "action");
        assert_eq!(after.scrolled, [0.0, 0.0], "two_axis={two_axis}");
        assert_eq!(after.rect, [0.0, 0.0, 600.0, 400.0], "two_axis={two_axis}");
    }
}

#[test]
fn on_layout_observer_refires_when_ancestor_stops_scrolling() {
    struct S {
        scrollable: bool,
        reported: Vec<[f32; 4]>,
        window_rect: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.window_rect.set(cx.window_layout("action"));
        let mut panel = col()
            .key("panel")
            .size(200.0, 100.0)
            .child(
                el().key("action")
                    .size(120.0, 24.0)
                    .on_layout(|st: &mut S, r| st.reported.push(r)),
            )
            .child(el().key("spacer").size(120.0, 400.0));
        if s.scrollable {
            panel = panel.scroll(ScrollSpec { stick_bottom: false });
        }
        col().key("root").size(300.0, 200.0).child(panel)
    }

    let mut rt = Runtime::new(
        S { scrollable: true, reported: Vec::new(), window_rect: Cell::new(None) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);

    scroll_to(&mut rt, "panel", 0.0, 150.0);
    assert_eq!(rt.state.reported.last().copied(), Some([0.0, -150.0, 120.0, 24.0]));
    let before_count = rt.state.reported.len();

    rt.update(|s, _| s.scrollable = false);
    settle(&mut rt);

    assert!(
        rt.state.reported.len() > before_count,
        "on_layout must re-fire when a scrolled ancestor stops scrolling",
    );
    assert_eq!(rt.state.reported.last().copied(), Some([0.0, 0.0, 120.0, 24.0]));
    assert_eq!(rt.state.window_rect.get(), Some([0.0, 0.0, 120.0, 24.0]));
    assert_eq!(find(&rt, "action").scrolled, [0.0, 0.0]);
}
