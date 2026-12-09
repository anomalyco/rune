//! Headless integration tests for same-window inline portals ([`El::portal`],
//! [`El::overlay_target`], [`OverlayTarget`], and [`EscapeBand`]).

use std::collections::{HashMap, HashSet};

use accesskit::{Node as AkNode, NodeId as AkId, TreeUpdate};
use serde_json::{Value, json};

use crate::{
    Align, Color, Cx, Direction, El, Env, EscapeBand, GrowthSpec, Key, KeyEvent, Mods,
    OverlayTarget, Provided, Runtime, ScrollSpec, Side, Transition, col, el, memo, provided, row,
    text,
};

const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
const TOOLTIPS: OverlayTarget = OverlayTarget::new("tooltips");
const MODALS: OverlayTarget = OverlayTarget::new("modals");
const MISSING: OverlayTarget = OverlayTarget::new("missing-layer");

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        rt.frame(0.016);
    }
}

fn button(key: &str, w: f32, h: f32) -> El {
    el().key(key)
        .size(w, h)
        .role("button")
        .label(key)
        .focusable(true)
        .fill(Color::WHITE)
}

fn overlay_host(key: &str, target: OverlayTarget) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .overlay_target(target)
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("expected live element keyed {key:?}"))
}

fn center<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let e = elem(rt, key);
    (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5)
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<usize> {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
}

fn paint_pos<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    let idx = node_index_by_key(rt, key).unwrap_or_else(|| panic!("expected node keyed {key:?}"));
    let order = rt.core().paint.layer_paint_order();
    if order.is_empty() {
        idx
    } else {
        order
            .iter()
            .position(|&i| i == idx)
            .unwrap_or_else(|| panic!("node {idx} ({key:?}) missing from layer_paint_order"))
    }
}

fn ak_nodes_by_key<'a>(tree: &'a TreeUpdate, key: &str) -> Vec<(AkId, &'a AkNode)> {
    tree.nodes
        .iter()
        .filter(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .collect()
}

fn ak_node<'a>(tree: &'a TreeUpdate, key: &str) -> (AkId, &'a AkNode) {
    let found = ak_nodes_by_key(tree, key);
    assert_eq!(
        found.len(),
        1,
        "expected exactly one AccessKit node keyed {key:?}, found {}",
        found.len()
    );
    found[0]
}

fn find_json<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(Value::as_str) == Some(key) {
        return Some(v);
    }
    v.get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|c| find_json(c, key))
}

/// Verifies across the entire AccessKit tree that every node id has at most one physical parent,
/// every child and `owns` reference resolves to a live node, and no node lists a physical child,
/// duplicate id, or itself inside `owns`.
fn assert_a11y_single_parent_invariant(tree: &TreeUpdate) {
    let by_id: HashMap<AkId, &AkNode> = tree.nodes.iter().map(|(id, n)| (*id, n)).collect();
    assert_eq!(
        by_id.len(),
        tree.nodes.len(),
        "duplicate NodeIds emitted in TreeUpdate"
    );
    let mut parent_of: HashMap<AkId, AkId> = HashMap::new();
    for &(pid, ref node) in &tree.nodes {
        for &cid in node.children() {
            assert!(
                by_id.contains_key(&cid),
                "dangling child id {cid:?} under {pid:?}"
            );
            if let Some(prev) = parent_of.insert(cid, pid) {
                panic!("a11y node {cid:?} has duplicate physical parents: {prev:?} and {pid:?}");
            }
        }
        let mut seen_owns: HashSet<AkId> = HashSet::new();
        for &oid in node.owns() {
            assert_ne!(oid, pid, "a11y node {pid:?} owns itself");
            assert!(
                by_id.contains_key(&oid),
                "dangling owns id {oid:?} on {pid:?}"
            );
            assert!(
                !node.children().contains(&oid),
                "a11y node {oid:?} is both physical child and aria-owns of {pid:?}"
            );
            assert!(
                seen_owns.insert(oid),
                "duplicate owns id {oid:?} on {pid:?}"
            );
        }
    }
}

#[test]
fn clipped_scrollable_trigger_inside_modal_portals_above_scrim_and_tracks_scroll() {
    struct S {
        pop_open: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = (0..8).map(|i| {
            let mut r = button(&format!("row-{i}"), 160.0, 30.0);
            if i == 1 && s.pop_open {
                let popover = col()
                    .key("pop")
                    .role("dialog")
                    .label("Row menu")
                    .size(220.0, 120.0)
                    .fill(Color::WHITE)
                    .anchored("row-1", Side::Bottom, Align::Start, 4.0)
                    .child(button("pop-action", 180.0, 28.0));
                r = r.portal(POPOVERS, popover);
            }
            r
        });
        el().key("root")
            .size(600.0, 400.0)
            .child(
                el().key("modal-scrim")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(Color::BLACK),
            )
            .child(
                col()
                    .key("outer-modal")
                    .absolute(40.0, 20.0)
                    .size(320.0, 220.0)
                    .role("dialog")
                    .label("Outer")
                    .fill(Color::WHITE)
                    .modal(false, |_: &mut S| {})
                    .child(
                        col()
                            .key("scroller")
                            .size(180.0, 80.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(col().key("rows").children(rows)),
                    ),
            )
            .child(overlay_host("popover-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S { pop_open: true },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(
        elem(&rt, "scroller").clips,
        "scroll container must clip descendants"
    );
    let pop = elem(&rt, "pop");
    assert!(
        (pop.rect[0] - 40.0).abs() < 1.0,
        "expected pop x=40, got {:?}",
        pop.rect
    );
    assert!(
        (pop.rect[1] - 84.0).abs() < 1.0,
        "expected pop y=84, got {:?}",
        pop.rect
    );
    assert!(
        pop.visible[2] >= 219.0,
        "portal must escape horizontal clip: {:?}",
        pop.visible
    );
    assert!(
        pop.visible[3] >= 119.0,
        "portal must escape vertical clip: {:?}",
        pop.visible
    );

    let host_idx = node_index_by_key(&rt, "popover-host").unwrap();
    let pop_idx = node_index_by_key(&rt, "pop").unwrap();
    assert_eq!(rt.core().tree.nodes[pop_idx].parent, Some(host_idx));
    assert!(paint_pos(&rt, "pop") > paint_pos(&rt, "modal-scrim"));
    assert!(paint_pos(&rt, "pop") > paint_pos(&rt, "outer-modal"));
    assert_eq!(pop.path, format!("{}/#p/pop", elem(&rt, "row-1").path));

    let before_y = pop.rect[1];
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 25.0));
    settle(&mut rt);
    let after_y = elem(&rt, "pop").rect[1];
    assert!(
        (before_y - after_y - 25.0).abs() < 1.5,
        "portal must track scroll: before={before_y}, after={after_y}"
    );
    assert!(rt.portal_warnings().is_empty());
}

#[test]
fn pointer_hits_portal_not_modal_beneath_and_scrim_dismisses_only_popover() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
        pop_open: bool,
        under_presses: u32,
        portal_presses: u32,
        scrim_presses: u32,
        modal_dismisses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(500.0, 400.0);
        if s.modal_open {
            let mut trigger =
                button("trigger", 80.0, 28.0).on_press(|s: &mut S| s.pop_open = !s.pop_open);
            if s.pop_open {
                let scrim = el()
                    .key("pop-scrim")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .a11y_hidden()
                    .on_press(|s: &mut S| {
                        s.scrim_presses += 1;
                        s.pop_open = false;
                    });
                let card = col()
                    .key("pop-card")
                    .absolute(100.0, 120.0)
                    .size(160.0, 90.0)
                    .role("dialog")
                    .label("Inline card")
                    .fill(Color::WHITE)
                    .hit()
                    .child(
                        button("portal-btn", 120.0, 40.0)
                            .on_press(|s: &mut S| s.portal_presses += 1),
                    );
                trigger = trigger.portal(POPOVERS, scrim).portal(POPOVERS, card);
            }
            root = root.child(
                el().key("outer-modal")
                    .absolute(40.0, 40.0)
                    .size(320.0, 240.0)
                    .role("dialog")
                    .label("Settings")
                    .fill(Color::WHITE)
                    .modal(true, |s: &mut S| {
                        s.modal_dismisses += 1;
                        s.modal_open = false;
                    })
                    .child(trigger)
                    .child(
                        button("under-btn", 120.0, 40.0)
                            .absolute(60.0, 80.0)
                            .on_press(|s: &mut S| s.under_presses += 1),
                    ),
            );
        }
        root.child(overlay_host("popover-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            modal_open: true,
            pop_open: true,
            ..S::default()
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Overlapping portal button receives press; modal button beneath does not.
    let (px, py) = center(&rt, "portal-btn");
    click(&mut rt, px, py);
    assert_eq!(
        (
            rt.state.portal_presses,
            rt.state.under_presses,
            rt.state.scrim_presses
        ),
        (1, 0, 0)
    );
    assert!(rt.state.modal_open && rt.state.pop_open);

    // Empty area of pop-card stays inside outer-modal's live surface.
    click(&mut rt, 180.0, 195.0);
    assert_eq!((rt.state.scrim_presses, rt.state.modal_dismisses), (0, 0));
    assert!(rt.state.modal_open && rt.state.pop_open);

    // Portaled scrim closes only the popover, not outer-modal.
    click(&mut rt, 450.0, 350.0);
    assert_eq!((rt.state.scrim_presses, rt.state.modal_dismisses), (1, 0));
    assert!(!rt.state.pop_open && rt.state.modal_open);

    // With portal closed, clicks reach under-btn beneath.
    let (ux, uy) = center(&rt, "under-btn");
    click(&mut rt, ux, uy);
    assert_eq!(rt.state.under_presses, 1);
}

#[test]
fn portal_target_declared_before_modal_still_lifts_paint_hit_and_modal_stack() {
    #[derive(Default)]
    struct S {
        outer_open: bool,
        inner_open: bool,
        outer_presses: u32,
        inner_presses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .key("root")
            .size(400.0, 300.0)
            .child(overlay_host("early-host", POPOVERS));
        if s.outer_open {
            let mut trig = button("trig", 80.0, 28.0);
            if s.inner_open {
                let inner = col()
                    .key("inner-modal")
                    .absolute(80.0, 80.0)
                    .size(160.0, 100.0)
                    .role("dialog")
                    .label("Inner")
                    .fill(Color::WHITE)
                    .modal(true, |s: &mut S| s.inner_open = false)
                    .child(
                        button("inner-btn", 120.0, 40.0).on_press(|s: &mut S| s.inner_presses += 1),
                    );
                trig = trig.portal(POPOVERS, inner);
            }
            root = root.child(
                el().key("outer-modal")
                    .absolute(40.0, 40.0)
                    .size(280.0, 200.0)
                    .role("dialog")
                    .label("Outer")
                    .fill(Color::WHITE)
                    .modal(true, |s: &mut S| s.outer_open = false)
                    .child(trig)
                    .child(
                        button("outer-btn", 120.0, 40.0)
                            .absolute(40.0, 40.0)
                            .on_press(|s: &mut S| s.outer_presses += 1),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            outer_open: true,
            inner_open: true,
            ..S::default()
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(paint_pos(&rt, "inner-modal") > paint_pos(&rt, "outer-modal"));
    let (ix, iy) = center(&rt, "inner-btn");
    click(&mut rt, ix, iy);
    assert_eq!((rt.state.inner_presses, rt.state.outer_presses), (1, 0));

    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.inner_open && rt.state.outer_open);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.outer_open);
}

#[test]
fn modal_portal_traps_tab_and_nested_escape_restores_focus_in_order() {
    #[derive(Default)]
    struct S {
        outer: bool,
        inner: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut page_btn = button("page-btn", 100.0, 28.0).on_press(|s: &mut S| s.outer = true);
        if s.outer {
            let mut inner_trig =
                button("inner-trig", 100.0, 28.0).on_press(|s: &mut S| s.inner = true);
            if s.inner {
                let inner_dlg = col()
                    .key("inner-dlg")
                    .absolute(140.0, 100.0)
                    .size(180.0, 120.0)
                    .role("dialog")
                    .label("Inner dialog")
                    .fill(Color::WHITE)
                    .modal(true, |s: &mut S| s.inner = false)
                    .child(button("in-a", 120.0, 28.0))
                    .child(button("in-b", 120.0, 28.0));
                inner_trig = inner_trig.portal(POPOVERS, inner_dlg);
            }
            let outer_dlg = col()
                .key("outer-dlg")
                .absolute(60.0, 40.0)
                .size(280.0, 180.0)
                .role("dialog")
                .label("Outer dialog")
                .fill(Color::WHITE)
                .modal(true, |s: &mut S| s.outer = false)
                .child(button("out-a", 100.0, 28.0))
                .child(inner_trig);
            page_btn = page_btn.portal(MODALS, outer_dlg);
        }
        el().key("root")
            .size(500.0, 400.0)
            .child(
                col()
                    .child(page_btn)
                    .child(button("page-other", 100.0, 28.0)),
            )
            .child(overlay_host("modal-host", MODALS).escape_band(EscapeBand::MODAL))
            .child(overlay_host("pop-host", POPOVERS).escape_band(EscapeBand::POPOVER))
    }

    let mut rt = Runtime::new(S::default(), view, (500.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);

    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("page-btn"));
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("out-a"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-trig"));
    press_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused_key(&rt).as_deref(), Some("in-a"));

    // Tab wraps strictly inside inner-dlg.
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-b"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("in-a"));

    // Escape dismisses inner-dlg -> restores inner-trig, then outer-dlg -> restores page-btn.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.inner && rt.state.outer);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-trig"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.outer);
    assert_eq!(focused_key(&rt).as_deref(), Some("page-btn"));
}

#[test]
fn escape_band_precedence_and_target_default_band_inheritance() {
    #[derive(Default)]
    struct S {
        tip: bool,
        pop_a: bool,
        pop_b: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut owner = el().key("owner").size(40.0, 40.0);
        if s.tip {
            owner = owner.portal(
                TOOLTIPS,
                el().key("tip").size(80.0, 24.0).on_escape(|s: &mut S, _| {
                    s.tip = false;
                    s.log.push("tip");
                }),
            );
        }
        if s.pop_a {
            owner = owner.portal(
                POPOVERS,
                el().key("pop-a")
                    .size(80.0, 24.0)
                    .on_escape(|s: &mut S, _| {
                        s.pop_a = false;
                        s.log.push("pop-a");
                    }),
            );
        }
        if s.pop_b {
            owner = owner.portal(
                POPOVERS,
                el().key("pop-b")
                    .size(80.0, 24.0)
                    .on_escape(|s: &mut S, _| {
                        s.pop_b = false;
                        s.log.push("pop-b");
                    }),
            );
        }
        el().key("root")
            .size(300.0, 200.0)
            .child(owner)
            .child(overlay_host("tip-host", TOOLTIPS).escape_band(EscapeBand::TOOLTIP))
            .child(overlay_host("pop-host", POPOVERS).escape_band(EscapeBand::POPOVER))
    }

    let mut rt = Runtime::new(
        S {
            tip: true,
            pop_a: true,
            pop_b: true,
            log: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    for _ in 0..3 {
        press_key(&mut rt, Key::Escape);
    }
    assert_eq!(rt.state.log, vec!["tip", "pop-b", "pop-a"]);
}

#[test]
fn escape_band_between_modal_and_surface_respects_explicit_and_default_rules() {
    const LOW: EscapeBand = EscapeBand::new("low-panel", 50);
    #[derive(Default)]
    struct S {
        modal: bool,
        unbanded: bool,
        low: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(300.0, 200.0);
        if s.modal {
            let mut trig = button("trig", 80.0, 28.0);
            if s.low {
                trig = trig.portal(
                    POPOVERS,
                    el().key("low")
                        .size(60.0, 20.0)
                        .escape_band(LOW)
                        .on_escape(|s: &mut S, _| {
                            s.low = false;
                            s.log.push("low");
                        }),
                );
            }
            if s.unbanded {
                trig = trig.portal(
                    POPOVERS,
                    el().key("unbanded")
                        .size(60.0, 20.0)
                        .on_escape(|s: &mut S, _| {
                            s.unbanded = false;
                            s.log.push("unbanded");
                        }),
                );
            }
            root = root.child(
                col()
                    .key("dlg")
                    .size(200.0, 120.0)
                    .role("dialog")
                    .label("Modal")
                    .escape_band(EscapeBand::MODAL)
                    .modal(true, |s: &mut S| {
                        s.modal = false;
                        s.log.push("modal");
                    })
                    .child(trig),
            );
        }
        root.child(overlay_host("pop-host", POPOVERS))
    }

    // Unbanded on_escape inside a MODAL-banded dialog dismisses before the dialog.
    let mut rt = Runtime::new(
        S {
            modal: true,
            unbanded: true,
            low: false,
            log: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    press_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, vec!["unbanded", "modal"]);

    // Explicitly lower-banded surface (50) yields to explicitly higher-banded modal (100).
    let mut rt2 = Runtime::new(
        S {
            modal: true,
            unbanded: false,
            low: true,
            log: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt2);
    press_key(&mut rt2, Key::Escape);
    assert_eq!(rt2.state.log, vec!["modal"]);
}

#[test]
fn a11y_tree_emits_portal_exactly_once_with_owns_and_modal_isolation() {
    struct S {
        modal_open: bool,
        in_modal_pop: bool,
        bg_pop: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut bg = button("bg-trig", 80.0, 28.0);
        if s.bg_pop {
            bg = bg.portal(
                POPOVERS,
                col()
                    .key("bg-pop")
                    .role("dialog")
                    .label("Bg pop")
                    .size(120.0, 40.0)
                    .child(button("bg-pop-btn", 80.0, 24.0)),
            );
        }
        let mut root = el().key("root").size(500.0, 400.0).child(bg);
        if s.modal_open {
            let mut mt = button("m-trig", 80.0, 28.0);
            if s.in_modal_pop {
                mt = mt.portal(
                    POPOVERS,
                    col()
                        .key("m-pop")
                        .role("dialog")
                        .label("Modal pop")
                        .size(140.0, 60.0)
                        .child(button("m-pop-btn", 90.0, 24.0)),
                );
            }
            root = root.child(
                col()
                    .key("outer-modal")
                    .size(260.0, 180.0)
                    .role("dialog")
                    .label("Outer")
                    .modal(true, |_: &mut S| {})
                    .child(mt),
            );
        }
        root.child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            modal_open: true,
            in_modal_pop: true,
            bg_pop: true,
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_tree();
    assert_a11y_single_parent_invariant(&tree);
    let (pop_id, _) = ak_node(&tree, "m-pop");
    let (_, trig_ak) = ak_node(&tree, "m-trig");
    assert_eq!(trig_ak.owns(), &[pop_id]);
    assert!(!trig_ak.children().contains(&pop_id));
    assert!(ak_node(&tree, "pop-host").1.children().contains(&pop_id));
    assert_eq!(ak_nodes_by_key(&tree, "m-pop-btn").len(), 1);
    assert!(ak_nodes_by_key(&tree, "bg-trig").is_empty());
    assert!(ak_nodes_by_key(&tree, "bg-pop").is_empty());
    assert_eq!(
        find_json(&rt.accessibility_json(), "m-trig").unwrap()["owns"],
        json!(["m-pop"])
    );
}

#[test]
fn a11y_incremental_cache_clears_owns_on_close_and_deduplicates_explicit_owns() {
    struct S {
        open: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut trig = button("trig", 80.0, 28.0).owns("pop");
        if s.open {
            trig = trig.portal(
                POPOVERS,
                col()
                    .key("pop")
                    .role("dialog")
                    .label("Details")
                    .size(120.0, 50.0),
            );
        }
        el().key("root")
            .size(300.0, 200.0)
            .child(trig)
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(S { open: true }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("test");
    settle(&mut rt);
    let _ = rt.a11y_update();

    let open_tree = rt.accessibility_tree();
    assert_a11y_single_parent_invariant(&open_tree);
    let (pop_id, _) = ak_node(&open_tree, "pop");
    assert_eq!(ak_node(&open_tree, "trig").1.owns(), &[pop_id]);

    rt.update(|s, tx| {
        tx.instant();
        s.open = false;
    });
    settle(&mut rt);
    let _ = rt.a11y_update();

    let closed_tree = rt.accessibility_tree();
    assert_a11y_single_parent_invariant(&closed_tree);
    assert!(ak_nodes_by_key(&closed_tree, "pop").is_empty());
    assert!(ak_node(&closed_tree, "trig").1.owns().is_empty());
}

#[test]
fn a11y_role_omitted_portal_wrapper_and_popup_modal_keep_valid_single_relations() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let wrapped = el()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .child(el().key("hidden-scrim").a11y_hidden())
            .child(
                col()
                    .key("menu")
                    .role("menu")
                    .label("Actions")
                    .size(120.0, 60.0)
                    .modal(true, |_: &mut ()| {})
                    .child(
                        el().key("mi-1")
                            .role("menuitem")
                            .label("Copy")
                            .focusable(true)
                            .size(100.0, 24.0),
                    ),
            );
        el().key("root")
            .size(300.0, 200.0)
            .child(button("menu-trig", 80.0, 28.0).portal(POPOVERS, wrapped))
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tree = rt.accessibility_tree();
    assert_a11y_single_parent_invariant(&tree);
    let (menu_id, menu_ak) = ak_node(&tree, "menu");
    assert!(
        !menu_ak.is_modal(),
        "popup modal keeps trigger readable per WAI-ARIA"
    );
    assert!(ak_nodes_by_key(&tree, "hidden-scrim").is_empty());
    assert_eq!(ak_node(&tree, "menu-trig").1.owns(), &[menu_id]);
}

#[test]
fn provided_context_shadowed_at_trigger_flows_into_portal_memo_and_virtual_rows() {
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ThemeTag(&'static str);
    struct S {
        outer: Provided<ThemeTag>,
        inner: Provided<ThemeTag>,
        tick: u32,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.provide(&s.outer, |cx| {
            let section = cx.provide(&s.inner, |_| {
                memo("trigger-card", 1u32, || {
                    let tag = provided::<ThemeTag>().map(|p| p.0).unwrap_or("none");
                    let vscroll = col()
                        .key("portal-vscroll")
                        .size(160.0, 40.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            col()
                                .key("portal-vrows")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    1,
                                    20.0,
                                    |_: &S, i| format!("vrow-{i}").into(),
                                    |_: &S, _| {
                                        let rtag =
                                            provided::<ThemeTag>().map(|p| p.0).unwrap_or("none");
                                        el().key("vrow-inner")
                                            .h(20.0)
                                            .child(text(rtag).key("vrow-text"))
                                    },
                                ),
                        );
                    button("trig", 80.0, 28.0).portal(
                        POPOVERS,
                        col()
                            .key("pop")
                            .size(180.0, 80.0)
                            .child(text(tag).key("pop-text"))
                            .child(vscroll),
                    )
                })
            });
            el().key("root")
                .size(400.0, 300.0)
                .label(format!("tick-{}", s.tick))
                .child(section)
                .child(overlay_host("pop-host", POPOVERS))
        })
    }

    let mut rt = Runtime::new(
        S {
            outer: Provided::new(ThemeTag("outer")),
            inner: Provided::new(ThemeTag("inner-v1")),
            tick: 0,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(elem(&rt, "pop-text").text.as_deref(), Some("inner-v1"));
    assert_eq!(elem(&rt, "vrow-text").text.as_deref(), Some("inner-v1"));

    // Memo cache hit on unrelated commit keeps the portal mounted (cached Rc<Built> untouched).
    rt.update(|s, _| s.tick += 1);
    settle(&mut rt);
    assert_eq!(elem(&rt, "pop-text").text.as_deref(), Some("inner-v1"));
    assert_eq!(elem(&rt, "vrow-text").text.as_deref(), Some("inner-v1"));

    // Replacing shadowed Provided<T> invalidates memo and updates both eager and virtual content.
    rt.update(|s, _| s.inner = Provided::new(ThemeTag("inner-v2")));
    settle(&mut rt);
    assert_eq!(elem(&rt, "pop-text").text.as_deref(), Some("inner-v2"));
    assert_eq!(elem(&rt, "vrow-text").text.as_deref(), Some("inner-v2"));
}

#[test]
fn logical_owner_rtl_direction_and_focus_within_flow_across_portal() {
    #[derive(Default)]
    struct S {
        within_log: Vec<bool>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        let trig = button("trig", 80.0, 28.0)
            .on_focus_within_change(|s: &mut S, on, _| s.within_log.push(on))
            .portal(
                POPOVERS,
                col()
                    .key("pop")
                    .size(120.0, 40.0)
                    .child(button("pop-btn", 80.0, 28.0)),
            );
        el().key("root")
            .size(400.0, 300.0)
            .dir(Direction::Ltr)
            .child(row().key("rtl-zone").dir(Direction::Rtl).child(trig))
            .child(button("outside", 80.0, 28.0))
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    let pop_idx = node_index_by_key(&rt, "pop").unwrap();
    assert_eq!(rt.core().tree.nodes[pop_idx].flow, crate::el::Flow::Rtl);

    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("trig"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside"));
    press_key(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("pop-btn"));
    assert_eq!(rt.state.within_log, vec![true, false, true]);
}

#[test]
fn trigger_unmount_mid_open_and_mid_exit_cleans_up_without_origin_jump() {
    struct S {
        show_trigger: bool,
        pop_open: bool,
        pop_presses: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut slot = el().key("trig-slot").instant_changes();
        if s.show_trigger {
            let mut trig = button("trig", 80.0, 30.0).absolute(120.0, 90.0);
            if s.pop_open {
                trig = trig.portal(
                    POPOVERS,
                    col()
                        .key("pop")
                        .role("dialog")
                        .label("Animated menu")
                        .size(120.0, 50.0)
                        .fill(Color::WHITE)
                        .animated_changes()
                        .transition(Transition::opacity())
                        .anchored("trig", Side::Bottom, Align::Start, 4.0)
                        .on_escape(|s: &mut S, _| s.pop_open = false)
                        .child(
                            button("pop-btn", 100.0, 30.0).on_press(|s: &mut S| s.pop_presses += 1),
                        ),
                );
            }
            slot = slot.child(trig);
        }
        el().key("root")
            .size(500.0, 400.0)
            .child(
                button("drop-trigger", 100.0, 28.0)
                    .absolute(350.0, 10.0)
                    .on_press(|s: &mut S| s.show_trigger = false),
            )
            .child(slot)
            .child(overlay_host("pop-host", POPOVERS))
    }

    // 1. Trigger unmounts immediately while portal is already running an exit transition.
    let mut rt = Runtime::new(
        S {
            show_trigger: true,
            pop_open: true,
            pop_presses: 0,
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let open_rect = elem(&rt, "pop").rect;
    assert!(
        open_rect[0] >= 100.0 && open_rect[1] >= 100.0,
        "got {open_rect:?}"
    );
    let pop_id = rt.core().tree.nodes[node_index_by_key(&rt, "pop").unwrap()].id;

    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.016);
    assert!(!rt.state.pop_open);
    let exiting_idx =
        node_index_by_key(&rt, "pop").expect("portal should stay mounted while exiting");
    assert!(rt.core().subtree_exiting(exiting_idx));

    let (dx, dy) = center(&rt, "drop-trigger");
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.016);
    assert!(!rt.state.show_trigger);
    assert!(
        node_index_by_key(&rt, "trig")
            .is_none_or(|i| !rt.core().scene.contains(rt.core().tree.nodes[i].id)),
        "trigger unmounted immediately from scene via instant_changes"
    );
    rt.frame(0.016);

    if let Some(idx) = node_index_by_key(&rt, "pop") {
        let d = rt.core().paint.drawn[idx];
        assert!(
            (d[0] - open_rect[0]).abs() < 1.5 && (d[1] - open_rect[1]).abs() < 1.5,
            "exiting portal jumped from {open_rect:?} to {d:?}"
        );
        let tree = rt.accessibility_tree();
        assert_a11y_single_parent_invariant(&tree);
        assert!(ak_nodes_by_key(&tree, "pop").is_empty());
        rt.pointer_down(d[0] + 20.0, d[1] + 15.0);
        rt.pointer_up(d[0] + 20.0, d[1] + 15.0);
        rt.frame(0.016);
        assert_eq!(rt.state.pop_presses, 0);
    }

    for _ in 0..300 {
        rt.frame(0.016);
    }
    assert!(
        node_index_by_key(&rt, "pop").is_none(),
        "exiting portal must prune cleanly"
    );
    assert!(!rt.core().paint.last_anchor_targets.contains_key(&pop_id));

    // 2. Trigger unmounts directly while portal is still open.
    let mut rt2 = Runtime::new(
        S {
            show_trigger: true,
            pop_open: true,
            pop_presses: 0,
        },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt2);
    let pop_id2 = rt2.core().tree.nodes[node_index_by_key(&rt2, "pop").unwrap()].id;
    let (dx2, dy2) = center(&rt2, "drop-trigger");
    rt2.pointer_move(dx2, dy2);
    rt2.pointer_down(dx2, dy2);
    rt2.pointer_up(dx2, dy2);
    for _ in 0..300 {
        rt2.frame(0.016);
    }
    assert!(node_index_by_key(&rt2, "trig").is_none());
    assert!(node_index_by_key(&rt2, "pop").is_none());
    assert!(!rt2.core().paint.last_anchor_targets.contains_key(&pop_id2));
    assert_a11y_single_parent_invariant(&rt2.accessibility_tree());
}

#[test]
fn focus_restores_only_when_previous_owner_is_mounted_enabled_and_non_inert() {
    #[derive(Clone, Copy)]
    enum Outcome {
        Keep,
        Unmount,
        Disable,
        MakeInert,
    }
    struct S {
        show_trigger: bool,
        disabled: bool,
        inert: bool,
        open: bool,
        outcome: Outcome,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.no_focus_rescue();
        let mut root = el()
            .key("root")
            .size(400.0, 300.0)
            .child(button("other", 80.0, 28.0));
        if s.show_trigger {
            let mut trig = button("trig", 80.0, 28.0)
                .disabled(s.disabled)
                .on_press(|s: &mut S| s.open = true);
            if s.inert {
                trig = trig.inert();
            }
            if s.open {
                trig = trig.portal(
                    POPOVERS,
                    col()
                        .key("dlg")
                        .size(160.0, 80.0)
                        .role("dialog")
                        .label("Confirm")
                        .modal(true, |s: &mut S| s.open = false)
                        .child(button("confirm", 100.0, 28.0).on_press(|s: &mut S| {
                            s.open = false;
                            match s.outcome {
                                Outcome::Keep => {}
                                Outcome::Unmount => s.show_trigger = false,
                                Outcome::Disable => s.disabled = true,
                                Outcome::MakeInert => s.inert = true,
                            }
                        })),
                );
            }
            root = root.child(trig);
        }
        root.child(overlay_host("pop-host", POPOVERS))
    }

    for (outcome, expected) in [
        (Outcome::Keep, Some("trig")),
        (Outcome::Unmount, None),
        (Outcome::Disable, None),
        (Outcome::MakeInert, None),
    ] {
        let mut rt = Runtime::new(
            S {
                show_trigger: true,
                disabled: false,
                inert: false,
                open: false,
                outcome,
            },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        press_key(&mut rt, Key::Tab);
        press_key(&mut rt, Key::Tab);
        assert_eq!(focused_key(&rt).as_deref(), Some("trig"));
        press_key(&mut rt, Key::Text(" ".into()));
        assert_eq!(focused_key(&rt).as_deref(), Some("confirm"));
        press_key(&mut rt, Key::Text(" ".into()));
        assert!(!rt.state.open);
        assert_eq!(focused_key(&rt).as_deref(), expected);
    }
}

#[test]
fn sibling_portals_keep_distinct_identities_and_focus_return_stays_on_owner() {
    struct S {
        open_a: bool,
        open_b: bool,
        open_b2: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut a = button("trig-a", 80.0, 28.0);
        if s.open_a {
            a = a.portal(
                POPOVERS,
                col()
                    .key("menu")
                    .size(80.0, 30.0)
                    .child(button("a-item", 60.0, 24.0)),
            );
        }
        let mut b = button("trig-b", 80.0, 28.0);
        if s.open_b {
            b = b.portal(
                POPOVERS,
                col()
                    .key("menu")
                    .size(80.0, 30.0)
                    .child(button("b-item", 60.0, 24.0).focus_selected(true)),
            );
        }
        if s.open_b2 {
            b = b.portal(
                POPOVERS,
                col()
                    .key("menu-2")
                    .size(80.0, 30.0)
                    .focus_return("trig-b")
                    .on_escape(|s: &mut S, _| s.open_b2 = false)
                    .child(button("b2-item", 60.0, 24.0)),
            );
        }
        el().key("root")
            .size(400.0, 300.0)
            .child(row().child(a).child(b))
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            open_a: true,
            open_b: true,
            open_b2: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let b_item_before = rt.core().tree.nodes[node_index_by_key(&rt, "b-item").unwrap()].id;
    let menu_ids: HashSet<_> = rt
        .core()
        .tree
        .nodes
        .iter()
        .filter(|n| n.key.as_deref() == Some("menu"))
        .map(|n| n.id)
        .collect();
    assert_eq!(
        menu_ids.len(),
        2,
        "two triggers sharing key \"menu\" must keep distinct NodeIds"
    );

    rt.update(|s, tx| {
        tx.instant();
        s.open_a = false;
    });
    settle(&mut rt);
    assert_eq!(
        b_item_before,
        rt.core().tree.nodes[node_index_by_key(&rt, "b-item").unwrap()].id
    );

    // focus_return("trig-b") returns to trig-b, not sibling portal b-item (focus_selected).
    rt.update(|_, tx| tx.focus("b2-item", true));
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.open_b2);
    assert_eq!(focused_key(&rt).as_deref(), Some("trig-b"));
}

#[test]
fn missing_empty_duplicate_and_cyclic_overlay_targets_degrade_safely() {
    #[derive(Clone, Copy)]
    enum Mode {
        Missing,
        Mounted,
        EmptyName,
        Duplicate,
        SelfCyclic,
    }
    struct S {
        mode: Mode,
        pop_open: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut trig = button("trig", 80.0, 28.0);
        if s.pop_open {
            match s.mode {
                Mode::Missing | Mode::Mounted => {
                    trig = trig.portal(
                        MISSING,
                        col()
                            .key("pop")
                            .role("dialog")
                            .label("Fallback")
                            .size(120.0, 60.0)
                            .fill(Color::WHITE)
                            .on_escape(|s: &mut S, _| s.pop_open = false)
                            .child(button("pop-ok", 80.0, 24.0)),
                    );
                }
                Mode::EmptyName => {
                    trig = trig.portal(
                        OverlayTarget::new(""),
                        col()
                            .key("pop")
                            .role("dialog")
                            .label("Empty")
                            .size(80.0, 40.0),
                    );
                }
                Mode::Duplicate => {
                    trig = trig.portal(
                        POPOVERS,
                        col()
                            .key("pop")
                            .role("dialog")
                            .label("Dup")
                            .size(80.0, 40.0),
                    );
                }
                Mode::SelfCyclic => {
                    let cyc = OverlayTarget::new("self-cycle");
                    trig = trig.portal(
                        cyc.clone(),
                        col()
                            .key("pop")
                            .role("dialog")
                            .label("Cyclic")
                            .size(80.0, 40.0)
                            .overlay_target(cyc),
                    );
                }
            }
        }
        let mut root = el().key("root").size(400.0, 300.0).child(trig);
        match s.mode {
            Mode::Mounted => {
                root = root.child(overlay_host("host-now-mounted", MISSING));
            }
            Mode::Duplicate => {
                root = root
                    .child(overlay_host("first-host", POPOVERS))
                    .child(overlay_host("second-host", POPOVERS));
            }
            Mode::Missing | Mode::EmptyName | Mode::SelfCyclic => {}
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            mode: Mode::Missing,
            pop_open: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.portal_warnings().len(), 1);
    assert!(rt.portal_warnings()[0].contains("missing-layer"));
    assert!(
        rt.core().tree.nodes[node_index_by_key(&rt, "pop").unwrap()]
            .portal_meta()
            .unwrap()
            .fallback
    );
    assert_a11y_single_parent_invariant(&rt.accessibility_tree());

    rt.update(|_, tx| tx.focus("pop-ok", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("pop-ok"));

    rt.update(|s, tx| {
        tx.instant();
        s.mode = Mode::Mounted;
    });
    settle(&mut rt);
    assert!(rt.portal_warnings().is_empty());
    let pop_idx = node_index_by_key(&rt, "pop").unwrap();
    assert_eq!(
        rt.core().tree.nodes[pop_idx].parent,
        node_index_by_key(&rt, "host-now-mounted")
    );
    assert!(
        !rt.core().tree.nodes[pop_idx]
            .portal_meta()
            .unwrap()
            .fallback
    );

    rt.update(|s, tx| {
        tx.instant();
        s.mode = Mode::EmptyName;
    });
    settle(&mut rt);
    assert_eq!(rt.portal_warnings().len(), 1);
    assert!(rt.portal_warnings()[0].contains("empty OverlayTarget"));

    rt.update(|s, tx| {
        tx.instant();
        s.mode = Mode::Duplicate;
    });
    settle(&mut rt);
    assert_eq!(rt.portal_warnings().len(), 1);
    assert!(rt.portal_warnings()[0].contains("duplicate OverlayTarget"));
    assert_eq!(
        rt.core().tree.nodes[node_index_by_key(&rt, "pop").unwrap()].parent,
        node_index_by_key(&rt, "second-host")
    );

    rt.update(|s, tx| {
        tx.instant();
        s.mode = Mode::SelfCyclic;
    });
    settle(&mut rt);
    assert_eq!(rt.portal_warnings().len(), 1);
    assert!(
        rt.core().tree.nodes[node_index_by_key(&rt, "pop").unwrap()]
            .portal_meta()
            .unwrap()
            .fallback
    );
    assert_a11y_single_parent_invariant(&rt.accessibility_tree());

    rt.update(|s, tx| {
        tx.instant();
        s.mode = Mode::Missing;
    });
    settle(&mut rt);
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.pop_open);
}

#[test]
fn portal_path_segment_escaping_stays_injective() {
    use super::super::path::{
        decode_key_segment, is_portal_segment, keyed_suffix_matches, node_path, push_portal_root,
    };

    use crate::el::PortalSlot;
    assert!(is_portal_segment("#p") && is_portal_segment("#p0") && is_portal_segment("#p42"));
    assert!(!is_portal_segment("#panel"));
    assert_eq!(decode_key_segment("#p"), None);
    assert_eq!(decode_key_segment("#p0"), None);

    for raw in ["#p", "#p0"] {
        let literal = node_path("root/trig", Some(raw), 0);
        assert!(
            literal.starts_with("root/trig/#!"),
            "expected {raw:?} escaped: {literal}"
        );
        assert_eq!(
            decode_key_segment(literal.strip_prefix("root/trig/").unwrap()).as_deref(),
            Some(raw)
        );
    }

    let mut unkeyed = String::new();
    push_portal_root(
        &mut unkeyed,
        "root/trig",
        PortalSlot::Unkeyed { ordinal: 0 },
        None,
    );
    assert_eq!(unkeyed, "root/trig/#p0/#0");

    let mut keyed = String::new();
    push_portal_root(
        &mut keyed,
        "root/trig",
        PortalSlot::Keyed { dup: 0 },
        Some("menu"),
    );
    assert_eq!(keyed, "root/trig/#p/menu");
    assert!(keyed_suffix_matches(&keyed, "trig/menu"));

    let mut keyed_dup = String::new();
    push_portal_root(
        &mut keyed_dup,
        "root/trig",
        PortalSlot::Keyed { dup: 1 },
        Some("menu"),
    );
    assert_eq!(keyed_dup, "root/trig/#p1/menu");
    assert_ne!(keyed_dup, unkeyed);

    let owned = OverlayTarget::owned("dynamic");
    assert_eq!(OverlayTarget::from(&owned).name(), "dynamic");
    assert_eq!(format!("{owned}"), "dynamic");
    assert_eq!(EscapeBand::default(), EscapeBand::DEFAULT);
    assert!(EscapeBand::TOOLTIP.rank() > EscapeBand::POPOVER.rank());
    assert!(EscapeBand::POPOVER.rank() > EscapeBand::MODAL.rank());
    assert!(EscapeBand::MODAL.rank() > EscapeBand::DEFAULT.rank());
    assert_eq!(EscapeBand::POPOVER.name(), "popover");
}
