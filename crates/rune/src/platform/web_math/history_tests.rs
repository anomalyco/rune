use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use crate::{
    App, AppSpec, Cx, El, Env, HistoryAction, HistoryRequest, OpenUrlError, Runtime, col, el, memo,
    text,
};

use super::{
    HistoryError, UrlSyncHub, UrlSyncOutcome, clear_live_page_url, live_page_url, origins_match,
    parse_origin, resolve_same_origin, set_live_page_url,
};

#[test]
fn origin_matching_normalizes_case_default_ports_ipv6_and_userinfo() {
    assert!(origins_match("https://Example.COM/a", "https://example.com:443/b"));
    assert!(origins_match("HTTP://app.test:80/a", "http://app.test/b?x=1"));
    assert!(origins_match("https://user:pass@app.test/a", "https://app.test/b"));
    assert!(origins_match("https://[::1]:8443/a", "https://[::1]:8443/b"));

    assert!(!origins_match("http://app.test/a", "https://app.test/a"));
    assert!(!origins_match("https://app.test:8443/a", "https://app.test/a"));
    assert!(!origins_match("https://sub.app.test/a", "https://app.test/a"));
    assert!(parse_origin("mailto:user@example.com").is_none());
    assert!(parse_origin("/relative").is_none());
}

#[test]
fn resolve_same_origin_handles_relative_paths_queries_fragments_and_rejects_cross_origin() {
    let base = Some("https://app.example/docs/guide/intro?a=1#old");

    assert_eq!(
        resolve_same_origin(base, "/notes/42").unwrap(),
        "https://app.example/notes/42"
    );
    assert_eq!(
        resolve_same_origin(base, "/notes/../items/./7").unwrap(),
        "https://app.example/items/7"
    );
    assert_eq!(
        resolve_same_origin(base, "next").unwrap(),
        "https://app.example/docs/guide/next"
    );
    assert_eq!(
        resolve_same_origin(base, "../api?v=2#sec").unwrap(),
        "https://app.example/docs/api?v=2#sec"
    );
    assert_eq!(
        resolve_same_origin(base, "?tab=edit").unwrap(),
        "https://app.example/docs/guide/intro?tab=edit"
    );
    assert_eq!(
        resolve_same_origin(base, "#summary").unwrap(),
        "https://app.example/docs/guide/intro?a=1#summary"
    );
    assert_eq!(
        resolve_same_origin(Some("https://app.example"), "?q=1").unwrap(),
        "https://app.example/?q=1"
    );
    assert_eq!(
        resolve_same_origin(base, "https://APP.EXAMPLE:443/same").unwrap(),
        "https://APP.EXAMPLE:443/same"
    );

    assert_eq!(
        resolve_same_origin(base, "https://other.example/steal"),
        Err(HistoryError::CrossOrigin)
    );
    assert_eq!(
        resolve_same_origin(base, "http://app.example/downgrade"),
        Err(HistoryError::CrossOrigin)
    );
    assert_eq!(
        resolve_same_origin(base, "https://app.example:8443/port"),
        Err(HistoryError::CrossOrigin)
    );

    assert_eq!(resolve_same_origin(None, "/notes/42").unwrap(), "/notes/42");
    assert_eq!(
        resolve_same_origin(None, "https://app.example/notes/42").unwrap(),
        "https://app.example/notes/42"
    );
}

#[derive(Default)]
struct DeepLinkCapture {
    runs: Cell<usize>,
    memo_builds: Cell<usize>,
    url: RefCell<Option<String>>,
    retyped_url: RefCell<Option<String>>,
}

fn deep_link_view(s: &Rc<DeepLinkCapture>, cx: &mut Cx<Rc<DeepLinkCapture>>) -> El {
    s.runs.set(s.runs.get() + 1);
    *s.url.borrow_mut() = cx.current_url().map(str::to_owned);
    let sub: Cx<()> = cx.retype();
    *s.retyped_url.borrow_mut() = sub.current_url().map(str::to_owned);
    let route = memo("route-label", 1u32, || {
        s.memo_builds.set(s.memo_builds.get() + 1);
        text(cx.current_url().unwrap_or("none").to_owned())
    });
    col().size(200.0, 80.0).child(route)
}

#[test]
fn startup_deep_link_reaches_cx_current_url_and_invalidates_memos() {
    let cap = Rc::new(DeepLinkCapture::default());
    let mut rt = Runtime::new(cap.clone(), deep_link_view, (200.0, 80.0), Env::default());
    assert_eq!(rt.current_url(), None);

    // Startup deep link seeded before frame 1 is visible immediately on frame 1.
    rt.set_current_url(Some("https://app.example/notes/42?view=full#top"));
    rt.frame(0.0);
    assert_eq!(rt.current_url(), Some("https://app.example/notes/42?view=full#top"));
    assert_eq!(cap.url.borrow().as_deref(), Some("https://app.example/notes/42?view=full#top"));
    assert_eq!(
        cap.retyped_url.borrow().as_deref(),
        Some("https://app.example/notes/42?view=full#top")
    );
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Re-applying the same URL keeps an idle runtime clean.
    rt.set_current_url(Some("https://app.example/notes/42?view=full#top"));
    assert!(!rt.needs_commit(), "identical set_current_url must not dirty an idle runtime");
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(cap.runs.get(), 1);
    assert_eq!(cap.memo_builds.get(), 1);

    // Changing the URL dirties the view and rebuilds memos.
    rt.set_current_url(Some("https://app.example/settings"));
    assert!(rt.needs_commit());
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(cap.url.borrow().as_deref(), Some("https://app.example/settings"));
    assert_eq!(cap.runs.get(), 2);
    assert_eq!(cap.memo_builds.get(), 2);

    // Empty string normalizes to None.
    rt.set_current_url(Some(""));
    assert_eq!(rt.current_url(), None);
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(*cap.url.borrow(), None);
    assert_eq!(cap.runs.get(), 3);
    assert_eq!(cap.memo_builds.get(), 3);
}

#[derive(Default)]
struct RouterState {
    seen_changes: Vec<String>,
    last_cx_url: RefCell<Option<String>>,
    canonicalize_legacy: bool,
    panic_on_change: bool,
}

fn router_app(canonicalize_legacy: bool, panic_on_change: bool) -> Runtime<RouterState> {
    let spec = AppSpec::new(
        "web-history-router",
        (320.0, 200.0),
        RouterState::default,
        |s: &RouterState, cx: &mut Cx<RouterState>| {
            *s.last_cx_url.borrow_mut() = cx.current_url().map(str::to_owned);
            el().key("router-root").size(100.0, 40.0)
        },
    );
    let mut app = App::new(spec)
        .init(move || RouterState {
            canonicalize_legacy,
            panic_on_change,
            ..Default::default()
        })
        .on_url_change(|s, url, tx| {
            if s.panic_on_change {
                tx.copy("discarded on panic");
                panic!("on_url_change boom");
            }
            s.seen_changes.push(url.to_owned());
            if s.canonicalize_legacy && url.ends_with("/legacy") {
                tx.replace_url("/canonical").ok();
            }
        });
    if panic_on_change {
        app = app.recover_panics(true);
    }
    let (rt, _, _, _, _) = crate::platform::web_math::start_web_runtime(
        app,
        (320.0, 200.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    rt
}

#[test]
fn popstate_delivery_deduplicates_hashchange_and_keeps_cx_current_url_in_sync() {
    let mut rt = router_app(false, false);
    rt.set_current_url(Some("https://app.example/home"));
    rt.frame(0.0);

    // Startup deep link populates Cx::current_url without firing on_url_change.
    assert!(rt.state.seen_changes.is_empty());
    assert_eq!(rt.state.last_cx_url.borrow().as_deref(), Some("https://app.example/home"));

    // Back / Forward popstate delivers once and updates Cx::current_url on the next frame.
    assert!(rt.notify_url_change("https://app.example/docs#intro"));
    assert_eq!(rt.state.seen_changes, vec!["https://app.example/docs#intro"]);
    assert_eq!(rt.current_url(), Some("https://app.example/docs#intro"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_cx_url.borrow().as_deref(), Some("https://app.example/docs#intro"));

    // Immediate hashchange double-fire for the same URL is deduplicated.
    assert!(!rt.notify_url_change("https://app.example/docs#intro"));
    assert_eq!(rt.state.seen_changes.len(), 1);
    assert!(!rt.needs_commit());

    // Empty URLs are ignored without clearing the current URL.
    assert!(!rt.notify_url_change(""));
    assert_eq!(rt.current_url(), Some("https://app.example/docs#intro"));

    // Forward to another fragment delivers cleanly.
    assert!(rt.notify_url_change("https://app.example/docs#api"));
    assert_eq!(
        rt.state.seen_changes,
        vec!["https://app.example/docs#intro", "https://app.example/docs#api"]
    );
}

#[test]
fn tx_push_url_and_replace_url_sync_current_url_without_firing_hook_and_enforce_same_origin() {
    let mut rt = router_app(false, false);
    rt.set_current_url(Some("https://app.example/docs/start"));
    rt.frame(0.0);

    // Programmatic push_url resolves relative paths and updates current_url without firing on_url_change.
    let mut bad_results = Vec::new();
    rt.update(|_, tx| {
        assert_eq!(tx.push_url("/notes/7"), Ok(()));
        assert_eq!(tx.replace_url("?tab=edit#bio"), Ok(()));
        bad_results.push(tx.push_url(""));
        bad_results.push(tx.push_url("javascript:alert(1)"));
        bad_results.push(tx.replace_url("mailto:user@example.com"));
        bad_results.push(tx.push_url("//evil.example/path"));
    });
    assert_eq!(
        bad_results,
        vec![
            Err(OpenUrlError::Empty),
            Err(OpenUrlError::UnsupportedScheme("javascript".into())),
            Err(OpenUrlError::UnsupportedScheme("mailto".into())),
            Err(OpenUrlError::Invalid),
        ]
    );
    assert!(rt.state.seen_changes.is_empty(), "push_url/replace_url must not fire on_url_change");
    assert_eq!(rt.current_url(), Some("https://app.example/notes/7?tab=edit#bio"));
    assert_eq!(
        rt.take_history_requests(),
        vec![
            HistoryRequest {
                url: "https://app.example/notes/7".into(),
                action: HistoryAction::Push,
            },
            HistoryRequest {
                url: "https://app.example/notes/7?tab=edit#bio".into(),
                action: HistoryAction::Replace,
            },
        ]
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.last_cx_url.borrow().as_deref(),
        Some("https://app.example/notes/7?tab=edit#bio")
    );

    // Cross-origin push_url / replace_url are safely refused without mutating cached current_url.
    rt.update(|_, tx| {
        assert_eq!(tx.push_url("https://other.example/steal"), Ok(()));
        assert_eq!(tx.replace_url("http://app.example/downgrade"), Ok(()));
    });
    assert_eq!(rt.current_url(), Some("https://app.example/notes/7?tab=edit#bio"));
    assert!(rt.take_history_requests().is_empty());

    // Pressing Back to the startup URL delivers to on_url_change cleanly.
    assert!(rt.notify_url_change("https://app.example/docs/start"));
    assert_eq!(rt.state.seen_changes, vec!["https://app.example/docs/start"]);
    assert_eq!(rt.current_url(), Some("https://app.example/docs/start"));
}

#[test]
fn on_url_change_can_replace_url_without_looping_and_recovers_from_panic() {
    let mut rt = router_app(true, false);
    rt.set_current_url(Some("https://app.example/home"));
    rt.frame(0.0);

    // Canonicalizing inside on_url_change updates current_url once without re-firing on_url_change.
    assert!(rt.notify_url_change("https://app.example/legacy"));
    assert_eq!(rt.state.seen_changes, vec!["https://app.example/legacy"]);
    assert_eq!(rt.current_url(), Some("https://app.example/canonical"));
    assert_eq!(
        rt.take_history_requests(),
        vec![HistoryRequest {
            url: "https://app.example/canonical".into(),
            action: HistoryAction::Replace,
        }]
    );

    // Panics inside on_url_change are caught under recover_panics(true) and discard Tx side effects.
    let mut panic_rt = router_app(false, true);
    panic_rt.set_current_url(Some("https://app.example/home"));
    panic_rt.frame(0.0);
    assert!(panic_rt.notify_url_change("https://app.example/boom"));
    assert_eq!(panic_rt.current_url(), Some("https://app.example/boom"));
    assert!(panic_rt.take_copy_request().is_none(), "panicking on_url_change must discard its Tx");
}

struct LiveUrlGuard;

impl Drop for LiveUrlGuard {
    fn drop(&mut self) {
        clear_live_page_url();
    }
}

fn register_test_host(
    hub: &RefCell<UrlSyncHub>,
    host: Weak<RefCell<Option<Runtime<Rc<DeepLinkCapture>>>>>,
    redraws: Rc<Cell<usize>>,
) -> u64 {
    hub.borrow_mut().register(move |href, _is_popstate| {
        let Some(rc) = host.upgrade() else {
            return UrlSyncOutcome::Gone;
        };
        let Ok(mut guard) = rc.try_borrow_mut() else {
            return UrlSyncOutcome::Deferred;
        };
        let Some(rt) = &mut *guard else {
            return UrlSyncOutcome::Deferred;
        };
        let changed = rt.core_mut().sync_programmatic_url(href);
        if changed || rt.needs_commit() {
            redraws.set(redraws.get() + 1);
        }
        UrlSyncOutcome::Synced
    })
}

#[test]
fn reentrant_push_url_inside_borrowed_handler_updates_cx_current_url_and_sibling_islands() {
    clear_live_page_url();
    let _guard = LiveUrlGuard;

    let hub = Rc::new(RefCell::new(UrlSyncHub::default()));
    set_live_page_url(Some("https://app.example/start"));

    let primary_cap = Rc::new(DeepLinkCapture::default());
    let mut primary_rt = Runtime::new(primary_cap.clone(), deep_link_view, (200.0, 80.0), Env::default());
    primary_rt.core_mut().enable_live_page_url();
    primary_rt.frame(0.0);

    let sibling_cap = Rc::new(DeepLinkCapture::default());
    let mut sibling_rt = Runtime::new(sibling_cap.clone(), deep_link_view, (200.0, 80.0), Env::default());
    sibling_rt.core_mut().enable_live_page_url();
    sibling_rt.frame(0.0);

    assert_eq!(primary_cap.url.borrow().as_deref(), Some("https://app.example/start"));
    assert_eq!(sibling_cap.url.borrow().as_deref(), Some("https://app.example/start"));
    assert_eq!(primary_cap.memo_builds.get(), 1);
    assert_eq!(sibling_cap.memo_builds.get(), 1);

    let primary = Rc::new(RefCell::new(Some(primary_rt)));
    let sibling = Rc::new(RefCell::new(Some(sibling_rt)));
    let primary_redraws = Rc::new(Cell::new(0));
    let sibling_redraws = Rc::new(Cell::new(0));
    let _primary_id = register_test_host(&hub, Rc::downgrade(&primary), primary_redraws.clone());
    let _sibling_id = register_test_host(&hub, Rc::downgrade(&sibling), sibling_redraws.clone());

    // Simulate a handler running while the primary host's `Running` cell is mutably borrowed and
    // calling `web::push_url` directly without mutating app state (`update_if` returns `false`).
    {
        let mut guard = primary.borrow_mut();
        let rt = guard.as_mut().unwrap();
        let hub_for_handler = hub.clone();
        let sibling_for_handler = sibling.clone();
        let sibling_redraws_for_handler = sibling_redraws.clone();

        let stale = rt.update_if(move |_, _| {
            let deferred = UrlSyncHub::dispatch_cell(&hub_for_handler, "https://app.example/reentrant");
            assert!(deferred, "borrowed primary host must defer its sync callback");
            assert_eq!(
                live_page_url().as_deref(),
                Some("https://app.example/reentrant"),
                "shared live URL cell must update synchronously"
            );
            // Unborrowed sibling island must already be synchronized and scheduled to redraw.
            assert_eq!(
                sibling_for_handler.borrow().as_ref().unwrap().current_url(),
                Some("https://app.example/reentrant")
            );
            assert_eq!(sibling_redraws_for_handler.get(), 1);
            false
        });

        assert!(stale, "reentrant live URL update must mark the borrowed runtime stale");
        assert!(rt.needs_commit());
        assert_eq!(rt.current_url(), Some("https://app.example/reentrant"));

        // Same-frame commit while `Running` is still borrowed must immediately observe the new URL
        // in `Cx::current_url()` and rebuild memos.
        rt.frame(1.0 / 60.0);
        assert_eq!(primary_cap.url.borrow().as_deref(), Some("https://app.example/reentrant"));
        assert_eq!(primary_cap.memo_builds.get(), 2);
        assert!(!rt.needs_commit());
    }

    // Flushing the deferred `Wake::SyncUrl` after the borrow releases must not schedule a redundant
    // redraw for the primary host that already committed the new URL in the same frame.
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(primary_redraws.get(), 0);

    // Sibling island redraw observes the new URL and rebuilds memos.
    sibling.borrow_mut().as_mut().unwrap().frame(1.0 / 60.0);
    assert_eq!(sibling_cap.url.borrow().as_deref(), Some("https://app.example/reentrant"));
    assert_eq!(sibling_cap.memo_builds.get(), 2);
}

#[test]
fn deferred_url_sync_redraws_uncommitted_hosts_stays_monotonic_and_prunes_unmounted_islands() {
    clear_live_page_url();
    let _guard = LiveUrlGuard;

    let hub = Rc::new(RefCell::new(UrlSyncHub::default()));
    set_live_page_url(Some("https://app.example/home"));

    let primary_cap = Rc::new(DeepLinkCapture::default());
    let mut primary_rt = Runtime::new(primary_cap.clone(), deep_link_view, (200.0, 80.0), Env::default());
    primary_rt.core_mut().enable_live_page_url();
    primary_rt.frame(0.0);

    let sibling_cap = Rc::new(DeepLinkCapture::default());
    let mut sibling_rt = Runtime::new(sibling_cap.clone(), deep_link_view, (200.0, 80.0), Env::default());
    sibling_rt.core_mut().enable_live_page_url();
    sibling_rt.frame(0.0);

    let primary = Rc::new(RefCell::new(Some(primary_rt)));
    let sibling = Rc::new(RefCell::new(Some(sibling_rt)));
    let primary_redraws = Rc::new(Cell::new(0));
    let sibling_redraws = Rc::new(Cell::new(0));
    let primary_id = register_test_host(&hub, Rc::downgrade(&primary), primary_redraws.clone());
    let _sibling_id = register_test_host(&hub, Rc::downgrade(&sibling), sibling_redraws.clone());

    // Reentrant `web::replace_url` while `Running` is borrowed outside a frame commit (e.g. inside
    // `on_ready`): deferred flush must sync and request a redraw once the borrow unwinds.
    {
        let _guard = primary.borrow_mut();
        assert!(UrlSyncHub::dispatch_cell(&hub, "https://app.example/from-on-ready"));
        assert_eq!(sibling_redraws.get(), 1);
    }
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(primary_redraws.get(), 1);
    assert_eq!(
        primary.borrow().as_ref().unwrap().current_url(),
        Some("https://app.example/from-on-ready")
    );
    primary.borrow_mut().as_mut().unwrap().frame(1.0 / 60.0);
    assert_eq!(primary_cap.url.borrow().as_deref(), Some("https://app.example/from-on-ready"));
    assert_eq!(primary_cap.memo_builds.get(), 2);

    // Monotonicity: if an out-of-frame navigation lands before an earlier deferred wake flushes,
    // flushing must never regress hosts back to the older URL.
    {
        let _guard = primary.borrow_mut();
        assert!(UrlSyncHub::dispatch_cell(&hub, "https://app.example/older"));
    }
    assert!(!UrlSyncHub::dispatch_cell(&hub, "https://app.example/newer"));
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(primary.borrow().as_ref().unwrap().current_url(), Some("https://app.example/newer"));
    assert_eq!(sibling.borrow().as_ref().unwrap().current_url(), Some("https://app.example/newer"));

    // Dropping a sibling island prunes its entry cleanly on the next dispatch, and explicit
    // `unregister` stops further callbacks to the unregistered host.
    drop(sibling);
    assert!(!UrlSyncHub::dispatch_cell(&hub, "https://app.example/after-unmount"));
    assert_eq!(
        primary.borrow().as_ref().unwrap().current_url(),
        Some("https://app.example/after-unmount")
    );

    // Reentrant location deferral latches the new URL and flushes cleanly once borrows unwind.
    assert!(UrlSyncHub::defer_cell(&hub, "https://app.example/deferred-popstate"));
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(
        primary.borrow().as_ref().unwrap().current_url(),
        Some("https://app.example/deferred-popstate")
    );

    let before_unreg = primary_redraws.get();
    hub.borrow_mut().unregister(primary_id);
    assert!(!UrlSyncHub::dispatch_cell(&hub, "https://app.example/after-unregister"));
    assert_eq!(primary_redraws.get(), before_unreg);

    // Clearing the hub drops any remaining hooks and pending URL cleanly on teardown.
    assert!(UrlSyncHub::defer_cell(&hub, "https://app.example/teardown"));
    hub.borrow_mut().clear();
    assert!(!UrlSyncHub::flush_cell(&hub));
}

#[test]
fn parse_origin_and_resolve_same_origin_reject_malformed_ipv6_ports_and_scheme_targets() {
    for bad in [
        "https://[]/a",
        "https://[]:443/a",
        "https://[::1]evil/a",
        "https://[::1].app.example/a",
        "https://app.example:+443/a",
        "https://[::1]:+8443/a",
        "https://app.example:-1/a",
        "https://app.example:443:80/a",
        "https://app.example:/a",
        "https://[::1]:/a",
    ] {
        assert!(parse_origin(bad).is_none(), "expected None for {bad}");
    }
    assert!(origins_match("https://[::1]/a", "https://[::1]:443/b"));

    let base = Some("https://app.example/docs/start");
    for rejected in [
        "//other.example/path",
        "javascript:alert(1)",
        "data:text/html,hi",
        "mailto:user@example.com",
        "ftp://other.example/file",
        "http:///missing-host",
        "https://[]/path",
        "https://[::1]evil/path",
        "https://app.example:+443/path",
        "https://user:pass@:443/path",
    ] {
        assert_eq!(resolve_same_origin(base, rejected), Err(HistoryError::CrossOrigin), "{rejected}");
        assert_eq!(resolve_same_origin(None, rejected), Err(HistoryError::CrossOrigin), "{rejected}");
    }

    assert_eq!(resolve_same_origin(base, "/section:1").unwrap(), "https://app.example/section:1");
    assert_eq!(resolve_same_origin(base, "./item:2").unwrap(), "https://app.example/docs/item:2");
    assert_eq!(
        resolve_same_origin(base, "/auth?next=https://app.example/home").unwrap(),
        "https://app.example/auth?next=https://app.example/home"
    );
    assert_eq!(
        resolve_same_origin(base, "?ref=https://other.example").unwrap(),
        "https://app.example/docs/start?ref=https://other.example"
    );
    assert_eq!(resolve_same_origin(base, "#sec:1").unwrap(), "https://app.example/docs/start#sec:1");
    assert_eq!(
        resolve_same_origin(Some("https://[::1]/a"), "https://[::1]:443/b").unwrap(),
        "https://[::1]:443/b"
    );
}

#[test]
fn tx_history_back_and_same_url_notify_popstate() {
    let mut rt = router_app(false, false);
    rt.set_current_url(Some("https://app.example/home"));
    rt.frame(0.0);

    // Same-URL push_url guard does not fire on_url_change, and notify_url_change still deduplicates.
    rt.update(|_, tx| {
        assert_eq!(tx.push_url("/home"), Ok(()));
    });
    assert!(rt.state.seen_changes.is_empty());
    assert_eq!(
        rt.take_history_requests(),
        vec![HistoryRequest { url: "https://app.example/home".into(), action: HistoryAction::Push }]
    );
    assert!(!rt.notify_url_change("https://app.example/home"));
    assert!(rt.state.seen_changes.is_empty());

    // notify_popstate forwards even when the URL matches, ignores empty URLs, and updates on change.
    assert!(rt.notify_popstate("https://app.example/home"));
    assert!(rt.notify_popstate("https://app.example/home"));
    assert!(!rt.notify_popstate(""));
    assert!(rt.notify_popstate("https://app.example/next"));
    assert_eq!(
        rt.state.seen_changes,
        vec![
            "https://app.example/home",
            "https://app.example/home",
            "https://app.example/next",
        ]
    );
    assert_eq!(rt.current_url(), Some("https://app.example/next"));

    // Tx::history_back is recorded separately from HistoryRequest without altering current_url.
    assert_eq!(rt.take_history_back_requests(), 0);
    rt.update(|_, tx| {
        assert_eq!(tx.push_url("/guard"), Ok(()));
        tx.history_back();
        tx.history_back();
    });
    assert_eq!(rt.take_history_back_requests(), 2);
    assert_eq!(rt.take_history_back_requests(), 0);
    assert_eq!(
        rt.take_history_requests(),
        vec![HistoryRequest { url: "https://app.example/guard".into(), action: HistoryAction::Push }]
    );
    assert_eq!(rt.current_url(), Some("https://app.example/guard"));

    // Without an on_url_change handler, same-URL popstate returns false without dirtying commit.
    let mut plain = Runtime::new((), |_, _| el(), (100.0, 100.0), Env::default());
    plain.set_current_url(Some("https://app.example/home"));
    plain.frame(0.0);
    assert!(!plain.notify_popstate("https://app.example/home"));
    assert!(!plain.needs_commit());
    assert!(plain.notify_popstate("https://app.example/other"));
    assert_eq!(plain.current_url(), Some("https://app.example/other"));
}

#[test]
fn deferred_popstate_preserves_multiplicity_order_and_isolates_siblings() {
    clear_live_page_url();
    let _guard = LiveUrlGuard;

    let hub = Rc::new(RefCell::new(UrlSyncHub::default()));
    set_live_page_url(Some("https://app.example/home"));

    let mut primary_rt = router_app(false, false);
    primary_rt.core_mut().enable_live_page_url();
    primary_rt.set_current_url(Some("https://app.example/home"));
    primary_rt.frame(0.0);

    let mut sibling_rt = router_app(false, false);
    sibling_rt.core_mut().enable_live_page_url();
    sibling_rt.set_current_url(Some("https://app.example/home"));
    sibling_rt.frame(0.0);

    let primary = Rc::new(RefCell::new(Some(primary_rt)));
    let sibling = Rc::new(RefCell::new(Some(sibling_rt)));

    let register_router = |host: Weak<RefCell<Option<Runtime<RouterState>>>>| {
        hub.borrow_mut().register(move |href, is_popstate| {
            let Some(rc) = host.upgrade() else {
                return UrlSyncOutcome::Gone;
            };
            let Ok(mut guard) = rc.try_borrow_mut() else {
                return UrlSyncOutcome::Deferred;
            };
            let Some(rt) = &mut *guard else {
                return UrlSyncOutcome::Deferred;
            };
            if is_popstate {
                let _ = rt.notify_popstate(href);
            } else {
                let _ = rt.core_mut().sync_programmatic_url(href);
            }
            UrlSyncOutcome::Synced
        })
    };
    let pid = register_router(Rc::downgrade(&primary));
    let _sid = register_router(Rc::downgrade(&sibling));

    // Empty URL and unknown host ID are ignored without scheduling a flush.
    assert!(!UrlSyncHub::defer_popstate_cell(&hub, pid, ""));
    assert!(!UrlSyncHub::defer_popstate_cell(&hub, 999_999, "https://app.example/home"));

    // Two consecutive deferred same-URL popstates while primary is borrowed survive a still-borrowed
    // flush and both fire on flush, without double-firing an unborrowed sibling that handled them.
    {
        let _borrow = primary.borrow_mut();
        assert!(UrlSyncHub::defer_popstate_cell(&hub, pid, "https://app.example/home"));
        assert!(UrlSyncHub::defer_popstate_cell(&hub, pid, "https://app.example/home"));
        assert!(sibling.borrow_mut().as_mut().unwrap().notify_popstate("https://app.example/home"));
        assert!(sibling.borrow_mut().as_mut().unwrap().notify_popstate("https://app.example/home"));
        assert!(UrlSyncHub::flush_cell(&hub));
    }
    assert!(primary.borrow().as_ref().unwrap().state.seen_changes.is_empty());
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(
        primary.borrow().as_ref().unwrap().state.seen_changes,
        vec!["https://app.example/home", "https://app.example/home"]
    );
    assert_eq!(
        sibling.borrow().as_ref().unwrap().state.seen_changes,
        vec!["https://app.example/home", "https://app.example/home"]
    );

    // Two consecutive deferred distinct-URL popstates fire in FIFO order on flush.
    {
        let _borrow = primary.borrow_mut();
        assert!(UrlSyncHub::defer_popstate_cell(&hub, pid, "https://app.example/b"));
        assert!(UrlSyncHub::defer_popstate_cell(&hub, pid, "https://app.example/a"));
        assert!(sibling.borrow_mut().as_mut().unwrap().notify_popstate("https://app.example/b"));
        assert!(sibling.borrow_mut().as_mut().unwrap().notify_popstate("https://app.example/a"));
    }
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(
        primary.borrow().as_ref().unwrap().state.seen_changes,
        vec![
            "https://app.example/home",
            "https://app.example/home",
            "https://app.example/b",
            "https://app.example/a",
        ]
    );
    assert_eq!(primary.borrow().as_ref().unwrap().current_url(), Some("https://app.example/a"));
    assert_eq!(sibling.borrow().as_ref().unwrap().state.seen_changes.len(), 4);

    // Trailing non-popstate deferral (e.g. hashchange) and intervening programmatic dispatch do
    // not drop or duplicate a pending popstate, and plain non-popstate deferral skips the hook.
    assert!(UrlSyncHub::defer_cell(&hub, "https://app.example/promoted"));
    assert!(UrlSyncHub::defer_popstate_cell(&hub, pid, "https://app.example/promoted"));
    assert!(UrlSyncHub::defer_cell(&hub, "https://app.example/promoted"));
    assert!(!UrlSyncHub::dispatch_cell(&hub, "https://app.example/promoted"));
    assert_eq!(primary.borrow().as_ref().unwrap().state.seen_changes.len(), 4);
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(primary.borrow().as_ref().unwrap().state.seen_changes.len(), 5);
    assert_eq!(sibling.borrow().as_ref().unwrap().state.seen_changes.len(), 4);

    assert!(UrlSyncHub::defer_cell(&hub, "https://app.example/hash-only"));
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(primary.borrow().as_ref().unwrap().state.seen_changes.len(), 5);
    assert_eq!(
        primary.borrow().as_ref().unwrap().current_url(),
        Some("https://app.example/hash-only")
    );

    // Reentrant popstate queued while flushing stays queued for the next flush in FIFO order.
    let hub2 = Rc::new(RefCell::new(UrlSyncHub::default()));
    let hub2_cb = hub2.clone();
    let seen = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let seen_cb = seen.clone();
    let id_cell = Rc::new(Cell::new(0u64));
    let id_cb = id_cell.clone();
    let h2_id = hub2.borrow_mut().register(move |href, is_popstate| {
        seen_cb.borrow_mut().push((href.to_owned(), is_popstate));
        if seen_cb.borrow().len() == 1 {
            assert!(UrlSyncHub::defer_popstate_cell(&hub2_cb, id_cb.get(), "https://app.example/re"));
        }
        UrlSyncOutcome::Synced
    });
    id_cell.set(h2_id);
    assert!(UrlSyncHub::defer_popstate_cell(&hub2, h2_id, "https://app.example/first"));
    assert!(UrlSyncHub::defer_popstate_cell(&hub2, h2_id, "https://app.example/second"));
    assert!(!UrlSyncHub::flush_cell(&hub2));
    assert!(!UrlSyncHub::flush_cell(&hub2));
    assert_eq!(
        *seen.borrow(),
        vec![
            ("https://app.example/first".to_owned(), true),
            ("https://app.example/second".to_owned(), true),
            ("https://app.example/re".to_owned(), true),
        ]
    );
    assert!(!UrlSyncHub::flush_cell(&hub2));
    assert_eq!(seen.borrow().len(), 3);
}

#[test]
fn deferred_popstate_blocks_later_immediate_popstate_until_flushed() {
    clear_live_page_url();
    let _guard = LiveUrlGuard;

    let hub = Rc::new(RefCell::new(UrlSyncHub::default()));
    let make_host = || {
        let mut rt = router_app(false, false);
        rt.core_mut().enable_live_page_url();
        rt.set_current_url(Some("https://app.example/home"));
        rt.frame(0.0);
        Rc::new(RefCell::new(Some(rt)))
    };
    let primary = make_host();
    let sibling = make_host();
    let register = |host: &Rc<RefCell<Option<Runtime<RouterState>>>>| {
        let weak = Rc::downgrade(host);
        hub.borrow_mut().register(move |href, is_popstate| {
            let Some(rc) = weak.upgrade() else {
                return UrlSyncOutcome::Gone;
            };
            let Ok(mut guard) = rc.try_borrow_mut() else {
                return UrlSyncOutcome::Deferred;
            };
            let Some(rt) = &mut *guard else {
                return UrlSyncOutcome::Deferred;
            };
            if is_popstate {
                let _ = rt.notify_popstate(href);
            } else {
                let _ = rt.core_mut().sync_programmatic_url(href);
            }
            UrlSyncOutcome::Synced
        })
    };
    let pid = register(&primary);
    let sid = register(&sibling);

    let dispatch = |host: &Rc<RefCell<Option<Runtime<RouterState>>>>, id: u64, url: &str| {
        set_live_page_url(Some(url));
        UrlSyncHub::deliver_or_defer_popstate_cell(&hub, id, url, || {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return false;
            };
            if let Some(rt) = &mut *guard {
                let _ = rt.notify_popstate(url);
            }
            true
        })
    };

    // Popstate A arrives while primary is borrowed and is deferred; sibling delivers immediately.
    {
        let _borrow = primary.borrow_mut();
        assert!(dispatch(&primary, pid, "https://app.example/a"));
        assert!(!dispatch(&sibling, sid, "https://app.example/a"));
    }
    assert!(UrlSyncHub::has_pending_popstate_cell(&hub, pid));
    assert!(!UrlSyncHub::has_pending_popstate_cell(&hub, sid));
    assert!(
        primary
            .borrow()
            .as_ref()
            .unwrap()
            .state
            .seen_changes
            .is_empty()
    );

    // After the borrow clears (before flush), popstate B must queue behind A instead of overtaking
    // it; sibling still has an empty queue and receives B immediately.
    assert!(dispatch(&primary, pid, "https://app.example/b"));
    assert!(!dispatch(&sibling, sid, "https://app.example/b"));
    assert!(
        primary
            .borrow()
            .as_ref()
            .unwrap()
            .state
            .seen_changes
            .is_empty()
    );

    // Empty URL while pending is ignored without scheduling a wake.
    assert!(!dispatch(&primary, pid, ""));

    // Flushing delivers [A, B] in FIFO order without double-firing sibling.
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert!(!UrlSyncHub::has_pending_popstate_cell(&hub, pid));
    assert_eq!(
        primary.borrow().as_ref().unwrap().state.seen_changes,
        vec!["https://app.example/a", "https://app.example/b"]
    );
    assert_eq!(
        sibling.borrow().as_ref().unwrap().state.seen_changes,
        vec!["https://app.example/a", "https://app.example/b"]
    );

    // Once flushed, a subsequent popstate C delivers synchronously again.
    assert!(!dispatch(&primary, pid, "https://app.example/c"));
    assert_eq!(
        primary.borrow().as_ref().unwrap().state.seen_changes,
        vec![
            "https://app.example/a",
            "https://app.example/b",
            "https://app.example/c",
        ]
    );
    assert_eq!(
        primary.borrow().as_ref().unwrap().current_url(),
        Some("https://app.example/c")
    );

    // Pending Tx::history_back disqualifies text-edit coalescing.
    let mut back = crate::Tx::default();
    back.history_back();
    assert!(!back.is_clean_for_text_coalesce());
}

#[test]
fn reentrant_popstate_during_host_one_flush_preserves_host_two_fifo() {
    clear_live_page_url();
    let _guard = LiveUrlGuard;

    let hub = Rc::new(RefCell::new(UrlSyncHub::default()));
    let seen1 = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen2 = Rc::new(RefCell::new(Vec::<String>::new()));
    let h1_cell = Rc::new(Cell::new(0u64));
    let h2_cell = Rc::new(Cell::new(0u64));

    let hub_cb = hub.clone();
    let seen1_cb = seen1.clone();
    let h1_cb = h1_cell.clone();
    let h2_cb = h2_cell.clone();
    let h1 = hub.borrow_mut().register(move |href, is_popstate| {
        assert!(is_popstate);
        seen1_cb.borrow_mut().push(href.to_owned());
        if href == "https://app.example/a" {
            let id1 = h1_cb.get();
            let id2 = h2_cb.get();
            assert!(UrlSyncHub::has_pending_popstate_cell(&hub_cb, id1));
            assert!(UrlSyncHub::has_pending_popstate_cell(&hub_cb, id2));
            assert!(UrlSyncHub::deliver_or_defer_popstate_cell(
                &hub_cb,
                id1,
                "https://app.example/b",
                || panic!("host 1 must not receive B synchronously while flushing A"),
            ));
            assert!(UrlSyncHub::deliver_or_defer_popstate_cell(
                &hub_cb,
                id2,
                "https://app.example/b",
                || panic!("host 2 must not receive B synchronously before its queued A"),
            ));
        }
        UrlSyncOutcome::Synced
    });

    let seen2_cb = seen2.clone();
    let h2 = hub.borrow_mut().register(move |href, is_popstate| {
        assert!(is_popstate);
        seen2_cb.borrow_mut().push(href.to_owned());
        UrlSyncOutcome::Synced
    });
    h1_cell.set(h1);
    h2_cell.set(h2);

    assert!(UrlSyncHub::defer_popstate_cell(
        &hub,
        h1,
        "https://app.example/a"
    ));
    assert!(UrlSyncHub::defer_popstate_cell(
        &hub,
        h2,
        "https://app.example/a"
    ));

    // First flush delivers the initial snapshot [A] to each host; B stays queued for next flush.
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(*seen1.borrow(), vec!["https://app.example/a"]);
    assert_eq!(*seen2.borrow(), vec!["https://app.example/a"]);
    assert!(UrlSyncHub::has_pending_popstate_cell(&hub, h1));
    assert!(UrlSyncHub::has_pending_popstate_cell(&hub, h2));

    // Second flush delivers [B] behind [A] in FIFO order on both hosts.
    assert!(!UrlSyncHub::flush_cell(&hub));
    assert_eq!(
        *seen1.borrow(),
        vec!["https://app.example/a", "https://app.example/b"]
    );
    assert_eq!(
        *seen2.borrow(),
        vec!["https://app.example/a", "https://app.example/b"]
    );
    assert!(!UrlSyncHub::has_pending_popstate_cell(&hub, h1));
    assert!(!UrlSyncHub::has_pending_popstate_cell(&hub, h2));
}
