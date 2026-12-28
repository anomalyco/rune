//! Hit-testing tests for iOS accessibility (`IosTreeState::hit_test` / `IosAdapter::hit_test` and
//! `RuneView`'s UIKit `accessibilityHitTest:withEvent:` wiring).

use std::sync::Arc;

use rune_a11y::{Action, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};

use super::IosTreeState;
use crate::a11y::ios::{IosAdapter, IosFrame};
use crate::{Color, Cx, El, Env, Link, Runtime, ScrollSpec, TouchPhase, Waker, col, el, row, text};

const IOS_ACCESSIBILITY_RS: &str = include_str!("../../platform/ios/accessibility.rs");

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn hit_label<'a>(adapter: &'a IosAdapter, x: f64, y: f64) -> Option<&'a str> {
    let id = adapter.hit_test(x, y)?;
    adapter.element_by_node(id)?.label.as_deref()
}

#[test]
fn overlapping_overlay_button_wins_hit_test_and_matches_touch() {
    fn button(name: &'static str, y: f32, h: f32) -> El {
        el().key(name)
            .role("button")
            .label(name)
            .absolute(40.0, y)
            .w(200.0)
            .h(h)
            .on_press(move |s: &mut &'static str| *s = name)
    }

    fn view(pressed: &&'static str, _: &mut Cx<&'static str>) -> El {
        el().w_full()
            .h_full()
            .child(button("Covered", 300.0, 200.0).fill(Color::srgb(0xffcc88)))
            .child(button("Top", 440.0, 60.0).fill(Color::srgb(0x88ccff)))
            .child(el().absolute(40.0, 200.0).child(text(format!("Pressed: {pressed}"))))
    }

    let mut rt = Runtime::new("nothing", view, (393.0, 852.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Hit test");

    // Reading order keeps Covered before Top; hit test must still return Top at the overlap.
    let labels: Vec<Option<&str>> = adapter.elements().iter().map(|e| e.label.as_deref()).collect();
    assert_eq!(labels, vec![Some("Covered"), Some("Top"), Some("Pressed: nothing")]);

    // Overlap point (140, 470): both touch and accessibility hit test reach "Top".
    assert_eq!(hit_label(&adapter, 140.0, 470.0), Some("Top"));
    rt.touch(1, TouchPhase::Started, 140.0, 470.0, 0.01);
    rt.touch(1, TouchPhase::Ended, 140.0, 470.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, "Top");

    // Exposed upper part of Covered (140, 350): both touch and accessibility hit test reach "Covered".
    assert_eq!(hit_label(&adapter, 140.0, 350.0), Some("Covered"));
    rt.touch(2, TouchPhase::Started, 140.0, 350.0, 0.03);
    rt.touch(2, TouchPhase::Ended, 140.0, 350.0, 0.04);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state, "Covered");

    // Empty background and non-finite coordinates miss.
    assert_eq!(adapter.hit_test(10.0, 10.0), None);
    assert_eq!(adapter.hit_test(f64::NAN, 470.0), None);
    assert_eq!(adapter.hit_test(140.0, f64::INFINITY), None);
}

#[test]
fn tab_bar_over_scroll_list_hits_tab_instead_of_covered_card() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(
                col().key("feed")
                    .role("list")
                    .label("Feed")
                    .w(393.0)
                    .h(852.0)
                    .scroll(ScrollSpec::default())
                    .children((0..12).map(|i| {
                        el().key(format!("card-{i}"))
                            .role("button")
                            .label(format!("Card {i}"))
                            .w(393.0)
                            .h(100.0)
                            .on_press(|_: &mut ()| {})
                    })),
            )
            .child(
                row().key("tabs")
                    .role("tablist")
                    .label("Navigation")
                    .absolute(0.0, 772.0)
                    .w(393.0)
                    .h(80.0)
                    .child(
                        el().key("home")
                            .role("tab")
                            .label("Home")
                            .w(196.0)
                            .h(80.0)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        el().key("explore")
                            .role("tab")
                            .label("Explore")
                            .w(197.0)
                            .h(80.0)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (393.0, 852.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Tabs");

    // Both Feed and Navigation emit semantic groups, while hit_test still returns the leaf tab.
    assert!(adapter.groups().iter().any(|g| g.label == "Feed"));
    assert!(adapter.groups().iter().any(|g| g.label == "Navigation"));
    assert_eq!(hit_label(&adapter, 290.0, 810.0), Some("Explore"));
    assert_eq!(hit_label(&adapter, 90.0, 810.0), Some("Home"));
    // Above the tab bar hits the list card at that point.
    assert_eq!(hit_label(&adapter, 200.0, 150.0), Some("Card 1"));
}

#[test]
fn hit_test_respects_zoom_inline_links_bounds_and_clipped_offscreen_focus() {
    // 1. Zoom scaling: hit test operates in UIKit logical points (zoom-scaled, not window_scale).
    fn zoom_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(1.5);
        el().w_full()
            .h_full()
            .child(
                el().key("under")
                    .role("button")
                    .label("Under")
                    .absolute(20.0, 20.0)
                    .w(100.0)
                    .h(100.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("over")
                    .role("button")
                    .label("Over")
                    .absolute(60.0, 60.0)
                    .w(60.0)
                    .h(60.0)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let mut rt = Runtime::new((), zoom_view, (400.0, 400.0), Env::new(true, 3.0));
    rt.frame(0.0);
    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Zoom");

    // Over sits at view [60..120, 60..120] -> UIKit points [90..180, 90..180].
    assert_eq!(hit_label(&adapter, 120.0, 120.0), Some("Over"));
    // Under's exposed corner at view [20..60, 20..60] -> UIKit points [30..90, 30..90].
    assert_eq!(hit_label(&adapter, 50.0, 50.0), Some("Under"));
    // Half-open right/bottom edge of Over (180, 180) is outside both buttons.
    assert_eq!(adapter.hit_test(180.0, 180.0), None);
    assert!(IosFrame::new(10.0, 20.0, 30.0, 40.0).contains(10.0, 20.0));
    assert!(!IosFrame::new(10.0, 20.0, 30.0, 40.0).contains(40.0, 20.0));
    assert!(!IosFrame::new(10.0, 20.0, 30.0, 40.0).contains(10.0, 60.0));
    assert!(!IosFrame::new(10.0, 20.0, 0.0, 40.0).contains(10.0, 20.0));

    // 2. Inline link inside a paragraph wins over its enclosing paragraph, while prose outside
    //    the link hits the paragraph.
    fn link_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 120.0).child(
            text("Read the guide now.")
                .key("para")
                .role("paragraph")
                .link(Link::new(9..14, "guide"))
                .on_link(|_: &mut (), _, _| {}),
        )
    }
    let mut rt_link = Runtime::new((), link_view, (400.0, 120.0), Env::new(true, 2.0));
    rt_link.frame(0.0);
    let mut link_adapter = IosAdapter::new(noop_waker());
    let _ = link_adapter.sync_immediate(rt_link.core_mut(), "Link");
    let link_el = link_adapter
        .elements()
        .iter()
        .find(|e| e.role == Role::Link)
        .expect("inline link element");
    let link_cx = link_el.frame.x + link_el.frame.width * 0.5;
    let link_cy = link_el.frame.y + link_el.frame.height * 0.5;
    assert_eq!(link_adapter.hit_test(link_cx, link_cy), Some(link_el.node_id));

    // 3. Offscreen focused element inside a clipping scroll view (clipped_empty == true) must not
    //    intercept hit tests over the scroll viewport, and incremental delta moves update hit test.
    let (root, scroller, visible, offscreen_focused, overlay) =
        (NodeId(900), NodeId(901), NodeId(902), NodeId(903), NodeId(904));
    let mut root_n = Node::new(Role::Window);
    root_n.set_bounds(Rect::new(0.0, 0.0, 300.0, 300.0));
    root_n.set_children(vec![scroller, overlay]);

    let mut scroll_n = Node::new(Role::ScrollView);
    scroll_n.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    scroll_n.set_clips_children();
    scroll_n.set_children(vec![visible, offscreen_focused]);

    let mut vis_n = Node::new(Role::Button);
    vis_n.set_label("Visible");
    vis_n.set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0));
    vis_n.add_action(Action::Click);

    let mut off_n = Node::new(Role::Button);
    off_n.set_label("OffscreenFocused");
    off_n.set_bounds(Rect::new(0.0, 250.0, 100.0, 290.0));
    off_n.add_action(Action::Click);
    off_n.add_action(Action::Focus);

    let mut ov_n = Node::new(Role::Button);
    ov_n.set_label("Overlay");
    ov_n.set_bounds(Rect::new(150.0, 0.0, 200.0, 40.0));
    ov_n.add_action(Action::Click);

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, root_n),
            (scroller, scroll_n),
            (visible, vis_n),
            (offscreen_focused, off_n),
            (overlay, ov_n),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: offscreen_focused,
        kind: rune_a11y::UpdateKind::Full,
    });

    // Offscreen focused button is retained for VoiceOver focus stability, yet sits after Visible
    // in elements[]; it must NOT swallow hits over Visible or empty scroll-viewport space.
    assert!(state.element_by_node(offscreen_focused).is_some());
    assert_eq!(state.hit_test(50.0, 20.0), Some(visible));
    assert_eq!(state.hit_test(50.0, 80.0), None);
    assert_eq!(state.hit_test(175.0, 20.0), Some(overlay));

    // Incremental delta update moving Overlay over Visible updates hit_test in place.
    let mut moved_ov = Node::new(Role::Button);
    moved_ov.set_label("Overlay");
    moved_ov.set_bounds(Rect::new(0.0, 0.0, 100.0, 40.0));
    moved_ov.add_action(Action::Click);
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![(overlay, moved_ov)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: offscreen_focused,
        kind: rune_a11y::UpdateKind::Incremental,
    });
    assert_eq!(state.hit_test(50.0, 20.0), Some(overlay));
    assert_eq!(state.hit_test(175.0, 20.0), None);
}

#[test]
fn ios_rune_view_registers_accessibility_hit_test_with_event() {
    assert!(
        IOS_ACCESSIBILITY_RS.contains("sel!(accessibilityHitTest:withEvent:)")
            && IOS_ACCESSIBILITY_RS.contains(r#"c"@@:{CGPoint=dd}@""#)
            && IOS_ACCESSIBILITY_RS.contains("inner.a11y.hit_test("),
        "crates/rune/src/platform/ios/accessibility.rs must register UIKit accessibilityHitTest:withEvent: on RuneView"
    );
}
