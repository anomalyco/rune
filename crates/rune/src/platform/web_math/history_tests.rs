use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use crate::{
    App, AppSpec, Cx, El, Env, HistoryAction, HistoryRequest, OpenUrlError, Runtime, col, el, memo,
    text,
};

use super::{HistoryError, origins_match, parse_origin, resolve_same_origin};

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
    let (rt, _, _, _, _) = super::super::start_web_runtime(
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
