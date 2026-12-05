//! Composable `El::chain_*` handler registration, ordering, short-circuiting, role promotion,
//! `Tx` flag merging, multi-state `States::reborrow`, and single-node preservation.

use std::cell::RefCell;
use std::rc::Rc;

use super::Tx;
use crate::states::States;
use crate::{
    Cx, El, Env, Key, KeyEvent, KeyHandler, Mods, Runtime, ScrollPos, ScrollSpec, TextEdit,
    TextStyle, TxHandler, col, el, text_input,
};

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

#[test]
fn chain_on_input_key_empty_two_and_three_layers_and_plain_noop() {
    let plain = el()
        .chain_on_input_key(|_: &mut (), _, _| true)
        .chain_on_input_key_handler(KeyHandler::any(|_, _| true));
    assert!(plain.cold.get().is_none());

    #[derive(Default)]
    struct S { empty: TextEdit, pair: TextEdit, triple: TextEdit, take_1: bool, take_2: bool, log: Vec<&'static str> }
    fn mk(k: &str, e: &TextEdit) -> El { text_input(e, TextStyle::new(14.0, 400.0)).key(k).single_line().size(180.0, 30.0) }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(mk("empty", &s.empty).on_edit(|s: &mut S| &mut s.empty)
                .chain_on_input_key(|s: &mut S, _, _| { s.log.push("e1"); true }))
            .child(mk("pair", &s.pair).on_edit(|s: &mut S| &mut s.pair)
                .on_input_key(|s: &mut S, _, _| { s.log.push("p1"); s.take_1 })
                .chain_on_input_key(|s: &mut S, _, _| { s.log.push("p2"); s.take_2 }))
            .child(mk("triple", &s.triple).on_edit(|s: &mut S| &mut s.triple)
                .on_input_key(|s: &mut S, _, tx| { s.log.push("k1"); tx.live_only(); s.take_1 })
                .chain_on_input_key_handler(KeyHandler::new(|s: &mut S, _, _| { s.log.push("k2"); s.take_2 }))
                .chain_on_input_key(|s: &mut S, _, _| { s.log.push("k3"); false }))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("empty", true));
    rt.frame(0.0);
    send_key(&mut rt, Key::Text("x".into()));
    assert_eq!((rt.state.log.as_slice(), rt.state.empty.text.as_str()), (&["e1"][..], ""));

    rt.update(|s, tx| { s.log.clear(); s.take_2 = true; tx.focus("pair", true); });
    rt.frame(0.0);
    send_key(&mut rt, Key::Text("a".into()));
    assert_eq!((rt.state.log.as_slice(), rt.state.pair.text.as_str()), (&["p1", "p2"][..], ""));
    rt.state.log.clear();
    rt.state.take_1 = true;
    send_key(&mut rt, Key::Text("b".into()));
    assert_eq!(rt.state.log, ["p1"]);

    rt.update(|s, tx| { s.log.clear(); s.take_1 = false; s.take_2 = false; tx.focus("triple", true); });
    rt.frame(0.0);
    send_key(&mut rt, Key::Text("z".into()));
    assert_eq!((rt.state.log.as_slice(), rt.state.triple.text.as_str()), (&["k1", "k2", "k3"][..], "z"));

    rt.state.log.clear();
    rt.state.take_1 = true;
    send_key(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.state.log, ["k1"]);
    rt.state.log.clear();
    rt.state.take_1 = false;
    rt.state.take_2 = true;
    send_key(&mut rt, Key::Text("w".into()));
    assert_eq!((rt.state.log.as_slice(), rt.state.triple.text.as_str()), (&["k1", "k2"][..], "z"));
}

#[test]
fn chain_on_key_up_empty_two_and_three_layers_with_short_circuit() {
    #[derive(Default)]
    struct S { take_1: bool, take_2: bool, log: Vec<&'static str> }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 120.0)
            .child(el().key("empty").size(100.0, 30.0).focusable(true)
                .chain_on_key_up(|s: &mut S, _, _| { s.log.push("empty"); true }))
            .child(el().key("pair").size(100.0, 30.0).focusable(true)
                .on_key_up(|s: &mut S, _, _| { s.log.push("p1"); s.take_1 })
                .chain_on_key_up(|s: &mut S, _, _| { s.log.push("p2"); s.take_2 }))
            .child(el().key("triple").size(100.0, 30.0).focusable(true)
                .on_key_up(|s: &mut S, _, tx| { s.log.push("u1"); tx.live_only(); s.take_1 })
                .chain_on_key_up_handler(KeyHandler::new(|s: &mut S, _, _| { s.log.push("u2"); s.take_2 }))
                .chain_on_key_up(|s: &mut S, _, _| { s.log.push("u3"); false }))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    let send_up = |rt: &mut Runtime<S>| -> (u64, u64) {
        let (commits, skips) = (rt.stats.commits, rt.live_only_events());
        assert!(rt.key_up(KeyEvent { key: Key::Enter, mods: Mods::default() }));
        rt.frame(0.0);
        (rt.stats.commits - commits, rt.live_only_events() - skips)
    };
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("empty", true));
    rt.frame(0.0);
    assert_eq!(send_up(&mut rt), (1, 0));
    assert_eq!(rt.state.log, ["empty"]);

    rt.update(|s, tx| { s.log.clear(); s.take_2 = true; tx.focus("pair", true); });
    rt.frame(0.0);
    assert_eq!(send_up(&mut rt), (1, 0));
    assert_eq!(rt.state.log, ["p1", "p2"]);

    rt.update(|s, tx| { s.log.clear(); s.take_2 = false; tx.focus("triple", true); });
    rt.frame(0.0);
    assert_eq!(send_up(&mut rt), (0, 0));
    assert_eq!(rt.state.log, ["u1", "u2", "u3"]);

    rt.state.log.clear();
    rt.state.take_1 = true;
    assert_eq!(send_up(&mut rt), (0, 1));
    assert_eq!(rt.state.log, ["u1"]);

    rt.state.log.clear();
    rt.state.take_1 = false;
    rt.state.take_2 = true;
    assert_eq!(send_up(&mut rt), (1, 0));
    assert_eq!(rt.state.log, ["u1", "u2"]);
}

#[test]
fn chain_on_escape_and_submit_empty_two_and_three_layers_in_order() {
    let plain = el()
        .chain_on_submit(|_: &mut (), _| {})
        .chain_on_submit_handler(TxHandler::any(|_| {}));
    assert!(plain.cold.get().is_none());

    #[derive(Default)]
    struct S { mode: u8, edit: TextEdit, log: Vec<&'static str>, submitted: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut surface = col().key("surface").size(200.0, 80.0);
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field").single_line().size(180.0, 30.0)
            .on_edit(|s: &mut S| &mut s.edit);
        match s.mode {
            0 => {
                surface = surface.chain_on_escape(|s: &mut S, _| s.log.push("e1"));
                field = field.chain_on_submit(|s: &mut S, _| s.log.push("s1"));
            }
            1 => {
                surface = surface.on_escape(|s: &mut S, _| s.log.push("e1"))
                    .chain_on_escape(|s: &mut S, _| s.log.push("e2"));
                field = field.on_submit(|s: &mut S, _| s.log.push("s1"))
                    .chain_on_submit(|s: &mut S, _| s.log.push("s2"));
            }
            _ => {
                surface = surface.on_escape(|s: &mut S, _| s.log.push("e1"))
                    .chain_on_escape_handler(TxHandler::new(|s: &mut S, _| s.log.push("e2")))
                    .chain_on_escape(|s: &mut S, _| s.log.push("e3"));
                field = field
                    .on_submit(|s: &mut S, _| { s.edit = TextEdit::new(s.edit.text.trim()); s.log.push("s1"); })
                    .chain_on_submit_handler(TxHandler::new(|s: &mut S, _| { s.submitted.push(s.edit.text.clone()); s.log.push("s2"); }))
                    .chain_on_submit(|s: &mut S, _| s.log.push("s3"));
            }
        }
        surface.child(field)
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.elements().len(), 2);

    for (mode, want_esc, want_sub) in [
        (0_u8, &["e1"][..], &["s1"][..]),
        (1, &["e1", "e2"][..], &["s1", "s2"][..]),
        (2, &["e1", "e2", "e3"][..], &["s1", "s2", "s3"][..]),
    ] {
        rt.update(|s, tx| { s.mode = mode; s.edit = TextEdit::new("  hi  "); s.log.clear(); tx.focus("field", true); });
        rt.frame(0.0);
        send_key(&mut rt, Key::Enter);
        assert_eq!(rt.state.log, want_sub);
        rt.state.log.clear();
        send_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.log, want_esc);
    }
    assert_eq!(rt.state.submitted, ["hi"]);
}

#[test]
fn chain_on_followup_tx_flag_semantics() {
    let edit = TextEdit::default();
    let ev = KeyEvent { key: Key::Enter, mods: Mods::default() };
    fn apply(mode: u8, tx: &mut Tx) { match mode { 0 => tx.live_only(), 1 => tx.local_only(), _ => {} } }

    for (use_input, use_handle) in [(true, false), (true, true), (false, false), (false, true)] {
        let run = |t1: bool, m1: u8, t2: bool, m2: u8, t3: bool| -> (bool, bool, bool) {
            let h2 = KeyHandler::new(move |_: &mut (), _, tx| { apply(m2, tx); t2 });
            let node = if use_input {
                let b = text_input(&edit, TextStyle::new(14.0, 400.0))
                    .on_input_key(move |_: &mut (), _, tx| { apply(m1, tx); if !t1 && m1 == 0 { tx.local_only(); } t1 });
                let b = if use_handle { b.chain_on_input_key_handler(h2) } else { b.chain_on_input_key(move |_: &mut (), _, tx| { apply(m2, tx); t2 }) };
                b.chain_on_input_key(move |_: &mut (), _, _| t3)
            } else {
                let b = el().on_key_up(move |_: &mut (), _, tx| { apply(m1, tx); if !t1 && m1 == 0 { tx.local_only(); } t1 });
                let b = if use_handle { b.chain_on_key_up_handler(h2) } else { b.chain_on_key_up(move |_: &mut (), _, tx| { apply(m2, tx); t2 }) };
                b.chain_on_key_up(move |_: &mut (), _, _| t3)
            };
            let f = if use_input {
                let Some(f) = node.cold.input.as_deref().and_then(|i| i.key.clone()) else { panic!("missing input.key") };
                f
            } else {
                let Some(f) = node.cold.focus.key_up.clone() else { panic!("missing key_up") };
                f
            };
            let (mut s, mut tx) = ((), Tx::default());
            let took = f(States::one(&mut s), &ev, &mut tx);
            (took, tx.live_only, tx.local_only)
        };
        assert_eq!(run(false, 0, true, 2, false), (true, false, false));
        assert_eq!(run(false, 0, true, 1, false), (true, false, true));
        assert_eq!(run(true, 0, true, 2, false), (true, true, false));
        assert_eq!(run(false, 2, false, 0, true), (true, false, false));
    }

    for (first, second, want_live, want_local) in [
        (0, 0, true, false), (0, 1, false, true), (0, 2, false, false),
        (1, 0, false, true), (1, 1, false, true), (1, 2, false, false),
        (2, 0, false, false), (2, 1, false, false), (2, 2, false, false),
    ] {
        let e_node = el().on_escape(move |_: &mut (), tx| apply(first, tx))
            .chain_on_escape(move |_: &mut (), tx| apply(second, tx));
        let eh_node = el().on_escape_handler(TxHandler::new(move |_: &mut (), tx| apply(first, tx)))
            .chain_on_escape_handler(TxHandler::new(move |_: &mut (), tx| apply(second, tx)));
        let s_node = text_input(&edit, TextStyle::new(14.0, 400.0))
            .on_submit(move |_: &mut (), tx| apply(first, tx))
            .chain_on_submit(move |_: &mut (), tx| apply(second, tx));
        let sh_node = text_input(&edit, TextStyle::new(14.0, 400.0))
            .on_submit_handler(TxHandler::new(move |_: &mut (), tx| apply(first, tx)))
            .chain_on_submit_handler(TxHandler::new(move |_: &mut (), tx| apply(second, tx)));
        let Some(f1) = e_node.handlers.on_escape.clone() else { panic!("missing on_escape") };
        let Some(f2) = eh_node.handlers.on_escape.clone() else { panic!("missing on_escape_handler") };
        let Some(f3) = s_node.cold.input.as_deref().and_then(|i| i.submit.clone()) else { panic!("missing submit") };
        let Some(f4) = sh_node.cold.input.as_deref().and_then(|i| i.submit.clone()) else { panic!("missing submit_handler") };
        for f in [f1, f2, f3, f4] {
            let (mut s, mut tx) = ((), Tx::default());
            f(States::one(&mut s), &mut tx);
            assert_eq!((tx.live_only, tx.local_only), (want_live, want_local));
        }
    }
}

#[test]
fn chain_on_followup_zero_rc_on_empty_and_multi_state_reborrow() {
    let edit = TextEdit::default();
    let key_h = KeyHandler::any(|_, _| false);
    let tx_h = TxHandler::any(|_| {});

    let empty = text_input(&edit, TextStyle::new(14.0, 400.0))
        .chain_on_input_key_handler(key_h.clone())
        .chain_on_key_up_handler(key_h.clone())
        .chain_on_escape_handler(tx_h.clone())
        .chain_on_submit_handler(tx_h.clone());
    let Some(inp) = empty.cold.input.as_deref() else { panic!("missing input") };
    assert!(inp.key.as_ref().is_some_and(|f| Rc::ptr_eq(f, &key_h.0)));
    assert!(empty.cold.focus.key_up.as_ref().is_some_and(|f| Rc::ptr_eq(f, &key_h.0)));
    assert!(empty.handlers.on_escape.as_ref().is_some_and(|f| Rc::ptr_eq(f, &tx_h.0)));
    assert!(inp.submit.as_ref().is_some_and(|f| Rc::ptr_eq(f, &tx_h.0)));

    #[derive(Default)]
    struct StateA { hits: Vec<&'static str> }
    #[derive(Default)]
    struct StateB { hits: Vec<&'static str> }

    let node = text_input(&edit, TextStyle::new(14.0, 400.0))
        .on_input_key(|a: &mut StateA, _, _| { a.hits.push("ik-a"); false })
        .chain_on_input_key_handler(KeyHandler::new(|b: &mut StateB, _, _| { b.hits.push("ik-b"); true }))
        .on_key_up_handler(KeyHandler::new(|a: &mut StateA, _, _| { a.hits.push("ku-a"); false }))
        .chain_on_key_up(|b: &mut StateB, _, _| { b.hits.push("ku-b"); true })
        .on_escape(|a: &mut StateA, _| a.hits.push("esc-a"))
        .chain_on_escape_handler(TxHandler::new(|b: &mut StateB, _| b.hits.push("esc-b")))
        .on_submit_handler(TxHandler::new(|a: &mut StateA, _| a.hits.push("sub-a")))
        .chain_on_submit(|b: &mut StateB, _| b.hits.push("sub-b"));

    let (mut a, mut b, mut tx) = (StateA::default(), StateB::default(), Tx::default());
    let ev = KeyEvent { key: Key::Enter, mods: Mods::default() };
    let Some(inp) = node.cold.input.as_deref() else { panic!("missing input") };
    if let Some(f) = &inp.key { assert!(f(States::two(&mut a, &mut b), &ev, &mut tx)); }
    if let Some(f) = &node.cold.focus.key_up { assert!(f(States::two(&mut a, &mut b), &ev, &mut tx)); }
    if let Some(f) = &node.handlers.on_escape { f(States::two(&mut a, &mut b), &mut tx); }
    if let Some(f) = &inp.submit { f(States::two(&mut a, &mut b), &mut tx); }

    assert_eq!(a.hits, ["ik-a", "ku-a", "esc-a", "sub-a"]);
    assert_eq!(b.hits, ["ik-b", "ku-b", "esc-b", "sub-b"]);
}
