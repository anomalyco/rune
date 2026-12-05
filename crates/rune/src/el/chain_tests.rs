//! Composable `El::chain_*` handler registration, ordering, short-circuiting, role promotion,
//! `Tx` flag merging, multi-state `States::reborrow`, and single-node preservation.

use std::cell::RefCell;
use std::rc::Rc;

use super::Tx;
use crate::states::States;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollPos, ScrollSpec, col, el};

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    let Some(info) = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)) else {
        panic!("missing element keyed {key:?}");
    };
    info
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = element_by_key(rt, key).rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn chaining_does_not_grow_el_or_tx() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn chain_on_press_tx_empty_slot_promotes_role_and_preserves_existing_roles() {
    let fresh = el().chain_on_press_tx(|_: &mut (), _| {});
    assert_eq!(fresh.role_name(), "button");

    let explicit = el().role("menuitem").chain_on_press_tx(|_: &mut (), _| {});
    assert_eq!(explicit.role_name(), "menuitem");

    // Chaining onto an element that already has a press handler preserves its role
    // (for example, `on_background_press_tx` or an explicit `.role("group")`).
    let bg = el()
        .on_background_press_tx(|_: &mut (), _| {})
        .chain_on_press_tx(|_: &mut (), _| {});
    assert_eq!(bg.role_name(), "group");

    let grouped = el()
        .on_press_tx(|_: &mut (), _| {})
        .role("group")
        .chain_on_press_tx(|_: &mut (), _| {});
    assert_eq!(grouped.role_name(), "group");
}

#[test]
fn chain_on_press_tx_runs_empty_two_and_three_layers_in_order_without_wrappers() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(240.0, 160.0)
            .child(
                el().key("single")
                    .size(200.0, 40.0)
                    .chain_on_press_tx(|s: &mut S, _| s.log.push("s1")),
            )
            .child(
                el().key("pair")
                    .size(200.0, 40.0)
                    .on_press_tx(|s: &mut S, _| s.log.push("p1"))
                    .chain_on_press_tx(|s: &mut S, _| s.log.push("p2")),
            )
            .child(
                el().key("triple")
                    .size(200.0, 40.0)
                    .chain_on_press_tx(|s: &mut S, _| s.log.push("t1"))
                    .chain_on_press_tx(|s: &mut S, _| s.log.push("t2"))
                    .chain_on_press_tx(|s: &mut S, _| s.log.push("t3")),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Root + 3 buttons: zero wrapper elements created.
    assert_eq!(rt.elements().len(), 4);
    assert_eq!(element_by_key(&rt, "single").role, "button");
    assert_eq!(element_by_key(&rt, "pair").role, "button");
    assert_eq!(element_by_key(&rt, "triple").role, "button");

    click_key(&mut rt, "single");
    assert_eq!(rt.state.log, ["s1"]);

    rt.state.log.clear();
    click_key(&mut rt, "pair");
    assert_eq!(rt.state.log, ["p1", "p2"]);

    rt.state.log.clear();
    click_key(&mut rt, "triple");
    assert_eq!(rt.state.log, ["t1", "t2", "t3"]);
}

#[test]
fn chain_on_press_tx_preserves_on_press_tx_any_and_merges_tx_flags() {
    #[derive(Clone, Copy)]
    enum Mode {
        Full,
        Local,
        Live,
    }
    let apply = |mode: Mode, tx: &mut Tx| match mode {
        Mode::Full => {}
        Mode::Local => tx.local_only(),
        Mode::Live => tx.live_only(),
    };

    let cases = [
        (Mode::Live, Mode::Live, true, false),
        (Mode::Live, Mode::Local, false, true),
        (Mode::Local, Mode::Live, false, true),
        (Mode::Local, Mode::Local, false, true),
        (Mode::Live, Mode::Full, false, false),
        (Mode::Full, Mode::Live, false, false),
        (Mode::Local, Mode::Full, false, false),
        (Mode::Full, Mode::Local, false, false),
        (Mode::Full, Mode::Full, false, false),
    ];

    for (first, second, want_live, want_local) in cases {
        let log = Rc::new(RefCell::new(Vec::new()));
        let log_a = log.clone();
        let node = el()
            .on_press_tx_any(move |tx| {
                log_a.borrow_mut().push("any");
                apply(first, tx);
            })
            .chain_on_press_tx(move |s: &mut Vec<&'static str>, tx| {
                s.push("typed");
                apply(second, tx);
            });
        let Some(handler) = node.handlers.on_press.clone() else {
            panic!("missing on_press handler");
        };
        let mut state: Vec<&'static str> = Vec::new();
        let mut tx = Tx::default();
        handler(States::one(&mut state), &mut tx);
        assert_eq!(*log.borrow(), ["any"]);
        assert_eq!(state, ["typed"]);
        assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));
    }
}

#[test]
fn chain_on_key_empty_slot_runs_and_bubbles_inner_first_with_short_circuit() {
    #[derive(Default)]
    struct S {
        consume_1: bool,
        consume_2: bool,
        log: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                el().key("empty")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .chain_on_key(|s: &mut S, _, _| {
                        s.log.push("empty-only");
                        true
                    }),
            )
            .child(
                el().key("chained")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_key(|s: &mut S, _, tx| {
                        s.log.push("k1");
                        // Returning false must retract a speculative live_only flag.
                        tx.live_only();
                        s.consume_1
                    })
                    .chain_on_key(|s: &mut S, _, _| {
                        s.log.push("k2");
                        s.consume_2
                    })
                    .chain_on_key(|s: &mut S, _, _| {
                        s.log.push("k3");
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Empty-slot `chain_on_key` behaves like `on_key`.
    rt.update(|_, tx| tx.focus("empty", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["empty-only"]);

    // Focus the 3-layer chained control.
    rt.state.log.clear();
    rt.update(|_, tx| tx.focus("chained", true));
    rt.frame(0.0);

    // All return false: runs k1 -> k2 -> k3 in registration order.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["k1", "k2", "k3"]);

    // Innermost k1 consumes: short-circuits k2 and k3.
    rt.state.log.clear();
    rt.state.consume_1 = true;
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["k1"]);

    // k1 declines, k2 consumes: runs k1 -> k2 and short-circuits k3.
    rt.state.log.clear();
    rt.state.consume_1 = false;
    rt.state.consume_2 = true;
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["k1", "k2"]);
}

#[test]
fn chain_on_key_clears_declined_handler_tx_flags() {
    let node = el()
        .on_key(|_: &mut (), _, tx| {
            tx.live_only();
            tx.local_only();
            false
        })
        .chain_on_key(|_: &mut (), _, _| true);
    let Some(handler) = node.cold.focus.key.clone() else {
        panic!("missing key handler");
    };
    let mut state = ();
    let mut tx = Tx::default();
    let ev = KeyEvent { key: Key::Escape, mods: Mods::default() };
    assert!(handler(States::one(&mut state), &ev, &mut tx));
    assert!(!tx.live_only);
    assert!(!tx.local_only);
}

#[test]
fn chain_on_key_keeps_same_single_node_id_and_element_path() {
    struct S {
        chained: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut target = el()
            .key("target")
            .size(120.0, 40.0)
            .focusable(true)
            .on_key(|_: &mut S, _, _| false);
        if s.chained {
            target = target.chain_on_key(|_: &mut S, _, _| true);
        }
        col().key("root").size(200.0, 100.0).child(target)
    }

    let mut rt = Runtime::new(S { chained: false }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let before_count = rt.elements().len();
    let before_path = element_by_key(&rt, "target").path;
    let Some(before_id) = rt.core().node(&before_path).map(|n| n.id) else {
        panic!("missing target node before chaining");
    };

    rt.update(|s, _| s.chained = true);
    rt.frame(0.0);
    let after_count = rt.elements().len();
    let after_path = element_by_key(&rt, "target").path;
    let Some(after_id) = rt.core().node(&after_path).map(|n| n.id) else {
        panic!("missing target node after chaining");
    };

    assert_eq!(before_count, 2);
    assert_eq!(after_count, before_count);
    assert_eq!(after_path, before_path);
    assert_eq!(after_id, before_id);
}

#[test]
fn chain_on_key_preview_runs_outer_first_and_short_circuits() {
    #[derive(Default)]
    struct S {
        consume_3: bool,
        consume_2: bool,
        log: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 120.0)
            .child(
                el().key("empty")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .chain_on_key_preview(|s: &mut S, _, _| {
                        s.log.push("preview-only");
                        true
                    }),
            )
            .child(
                el().key("chained")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_key_preview(|s: &mut S, _, _| {
                        s.log.push("p1");
                        false
                    })
                    .chain_on_key_preview(|s: &mut S, _, _| {
                        s.log.push("p2");
                        s.consume_2
                    })
                    .chain_on_key_preview(|s: &mut S, _, tx| {
                        s.log.push("p3");
                        tx.live_only();
                        s.consume_3
                    })
                    .on_key(|s: &mut S, _, _| {
                        s.log.push("bubble-key");
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Empty-slot `chain_on_key_preview` behaves like `on_key_preview`.
    rt.update(|_, tx| tx.focus("empty", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["preview-only"]);

    rt.state.log.clear();
    rt.update(|_, tx| tx.focus("chained", true));
    rt.frame(0.0);

    // Capture order: outermost (p3) -> middle (p2) -> innermost (p1) -> bubble-key.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["p3", "p2", "p1", "bubble-key"]);

    // Outermost p3 consumes: skips p2, p1, and bubbling on_key.
    rt.state.log.clear();
    rt.state.consume_3 = true;
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["p3"]);

    // p3 declines, p2 consumes: runs p3 -> p2 and skips p1 and bubbling on_key.
    rt.state.log.clear();
    rt.state.consume_3 = false;
    rt.state.consume_2 = true;
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.log, ["p3", "p2"]);
}

#[test]
fn chain_on_key_preview_clears_declined_outer_tx_flags() {
    let node = el()
        .on_key_preview(|_: &mut (), _, _| true)
        .chain_on_key_preview(|_: &mut (), _, tx| {
            tx.live_only();
            tx.local_only();
            false
        });
    let Some(handler) = node.cold.focus.key_preview.clone() else {
        panic!("missing key_preview handler");
    };
    let mut state = ();
    let mut tx = Tx::default();
    let ev = KeyEvent { key: Key::Escape, mods: Mods::default() };
    assert!(handler(States::one(&mut state), &ev, &mut tx));
    assert!(!tx.live_only);
    assert!(!tx.local_only);
}

#[test]
fn chain_on_focus_change_and_focus_within_change_fire_all_layers_on_focus_and_blur() {
    #[derive(Default)]
    struct S {
        log: Vec<(&'static str, bool, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 200.0)
            .child(
                el().key("solo")
                    .size(100.0, 30.0)
                    .focusable(true)
                    .chain_on_focus_change(|s: &mut S, f, tx| s.log.push(("solo", f, tx.focus_visible()))),
            )
            .child(
                col().key("panel")
                    .size(200.0, 100.0)
                    .chain_on_focus_within_change(|s: &mut S, w, tx| {
                        s.log.push(("within-1", w, tx.focus_visible()));
                    })
                    .chain_on_focus_within_change(|s: &mut S, w, tx| {
                        s.log.push(("within-2", w, tx.focus_visible()));
                    })
                    .chain_on_focus_within_change(|s: &mut S, w, tx| {
                        s.log.push(("within-3", w, tx.focus_visible()));
                    })
                    .child(
                        el().key("item-a")
                            .size(100.0, 30.0)
                            .focusable(true)
                            .on_focus_change(|s: &mut S, f, tx| s.log.push(("a-1", f, tx.focus_visible())))
                            .chain_on_focus_change(|s: &mut S, f, tx| s.log.push(("a-2", f, tx.focus_visible())))
                            .chain_on_focus_change(|s: &mut S, f, tx| s.log.push(("a-3", f, tx.focus_visible()))),
                    )
                    .child(el().key("item-b").size(100.0, 30.0).focusable(true)),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    // Empty-slot `chain_on_focus_change` on solo.
    rt.update(|_, tx| tx.focus("solo", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, [("solo", true, true)]);
    rt.state.log.clear();

    // Move focus into panel -> item-a: solo blurs, item-a (3 layers) and panel within (3 layers) enter.
    rt.update(|_, tx| tx.focus("item-a", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [
            ("solo", false, true),
            ("a-1", true, true),
            ("a-2", true, true),
            ("a-3", true, true),
            ("within-1", true, true),
            ("within-2", true, true),
            ("within-3", true, true),
        ]
    );
    rt.state.log.clear();

    // Sibling move inside panel: item-a blurs (3 layers), panel focus_within stays silent.
    rt.update(|_, tx| tx.focus("item-b", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [("a-1", false, true), ("a-2", false, true), ("a-3", false, true)]
    );
    rt.state.log.clear();

    // Leave panel back to solo: panel focus_within fires false across all 3 layers.
    rt.update(|_, tx| tx.focus("solo", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.log,
        [
            ("within-1", false, false),
            ("within-2", false, false),
            ("within-3", false, false),
            ("solo", true, false),
        ]
    );
}

#[test]
fn chain_on_layout_tx_and_drawn_layout_tx_deliver_rects_in_order() {
    #[derive(Default)]
    struct S {
        top: f32,
        layout_log: Vec<(&'static str, [f32; 4])>,
        drawn_log: Vec<(&'static str, [f32; 4])>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 240.0)
            .child(el().key("spacer").size(300.0, s.top))
            .child(
                el().key("box-empty")
                    .size(80.0, 20.0)
                    .chain_on_layout_tx(|s: &mut S, r, _| s.layout_log.push(("empty", r)))
                    .chain_on_drawn_layout_tx(|s: &mut S, r, _| s.drawn_log.push(("empty", r))),
            )
            .child(
                el().key("box-chain")
                    .size(120.0, 40.0)
                    .on_layout_tx(|s: &mut S, r, _| s.layout_log.push(("l1", r)))
                    .chain_on_layout_tx(|s: &mut S, r, _| s.layout_log.push(("l2", r)))
                    .chain_on_layout_tx(|s: &mut S, r, _| s.layout_log.push(("l3", r)))
                    .on_drawn_layout_tx(|s: &mut S, r, _| s.drawn_log.push(("d1", r)))
                    .chain_on_drawn_layout_tx(|s: &mut S, r, _| s.drawn_log.push(("d2", r)))
                    .chain_on_drawn_layout_tx(|s: &mut S, r, _| s.drawn_log.push(("d3", r))),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 1.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(
        rt.state.layout_log,
        [
            ("empty", [0.0, 0.0, 80.0, 20.0]),
            ("l1", [0.0, 20.0, 120.0, 40.0]),
            ("l2", [0.0, 20.0, 120.0, 40.0]),
            ("l3", [0.0, 20.0, 120.0, 40.0]),
        ]
    );
    assert_eq!(
        rt.state.drawn_log,
        [
            ("empty", [0.0, 0.0, 80.0, 20.0]),
            ("d1", [0.0, 20.0, 120.0, 40.0]),
            ("d2", [0.0, 20.0, 120.0, 40.0]),
            ("d3", [0.0, 20.0, 120.0, 40.0]),
        ]
    );

    #[cfg(debug_assertions)]
    {
        let empty_path = element_by_key(&rt, "box-empty").path;
        let chain_path = element_by_key(&rt, "box-chain").path;
        let Some(empty_h) = rt.core().node(&empty_path).and_then(|n| n.handlers.get()) else {
            panic!("missing box-empty handlers");
        };
        let Some(chain_h) = rt.core().node(&chain_path).and_then(|n| n.handlers.get()) else {
            panic!("missing box-chain handlers");
        };
        assert!(empty_h.sites.layout.is_some());
        assert!(empty_h.sites.drawn_layout.is_some());
        let Some(layout_site) = chain_h.sites.layout else {
            panic!("missing box-chain layout site");
        };
        let Some(drawn_site) = chain_h.sites.drawn_layout else {
            panic!("missing box-chain drawn_layout site");
        };
        // First registered site (`on_layout_tx` / `on_drawn_layout_tx`) is preserved across chaining.
        assert!(layout_site.file().ends_with("chain_tests.rs"));
        assert!(drawn_site.file().ends_with("chain_tests.rs"));
        assert!(layout_site.line() < drawn_site.line());
    }

    // Move elements down and let the default layout frame spring settle so `on_drawn_layout_tx`
    // fires alongside `on_layout_tx` with the updated resting rect.
    rt.state.layout_log.clear();
    rt.state.drawn_log.clear();
    rt.update(|s, _| s.top = 50.0);
    for _ in 0..30 {
        rt.frame(0.1);
    }

    assert_eq!(
        rt.state.layout_log,
        [
            ("empty", [0.0, 50.0, 80.0, 20.0]),
            ("l1", [0.0, 70.0, 120.0, 40.0]),
            ("l2", [0.0, 70.0, 120.0, 40.0]),
            ("l3", [0.0, 70.0, 120.0, 40.0]),
        ]
    );
    assert_eq!(
        rt.state.drawn_log,
        [
            ("empty", [0.0, 50.0, 80.0, 20.0]),
            ("d1", [0.0, 70.0, 120.0, 40.0]),
            ("d2", [0.0, 70.0, 120.0, 40.0]),
            ("d3", [0.0, 70.0, 120.0, 40.0]),
        ]
    );
}

#[test]
fn chain_scroll_offset_is_public_and_runs_observers_in_order() {
    struct S {
        log: Rc<RefCell<Vec<(&'static str, f32)>>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let a = s.log.clone();
        let b = s.log.clone();
        let c = s.log.clone();
        col()
            .key("scroller")
            .size(200.0, 100.0)
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos: ScrollPos| a.borrow_mut().push(("s1", pos.offset[1])))
            .chain_scroll_offset(move |pos: ScrollPos| b.borrow_mut().push(("s2", pos.offset[1])))
            .chain_scroll_offset(move |pos: ScrollPos| c.borrow_mut().push(("s3", pos.offset[1])))
            .child(el().size(200.0, 400.0))
    }

    let log: Rc<RefCell<Vec<(&'static str, f32)>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(S { log: log.clone() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(*log.borrow(), [("s1", 0.0), ("s2", 0.0), ("s3", 0.0)]);

    log.borrow_mut().clear();
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 40.0));
    rt.frame(0.0);
    assert_eq!(*log.borrow(), [("s1", 40.0), ("s2", 40.0), ("s3", 40.0)]);

    // Empty-slot `chain_scroll_offset` works without a preceding `on_scroll_offset`.
    let solo = Rc::new(RefCell::new(Vec::new()));
    let solo_cb = solo.clone();
    let empty_el = el().chain_scroll_offset(move |pos: ScrollPos| solo_cb.borrow_mut().push(pos.offset[1]));
    let Some(obs) = empty_el.handlers.on_scroll_offset.clone() else {
        panic!("missing scroll_offset observer");
    };
    obs(ScrollPos { offset: [0.0, 12.5], ..ScrollPos::default() });
    assert_eq!(*solo.borrow(), [12.5]);
}

#[test]
fn chained_handlers_reborrow_across_distinct_state_types() {
    #[derive(Default)]
    struct StateA {
        hits: Vec<&'static str>,
    }
    #[derive(Default)]
    struct StateB {
        hits: Vec<&'static str>,
    }

    let node = el()
        .on_press_tx(|a: &mut StateA, _| a.hits.push("press-a"))
        .chain_on_press_tx(|b: &mut StateB, _| b.hits.push("press-b"))
        .on_focus_change(|a: &mut StateA, f, _| {
            if f {
                a.hits.push("focus-a");
            }
        })
        .chain_on_focus_change(|b: &mut StateB, f, _| {
            if f {
                b.hits.push("focus-b");
            }
        })
        .on_focus_within_change(|a: &mut StateA, w, _| {
            if w {
                a.hits.push("within-a");
            }
        })
        .chain_on_focus_within_change(|b: &mut StateB, w, _| {
            if w {
                b.hits.push("within-b");
            }
        })
        .on_layout_tx(|a: &mut StateA, _, _| a.hits.push("layout-a"))
        .chain_on_layout_tx(|b: &mut StateB, _, _| b.hits.push("layout-b"))
        .on_drawn_layout_tx(|a: &mut StateA, _, _| a.hits.push("drawn-a"))
        .chain_on_drawn_layout_tx(|b: &mut StateB, _, _| b.hits.push("drawn-b"))
        .on_key(|a: &mut StateA, _, _| {
            a.hits.push("key-a");
            false
        })
        .chain_on_key(|b: &mut StateB, _, _| {
            b.hits.push("key-b");
            true
        })
        .on_key_preview(|a: &mut StateA, _, _| {
            a.hits.push("preview-a");
            true
        })
        .chain_on_key_preview(|b: &mut StateB, _, _| {
            b.hits.push("preview-b");
            false
        });

    let mut a = StateA::default();
    let mut b = StateB::default();
    let mut tx = Tx::default();
    let ev = KeyEvent { key: Key::Escape, mods: Mods::default() };
    let rect = [1.0, 2.0, 3.0, 4.0];

    let Some(h) = node.handlers.get() else { panic!("missing handlers") };
    if let Some(f) = &h.on_press { f(States::two(&mut a, &mut b), &mut tx); }
    if let Some(f) = &h.on_focus_change { f(States::two(&mut a, &mut b), true, &mut tx); }
    if let Some(f) = &h.on_focus_within_change { f(States::two(&mut a, &mut b), true, &mut tx); }
    if let Some(f) = &h.on_layout { f(States::two(&mut a, &mut b), rect, &mut tx); }
    if let Some(f) = &h.on_drawn_layout { f(States::two(&mut a, &mut b), rect, &mut tx); }
    let Some(kf) = &node.cold.focus.key else { panic!("missing key") };
    assert!(kf(States::two(&mut a, &mut b), &ev, &mut tx));
    let Some(pf) = &node.cold.focus.key_preview else { panic!("missing key_preview") };
    assert!(pf(States::two(&mut a, &mut b), &ev, &mut tx));

    assert_eq!(
        a.hits,
        ["press-a", "focus-a", "within-a", "layout-a", "drawn-a", "key-a", "preview-a"]
    );
    assert_eq!(
        b.hits,
        ["press-b", "focus-b", "within-b", "layout-b", "drawn-b", "key-b", "preview-b"]
    );
}