//! Headless tests for `El::modal_secondary_repost(bool)`: policy overrides, same-frame and
//! cross-frame reposting across platforms, web `secondary_claim` suppression, repost guards,
//! and memo-reuse invalidation.

use crate::{Cx, El, Env, PointerPress, Runtime, col, el, memo};
use crate::runtime::input::secondary::{OutsideSecondary, SecondaryPlatform, outside_secondary_policy};

#[test]
fn outside_secondary_policy_respects_explicit_repost_override_and_dismiss_guard() {
    use OutsideSecondary::{DismissRepost, DismissSwallow, Swallow};
    use SecondaryPlatform::{Linux, MacOs, Web, Windows};

    for platform in [Windows, MacOs, Linux, Web] {
        for is_menu in [false, true] {
            // Non-dismissible modals always swallow regardless of modal_secondary_repost.
            for override_flag in [None, Some(true), Some(false)] {
                assert_eq!(
                    outside_secondary_policy(platform, is_menu, false, override_flag),
                    Swallow,
                    "non-dismissible swallows: platform={platform:?} is_menu={is_menu} override={override_flag:?}",
                );
            }
            // Some(true) opts into DismissRepost on every platform when outside clicks can dismiss.
            assert_eq!(
                outside_secondary_policy(platform, is_menu, true, Some(true)),
                DismissRepost,
                "Some(true) reposts: platform={platform:?} is_menu={is_menu}",
            );
            // Some(false) suppresses reposting on every platform, including Windows menus.
            assert_eq!(
                outside_secondary_policy(platform, is_menu, true, Some(false)),
                DismissSwallow,
                "Some(false) swallows: platform={platform:?} is_menu={is_menu}",
            );
            // None preserves Chrome's per-OS policy.
            let default_expected = if platform == Windows && is_menu { DismissRepost } else { DismissSwallow };
            assert_eq!(
                outside_secondary_policy(platform, is_menu, true, None),
                default_expected,
                "None keeps OS default: platform={platform:?} is_menu={is_menu}",
            );
        }
    }
}

#[test]
fn modal_secondary_repost_true_and_false_override_every_platform_same_and_cross_frame() {
    use SecondaryPlatform::{Linux, MacOs, Web, Windows};

    #[derive(Clone, Copy, Debug)]
    enum ModalKind { MenuSelf, MenuChild, Dialog, MenuTx, MenuLocked, MenuTrap }
    struct S {
        kind: ModalKind,
        repost: Option<bool>,
        open: bool,
        closes: usize,
        bg_hits: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full().child(
            el().key("bg").absolute(0.0, 0.0).size(120.0, 60.0)
                .on_secondary_press(|s: &mut S, _, _| s.bg_hits += 1),
        );
        if s.open {
            let m = col().key("modal").absolute(200.0, 0.0).size(140.0, 120.0);
            let mut modal = match s.kind {
                ModalKind::MenuSelf => m.role("menu").modal(true, |s: &mut S| { s.open = false; s.closes += 1; }),
                ModalKind::MenuChild => m.modal(true, |s: &mut S| { s.open = false; s.closes += 1; })
                    .child(col().key("inner-menu").role("menu").size(140.0, 120.0)),
                ModalKind::Dialog => m.role("dialog").modal(true, |s: &mut S| { s.open = false; s.closes += 1; }),
                ModalKind::MenuTx => m.role("menu").modal_tx(true, |s: &mut S, tx| {
                    s.open = false;
                    s.closes += 1;
                    tx.instant();
                }),
                ModalKind::MenuLocked => m.role("menu").modal(false, |s: &mut S| { s.open = false; s.closes += 1; }),
                ModalKind::MenuTrap => m.role("menu").modal_trap(),
            };
            if let Some(repost) = s.repost {
                modal = modal.modal_secondary_repost(repost);
            }
            root = root.child(modal);
        }
        root
    }

    for platform in [Windows, MacOs, Linux, Web] {
        for (kind, can_dismiss, is_menu) in [
            (ModalKind::MenuSelf, true, true),
            (ModalKind::MenuChild, true, true),
            (ModalKind::Dialog, true, false),
            (ModalKind::MenuTx, true, true),
            (ModalKind::MenuLocked, false, true),
            (ModalKind::MenuTrap, false, true),
        ] {
            for repost_opt in [None, Some(true), Some(false)] {
                let expect_repost = can_dismiss && match repost_opt {
                    Some(v) => v,
                    None => platform == Windows && is_menu,
                };
                for cross_frame in [false, true] {
                    let mut rt = Runtime::new(
                        S { kind, repost: repost_opt, open: true, closes: 0, bg_hits: 0 },
                        view,
                        (400.0, 200.0),
                        Env::new(true, 1.0),
                    );
                    rt.frame(0.0);
                    rt.core_mut().secondary_down_for(20.0, 20.0, platform);
                    // On web, both Dismissed and DismissRepost must claim "app" so the browser's
                    // native context menu does not open or send secondary_browser to abandon repost.
                    assert_eq!(
                        rt.secondary_claim(),
                        "app",
                        "secondary_claim suppresses browser menu (platform={platform:?} kind={kind:?} opt={repost_opt:?})",
                    );
                    if cross_frame {
                        rt.frame(0.016);
                        assert_eq!(
                            rt.state.open, !can_dismiss,
                            "cross-frame dismiss on down (platform={platform:?} kind={kind:?} opt={repost_opt:?})",
                        );
                        assert_eq!(rt.state.bg_hits, 0, "repost waits for secondary release");
                    }
                    rt.secondary_up(20.0, 20.0);
                    rt.frame(0.016);
                    assert_eq!(
                        rt.state.open, !can_dismiss,
                        "open state (platform={platform:?} kind={kind:?} opt={repost_opt:?} cross={cross_frame})",
                    );
                    assert_eq!(rt.state.closes, usize::from(can_dismiss));
                    assert_eq!(
                        rt.state.bg_hits,
                        usize::from(expect_repost),
                        "repost hits (platform={platform:?} kind={kind:?} opt={repost_opt:?} cross={cross_frame})",
                    );
                }
            }
        }
    }
}

#[test]
fn modal_secondary_repost_retargets_context_menu_on_linux_and_macos_and_keeps_guards() {
    use SecondaryPlatform::{Linux, MacOs, Web};

    #[derive(Clone, Copy)]
    enum Mode { Normal, RefuseClose, OpenNewModal, InertB }

    struct S {
        mode: Mode,
        point: Option<PointerPress>,
        on: Option<&'static str>,
        new_modal: bool,
        closes: usize,
        b_hits: usize,
    }

    fn row(key: &'static str, y: f32, inert: bool) -> El {
        let e = el().key(key).absolute(0.0, y).size(400.0, 40.0).on_secondary_press(move |s: &mut S, p, _| {
            s.point = Some(p);
            s.on = Some(key);
            if key == "b" {
                s.b_hits += 1;
            }
        });
        if inert { e.inert() } else { e }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().w_full().h_full()
            .child(row("a", 0.0, false))
            .child(row("b", 200.0, matches!(s.mode, Mode::InertB)));
        if let Some(p) = s.point {
            root = root.child(
                col().key("raw-menu").role("menu").absolute(p.x, p.y).size(120.0, 40.0)
                    .modal(true, |s: &mut S| {
                        s.closes += 1;
                        match s.mode {
                            Mode::RefuseClose => {}
                            Mode::OpenNewModal => { s.point = None; s.new_modal = true; }
                            Mode::Normal | Mode::InertB => s.point = None,
                        }
                    })
                    .modal_secondary_repost(true)
                    .child(el().key("item-open").role("menuitem").label("Open").size(120.0, 40.0).focusable(true)),
            );
        }
        if s.new_modal {
            root = root.child(
                col().key("confirm").role("dialog").absolute(0.0, 180.0).size(200.0, 80.0)
                    .modal(true, |s: &mut S| s.new_modal = false),
            );
        }
        root
    }

    for platform in [Linux, MacOs, Web] {
        for cross_frame in [false, true] {
            // Single-click retargeting from row a to row b.
            let mut rt = Runtime::new(
                S { mode: Mode::Normal, point: None, on: None, new_modal: false, closes: 0, b_hits: 0 },
                view,
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.core_mut().secondary_down_for(20.0, 20.0, platform);
            rt.secondary_up(20.0, 20.0);
            rt.frame(0.016);
            assert!(rt.state.point.is_some() && rt.state.on == Some("a"));

            rt.core_mut().secondary_down_for(20.0, 220.0, platform);
            if cross_frame { rt.frame(0.016); }
            rt.secondary_up(20.0, 220.0);
            rt.frame(0.016);
            assert!(rt.state.point.is_some(), "retargeted menu opens on b ({platform:?}, cross={cross_frame})");
            assert_eq!(rt.state.on, Some("b"));
            assert_eq!(rt.state.closes, 1);
            assert_eq!(rt.state.b_hits, 1);

            // Dragging off row b before release drops the repost.
            rt.core_mut().secondary_down_for(20.0, 20.0, platform);
            if cross_frame { rt.frame(0.016); }
            rt.secondary_up(20.0, 120.0);
            rt.frame(0.016);
            assert!(rt.state.point.is_none());
            assert_eq!(rt.state.closes, 2);
            assert_eq!(rt.state.b_hits, 1);
        }

        // Guards: RefuseClose, OpenNewModal and InertB all drop the repost.
        for mode in [Mode::RefuseClose, Mode::OpenNewModal, Mode::InertB] {
            let mut rt = Runtime::new(
                S { mode, point: Some(PointerPress { x: 20.0, y: 20.0 }), on: Some("a"), new_modal: false, closes: 0, b_hits: 0 },
                view,
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.core_mut().secondary_down_for(20.0, 220.0, platform);
            rt.secondary_up(20.0, 220.0);
            rt.frame(0.016);
            assert_eq!(rt.state.closes, 1);
            assert_eq!(rt.state.b_hits, 0, "guard drops repost ({platform:?})");
        }
    }
}

#[test]
fn memo_reuse_updates_when_modal_secondary_repost_changes() {
    use SecondaryPlatform::{Linux, Windows};

    #[derive(Clone, Copy)]
    enum Placement { OutsideMemo, ModalInsideMemo }

    struct S {
        placement: Placement,
        repost: Option<bool>,
        open: bool,
        closes: usize,
        bg_hits: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full().child(
            el().key("bg").absolute(0.0, 0.0).size(120.0, 60.0)
                .on_secondary_press(|s: &mut S, _, _| s.bg_hits += 1),
        );
        if s.open {
            // Keep the memo version constant (0u32) while toggling modal_secondary_repost so
            // memo reuse must still reflect the updated ModalSpec on the committed node.
            let mut modal = match s.placement {
                Placement::OutsideMemo => memo("menu", 0u32, || {
                    col().role("menu").absolute(200.0, 0.0).size(140.0, 120.0)
                        .child(el().key("item").role("menuitem").size(120.0, 32.0))
                })
                .modal(true, |s: &mut S| { s.open = false; s.closes += 1; }),
                Placement::ModalInsideMemo => memo("menu", 0u32, || {
                    col().role("menu").absolute(200.0, 0.0).size(140.0, 120.0)
                        .modal(true, |s: &mut S| { s.open = false; s.closes += 1; })
                        .child(el().key("item").role("menuitem").size(120.0, 32.0))
                }),
            };
            if let Some(repost) = s.repost {
                modal = modal.modal_secondary_repost(repost);
            }
            root = root.child(modal);
        }
        root
    }

    for placement in [Placement::OutsideMemo, Placement::ModalInsideMemo] {
        let mut rt = Runtime::new(
            S { placement, repost: None, open: true, closes: 0, bg_hits: 0 },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // 1. Default (None) on Linux: dismisses without reposting.
        rt.core_mut().secondary_down_for(20.0, 20.0, Linux);
        rt.secondary_up(20.0, 20.0);
        rt.frame(0.016);
        assert!(!rt.state.open && rt.state.closes == 1 && rt.state.bg_hits == 0);

        // 2. Re-open with Some(true) (same memo version 0u32): Linux now reposts.
        rt.update(|s, _| { s.open = true; s.repost = Some(true); });
        rt.frame(0.016);
        rt.core_mut().secondary_down_for(20.0, 20.0, Linux);
        rt.secondary_up(20.0, 20.0);
        rt.frame(0.016);
        assert!(!rt.state.open && rt.state.closes == 2 && rt.state.bg_hits == 1);

        // 3. Re-open with Some(false) (same memo version 0u32): even Windows suppresses repost.
        rt.update(|s, _| { s.open = true; s.repost = Some(false); });
        rt.frame(0.016);
        rt.core_mut().secondary_down_for(20.0, 20.0, Windows);
        rt.secondary_up(20.0, 20.0);
        rt.frame(0.016);
        assert!(!rt.state.open && rt.state.closes == 3 && rt.state.bg_hits == 1);

        // 4. Re-open with None again (same memo version 0u32): cached Built wasn't mutated,
        //    so Windows returns to its default DismissRepost.
        rt.update(|s, _| { s.open = true; s.repost = None; });
        rt.frame(0.016);
        rt.core_mut().secondary_down_for(20.0, 20.0, Windows);
        rt.secondary_up(20.0, 20.0);
        rt.frame(0.016);
        assert!(!rt.state.open && rt.state.closes == 4 && rt.state.bg_hits == 2);
    }
}

#[test]
fn pressing_selectable_text_in_modal_that_closes_modal_and_focuses_outside_field_does_not_panic() {
    use std::borrow::Cow;
    use crate::{GrowthSpec, ScrollSpec, TextEdit, TextStyle, Tx, text, text_input};

    struct S {
        open: bool,
        field: TextEdit,
        presses: usize,
    }

    fn view(s: &S, _cx: &mut Cx<S>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                20,
                24.0,
                |_: &S, i| Cow::Owned(format!("r{i}")),
                |_: &S, i| text(format!("Row {i}")).h(24.0),
            );
        let base = col()
            .key("base")
            .w_full()
            .h_full()
            .padding(20.0)
            .gap(8.0)
            .child(
                el().key("open")
                    .role("button")
                    .label("Open")
                    .w(120.0)
                    .h(40.0)
                    .center()
                    .on_press(|s: &mut S| s.open = true)
                    .child(text("Open")),
            )
            .child(
                text_input(&s.field, TextStyle::new(16.0, 400.0))
                    .key("field")
                    .label("Field")
                    .w_full()
                    .h(36.0)
                    .on_edit(|s: &mut S| &mut s.field),
            )
            .child(
                col()
                    .key("pane")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(rows),
            );
        if !s.open {
            return base;
        }
        let words = text("Tap this selectable text to close the modal and focus the field.")
            .key("words")
            .font(TextStyle::new(14.0, 400.0))
            .w_full()
            .h(32.0)
            .selectable(true);
        let row = col()
            .key("row")
            .role("button")
            .label("Row")
            .w_full()
            .padding(12.0)
            .on_press(|s: &mut S, tx: &mut Tx| {
                s.presses += 1;
                s.open = false;
                tx.focus("field", false);
            })
            .child(words);
        let sheet = col()
            .key("sheet")
            .role("dialog")
            .label("Sheet")
            .w(300.0)
            .padding(16.0)
            .modal(true, |s: &mut S| s.open = false)
            .child(row);
        el().key("root")
            .w_full()
            .h_full()
            .child(base)
            .child(
                col()
                    .key("layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .center()
                    .child(sheet),
            )
    }

    let mut rt = Runtime::new(
        S { open: false, field: TextEdit::new(""), presses: 0 },
        view,
        (480.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let base_len = rt.core().tree.live_len();

    let (ox, oy) = rt.find("open").expect("open button should be mounted");
    rt.pointer_move(ox, oy);
    rt.frame(0.016);
    rt.pointer_down(ox, oy);
    rt.frame(0.016);
    rt.pointer_up(ox, oy);
    for _ in 0..10 {
        rt.frame(0.016);
    }
    assert!(rt.state.open, "modal should open");
    let modal_idx = rt.core().active_modal().expect("sheet modal should be active");
    assert!(
        modal_idx >= base_len,
        "modal index {modal_idx} should exceed base tree len {base_len}",
    );

    let (wx, wy) = rt.find("words").expect("selectable text in modal should be mounted");
    rt.pointer_move(wx, wy);
    rt.frame(0.016);
    rt.pointer_down(wx, wy);
    rt.frame(0.016);
    assert!(rt.text_selection().is_some(), "pressing selectable text should arm a caret selection");
    rt.pointer_up(wx, wy);
    for _ in 0..10 {
        rt.frame(0.016);
    }

    assert_eq!(rt.state.presses, 1, "row press handler should run");
    assert!(!rt.state.open, "modal should close on row press");
    assert!(rt.core().active_modal().is_none(), "no modal should remain active");
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("sheet") && !e.exiting),
        "sheet should be unmounted",
    );
    let focused = rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key);
    assert_eq!(focused.as_deref(), Some("field"), "focus should move to the outside text field");
    assert!(rt.state.field.focused, "text field model should reflect focus");
    assert!(rt.text_selection().is_none(), "unmounted modal text selection should be pruned");
}

#[test]
fn stale_oob_modal_scope_indices_do_not_panic_in_modal_or_selection_queries() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(300.0, 200.0);
        for idx in 0..16 {
            root = root.child(el().key(format!("pad-{idx}")).size(10.0, 4.0));
        }
        root.child(
            col()
                .key("overlay")
                .role("menu")
                .size(120.0, 80.0)
                .modal(true, |_: &mut S| {}),
        )
    }

    let mut rt = Runtime::new(S, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let stale_modal = rt.core().active_modal().expect("modal should be active");
    assert!(stale_modal >= 4);

    // Shrink `tree.nodes` without refreshing `modal_scope` to exercise stale out-of-bounds
    // layer indices across every modal, hit, and selection query.
    rt.core_mut().tree.truncate_slots_for_test(2);

    assert!(!rt.core().is_menu_modal(stale_modal));
    assert!(!rt.core().is_menu_modal(usize::MAX));
    assert!(!rt.core().is_menu_or_listbox_modal(stale_modal));
    assert!(!rt.core().is_menu_or_listbox_modal(usize::MAX));
    assert!(!rt.core().blocked_only_by_menu_modal(0));
    assert!(!rt.core().blocked_only_by_menu_modal(stale_modal));
    assert!(!rt.core().selection_allowed(stale_modal));
    assert_eq!(rt.core().modal_blocking_point(10.0, 10.0), None);
    assert_eq!(rt.core().modal_at_point(10.0, 10.0), None);
    assert!(!rt.core().node_holds(0, stale_modal));
    assert!(!rt.core().node_disabled(stale_modal));
    assert_eq!(rt.core().focus_group(stale_modal), None);
}

#[test]
fn cyclic_and_oob_parent_links_terminate_cleanly_in_input_ancestor_walks() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(
                col()
                    .key("branch")
                    .size(100.0, 60.0)
                    .child(el().key("leaf").size(60.0, 30.0).focusable(true)),
            )
    }

    let mut rt = Runtime::new(S, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let len = rt.core().tree.live_len();
    let leaf = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("leaf")).expect("leaf node");
    let branch = rt.core().tree.node(leaf).parent().expect("leaf should have parent");

    // 1. Out-of-bounds parent link terminates without panicking.
    rt.core_mut().tree.node_mut(leaf).set_parent(Some(len + 10));
    assert!(rt.core().node_holds(leaf, leaf));
    assert!(!rt.core().node_holds(branch, leaf));
    assert!(!rt.core().node_disabled(leaf));
    assert_eq!(rt.core().focus_group(leaf), None);
    assert_eq!(rt.core().highlight_row(leaf), None);
    assert!(!rt.core().focus_ring_owner_focused(leaf));

    // 2. Cyclic parent links terminate without looping.
    rt.core_mut().tree.node_mut(leaf).set_parent(Some(branch));
    rt.core_mut().tree.node_mut(branch).set_parent(Some(leaf));
    assert!(rt.core().node_holds(branch, leaf));
    assert!(!rt.core().node_holds(0, leaf));
    assert!(!rt.core().node_disabled(leaf));
    assert_eq!(rt.core().focus_group(leaf), None);
    assert_eq!(rt.core().highlight_row(leaf), None);
    assert!(!rt.core().focus_ring_owner_focused(leaf));
}

#[test]
fn menu_in_front_stacked_dialog_allows_front_dialog_selection_and_blocks_rear_and_bg() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(400.0, 300.0)
            .child(el().key("bg-leaf").size(80.0, 20.0))
            .child(
                col()
                    .key("rear-dialog")
                    .role("dialog")
                    .size(200.0, 120.0)
                    .modal(true, |_: &mut S| {})
                    .child(el().key("rear-leaf").size(80.0, 20.0)),
            )
            .child(
                col()
                    .key("front-dialog")
                    .role("dialog")
                    .size(200.0, 120.0)
                    .modal(true, |_: &mut S| {})
                    .child(el().key("front-leaf").size(80.0, 20.0))
                    .child(
                        col()
                            .key("front-menu")
                            .role("menu")
                            .size(100.0, 60.0)
                            .modal(true, |_: &mut S| {})
                            .child(el().key("menu-leaf").size(80.0, 20.0)),
                    ),
            )
    }

    let mut rt = Runtime::new(S, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let find_idx = |key: &str| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"))
    };
    let rear_dialog = find_idx("rear-dialog");
    let front_dialog = find_idx("front-dialog");
    let front_menu = find_idx("front-menu");
    let bg = find_idx("bg-leaf");
    let rear = find_idx("rear-leaf");
    let front = find_idx("front-leaf");
    let menu = find_idx("menu-leaf");

    // Dialog modals containing a menu child are never misclassified as menu modals.
    assert!(!rt.core().is_menu_modal(rear_dialog));
    assert!(!rt.core().is_menu_modal(front_dialog));
    assert!(rt.core().is_menu_modal(front_menu));

    // Menu itself is directly allowed (inside active modal scope).
    assert!(rt.core().allowed(menu));
    assert!(rt.core().selection_allowed(menu));

    // Front dialog is shadowed only by the open menu, not by the rear sibling dialog.
    assert!(!rt.core().allowed(front));
    assert!(rt.core().blocked_only_by_menu_modal(front));
    assert!(rt.core().selection_allowed(front));

    // Rear dialog and background remain blocked by the front dialog beneath the menu.
    assert!(!rt.core().blocked_only_by_menu_modal(rear));
    assert!(!rt.core().selection_allowed(rear));
    assert!(!rt.core().blocked_only_by_menu_modal(bg));
    assert!(!rt.core().selection_allowed(bg));
}

#[test]
fn alertdialog_modal_with_direct_menu_child_is_not_classified_as_menu_modal() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("root").size(300.0, 200.0).child(
            col()
                .key("alert")
                .role("alertdialog")
                .size(200.0, 120.0)
                .modal(true, |_: &mut S| {})
                .child(col().key("inline-menu").role("menu").size(100.0, 60.0)),
        )
    }

    let mut rt = Runtime::new(S, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let alert = rt
        .core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some("alert"))
        .expect("missing alert node");
    assert!(!rt.core().is_menu_modal(alert));
}

#[test]
fn modal_primary_repost_same_and_cross_frame_and_refuse_guard() {
    struct S {
        open: bool,
        repost: bool,
        refuse: bool,
        closes: usize,
        hits: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(400.0, 200.0).child(
            el().key("btn")
                .size(100.0, 60.0)
                .on_press(|s: &mut S| s.hits += 1),
        );
        if s.open {
            root = root.child(
                el().key("pop")
                    .absolute(200.0, 20.0)
                    .size(120.0, 80.0)
                    .modal(true, |s: &mut S| {
                        s.closes += 1;
                        if !s.refuse {
                            s.open = false;
                        }
                    })
                    .modal_primary_repost(s.repost),
            );
        }
        root
    }

    // Default (false): outside press only dismisses.
    let mut rt = Runtime::new(S { open: true, repost: false, refuse: false, closes: 0, hits: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.016);
    assert!(!rt.state.open && rt.state.closes == 1 && rt.state.hits == 0);

    // Same-frame click with repost(true): dismisses and presses button once.
    rt.update(|s, _| { s.open = true; s.repost = true; });
    rt.frame(0.016);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.016);
    assert!(!rt.state.open && rt.state.closes == 2 && rt.state.hits == 1);

    // Cross-frame click with repost(true): dismisses on down frame, presses on up frame.
    rt.update(|s, _| { s.open = true; });
    rt.frame(0.016);
    rt.pointer_down(20.0, 20.0);
    rt.frame(0.016);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.016);
    assert!(!rt.state.open && rt.state.closes == 3 && rt.state.hits == 2);

    // Refused dismiss leaves modal open and drops the reposted press.
    rt.update(|s, _| { s.open = true; s.refuse = true; });
    rt.frame(0.016);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(0.016);
    assert!(rt.state.open && rt.state.closes == 4 && rt.state.hits == 2);
}
