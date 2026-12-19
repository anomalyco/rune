//! Tests for native AccessKit proxy hooks on `El` and `Cx::a11y_active` (#4126).

use std::cell::Cell;

use rune_a11y::{
    Action as Ak, ActionData, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler,
    Node, NodeId, Point, Rect, Role, TextDirection, Toggled, TreeId, TreeUpdate,
};
use rune_core::fx::FxHashMap;

use super::tests_support::{ak_node, press_key};
use super::{Actions, Activation, Deactivation};
use crate::edit::Key;
use crate::{
    AccessibilityLink, Cx, Direction, El, Env, GridRow, Link, Live as LiveValue, Runtime,
    ScrollSpec, TextEdit, Tx, col, el, grid, row, text, text_input, tok,
};

#[derive(Default)]
struct TreeMirror {
    root: Option<NodeId>,
    nodes: FxHashMap<NodeId, Node>,
    parent: FxHashMap<NodeId, NodeId>,
    focus: Option<NodeId>,
}

impl TreeMirror {
    fn apply(&mut self, update: TreeUpdate) {
        self.focus = Some(update.focus);
        if let Some(tree) = update.tree {
            self.root = Some(tree.root);
            self.nodes.clear();
        }
        for (id, node) in update.nodes {
            self.nodes.insert(id, node);
        }
        self.parent.clear();
        let mut live = rune_core::fx::FxHashSet::default();
        let mut stack: Vec<NodeId> = self.root.into_iter().collect();
        while let Some(id) = stack.pop() {
            if !live.insert(id) { continue; }
            if let Some(node) = self.nodes.get(&id) {
                for &child in node.children() {
                    self.parent.insert(child, id);
                    stack.push(child);
                }
            }
        }
        self.nodes.retain(|id, _| live.contains(id));
    }

    fn by_key(&self, key: &str) -> Option<(NodeId, &Node)> {
        self.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(id, n)| (*id, n))
    }
}

fn mount_a11y<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
) -> (Runtime<S>, TreeMirror) {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Window");
    let mut mirror = TreeMirror::default();
    mirror.apply(rt.a11y_update().expect("initial AccessKit tree"));
    (rt, mirror)
}

fn assert_no_scroll_actions(node: &Node) {
    for action in [
        Ak::ScrollUp,
        Ak::ScrollDown,
        Ak::ScrollLeft,
        Ak::ScrollRight,
        Ak::ScrollIntoView,
        Ak::ScrollToPoint,
        Ak::SetScrollOffset,
    ] {
        assert!(!node.supports_action(action), "{action:?} unexpectedly on {:?}", node.author_id());
    }
}

#[test]
fn el_and_tx_sizes_and_cold_allocation_stay_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    let plain = el();
    assert!(plain.cold.a11y.more.is_none());
    let invalid_scroll = el()
        .a11y_scroll_y(f64::NAN, 0.0, 1.0)
        .a11y_scroll_y(0.0, f64::NEG_INFINITY, 1.0)
        .a11y_scroll_y(0.0, 0.0, f64::INFINITY)
        .a11y_scroll_y(0.0, 5.0, 4.0);
    assert!(
        invalid_scroll.cold.a11y.more.is_none(),
        "invalid a11y_scroll_y on a fresh El must not allocate A11yMore",
    );
}

#[test]
fn cx_a11y_active_follows_activation_deactivation_absorb_and_surface_handoff() {
    let mut rt = Runtime::new(
        (),
        |_, cx| {
            let sub = cx.retype::<()>();
            let active = sub.a11y_active();
            cx.absorb(sub);
            let root = col().size(200.0, 120.0);
            if active {
                root.child(el().key("proxy").role("button").label("Proxy").size(40.0, 20.0))
            } else {
                root
            }
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut first = AccessibilityLink::new();
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none());
    assert!(first.service(&mut rt, "Window").is_none());

    // Warm activation marks the view dirty and suppresses publishing the stale pre-proxy tree.
    first.activate();
    assert!(first.receive_core(rt.core_mut(), "Window"), "activation requests a frame");
    assert!(rt.stale());
    assert!(!first.receive_core(rt.core_mut(), "Window"), "undrawn surface goes idle");
    assert!(first.service(&mut rt, "Window").is_none(), "stale view is not sent as initial tree");

    rt.frame(0.0);
    let initial = first.service(&mut rt, "Window").expect("first active tree");
    assert!(initial.tree.is_some());
    assert!(initial.nodes.iter().any(|(_, n)| n.author_id() == Some("proxy")));

    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.find("proxy").is_some(), "active link stays active across rebuilds");

    // Deactivation unmounts proxy nodes and drops back to idle once notified.
    Deactivation(first.shared.clone()).deactivate_accessibility();
    assert!(first.receive_core(rt.core_mut(), "Window"), "deactivation requests a frame");
    assert!(!first.receive_core(rt.core_mut(), "Window"), "undrawn surface stays idle");
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none());
    assert!(first.service(&mut rt, "Window").is_none());

    // Replacing the surface's link drops the previous adapter's active tree.
    first.activate();
    assert!(first.service(&mut rt, "Window").is_none());
    rt.frame(0.0);
    assert!(first.service(&mut rt, "Window").expect("reactivated tree").tree.is_some());
    drop(first);
    let mut next = AccessibilityLink::new();
    assert!(next.service(&mut rt, "Window").is_none());
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none(), "reopened surface starts with a11y inactive");
}

#[test]
fn cx_a11y_active_rebuilds_covered_window_once_per_transition() {
    thread_local! {
        static BUILDS: Cell<u32> = const { Cell::new(0) };
    }
    BUILDS.set(0);
    let mut rt = Runtime::new(
        (),
        |_, cx| {
            BUILDS.set(BUILDS.get() + 1);
            el().children(cx.a11y_active().then(|| text("Proxy").key("proxy")))
        },
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.set_live_visible(false);
    let before = BUILDS.get();
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.receive_core(rt.core_mut(), "Window"));
    rt.covered_wake();
    let initial = link.service(&mut rt, "Window").expect("covered activation publishes proxy");
    assert!(initial.nodes.iter().any(|(_, n)| n.author_id() == Some("proxy")));
    rt.covered_wake();
    assert_eq!(BUILDS.get() - before, 1, "activation builds once while covered");

    rt.a11y_deactivate();
    rt.covered_wake();
    assert!(rt.find("proxy").is_none(), "deactivation unmounts proxy while covered");
    rt.covered_wake();
    assert_eq!(BUILDS.get() - before, 2, "deactivation builds once while covered");
}

#[test]
fn a11y_clip_clips_nodes_text_runs_links_grid_nested_disjoint_and_live_pan() {
    struct State {
        clip: bool,
        clip_x: f32,
        pan: LiveValue<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let viewport = el().absolute(s.clip_x, 20.0).size(100.0, 80.0);
        let mut viewport = if s.clip { viewport.a11y_clip() } else { viewport };
        for (key, x, width) in [
            ("left", 20.0, 40.0),
            ("right", 120.0, 40.0),
            ("out", 150.0, 20.0),
            ("touch", 140.0, 10.0),
        ] {
            viewport = viewport.child(
                el().absolute(x - s.clip_x, 15.0)
                    .size(width, 20.0)
                    .live_offset(&s.pan)
                    .key(key)
                    .role("tab")
                    .label(key)
                    .focusable(true)
                    .on_press(|_: &mut State| {}),
            );
        }
        viewport = viewport
            .child(el().absolute(20.0, 10.0).size(10.0, 0.0).key("rule"))
            .child(
                el().absolute(60.0, -10.0).size(20.0, 40.0).a11y_clip().child(
                    el().absolute(0.0, -10.0)
                        .size(20.0, 60.0)
                        .key("nested")
                        .role("heading")
                        .label("Nested"),
                ),
            )
            // Disjoint inner clip: even a zero-width child at the inner clip's origin must omit bounds.
            .child(
                el().absolute(130.0, 0.0).size(20.0, 20.0).a11y_clip().child(
                    el().absolute(0.0, 0.0).size(0.0, 0.0).key("disjoint-zero"),
                ),
            )
            .child(
                text("abcdefghijk")
                    .absolute(-8.0, 50.0)
                    .size(95.0, 22.0)
                    .key("text")
                    .selectable(true)
                    .link(Link::new(0..6, "inline"))
                    .on_link(|_: &mut State, _, _| {}),
            )
            .child(
                text("אבגדהוזחטיכלמנסעפצקרשתאבגדהוזח")
                    .dir(Direction::Rtl)
                    .absolute(-32.0, 50.0)
                    .size(170.0, 22.0)
                    .selectable(true)
                    .key("rtl"),
            )
            .child(
                grid(
                    12,
                    10.0,
                    16.0,
                    vec![GridRow::new("grid", vec![], tok::type_::BODY).into()],
                )
                .absolute(-8.0, 65.0)
                .size(120.0, 16.0)
                .live_offset(&s.pan)
                .key("grid"),
            );
        if s.clip_x > 40.0 {
            viewport = viewport.child(
                text_input(&TextEdit::new("lazy field\n".repeat(6000)), tok::type_::BODY)
                    .absolute(-8.0, 2.0)
                    .size(130.0, 70.0)
                    .live_offset(&s.pan)
                    .key("long"),
            );
        }
        el().child(viewport).child(el().absolute(180.0, 20.0).size(30.0, 20.0).key("sibling"))
    }

    let pan = LiveValue::new([0.0, 0.0]);
    let (mut rt, mut mirror) = mount_a11y(
        State { clip: false, clip_x: 40.0, pan: pan.clone() },
        view,
        (250.0, 150.0),
    );
    let ids = ["left", "right", "out", "touch", "sibling"].map(|k| mirror.by_key(k).unwrap().0);
    let [text_child_id, rtl_id, grid_id] =
        ["text", "rtl", "grid"].map(|k| mirror.by_key(k).unwrap().1.children()[0]);
    let (inline_id, inline_node) = mirror.by_key("inline").unwrap();
    assert_eq!((text_child_id, inline_node.role()), (inline_id, Role::Link));
    let run_id = inline_node.children()[0];
    assert_eq!(mirror.nodes[&run_id].role(), Role::TextRun);
    let parent_tx = |mirror: &TreeMirror, mut id: NodeId| {
        let mut tx = 0.0;
        while let Some(&p) = mirror.parent.get(&id) {
            if let Some(t) = mirror.nodes.get(&p).and_then(|n| n.transform()) {
                tx += t.as_coeffs()[4];
            }
            id = p;
        }
        tx
    };
    let ltr_x = |mirror: &TreeMirror, id: NodeId| {
        let node = &mirror.nodes[&id];
        parent_tx(mirror, id)
            + node.bounds().unwrap().x0
            + f64::from(node.character_positions().unwrap()[0])
    };
    let original_char_x = ltr_x(&mirror, run_id);
    let original_link_x0 = parent_tx(&mirror, inline_id) + inline_node.bounds().unwrap().x0;
    let rtl_x = |mirror: &TreeMirror, id: NodeId| {
        let node = &mirror.nodes[&id];
        let tx = parent_tx(mirror, id);
        assert_eq!(node.text_direction(), Some(TextDirection::RightToLeft));
        node.character_positions()
            .unwrap()
            .iter()
            .map(|&x| tx + node.bounds().unwrap().x1 - f64::from(x))
            .collect::<Vec<_>>()
    };
    let original_rtl_x = rtl_x(&mirror, rtl_id);

    rt.update(|s, tx| {
        s.clip = true;
        tx.instant();
    });
    rt.frame(0.0);
    mirror.apply(rt.a11y_update().expect("clip activation delta"));

    let viewport_id = mirror.parent[&ids[0]];
    assert!(mirror.nodes[&viewport_id].clips_children());
    assert_eq!(mirror.nodes[&viewport_id].bounds(), Some(Rect::new(40.0, 20.0, 140.0, 100.0)));
    assert_eq!(&mirror.nodes[&viewport_id].children()[..4], &ids[..4]);
    assert_no_scroll_actions(&mirror.nodes[&viewport_id]);

    for (key, id, expected) in [
        ("left", ids[0], Some(Rect::new(40.0, 35.0, 60.0, 55.0))),
        ("right", ids[1], Some(Rect::new(120.0, 35.0, 140.0, 55.0))),
        ("out", ids[2], None),
        ("touch", ids[3], None),
    ] {
        let (cur_id, node) = mirror.by_key(key).unwrap();
        assert_eq!((cur_id, node.label(), node.bounds()), (id, Some(key), expected), "{key}");
        assert!(node.supports_action(Ak::Click) && node.supports_action(Ak::Focus));
        assert_no_scroll_actions(node);
    }
    assert_eq!(mirror.by_key("nested").unwrap().1.bounds(), Some(Rect::new(100.0, 20.0, 120.0, 50.0)));
    assert_eq!(mirror.by_key("disjoint-zero").unwrap().1.bounds(), None);
    assert_eq!(mirror.by_key("rule").unwrap().1.bounds(), Some(Rect::new(60.0, 30.0, 70.0, 30.0)));
    assert_eq!(mirror.nodes[&run_id].bounds().unwrap().x0, 40.0);
    assert_eq!(ltr_x(&mirror, run_id), original_char_x);
    assert!(original_link_x0 < 40.0);
    assert_eq!(mirror.by_key("inline").unwrap().1.bounds().unwrap().x0, 40.0);
    let rtl = &mirror.nodes[&rtl_id];
    assert_eq!(rtl.bounds().map(|r| (r.x0, r.x1)), Some((40.0, 140.0)));
    let clipped_x = rtl_x(&mirror, rtl_id);
    assert_eq!(clipped_x.len(), original_rtl_x.len());
    assert!(clipped_x.iter().zip(original_rtl_x).all(|(a, b)| (a - b).abs() < 1e-4));
    assert_eq!(mirror.nodes[&grid_id].bounds(), Some(Rect::new(40.0, 85.0, 140.0, 100.0)));

    // Unchanged idle frame and unchanged paint-only repaint both skip the tree walk completely.
    rt.frame(0.0);
    assert!(rt.a11y_update().is_none());
    let paints = rt.paint_count();
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(rt.paint_count() > paints);
    assert!(rt.a11y_update().is_none());

    // Moving the clip updates bounds and clips lazy-filled long-field lines.
    rt.update(|s, tx| {
        s.clip_x = 50.0;
        tx.instant();
    });
    rt.frame(0.0);
    mirror.apply(rt.a11y_update().unwrap());
    assert_eq!(mirror.by_key("left").unwrap().1.bounds().unwrap().x0, 50.0);

    use crate::text::TextLayout::Paragraphs;
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("long")).unwrap();
    let spec = rt.tree.nodes[i].text().cloned().unwrap();
    let input = rt.tree.nodes[i].input.clone();
    let Paragraphs(waiting) = rt
        .text
        .layout_text(&spec.as_text_input_with(input.as_deref(), 1.0), true, 1.0, Some(120.0), crate::text::Alignment::Start, None)
    else {
        panic!("expected paragraph layout");
    };
    rt.core_mut().tree.nodes[i].set_text_layout(Some(Paragraphs(waiting.clone())));
    mirror.apply(rt.a11y_update().unwrap());
    let (filled, _) =
        rt.text.fill_paragraphs(&waiting, std::time::Duration::ZERO, (0.0, 100.0), f32::INFINITY).unwrap();
    assert!(filled.waiting());
    rt.core_mut().tree.nodes[i].set_text_layout(Some(Paragraphs(filled)));
    let delta = rt.a11y_update().expect("lazy fill delta");
    assert!(delta.nodes.iter().any(|(_, n)| {
        n.class_name() == Some(super::tree::LINE_CLASS) && n.bounds().is_some_and(|b| b.x0 == 50.0)
    }));
    mirror.apply(delta);

    // Live offset movement updates clipped bounds on paint-only turns without committing.
    let commits = rt.stats.commits;
    for (offset, expected) in [(-45.0, Some(Rect::new(105.0, 35.0, 125.0, 55.0))), (-130.0, None)] {
        pan.set([offset, 0.0]);
        rt.frame(0.0);
        assert_eq!(rt.stats.commits, commits, "live pan must stay paint-only");
        let delta = rt.a11y_update().expect("live pan updates clipped node");
        assert!(delta.nodes.iter().any(|(id, node)| *id == ids[2] && node.bounds() == expected));
        mirror.apply(delta);
    }
    assert_eq!(["left", "sibling"].map(|k| mirror.by_key(k).unwrap().0), [ids[0], ids[4]]);
}

#[test]
fn a11y_scroll_y_is_exact_passive_and_ignores_invalid_bounds() {
    fn view(offset: &f64, _: &mut Cx<f64>) -> El {
        col()
            .child(
                el().key("agents")
                    .role("complementary")
                    .label("Agents")
                    .a11y_scroll_y(*offset, -1.25, 100.5)
                    .child(el().key("agent").role("button").focusable(true).on_press(|_: &mut f64| {})),
            )
            .child(el().key("nan").a11y_scroll_y(f64::NAN, 0.0, 1.0))
            .child(el().key("inf").a11y_scroll_y(0.0, 0.0, f64::INFINITY))
            .child(el().key("inverted").a11y_scroll_y(0.0, 5.0, 4.0))
            .child(el().key("cleared").a11y_scroll_y(1.0, 0.0, 10.0).a11y_scroll_y(0.0, 9.0, 2.0))
            .child(
                el().key("native")
                    .size(40.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .a11y_scroll_y(99.0, -1.0, 999.0)
                    .child(el().size(40.0, 100.0)),
            )
            // Unkeyed plain group with valid scroll_y enters the tree.
            .child(el().a11y_scroll_y(2.0, 0.0, 10.0).child(text("inner").key("inner")))
    }

    let (mut rt, mirror) = mount_a11y(12.75, view, (120.0, 120.0));
    let scroll_y = |n: &Node| (n.scroll_y(), n.scroll_y_min(), n.scroll_y_max());
    let (id, agents) = mirror.by_key("agents").unwrap();
    assert_eq!(scroll_y(agents), (Some(12.75), Some(-1.25), Some(100.5)));
    assert!(agents.transform().is_none() && !agents.clips_children());
    assert_no_scroll_actions(agents);
    assert_no_scroll_actions(mirror.by_key("agent").unwrap().1);

    for key in ["nan", "inf", "inverted", "cleared"] {
        assert_eq!(scroll_y(mirror.by_key(key).unwrap().1), (None, None, None), "{key}");
    }
    let (_, native) = mirror.by_key("native").unwrap();
    assert_eq!(scroll_y(native), (Some(0.0), Some(0.0), Some(60.0)));
    assert!(native.supports_action(Ak::SetScrollOffset));

    let inner_parent = mirror.parent[&mirror.by_key("inner").unwrap().0];
    assert_eq!(scroll_y(&mirror.nodes[&inner_parent]), (Some(2.0), Some(0.0), Some(10.0)));

    assert!(!rt.a11y_action(&ActionRequest {
        action: Ak::SetScrollOffset,
        target_tree: TreeId::ROOT,
        target_node: id,
        data: Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 30.0 })),
    }));

    rt.update(|offset, _| *offset = 25.5);
    rt.frame(0.0);
    let delta = rt.a11y_update().expect("scroll_y incremental delta");
    assert!(delta.nodes.iter().any(|(nid, n)| *nid == id && scroll_y(n) == (Some(25.5), Some(-1.25), Some(100.5))));
}

#[test]
fn a11y_selected_sets_selected_on_selectable_roles_and_buttons_without_focus_groups() {
    fn view(sel: &bool, _: &mut Cx<bool>) -> El {
        col()
            .child(
                row()
                    .role("tablist")
                    .child(el().size(30.0, 20.0).key("tab-on").role("tab").label("A").a11y_selected(*sel))
                    .child(el().size(30.0, 20.0).key("tab-off").role("tab").label("B").a11y_selected(!*sel))
                    .child(el().size(30.0, 20.0).key("tab-unset").role("tab").label("C")),
            )
            .child(
                el().size(30.0, 20.0)
                    .key("btn")
                    .role("button")
                    .label("Filter")
                    .checked(true)
                    .a11y_selected(*sel)
                    .expanded(true),
            )
            .child(
                el().size(30.0, 20.0)
                    .key("treeitem")
                    .role("treeitem")
                    .label("Branch")
                    .checked(false)
                    .a11y_selected(*sel),
            )
            .child(el().size(30.0, 20.0).key("row").role("row").label("Row").a11y_selected(*sel))
            .child(el().size(30.0, 20.0).key("heading").role("heading").label("Title").a11y_selected(*sel))
    }

    let (mut rt, mirror) = mount_a11y(true, view, (160.0, 160.0));
    assert_eq!(mirror.by_key("tab-on").unwrap().1.is_selected(), Some(true));
    assert_eq!(mirror.by_key("tab-off").unwrap().1.is_selected(), Some(false));
    assert_eq!(mirror.by_key("tab-unset").unwrap().1.is_selected(), None);
    let (_, btn) = mirror.by_key("btn").unwrap();
    assert_eq!(btn.is_selected(), Some(true));
    assert_eq!(btn.toggled(), Some(Toggled::True));
    assert_eq!(btn.is_expanded(), Some(true));
    assert!(!btn.supports_action(Ak::Expand) && !btn.supports_action(Ak::Collapse));
    assert_eq!(mirror.by_key("treeitem").unwrap().1.is_selected(), Some(true));
    assert_eq!(mirror.by_key("treeitem").unwrap().1.toggled(), Some(Toggled::False));
    assert_eq!(mirror.by_key("row").unwrap().1.is_selected(), Some(true));
    assert_eq!(mirror.by_key("heading").unwrap().1.is_selected(), None);

    // Does not mutate focus.selected on runtime nodes.
    let btn_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("btn")).unwrap();
    assert!(!btn_node.focus.selected);

    rt.update(|sel, _| *sel = false);
    rt.frame(0.0);
    let delta = rt.a11y_update().expect("selection delta");
    for key in ["tab-on", "btn", "treeitem", "row"] {
        assert!(
            delta.nodes.iter().any(|(_, n)| n.author_id() == Some(key) && n.is_selected() == Some(false)),
            "{key} updated to Some(false)",
        );
    }
}

#[test]
fn a11y_focused_modal_and_omit_bounds_follow_incremental_updates_and_scroll() {
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let copy = el()
            .role("button")
            .key("copy")
            .label("Copy")
            .size(60.0, 20.0)
            .a11y_actions(&[Ak::Click]);
        let dialog = col()
            .role("dialog")
            .key("inbox")
            .label("Inbox")
            .a11y_modal()
            .on_a11y_action(|_: &mut u8, _, _, _| true)
            .child(if matches!(*phase, 0 | 3) { copy.a11y_focused() } else { copy.a11y_omit_bounds() })
            .child(if *phase == 1 {
                el().key("next").label("Next").role("button").size(60.0, 20.0).a11y_focused()
            } else {
                el()
            });
        let container = col()
            .key("wrapper")
            .role("group")
            .label("Wrapper")
            .size(80.0, 30.0)
            .a11y_omit_bounds()
            .child(el().key("child-kept").role("button").label("Kept").size(40.0, 20.0));
        // A scoped modal_trap dialog is NOT modal unless caller sets a11y_modal.
        let scoped = col().key("scope").size(80.0, 30.0).child(
            col().key("scoped-dlg").role("dialog").label("Scoped").modal_trap().a11y_modal(),
        );
        // Leaf control keeps a child marked a11y_focused.
        let nested_focus = el()
            .key("outer-btn")
            .role("button")
            .label("Outer")
            .size(60.0, 20.0)
            .child(el().key("inner-focus").role("button").label("Outer").size(20.0, 20.0).a11y_focused());
        col()
            .child(el().key("native").role("button").label("Native").focusable(true).size(60.0, 20.0))
            .child(el().key("inert-first").role("button").label("Inert").size(20.0, 20.0).inert().a11y_focused())
            .child(dialog)
            .child(container)
            .children((*phase == 4).then_some(nested_focus))
            .children((*phase == 5).then_some(scoped))
            .children((*phase == 3).then(|| {
                col().key("sheet").role("dialog").modal_trap().child(
                    el().key("confirm").label("Confirm").role("button").size(60.0, 20.0).focusable(true),
                )
            }))
    }

    let (mut rt, mut mirror) = mount_a11y(0, view, (200.0, 200.0));
    let (copy_id, copy_node) = mirror.by_key("copy").unwrap();
    assert!(copy_node.bounds().is_some());
    assert!(mirror.by_key("inbox").unwrap().1.is_modal());
    assert_eq!(mirror.by_key("wrapper").unwrap().1.bounds(), None);
    assert!(mirror.by_key("child-kept").unwrap().1.bounds().is_some());
    assert_eq!(rt.accessibility_tree().focus, copy_id, "inert node skipped; first reachable wins");

    // Moving proxy focus and toggling omit_bounds updates incrementally without moving keyboard focus.
    rt.update(|p, tx| {
        *p = 1;
        tx.focus("native", false);
    });
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    let focus = delta.focus;
    mirror.apply(delta);
    let (same_copy, n) = mirror.by_key("copy").unwrap();
    assert_eq!(same_copy, copy_id);
    assert_eq!(n.bounds(), None);
    assert!(n.supports_action(Ak::Click));
    assert_eq!(focus, mirror.by_key("next").unwrap().0);
    assert_eq!(rt.presented_focus_key(), Some("native"));

    // Removing proxy focus falls back to Rune's keyboard focus.
    rt.update(|p, _| *p = 2);
    rt.frame(0.0);
    assert_eq!(rt.a11y_update().unwrap().focus, mirror.by_key("native").unwrap().0);

    // Covering the proxy with modal_trap hides it and falls back to modal focus.
    rt.update(|p, _| *p = 3);
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    let focus = delta.focus;
    mirror.apply(delta);
    assert!(mirror.by_key("copy").is_none());
    assert_eq!(focus, mirror.by_key("confirm").unwrap().0);

    // Leaf control does not collapse a child marked a11y_focused.
    rt.update(|p, _| *p = 4);
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    let focus = delta.focus;
    mirror.apply(delta);
    assert_eq!(focus, mirror.by_key("inner-focus").unwrap().0);

    // a11y_modal composes cleanly with modal_trap dialog.
    rt.update(|p, _| *p = 5);
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    mirror.apply(delta);
    assert!(mirror.by_key("scoped-dlg").unwrap().1.is_modal());
}

#[test]
fn a11y_focused_and_omit_bounds_survive_scroll_only_updates() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(100.0, 80.0)
            .key("scroller")
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().key("sticky-omit")
                    .role("group")
                    .label("Header")
                    .size(100.0, 20.0)
                    .sticky_top(0.0)
                    .a11y_omit_bounds(),
            )
            .child(el().key("target").role("button").label("Target").size(100.0, 20.0).a11y_focused())
            .child(el().size(100.0, 200.0))
    }

    let (mut rt, mirror) = mount_a11y((), view, (100.0, 80.0));
    let target_id = mirror.by_key("target").unwrap().0;
    assert_eq!(mirror.focus, Some(target_id));
    assert_eq!(mirror.by_key("sticky-omit").unwrap().1.bounds(), None);

    let commits = rt.stats.commits;
    rt.wheel(50.0, 40.0, -40.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "wheel scroll must stay on the scroll-only fast path");
    let delta = rt.a11y_update().expect("scroll-only update");
    assert_eq!(delta.focus, target_id, "proxy focus preserved on scroll-only update");
    assert_eq!(ak_node(&rt.accessibility_tree(), "sticky-omit").1.bounds(), None);
}

#[test]
fn a11y_actions_delegates_explicit_set_keeps_custom_actions_and_expires_stale() {
    #[derive(Default)]
    struct State {
        clipped: bool,
        covered: bool,
        disabled_group: bool,
        presses: u8,
        pinned: u8,
        actions: Vec<(String, Ak)>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut group = col()
            .size(220.0, 140.0)
            .on_press(|s: &mut State| s.presses += 1)
            .on_a11y_action(|s: &mut State, key, action, _| {
                s.actions.push((key.into(), action));
                true
            });
        if s.disabled_group {
            group = group.disabled(true);
        }
        let group = group
            .children(["button", "link", "tab"].map(|role| {
                let actions = if s.clipped {
                    &[Ak::Focus][..]
                } else {
                    // Unsupported actions in the slice are ignored safely.
                    &[Ak::Click, Ak::Focus, Ak::Expand, Ak::Increment][..]
                };
                el().role(role).key(role).label(role).size(60.0, 22.0).a11y_actions(actions)
            }))
            .child(
                el().key("custom")
                    .role("button")
                    .label("Custom")
                    .size(60.0, 22.0)
                    .a11y_actions(&[Ak::Click])
                    .a11y_action("pin", "Pin", |s: &mut State, _| s.pinned += 1),
            )
            .child(el().key("native").role("button").label("Native").size(60.0, 22.0).focusable(true))
            .child(el().key("empty").role("tab").label("Empty").size(60.0, 22.0).a11y_actions(&[]));
        let orphan = el()
            .key("orphan")
            .role("button")
            .label("Orphan")
            .size(60.0, 22.0)
            .a11y_actions(&[Ak::Click, Ak::Focus]);
        let root = col().child(group).child(orphan);
        if s.covered {
            root.child(el().key("modal").role("dialog").size(60.0, 22.0).modal_trap())
        } else {
            root
        }
    }

    let mut rt = Runtime::new(State::default(), view, (220.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    for key in ["button", "link", "tab"] {
        let (_, node) = ak_node(&tree, key);
        assert!(node.supports_action(Ak::Click) && node.supports_action(Ak::Focus), "{key}");
        assert!(!node.supports_action(Ak::Expand) && !node.supports_action(Ak::Increment), "{key}");
        assert!(rt.accessibility_action(key, Ak::Focus, None));
        assert!(rt.accessibility_action(key, Ak::Click, None));
        assert!(!rt.accessibility_action(key, Ak::ScrollIntoView, None));
        assert!(!rt.accessibility_action(key, Ak::Expand, None));
    }
    assert!(!ak_node(&tree, "empty").1.supports_action(Ak::Click));
    assert!(!rt.accessibility_action("empty", Ak::Click, None));
    // Without an enclosing on_a11y_action, explicit actions are neither advertised nor accepted.
    let (_, orphan) = ak_node(&tree, "orphan");
    assert!(!orphan.supports_action(Ak::Click) && !orphan.supports_action(Ak::Focus));
    assert!(!rt.accessibility_action("orphan", Ak::Click, None));

    // Custom actions coexist with a11y_actions.
    let (_, custom) = ak_node(&tree, "custom");
    assert!(custom.supports_action(Ak::Click) && !custom.supports_action(Ak::Focus));
    assert!(custom.supports_action(Ak::CustomAction));
    let pin = custom.custom_actions().first().expect("pin action").id;
    assert!(rt.accessibility_action("custom", Ak::CustomAction, Some(ActionData::CustomAction(pin))));
    assert!(rt.accessibility_action("custom", Ak::Click, None));

    rt.frame(0.0);
    assert_eq!(rt.state.pinned, 1);
    assert_eq!(rt.state.actions.len(), 7);
    assert_eq!(rt.state.actions[0], ("button".into(), Ak::Focus));
    assert_eq!(rt.state.actions[6], ("custom".into(), Ak::Click));

    // Does not interfere with pointer hit-testing or Tab keyboard focus.
    let (x, y) = rt.find("button").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("native"));

    // Stale actions expire across deactivation and same-turn reactivation.
    let stale_id = ak_node(&tree, "tab").0;
    let click = ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node: stale_id,
        data: None,
    };
    let mut link = AccessibilityLink::new();
    for (in_runtime, reactivate) in [(false, true), (true, false), (true, true)] {
        link.activate();
        assert!(link.service(&mut rt, "Window").is_some());
        Actions(link.shared.clone()).do_action(click.clone());
        if in_runtime {
            assert!(link.receive_core(rt.core_mut(), "Window"));
        }
        Deactivation(link.shared.clone()).deactivate_accessibility();
        if reactivate {
            link.activate();
            assert!(Activation(link.shared.clone()).request_initial_tree().is_none());
        }
        assert!(!link.receive_core(rt.core_mut(), "Window"));
        rt.frame(0.0);
        assert_eq!(rt.state.actions.len(), 7, "stale click: in_runtime={in_runtime}, reactivate={reactivate}");
    }

    // Disabled ancestor suppresses explicit advertisement and dispatch.
    rt.update(|s, _| s.disabled_group = true);
    rt.frame(0.0);
    assert!(!ak_node(&rt.accessibility_tree(), "tab").1.supports_action(Ak::Click));
    assert!(!rt.a11y_action(&click));
    rt.update(|s, _| s.disabled_group = false);
    rt.frame(0.0);

    // Shrinking a11y_actions rejects Click both at queue time and execution time.
    rt.update(|s, _| s.clipped = true);
    rt.frame(0.0);
    assert!(!rt.a11y_action(&click));
    let nid = super::tree::split_id(stale_id).0;
    let (core, mut app) = rt.split_mut();
    let path = core.tree.nodes.iter().find(|n| n.id == nid).unwrap().path.clone();
    assert!(!core.run_a11y(
        &mut app,
        path.to_string(),
        super::actions::A11yAct::Delegate(Box::new(super::actions::DelegateAct {
            target_key: "tab".into(),
            action: Ak::Click,
            proxy: Some(nid),
        })),
        &mut Tx::default(),
    ));
    assert!(rt.accessibility_action("tab", Ak::Focus, None));
    rt.frame(0.0);
    assert_eq!(rt.state.actions.last(), Some(&("tab".into(), Ak::Focus)));

    // Modal occlusion rejects remaining proxy actions.
    rt.update(|s, _| s.covered = true);
    rt.frame(0.0);
    assert!(!rt.a11y_action(&ActionRequest { action: Ak::Focus, ..click }));
}

#[test]
fn cx_a11y_active_inside_memo_and_retained_region_rebuilds_on_toggle() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use crate::{RetainedRegion, memo};

    struct S {
        tick: u32,
        outer_builds: Arc<AtomicUsize>,
        inner_builds: Arc<AtomicUsize>,
        region: RetainedRegion,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let outer = memo("a11y-outer", 0u32, || {
            s.outer_builds.fetch_add(1, Ordering::Relaxed);
            el().size(40.0, 20.0).child(memo("a11y-inner", 0u32, || {
                s.inner_builds.fetch_add(1, Ordering::Relaxed);
                let child = if cx.a11y_active() {
                    el().key("proxy").role("button").label("Proxy").size(40.0, 20.0)
                } else {
                    el().key("plain").size(40.0, 20.0)
                };
                el().size(40.0, 20.0).child(child)
            }))
        });
        let reg = el()
            .key("rhost")
            .size(40.0, 20.0)
            .retained(&s.region, |_: &S, rcx| {
                memo("a11y-reg-memo", 0u32, || {
                    let child = if rcx.a11y_active() {
                        el().key("rproxy").size(40.0, 20.0)
                    } else {
                        el().key("rplain").size(40.0, 20.0)
                    };
                    el().size(40.0, 20.0).child(child)
                })
            });
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key(format!("tick-{}", s.tick)).size(1.0, 1.0))
            .child(outer)
            .child(reg)
    }

    let outer_builds = Arc::new(AtomicUsize::new(0));
    let inner_builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        S {
            tick: 0,
            outer_builds: Arc::clone(&outer_builds),
            inner_builds: Arc::clone(&inner_builds),
            region: RetainedRegion::new(),
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!((outer_builds.load(Ordering::Relaxed), inner_builds.load(Ordering::Relaxed)), (1, 1));
    assert_eq!(rt.core().commit.a11y_view(), Some(false));
    assert!(rt.find("plain").is_some() && rt.find("proxy").is_none());
    assert!(rt.find("rplain").is_some() && rt.find("rproxy").is_none());

    // Unrelated root rebuild reuses both nested memos and preserves `a11y_view`.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!((outer_builds.load(Ordering::Relaxed), inner_builds.load(Ordering::Relaxed)), (1, 1));
    assert_eq!(rt.core().commit.a11y_view(), Some(false));

    // Activating a11y (`false -> true`) invalidates the view and rebuilds memos with constant keys.
    rt.core_mut().a11y_activate("Window");
    assert!(rt.stale());
    rt.frame(2.0 / 60.0);
    assert_eq!((outer_builds.load(Ordering::Relaxed), inner_builds.load(Ordering::Relaxed)), (2, 2));
    assert_eq!(rt.core().commit.a11y_view(), Some(true));
    assert!(rt.find("proxy").is_some() && rt.find("plain").is_none());
    assert!(rt.find("rproxy").is_some() && rt.find("rplain").is_none());

    // Wait for exit transitions from replacing keyed nodes to prune before testing an isolated
    // retained splice, which intentionally falls back while exiting nodes remain active.
    let settled = (0..120).any(|_| !rt.frame(1.0 / 60.0));
    assert!(
        settled,
        "activation exit transitions did not settle within 120 frames"
    );

    // Isolated retained splice reusing `a11y-reg-memo` keeps `a11y_view` at `Some(true)`.
    rt.update_retained(|s, _| {
        s.region.invalidate();
    });
    rt.frame(3.0 / 60.0);
    let stats = rt.retained_stats();
    assert_eq!(
        (stats.splices, stats.fallbacks),
        (1, 0),
        "unexpected retained fallback: {:?}",
        stats.last_fallback,
    );
    assert_eq!(rt.core().commit.a11y_view(), Some(true));
    assert!(rt.find("rproxy").is_some() && rt.find("rplain").is_none());

    // Deactivating a11y (`true -> false`) invalidates and rebuilds memos back to plain output.
    rt.core_mut().a11y_deactivate();
    assert!(rt.stale());
    rt.frame(4.0 / 60.0);
    assert_eq!((outer_builds.load(Ordering::Relaxed), inner_builds.load(Ordering::Relaxed)), (3, 3));
    assert_eq!(rt.core().commit.a11y_view(), Some(false));
    assert!(rt.find("plain").is_some() && rt.find("proxy").is_none());
    assert!(rt.find("rplain").is_some() && rt.find("rproxy").is_none());
}
