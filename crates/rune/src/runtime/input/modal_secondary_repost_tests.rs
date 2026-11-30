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
