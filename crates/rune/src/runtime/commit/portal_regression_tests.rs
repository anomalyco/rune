//! Regression tests covering scroll-only `CommitKind::Remount`, `region` + `virtual_rows`
//! reuse, key-addressed portal stability, paint-order modal stacking, unbanded target band
//! inheritance, per-thread `O(1)` fast-path reset, transparent wrappers, logical key preview
//! routing, and web accessibility mirror ID disambiguation.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use crate::{
    Color, Cx, El, Env, EscapeBand, GrowthSpec, Key, KeyEvent, Mods, OverlayTarget, Runtime,
    ScrollSpec, col, el, region, row,
};

const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
const TOOLTIPS: OverlayTarget = OverlayTarget::new("tooltips");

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

fn live_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<usize> {
    let core = rt.core();
    core.tree
        .nodes
        .iter()
        .enumerate()
        .find(|&(i, n)| n.key.as_deref() == Some(key) && !core.subtree_exiting(i))
        .map(|(i, _)| i)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    settle(rt);
}

fn click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn virtual_rows_scroll_remount_falls_back_when_portal_leaves_or_enters() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("vrows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                30,
                30.0,
                |_: &(), i| format!("r-{i}").into(),
                |_: &(), i| {
                    let row_el = el().size(180.0, 30.0);
                    if i == 0 {
                        row_el.portal(
                            POPOVERS,
                            col()
                                .key("row0-pop")
                                .role("dialog")
                                .label("R0")
                                .size(80.0, 24.0),
                        )
                    } else if i == 25 {
                        row_el.portal(
                            POPOVERS,
                            col()
                                .key("row25-pop")
                                .role("dialog")
                                .label("R25")
                                .size(80.0, 24.0),
                        )
                    } else {
                        row_el
                    }
                },
            );
        el().key("root")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("vscroll")
                    .size(200.0, 90.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            )
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let host = live_index_by_key(&rt, "pop-host").unwrap();
    let r0 = live_index_by_key(&rt, "row0-pop").expect("row 0 portal should mount initially");
    assert_eq!(rt.core().tree.nodes[r0].parent(), Some(host));
    assert!(live_index_by_key(&rt, "row25-pop").is_none());

    // Scroll-only commit (no state change): leaving row 0 and entering row 25 must fall back from
    // `CommitKind::Remount` to a full rebuild so row 0's portal tears down and row 25's relocates.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("vscroll", 0.0, 750.0);
        false
    });
    settle(&mut rt);
    let host_after = live_index_by_key(&rt, "pop-host").unwrap();
    assert!(
        live_index_by_key(&rt, "row0-pop").is_none(),
        "scrolled-out row's portal must not remain orphaned after scroll remount"
    );
    let r25 = live_index_by_key(&rt, "row25-pop").expect("entering row 25 portal must relocate");
    assert_eq!(rt.core().tree.nodes[r25].parent(), Some(host_after));

    // Scroll back to top: row 25 unmounts and row 0 re-mounts into pop-host.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("vscroll", 0.0, 0.0);
        false
    });
    settle(&mut rt);
    assert!(live_index_by_key(&rt, "row25-pop").is_none());
    let r0_back = live_index_by_key(&rt, "row0-pop").expect("row 0 portal should return");
    assert_eq!(
        rt.core().tree.nodes[r0_back].parent(),
        live_index_by_key(&rt, "pop-host")
    );
}

#[test]
fn region_virtual_rows_with_portal_survives_unrelated_commit() {
    struct S {
        tick: u32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let pane = region("vreg", || {
            col()
                .key("vscroll")
                .size(200.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("vrows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            4,
                            24.0,
                            |_: &S, i| format!("row-{i}").into(),
                            |_: &S, i| {
                                let base = el().size(180.0, 24.0);
                                if i == 0 {
                                    base.portal(
                                        POPOVERS,
                                        col().key("reg-pop").size(90.0, 28.0).fill(Color::WHITE),
                                    )
                                } else {
                                    base
                                }
                            },
                        ),
                )
        });
        el().key("root")
            .size(300.0, 200.0)
            .label(format!("tick-{}", s.tick))
            .child(pane)
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(S { tick: 0 }, view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let pop_before = live_index_by_key(&rt, "reg-pop").expect("initial portal missing");
    assert_eq!(
        rt.core().tree.nodes[pop_before].parent(),
        live_index_by_key(&rt, "pop-host")
    );

    // Unrelated commit outside `region`: `nodes_reusable` must reject flatten-caching portal rows
    // so `reg-pop` is never dropped.
    rt.update(|s, _| s.tick += 1);
    settle(&mut rt);
    let pop_after = live_index_by_key(&rt, "reg-pop").expect("region virtual_rows dropped portal");
    assert_eq!(
        rt.core().tree.nodes[pop_after].parent(),
        live_index_by_key(&rt, "pop-host")
    );
}

#[test]
fn hiding_preceding_sibling_portal_preserves_keyed_portal_identity_and_focus() {
    struct S {
        show_tip: bool,
        show_dup: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut trig = button("trig", 80.0, 28.0);
        if s.show_tip {
            trig = trig.portal(TOOLTIPS, el().key("tip").size(40.0, 20.0));
        }
        trig = trig.portal(
            POPOVERS,
            col()
                .key("menu")
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .child(button("menu-item", 80.0, 24.0)),
        );
        if s.show_dup {
            trig = trig.portal(POPOVERS, col().key("menu").size(60.0, 20.0));
        }
        el().key("root")
            .size(300.0, 200.0)
            .child(trig)
            .child(overlay_host("tip-host", TOOLTIPS))
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            show_tip: true,
            show_dup: false,
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("menu-item", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("menu-item"));

    let menu_idx = live_index_by_key(&rt, "menu").unwrap();
    let item_idx = live_index_by_key(&rt, "menu-item").unwrap();
    let menu_id_before = rt.core().tree.nodes[menu_idx].id;
    let item_id_before = rt.core().tree.nodes[item_idx].id;
    assert_eq!(rt.core().tree.nodes[menu_idx].path, "root/trig/#p/menu");

    // Hiding preceding tooltip must keep keyed menu's path, NodeId, and focus intact.
    rt.update(|s, tx| {
        tx.instant();
        s.show_tip = false;
    });
    settle(&mut rt);
    let menu_idx_after = live_index_by_key(&rt, "menu").unwrap();
    let item_idx_after = live_index_by_key(&rt, "menu-item").unwrap();
    assert_eq!(
        rt.core().tree.nodes[menu_idx_after].path,
        "root/trig/#p/menu"
    );
    assert_eq!(rt.core().tree.nodes[menu_idx_after].id, menu_id_before);
    assert_eq!(rt.core().tree.nodes[item_idx_after].id, item_id_before);
    assert_eq!(focused_key(&rt).as_deref(), Some("menu-item"));

    // Duplicate keyed portal on the same owner gets disambiguated (#p1/menu) with a warning.
    rt.update(|s, tx| {
        tx.instant();
        s.show_dup = true;
    });
    settle(&mut rt);
    let paths: Vec<&str> = rt
        .core()
        .tree
        .nodes
        .iter()
        .filter(|n| n.key.as_deref() == Some("menu"))
        .map(|n| n.path.as_str())
        .collect();
    assert_eq!(paths, vec!["root/trig/#p/menu", "root/trig/#p1/menu"]);
    assert!(
        rt.portal_warnings()
            .iter()
            .any(|w| w.contains("duplicate El::portal key"))
    );
}

#[test]
fn modal_stacking_follows_paint_order_not_escape_band() {
    #[derive(Default)]
    struct S {
        bot_open: bool,
        top_open: bool,
        bot_presses: u32,
        top_presses: u32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(400.0, 300.0);
        if s.bot_open {
            root = root.child(
                col()
                    .key("m-bottom")
                    .absolute(40.0, 40.0)
                    .size(200.0, 120.0)
                    .role("dialog")
                    .label("Bottom")
                    .fill(Color::WHITE)
                    .escape_band(EscapeBand::new("high", 400))
                    .modal(true, |s: &mut S| s.bot_open = false)
                    .child(button("bot-btn", 120.0, 40.0).on_press(|s: &mut S| s.bot_presses += 1)),
            );
        }
        if s.top_open {
            root = root.child(
                col()
                    .key("m-top")
                    .absolute(40.0, 40.0)
                    .size(200.0, 120.0)
                    .role("dialog")
                    .label("Top")
                    .fill(Color::WHITE)
                    .escape_band(EscapeBand::new("low", 10))
                    .modal(true, |s: &mut S| s.top_open = false)
                    .child(button("top-btn", 120.0, 40.0).on_press(|s: &mut S| s.top_presses += 1)),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            bot_open: true,
            top_open: true,
            ..S::default()
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Painted-on-top modal wins active_modal and pointer hits even though its EscapeBand is lower.
    assert_eq!(rt.core().active_modal(), live_index_by_key(&rt, "m-top"));
    click(&mut rt, 80.0, 60.0);
    assert_eq!((rt.state.top_presses, rt.state.bot_presses), (1, 0));

    // Scoped modals sharing one host also rank by paint order (`paint_order(5)` beats later `0`).
    fn scoped_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("pane")
            .size(300.0, 200.0)
            .child(
                col()
                    .key("s-front")
                    .absolute(20.0, 20.0)
                    .size(120.0, 80.0)
                    .paint_order(5)
                    .fill(Color::WHITE)
                    .modal(true, |_: &mut ()| {})
                    .modal_scope("pane"),
            )
            .child(
                col()
                    .key("s-back")
                    .absolute(20.0, 20.0)
                    .size(120.0, 80.0)
                    .paint_order(0)
                    .fill(Color::WHITE)
                    .modal(true, |_: &mut ()| {})
                    .modal_scope("pane"),
            )
    }

    let mut srt = Runtime::new((), scoped_view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut srt);
    let front = live_index_by_key(&srt, "s-front").unwrap();
    let back = live_index_by_key(&srt, "s-back").unwrap();
    assert!(srt.core().is_active_modal(front));
    assert!(!srt.core().is_active_modal(back));
}

#[test]
fn unbanded_overlay_target_inherits_logical_owner_escape_band() {
    #[derive(Default)]
    struct S {
        dlg: bool,
        inline: bool,
        pop: bool,
        log: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(300.0, 200.0);
        if s.dlg {
            let mut trig = button("trig", 80.0, 28.0);
            if s.pop {
                trig = trig.portal(
                    POPOVERS,
                    el().key("pop").size(80.0, 28.0).on_escape(|s: &mut S, _| {
                        s.pop = false;
                        s.log.push("pop");
                    }),
                );
            }
            let mut dlg = col()
                .key("dlg")
                .size(220.0, 140.0)
                .role("dialog")
                .label("Dialog")
                .escape_band(EscapeBand::MODAL)
                .modal(true, |s: &mut S| {
                    s.dlg = false;
                    s.log.push("dlg");
                })
                .child(trig);
            if s.inline {
                dlg = dlg.child(
                    el().key("inline")
                        .size(80.0, 24.0)
                        .on_escape(|s: &mut S, _| {
                            s.inline = false;
                            s.log.push("inline");
                        }),
                );
            }
            root = root.child(dlg);
        }
        // Deliberately unbanded OverlayTarget host painted after `dlg`.
        root.child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            dlg: true,
            inline: true,
            pop: true,
            log: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // `pop` inherits MODAL from `dlg` across its owner link and ties `inline` on band rank, so
    // `pop` (painted above `dlg` and `inline`) dismisses first.
    for _ in 0..3 {
        press_key(&mut rt, Key::Escape);
    }
    assert_eq!(rt.state.log, vec!["pop", "inline", "dlg"]);
}

#[test]
fn non_portal_commits_skip_relocation_scan_after_transient_portal_closes() {
    struct S {
        open: bool,
        tick: u32,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut trig = button("trig", 80.0, 28.0);
        if s.open {
            trig = trig.portal(POPOVERS, el().key("pop").size(60.0, 20.0));
        }
        el().key("root")
            .size(200.0, 120.0)
            .label(format!("t-{}", s.tick))
            .child(trig)
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S {
            open: false,
            tick: 0,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.core().commit.portal_relocation_scans(), 0);

    rt.update(|s, tx| {
        tx.instant();
        s.open = true;
    });
    settle(&mut rt);
    let scans_open = rt.core().commit.portal_relocation_scans();
    assert_eq!(scans_open, 1);

    // Closing the transient portal and running further commits must NOT re-scan the tree.
    rt.update(|s, tx| {
        tx.instant();
        s.open = false;
    });
    settle(&mut rt);
    rt.update(|s, tx| {
        tx.instant();
        s.tick += 1;
    });
    settle(&mut rt);
    assert_eq!(rt.core().commit.portal_relocation_scans(), scans_open);
}

#[test]
fn transparent_portal_wrapper_does_not_block_outer_modal_outside_click() {
    struct S {
        modal_open: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(400.0, 300.0);
        if s.modal_open {
            let wrapper = el()
                .key("transparent-wrap")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(
                    col()
                        .key("small-card")
                        .absolute(100.0, 80.0)
                        .size(80.0, 40.0)
                        .fill(Color::WHITE)
                        .hit(),
                );
            root = root.child(
                col()
                    .key("outer")
                    .absolute(20.0, 20.0)
                    .size(160.0, 100.0)
                    .fill(Color::WHITE)
                    .modal(true, |s: &mut S| s.modal_open = false)
                    .child(button("trig", 60.0, 24.0).portal(POPOVERS, wrapper)),
            );
        }
        root.child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(
        S { modal_open: true },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let wrap_idx = live_index_by_key(&rt, "transparent-wrap").unwrap();
    assert!(!rt.core().tree.nodes[wrap_idx].is_portal_surface());

    // Clicking empty space covered only by transparent full-window wrapper dismisses outer modal.
    click(&mut rt, 350.0, 250.0);
    assert!(!rt.state.modal_open);
}

#[test]
fn web_a11y_mirror_merges_multiple_portals_into_controls_with_unique_ids() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let trig_a = button("trig-a", 80.0, 28.0)
            .controls("extra")
            .portal(
                POPOVERS,
                col()
                    .key("menu")
                    .role("dialog")
                    .label("Menu A")
                    .size(80.0, 30.0),
            )
            .portal(
                POPOVERS,
                col()
                    .key("panel")
                    .role("dialog")
                    .label("Panel A")
                    .size(80.0, 30.0),
            );
        let trig_b = button("trig-b", 80.0, 28.0).portal(
            POPOVERS,
            col()
                .key("menu")
                .role("dialog")
                .label("Menu B")
                .size(80.0, 30.0),
        );
        el().key("root")
            .size(300.0, 200.0)
            .child(row().child(trig_a).child(trig_b))
            .child(
                el().key("extra")
                    .role("region")
                    .label("Extra")
                    .size(40.0, 20.0),
            )
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let items = rt.web_a11y_items();

    let menus: Vec<&str> = items
        .iter()
        .filter(|it| it.text == "Menu A" || it.text == "Menu B")
        .filter_map(|it| it.id.as_deref())
        .collect();
    assert_eq!(menus.len(), 2);
    assert_ne!(
        menus[0], menus[1],
        "colliding portal keys must get distinct HTML IDs"
    );
    assert!(menus[0].starts_with("menu--p") && menus[1].starts_with("menu--p"));

    let ta = items
        .iter()
        .find(|it| it.path.ends_with("/trig-a"))
        .unwrap();
    let ctrl: Vec<&str> = ta
        .aria
        .controls
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    assert_eq!(
        ctrl.len(),
        3,
        "expected explicit extra + menu--p* + panel, got {ctrl:?}"
    );
    assert_eq!(ctrl[0], "extra");
    assert!(ctrl[1].starts_with("menu--p"));
    assert_eq!(ctrl[2], "panel");
    assert!(
        ta.aria.owns.is_none(),
        "web mirror avoids browser aria-owns reparenting"
    );
}

#[test]
fn on_key_preview_bubbles_along_logical_owner_and_focus_skips_foreign_portals() {
    #[derive(Default)]
    struct S {
        preview_hits: u32,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let foreign_trig = button("foreign-trig", 60.0, 24.0).portal(
            TOOLTIPS,
            col()
                .key("foreign-pop")
                .size(60.0, 24.0)
                .child(button("foreign-btn", 50.0, 20.0)),
        );
        let box_with_host = col()
            .key("target-box")
            .size(160.0, 100.0)
            .child(overlay_host("nested-host", TOOLTIPS))
            .child(button("real-child", 80.0, 24.0));
        let owner_panel = col()
            .key("owner-panel")
            .size(120.0, 60.0)
            .on_key_preview(|s: &mut S, ev, _| {
                if ev.key == Key::Text("k".into()) {
                    s.preview_hits += 1;
                    true
                } else {
                    false
                }
            })
            .child(
                button("trig", 80.0, 24.0).portal(
                    POPOVERS,
                    col()
                        .key("pop")
                        .size(100.0, 40.0)
                        .child(button("pop-btn", 80.0, 24.0)),
                ),
            );
        el().key("root")
            .size(400.0, 300.0)
            .child(foreign_trig)
            .child(box_with_host)
            .child(owner_panel)
            .child(overlay_host("pop-host", POPOVERS))
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    // `Tx::focus("target-box")` must not stop early at the foreign portal inside `nested-host`.
    rt.update(|_, tx| tx.focus("target-box", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("real-child"));

    // `on_key_preview` on `owner-panel` receives keys pressed while focus is inside its portal.
    rt.update(|_, tx| tx.focus("pop-btn", true));
    settle(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("pop-btn"));
    press_key(&mut rt, Key::Text("k".into()));
    assert_eq!(rt.state.preview_hits, 1);
}

#[test]
fn cloned_prebuilt_portal_owner_relocates_and_mounts_retained_content() {
    use crate::{RetainedRegion, text};

    struct S {
        open: bool,
        tick: u32,
        region: RetainedRegion,
        cached_owner: El,
        cached_target: El,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().key("root").size(300.0, 200.0);
        if s.open {
            root = root.child(s.cached_owner.clone());
        }
        root.child(s.cached_target.clone())
    }

    let region = RetainedRegion::new();
    let cached_owner = el().key("cloned-trig").size(80.0, 28.0).portal(
        POPOVERS,
        region
            .view("cloned-pop-reg", |s: &S, _| {
                text(format!("cp:{}", s.tick)).key("cloned-pop-txt").size(120.0, 24.0)
            })
            .size(120.0, 24.0),
    );
    let cached_target = overlay_host("cloned-pop-host", POPOVERS);

    let mut rt = Runtime::new(
        S { open: false, tick: 0, region, cached_owner, cached_target },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(!rt.state.region.is_mounted());
    assert_eq!(rt.core().commit.portal_relocation_scans(), 0);

    // Cloned prebuilt portal owner + target must relocate without fresh .portal() calls in view().
    rt.update(|s, tx| {
        s.open = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.region.is_mounted(),
        "cloned prebuilt portal owner must relocate and mount its RetainedRegion"
    );
    assert!(
        rt.portal_warnings().is_empty(),
        "cloned overlay_target must match without fallback warnings: {:?}",
        rt.portal_warnings()
    );
    let els = rt.elements();
    let pop_txt = els
        .iter()
        .find(|e| e.key.as_deref() == Some("cloned-pop-txt") && !e.exiting)
        .expect("cloned portal retained child must mount");
    assert_eq!(pop_txt.text.as_deref(), Some("cp:0"));
    assert!(pop_txt.path.contains("/#p"), "expected portal path, got {}", pop_txt.path);

    // Closing unmounts cleanly.
    rt.update(|s, tx| {
        s.open = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.region.is_mounted());
}
