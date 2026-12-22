use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use rune_el::open_url::scheme::{Reply, Slot, poll_slot};

use super::{
    Request, UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeRestoreToken,
    UrlSchemeStatus, dispatch_headless, dispatch_unsupported, headless_current_handler,
};

struct CountWaker(AtomicUsize);

impl Wake for CountWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn run_request<T>(
    dispatch: impl FnOnce(Request),
    build: impl FnOnce(Reply<T>) -> Request,
) -> Result<T, UrlSchemeError> {
    let slot = Arc::new(Mutex::new(Slot::<T>::default()));
    let wakes = Arc::new(CountWaker(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wakes));
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(poll_slot(&slot, &mut cx), Poll::Pending));
    dispatch(build(Reply(Arc::clone(&slot))));
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1, "dispatch must wake pending reply slot");
    match poll_slot(&slot, &mut cx) {
        Poll::Ready(result) => result,
        Poll::Pending => panic!("URL scheme reply stayed pending after dispatch"),
    }
}

#[test]
fn dispatch_unsupported_settles_all_request_variants() {
    let register = run_request(dispatch_unsupported, |reply| Request::Register {
        scheme: "myapp".into(),
        reply,
    });
    assert!(matches!(register, Err(UrlSchemeError::Unsupported(_))));

    let status: UrlSchemeStatus = run_request(dispatch_unsupported, |reply| Request::Status {
        scheme: "myapp".into(),
        reply,
    })
    .expect("status settles cleanly");
    assert!(status.handler.is_none());
    assert!(!status.can_claim);

    let claim = run_request(dispatch_unsupported, |reply| Request::Claim {
        scheme: "myapp".into(),
        reply,
    });
    assert!(matches!(claim, Err(UrlSchemeError::Unsupported(_))));

    let restore = run_request(dispatch_unsupported, |reply| Request::Restore {
        scheme: "myapp".into(),
        previous: None,
        reply,
    });
    assert!(matches!(restore, Err(UrlSchemeError::Unsupported(_))));
}

#[test]
fn dispatch_headless_round_trips_claim_and_restore() {
    let mut host = crate::runtime::HostState::new((0.0, 0.0), &crate::Env::default());
    let prior = UrlSchemeHandler::from_parts(
        Some("Other App".to_owned()),
        Some(PathBuf::from("other-app")),
        Some("com.example.other".to_owned()),
        false,
    );
    host.set_headless_url_scheme_handler("myapp".to_owned(), Some(prior.clone()));

    let before = run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Status { scheme: "myapp".into(), reply },
    )
    .expect("status succeeds");
    assert!(before.can_claim);
    assert_eq!(before.handler.as_ref(), Some(&prior));

    let skipped = run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Restore { scheme: "myapp".into(), previous: None, reply },
    )
    .expect("restore succeeds");
    assert_eq!(skipped, UrlSchemeRestore::NotCurrentDefault);
    assert_eq!(host.take_url_scheme_restore_requests(), ["myapp"]);

    let token = run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Claim { scheme: "myapp".into(), reply },
    )
    .expect("claim succeeds");
    assert_eq!(host.take_url_scheme_requests(), ["myapp"]);
    assert!(headless_current_handler().is_current_app);
    assert!(host.headless_url_scheme_handler("myapp").is_some_and(|h| h.is_current_app));

    let parsed = UrlSchemeRestoreToken::from_str(token.as_str()).expect("valid restore token");
    let wrong_scheme = run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Restore { scheme: "other".into(), previous: Some(parsed.clone()), reply },
    );
    assert!(matches!(wrong_scheme, Err(UrlSchemeError::Failed(_))));

    let restored = run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Restore { scheme: "myapp".into(), previous: Some(parsed), reply },
    )
    .expect("restore succeeds");
    assert_eq!(restored, UrlSchemeRestore::Restored);
    assert_eq!(host.take_url_scheme_restore_requests(), ["other", "myapp"]);
    assert_eq!(host.headless_url_scheme_handler("myapp"), Some(&prior));

    run_request(
        |req| dispatch_headless(&mut host, req),
        |reply| Request::Register { scheme: "myapp".into(), reply },
    )
    .expect("register succeeds");
    assert!(host.headless_url_scheme_handler("myapp").is_some_and(|h| h.is_current_app));
}

#[test]
fn browser_wasm32_gates_match_declared_features_and_keep_unsupported_fallback() {
    let scheme_src = include_str!("mod.rs");
    let clipboard_src = include_str!("../../clipboard.rs");
    for (label, src) in [("open_url/scheme/mod.rs", scheme_src), ("clipboard.rs", clipboard_src)] {
        assert!(
            !src.contains("feature = \"headless\""),
            "{label} must not reference undeclared `rune-shell` feature `headless`",
        );
        assert!(
            src.contains("target_arch = \"wasm32\"") && src.contains("target_os = \"unknown\""),
            "{label} must scope its browser gate to `wasm32-unknown-unknown`",
        );
    }
    assert!(
        scheme_src.contains("fn dispatch_headless(_host: &mut crate::runtime::HostState, request: Request)"),
        "browser wasm32 `dispatch_headless` stub must keep exact signature",
    );
    assert!(
        clipboard_src.contains("pub fn register_clipboard() {}")
            && clipboard_src.contains("pub fn register_clipboard_cold() {}"),
        "browser wasm32 clipboard hook registration must compile to no-ops",
    );
}
