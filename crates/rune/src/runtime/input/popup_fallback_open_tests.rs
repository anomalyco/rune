//! Deterministic unit tests for [`crate::Cx::popup_menu_fallback_open`] and
//! [`crate::PopupMenuRequest::is_open`] lifecycle and per-read `memo` invalidation (#4205).

use std::cell::Cell;

use super::PopupFallbackState;
use crate::{
    App, AppSpec, Cx, El, Env, PopupItem, PopupMenu, PopupMenuRequest, Tx, col, el, text,
};

#[test]
fn views_see_whether_the_delivered_menu_is_still_open() {
    #[derive(Default)]
    struct S {
        show_anchor: bool,
        popup: Option<PopupMenuRequest>,
        picks: Vec<Option<String>>,
        cx_open: Cell<bool>,
        req_open: Cell<bool>,
        views: Cell<usize>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        s.cx_open.set(cx.popup_menu_fallback_open());
        s.req_open.set(s.popup.as_ref().is_some_and(PopupMenuRequest::is_open));
        col()
            .key("root")
            .size(300.0, 200.0)
            .children(s.show_anchor.then(|| el().key("anchor").absolute(20.0, 20.0).size(80.0, 24.0)))
    }

    // Pure state helper: `is_open()` is true ONLY in `Open`, never in `Idle` or `DeferredPick`.
    assert!(!PopupFallbackState::Idle.is_open());
    assert!(!PopupFallbackState::Idle.is_active());
    let open_state = PopupFallbackState::Open { token: 1, anchor_key: None, field_path: None, queued_at_open: 0 };
    assert!(open_state.is_open() && open_state.is_active());
    let deferred_state = PopupFallbackState::DeferredPick { token: 1, id: "ok".into(), field_path: None };
    assert!(!deferred_state.is_open() && deferred_state.is_active());

    let mut rt = App::new(AppSpec::new("fallback-open", (300.0, 200.0), || S { show_anchor: true, ..S::default() }, view))
        .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get(), "closed initially");
    assert!(!rt.state.req_open.get());

    // Open -> still open across invalid/disabled resolves and idle frames.
    rt.update(|_, tx| {
        let menu = PopupMenu::new()
            .item(PopupItem::new("a", "A"))
            .item(PopupItem::new("off", "Off").enabled(false));
        tx.popup_menu(menu, (10.0, 10.0), |s: &mut S, p, _| s.picks.push(p.map(str::to_owned)));
    });
    rt.frame(0.0);
    let req1 = rt.state.popup.clone().expect("first request delivered");
    assert!(rt.state.cx_open.get(), "delivered menu waits for its answer");
    assert!(rt.state.req_open.get() && req1.is_open(), "request clone reports open");

    rt.update(|_, tx| tx.resolve_popup_menu(Some("missing")));
    rt.frame(0.0);
    assert!(rt.state.cx_open.get() && req1.is_open(), "unknown id leaves menu open");

    rt.update(|_, tx| tx.resolve_popup_menu(Some("off")));
    rt.frame(0.0);
    assert!(rt.state.cx_open.get() && req1.is_open(), "disabled id leaves menu open");

    rt.frame(0.0);
    assert!(rt.state.cx_open.get() && req1.is_open(), "idle frame leaves menu open");

    // Resolved with pick (without clearing `s.popup`) -> closed.
    rt.update(|_, tx| tx.resolve_popup_menu(Some("a")));
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get(), "answered menu is closed");
    assert!(!rt.state.req_open.get() && !req1.is_open(), "answered request reports closed");
    assert_eq!(rt.state.picks, [Some("a".into())]);

    // Opened -> dismissed with `None` -> closed.
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("b", "B")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req2 = rt.state.popup.clone().expect("second request delivered");
    assert!(rt.state.cx_open.get() && req2.is_open());
    rt.update(|_, tx| tx.resolve_popup_menu(None));
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get() && !req2.is_open());
    assert_eq!(rt.state.picks.last(), Some(&None));

    // Opened -> window blur dismisses without clearing `s.popup`, marking runtime stale for redraw.
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("c", "C")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req3 = rt.state.popup.clone().expect("third request delivered");
    assert!(rt.state.cx_open.get() && req3.is_open());
    let views_before_blur = rt.state.views.get();
    rt.window_focus(false);
    assert!(!req3.is_open(), "blur flips request closed immediately");
    assert!(rt.stale(), "blur dismissal marks runtime stale so host repaints");
    rt.frame(0.0);
    assert!(rt.state.views.get() > views_before_blur, "view rebuilt after blur dismissal");
    assert!(!rt.state.cx_open.get() && !rt.state.req_open.get());
    assert_eq!(rt.state.picks.last(), Some(&None));

    // Key-anchored menu -> anchor removed -> auto-dismissed same frame.
    rt.window_focus(true);
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("k", "Keyed")), "anchor", |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req4 = rt.state.popup.clone().expect("keyed request delivered");
    assert!(rt.state.cx_open.get() && req4.is_open());
    rt.update(|s, _| s.show_anchor = false);
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get() && !req4.is_open(), "removing anchor closes fallback same frame");
    assert_eq!(rt.state.picks.last(), Some(&None));

    // Superseding request -> older request closes while replacement stays open.
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("old", "Old")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req_old = rt.state.popup.clone().expect("old request delivered");
    assert!(req_old.is_open() && rt.state.cx_open.get());
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("new", "New")), (20.0, 20.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req_new = rt.state.popup.clone().expect("new request delivered");
    assert!(!req_old.is_open(), "superseded request reports closed even while replacement is open");
    assert!(req_new.is_open() && rt.state.cx_open.get());
    assert_eq!(rt.state.picks.last(), Some(&None));

    // `cancel_popups` -> closed and stale.
    let views_before_cancel = rt.state.views.get();
    rt.cancel_popups();
    assert!(!req_new.is_open() && rt.stale());
    rt.frame(0.0);
    assert!(rt.state.views.get() > views_before_cancel);
    assert!(!rt.state.cx_open.get() && !rt.state.req_open.get());

    // `cancel_non_text_popups` with `host.text_menus = true` -> closed and stale.
    rt.core_mut().host.text_menus = true;
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("nt", "NonText")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req_nt = rt.state.popup.clone().expect("non-text request delivered");
    assert!(req_nt.is_open() && rt.state.cx_open.get());
    {
        let (core, mut app) = rt.split_mut();
        core.cancel_non_text_popups(&mut app);
    }
    assert!(!req_nt.is_open() && rt.stale());
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get());
    rt.core_mut().host.text_menus = false;

    // Direct headless `Runtime::resolve_popup` -> closed.
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("d", "Direct")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let req_direct = rt.state.popup.clone().expect("direct request delivered");
    assert!(req_direct.is_open() && rt.state.cx_open.get());
    rt.resolve_popup(Some("d")).unwrap();
    assert!(!req_direct.is_open());
    rt.frame(0.0);
    assert!(!rt.state.cx_open.get());
    assert_eq!(rt.state.picks.last(), Some(&Some("d".into())));
}

#[test]
fn deferred_modal_pick_closes_before_commit_and_sync_resolve_closes_request() {
    #[derive(Default)]
    struct S {
        popup: Option<PopupMenuRequest>,
        picks: Vec<Option<String>>,
        sync_dismiss: bool,
        open_inside_hook: Cell<bool>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(300.0, 200.0);
        // Gate the modal ONLY on runtime open state; press handler does not clear `s.popup`.
        if cx.popup_menu_fallback_open()
            && let Some(req) = &s.popup
            && req.is_open()
        {
            let surface = col()
                .key("modal-surface")
                .role("menu")
                .absolute(10.0, 10.0)
                .modal_tx(true, |_: &mut S, tx: &mut Tx| tx.resolve_popup_menu(None))
                .child(el().key("modal-item").size(120.0, 28.0).focusable(true).on_press_tx(|_: &mut S, tx: &mut Tx| {
                    tx.resolve_popup_menu(Some("ok"));
                }));
            root = root.child(surface);
        }
        root
    }

    let mut rt = App::new(AppSpec::new("fallback-modal-open", (300.0, 200.0), S::default, view))
        .on_popup_menu(|s: &mut S, req: PopupMenuRequest, tx: &mut Tx| {
            s.open_inside_hook.set(req.is_open());
            s.popup = Some(req);
            if s.sync_dismiss {
                tx.resolve_popup_menu(None);
            }
        })
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("ok", "OK")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    assert!(rt.state.open_inside_hook.get());
    let (ix, iy) = rt.find("modal-item").expect("modal menu mounted while open");
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some(), "app did not clear stored request");
    assert!(!rt.state.popup.as_ref().unwrap().is_open(), "deferred pick flips open state false before commit");
    assert!(rt.find("modal-item").is_none(), "modal unmounted automatically during DeferredPick commit");
    assert_eq!(rt.state.picks, [Some("ok".into())], "deferred pick still resolved after modal unmounted");

    // Synchronous resolution inside `App::on_popup_menu`: open during hook, closed once latched.
    rt.update(|s, tx| {
        s.sync_dismiss = true;
        s.open_inside_hook.set(false);
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("x", "X")), (10.0, 10.0), |s: &mut S, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    assert!(rt.state.open_inside_hook.get(), "request is open inside on_popup_menu before tx latches");
    assert!(!rt.state.popup.as_ref().unwrap().is_open(), "synchronous resolve closes request");
    assert!(rt.find("modal-item").is_none());
    assert_eq!(rt.state.picks, [Some("ok".into()), None]);
}

#[test]
fn memo_tracks_popup_menu_fallback_open_and_request_is_open_per_read() {
    #[derive(Default)]
    struct S {
        tick: u32,
        capture_next: bool,
        req_gen: u32,
        tracked: Option<PopupMenuRequest>,
        cx_builds: Cell<u32>,
        req_builds: Cell<u32>,
        static_builds: Cell<u32>,
        seen_cx_open: Cell<bool>,
        seen_req_open: Cell<bool>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let _ = s.tick;
        col()
            .size(300.0, 200.0)
            .child(crate::memo::memo("cx-open", 0u32, || {
                s.cx_builds.set(s.cx_builds.get() + 1);
                let open = cx.popup_menu_fallback_open();
                s.seen_cx_open.set(open);
                col().child(el().key(if open { "cx-yes" } else { "cx-no" }).size(10.0, 10.0))
            }))
            .child(crate::memo::memo("req-open", s.req_gen, || {
                s.req_builds.set(s.req_builds.get() + 1);
                let open = s.tracked.as_ref().is_some_and(PopupMenuRequest::is_open);
                s.seen_req_open.set(open);
                col().child(el().key(if open { "req-yes" } else { "req-no" }).size(10.0, 10.0))
            }))
            .child(crate::memo::memo("static", 0u32, || {
                s.static_builds.set(s.static_builds.get() + 1);
                col().child(text("unchanged"))
            }))
    }

    let mut rt = App::new(AppSpec::new("fallback-memo", (300.0, 200.0), || S { capture_next: true, ..S::default() }, view))
        .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _| {
            if s.capture_next {
                s.tracked = Some(req);
                s.req_gen += 1;
                s.capture_next = false;
            }
        })
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.force_popup_menu_fallback = true;
    rt.window_focus(true);
    rt.frame(0.0);
    assert_eq!((rt.state.cx_builds.get(), rt.state.req_builds.get(), rt.state.static_builds.get()), (1, 1, 1));
    assert!(!rt.state.seen_cx_open.get() && !rt.state.seen_req_open.get());

    // Open menu 1 -> only memos observing open state / new request rebuild; static stays cached.
    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("a", "A")), (10.0, 10.0), |_: &mut S, _, _| {}));
    rt.frame(0.0);
    assert_eq!((rt.state.cx_builds.get(), rt.state.req_builds.get(), rt.state.static_builds.get()), (2, 2, 1));
    assert!(rt.state.seen_cx_open.get() && rt.state.seen_req_open.get());

    // Unrelated commit keeps every memo cached.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!((rt.state.cx_builds.get(), rt.state.req_builds.get(), rt.state.static_builds.get()), (2, 2, 1));

    // Blur flips both reads to false with unchanged memo versions; static still stays cached.
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!((rt.state.cx_builds.get(), rt.state.req_builds.get(), rt.state.static_builds.get()), (3, 3, 1));
    assert!(!rt.state.seen_cx_open.get() && !rt.state.seen_req_open.get());

    // Open menu 2, then supersede with menu 3 while keeping `tracked` on menu 2 (same `req_gen`).
    rt.window_focus(true);
    rt.update(|s, tx| {
        s.capture_next = true;
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("b", "B")), (10.0, 10.0), |_: &mut S, _, _| {});
    });
    rt.frame(0.0);
    let req_builds_open = rt.state.req_builds.get();
    assert!(rt.state.seen_req_open.get() && rt.state.seen_cx_open.get());

    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("c", "C")), (20.0, 20.0), |_: &mut S, _, _| {}));
    rt.frame(0.0);
    assert_eq!(rt.state.req_builds.get(), req_builds_open + 1, "memo reading superseded request.is_open() rebuilt");
    assert!(!rt.state.seen_req_open.get(), "superseded request memo reports closed");
    assert!(rt.state.seen_cx_open.get(), "cx memo sees replacement menu open");
    assert_eq!(rt.state.static_builds.get(), 1, "unrelated memo never rebuilt across popup lifecycle");
}
