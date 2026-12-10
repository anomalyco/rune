//! Headless lifecycle, context-propagation, focus-restoration, and fallback tests for
//! same-window inline portals.

use std::collections::HashSet;

use crate::{
    Align, Color, Cx, Direction, El, Env, EscapeBand, GrowthSpec, Key, KeyEvent, Mods,
    OverlayTarget, Provided, Runtime, ScrollSpec, Side, Transition, col, el, memo, provided, row,
    text,
};

use super::tests::{
    MISSING, POPOVERS, ak_node, ak_nodes_by_key, assert_a11y_single_parent_invariant, button,
    center, elem, focused_key, node_index_by_key, overlay_host, press_key, settle,
};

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
    assert_eq!(rt.core().tree.nodes[pop_idx].flow(), crate::el::Flow::Rtl);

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
            .fallback()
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
        rt.core().tree.nodes[pop_idx].parent(),
        node_index_by_key(&rt, "host-now-mounted")
    );
    assert!(
        !rt.core().tree.nodes[pop_idx]
            .portal_meta()
            .unwrap()
            .fallback()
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
        rt.core().tree.nodes[node_index_by_key(&rt, "pop").unwrap()].parent(),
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
            .fallback()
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
