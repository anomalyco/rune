//! Headless integration tests for same-window inline portals ([`El::portal`],
//! [`El::overlay_target`], [`OverlayTarget`], and [`EscapeBand`]).

use std::collections::{HashMap, HashSet};

use accesskit::{Node as AkNode, NodeId as AkId, TreeUpdate};
use serde_json::{Value, json};

use crate::{
    Align, Color, Cx, El, Env, EscapeBand, Key, KeyEvent, Mods, OverlayTarget, Runtime, ScrollSpec,
    Side, col, el,
};

pub(super) const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
const TOOLTIPS: OverlayTarget = OverlayTarget::new("tooltips");
const MODALS: OverlayTarget = OverlayTarget::new("modals");
pub(super) const MISSING: OverlayTarget = OverlayTarget::new("missing-layer");

pub(super) fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        rt.frame(0.016);
    }
}

pub(super) fn button(key: &str, w: f32, h: f32) -> El {
    el().key(key)
        .size(w, h)
        .role("button")
        .label(key)
        .focusable(true)
        .fill(Color::WHITE)
}

pub(super) fn overlay_host(key: &str, target: OverlayTarget) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .overlay_target(target)
}

pub(super) fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("expected live element keyed {key:?}"))
}

pub(super) fn center<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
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

pub(super) fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

pub(super) fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

pub(super) fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<usize> {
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
            .position(|&i| i as usize == idx)
            .unwrap_or_else(|| panic!("node {idx} ({key:?}) missing from layer_paint_order"))
    }
}

pub(super) fn ak_nodes_by_key<'a>(tree: &'a TreeUpdate, key: &str) -> Vec<(AkId, &'a AkNode)> {
    tree.nodes
        .iter()
        .filter(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .collect()
}

pub(super) fn ak_node<'a>(tree: &'a TreeUpdate, key: &str) -> (AkId, &'a AkNode) {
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
pub(super) fn assert_a11y_single_parent_invariant(tree: &TreeUpdate) {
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
    assert_eq!(rt.core().tree.nodes[pop_idx].parent(), Some(host_idx));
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
                    .on_press(|_: &mut S| {})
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
