use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::auth_session::{
    APPLE_AUTH_ERROR_CANCELED_LOGIN, APPLE_AUTH_ERROR_DOMAIN, Effect, Event, Pending, State,
    check_callback_scheme, map_apple_auth_outcome, matches_callback_scheme, step,
};
use crate::open_url::OpenUrlError;
use crate::{AuthResult, AuthSessionOptions, Cx, El, Env, Runtime, Tx, el};

#[derive(Default)]
struct App {
    heard: Vec<AuthResult>,
    reopen_on_cancel: bool,
}

fn view(_: &App, _: &mut Cx<App>) -> El {
    el().key("login").size(80.0, 20.0).on_press(|_: &mut App, tx: &mut Tx| {
        tx.open_auth("https://auth.example.com/authorize?state=abc", "MyApp", |s: &mut App, res, _| {
            s.heard.push(res);
        });
    })
}

fn make_rt() -> Runtime<App> {
    let mut rt = Runtime::new(App::default(), view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

#[test]
fn options_validate_and_redact_debug() {
    let opts = AuthSessionOptions::new(
        "  HTTPS://auth.example.com/oauth?code_challenge=secret&state=xyz  ",
        "Com.Example.App",
    )
    .ephemeral(true);
    assert!(opts.ephemeral);
    assert_eq!(
        opts.validate(),
        Ok((
            "https://auth.example.com/oauth?code_challenge=secret&state=xyz".to_owned(),
            "com.example.app".to_owned(),
        ))
    );
    let dbg = format!("{opts:?}");
    assert!(!dbg.contains("secret"), "debug output leaked query: {dbg}");
    assert!(dbg.contains("https://auth.example.com/<redacted>"), "{dbg}");

    let http_opts = AuthSessionOptions::new("http://127.0.0.1:8080/login", "myapp+1-dev.v2");
    assert!(!http_opts.ephemeral);
    assert!(http_opts.validate().is_ok());
}

#[test]
fn rejects_non_http_urls_and_unsafe_callback_schemes() {
    for bad_url in [
        "",
        "   ",
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "file:///etc/passwd",
        "data:text/html,<script>1</script>",
        "blob:https://example.com/1",
        "mailto:user@example.com",
        "tel:+14155550100",
        "sms:+14155550100",
        "myapp://callback",
        "/relative/path",
        "//example.com/path",
        "https://",
        "https://bad host.example/login",
        "https://example.com/login\n",
        "https://example.com/login\0",
    ] {
        let res = AuthSessionOptions::new(bad_url, "myapp").validate();
        assert!(res.is_err(), "expected {bad_url:?} to be rejected, got {res:?}");
    }

    for bad_scheme in [
        "",
        "myapp:",
        "myapp://",
        "my app",
        "1myapp",
        "my_app",
        "myapp\0",
        "http",
        "https",
        "HTTPS",
        "javascript",
        "JavaScript",
        "vbscript",
        "file",
        "data",
        "blob",
        "about",
        "content",
        "intent",
    ] {
        let res = check_callback_scheme(bad_scheme);
        assert!(res.is_err(), "expected scheme {bad_scheme:?} to be rejected, got {res:?}");
    }

    let too_long = "a".repeat(257);
    assert!(check_callback_scheme(&too_long).is_err());
    assert_eq!(check_callback_scheme("MyApp").as_deref(), Ok("myapp"));
}

#[test]
fn matches_callback_scheme_checks_scheme_and_body() {
    assert!(matches_callback_scheme("myapp://cb?code=123", "myapp"));
    assert!(matches_callback_scheme("MYAPP://cb?code=123", "myapp"));
    assert!(matches_callback_scheme("com.example.app:/oauth2redirect", "com.example.app"));
    assert!(!matches_callback_scheme("myapp:", "myapp"));
    assert!(!matches_callback_scheme("other://cb", "myapp"));
    assert!(!matches_callback_scheme("myapp2://cb", "myapp"));
    assert!(!matches_callback_scheme("myapp://cb with space", "myapp"));
    assert!(!matches_callback_scheme("myapp://cb\n", "myapp"));
    assert!(!matches_callback_scheme("", "myapp"));
}

#[test]
fn state_machine_done_cancel_busy_and_stale_fencing() {
    let mut state = State::Idle;
    let pending = |id, url: &str, scheme: &str| Pending {
        id,
        options: AuthSessionOptions::new(url, scheme),
    };

    // Invalid request fails immediately and stays Idle.
    let fx: Vec<_> = step(&mut state, Event::Asked(pending(1, "javascript:1", "myapp")))
        .into_iter()
        .collect();
    assert_eq!(state, State::Idle);
    assert!(matches!(fx.as_slice(), [Effect::Answer(1, AuthResult::Failed(_))]));

    // Valid request normalizes scheme and enters Requested.
    let fx: Vec<_> = step(&mut state, Event::Asked(pending(2, "HTTPS://example.com/a", "MyApp")))
        .into_iter()
        .collect();
    assert!(fx.is_empty());
    match &state {
        State::Requested(p) => {
            assert_eq!(p.id, 2);
            assert_eq!(p.options.url, "https://example.com/a");
            assert_eq!(p.options.callback_scheme, "myapp");
        }
        other => panic!("expected Requested, got {other:?}"),
    }

    // Second request while busy fails without disturbing the active one.
    let fx: Vec<_> = step(&mut state, Event::Asked(pending(3, "https://example.com/b", "myapp")))
        .into_iter()
        .collect();
    assert!(matches!(fx.as_slice(), [Effect::Answer(3, AuthResult::Failed(_))]));
    assert!(matches!(state, State::Requested(ref p) if p.id == 2));

    // Transition to Showing; stale answer id is ignored.
    assert!(step(&mut state, Event::Shown).into_iter().next().is_none());
    assert!(matches!(state, State::Showing(ref p) if p.id == 2));
    assert!(
        step(&mut state, Event::Answered(99, AuthResult::Cancelled))
            .into_iter()
            .next()
            .is_none()
    );
    assert!(matches!(state, State::Showing(ref p) if p.id == 2));

    // Matching Done answer completes and returns to Idle.
    let done = AuthResult::Done("myapp://cb?code=ok".into());
    let fx: Vec<_> = step(&mut state, Event::Answered(2, done.clone()))
        .into_iter()
        .collect();
    assert_eq!(fx, [Effect::Answer(2, done)]);
    assert_eq!(state, State::Idle);

    // Duplicate answer after completion is ignored.
    assert!(
        step(&mut state, Event::Answered(2, AuthResult::Cancelled))
            .into_iter()
            .next()
            .is_none()
    );

    // Cancel path.
    step(&mut state, Event::Asked(pending(4, "https://example.com/c", "myapp")));
    step(&mut state, Event::Shown);
    let fx: Vec<_> = step(&mut state, Event::Answered(4, AuthResult::Cancelled))
        .into_iter()
        .collect();
    assert_eq!(fx, [Effect::Answer(4, AuthResult::Cancelled)]);
    assert_eq!(state, State::Idle);

    // Refused path from Requested.
    step(&mut state, Event::Asked(pending(5, "https://example.com/d", "myapp")));
    let fx: Vec<_> = step(&mut state, Event::Refused("unsupported".into()))
        .into_iter()
        .collect();
    assert_eq!(fx, [Effect::Answer(5, AuthResult::Failed("unsupported".into()))]);
    assert_eq!(state, State::Idle);
}

#[test]
fn apple_outcome_mapping_handles_cancel_done_and_mismatch() {
    assert_eq!(
        map_apple_auth_outcome(
            None,
            Some(APPLE_AUTH_ERROR_DOMAIN),
            APPLE_AUTH_ERROR_CANCELED_LOGIN,
            Some("The user canceled"),
            "myapp",
        ),
        AuthResult::Cancelled
    );
    assert_eq!(
        map_apple_auth_outcome(
            None,
            Some(APPLE_AUTH_ERROR_DOMAIN),
            2,
            Some("presentation context invalid"),
            "myapp",
        ),
        AuthResult::Failed("presentation context invalid".into())
    );
    assert_eq!(
        map_apple_auth_outcome(Some("myapp://done?code=42"), None, 0, None, "myapp"),
        AuthResult::Done("myapp://done?code=42".into())
    );
    assert!(matches!(
        map_apple_auth_outcome(Some("evil://done?code=42"), None, 0, None, "myapp"),
        AuthResult::Failed(_)
    ));
    assert!(matches!(
        map_apple_auth_outcome(None, None, 0, None, "myapp"),
        AuthResult::Failed(_)
    ));
}

#[test]
fn runtime_open_auth_resolve_reply_and_cancel() {
    let mut rt = make_rt();
    assert!(rt.auth_session().is_none());
    assert!(rt.resolve_auth_session(AuthResult::Cancelled).is_err());

    // Press triggers Tx::open_auth.
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    let open = rt.auth_session().expect("auth session should be open");
    assert_eq!(open.callback_scheme, "myapp");
    assert!(!open.ephemeral);

    rt.resolve_auth_session(AuthResult::Done("myapp://cb?code=1".into()))
        .expect("resolve pending auth session");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.heard, [AuthResult::Done("myapp://cb?code=1".into())]);
    assert!(rt.auth_session().is_none());

    // open_auth_with (ephemeral) answered through host Reply + Waker, with duplicate ignored.
    rt.state.heard.clear();
    rt.update(|_, tx| {
        let opts = AuthSessionOptions::new("https://auth.example.com/3ds", "myapp").ephemeral(true);
        tx.open_auth_with(opts, |s: &mut App, res, _| s.heard.push(res));
    });
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let shown = rt
        .core_mut()
        .take_auth_session(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }))
        .expect("host takes requested auth session");
    assert!(shown.options.ephemeral);
    shown.reply.send(AuthResult::Cancelled);
    shown.reply.send(AuthResult::Done("myapp://stale".into()));
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert!(rt.core().has_auth_session_answers());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.heard, [AuthResult::Cancelled]);

    // open_auth_with_erased + cancel_auth_sessions.
    rt.state.heard.clear();
    rt.update(|_, tx| {
        tx.open_auth_with_erased(
            AuthSessionOptions::new("https://auth.example.com/erased", "myapp"),
            |state, res, _| {
                if let Some(s) = state.cast::<App>() {
                    s.heard.push(res);
                }
            },
        );
    });
    rt.cancel_auth_sessions();
    assert_eq!(rt.state.heard, [AuthResult::Cancelled]);
    assert!(rt.auth_session().is_none());
}

#[test]
fn cancel_auth_sessions_bounds_re_requesting_callbacks() {
    fn ask(tx: &mut Tx) {
        tx.open_auth("https://auth.example.com/loop", "myapp", |s: &mut App, res, tx| {
            s.heard.push(res);
            if s.reopen_on_cancel {
                ask(tx);
            }
        });
    }
    let mut rt = make_rt();
    rt.state.reopen_on_cancel = true;
    rt.update(|_, tx| ask(tx));
    rt.cancel_auth_sessions();
    assert_eq!(rt.state.heard.len(), 64);
    assert!(rt.auth_session().is_none());
}

#[test]
fn open_in_app_browser_validates_http_only_and_records_headless() {
    let mut rt = make_rt();
    let mut results = Vec::new();
    rt.update(|_, tx| {
        results.push(tx.open_in_app_browser("https://example.com/terms"));
        results.push(tx.open_in_app_browser("HTTP://example.com/track/1"));
        results.push(tx.open_in_app_browser("javascript:alert(1)"));
        results.push(tx.open_in_app_browser("file:///etc/hosts"));
        results.push(tx.open_in_app_browser("mailto:a@example.com"));
        results.push(tx.open_in_app_browser("tel:+14155550100"));
        results.push(tx.open_in_app_browser("sms:+14155550100"));
        results.push(tx.open_in_app_browser("/relative"));
        results.push(tx.open_in_app_browser(""));
    });
    assert_eq!(
        results,
        [
            Ok(()),
            Ok(()),
            Err(OpenUrlError::UnsupportedScheme("javascript".into())),
            Err(OpenUrlError::UnsupportedScheme("file".into())),
            Err(OpenUrlError::UnsupportedScheme("mailto".into())),
            Err(OpenUrlError::UnsupportedScheme("tel".into())),
            Err(OpenUrlError::UnsupportedScheme("sms".into())),
            Err(OpenUrlError::Invalid),
            Err(OpenUrlError::Empty),
        ]
    );
    assert_eq!(
        rt.take_url_requests(),
        ["https://example.com/terms", "http://example.com/track/1"]
    );
}

#[cfg(not(target_os = "android"))]
#[path = "../platform/android/auth.rs"]
mod android_auth;
#[cfg(target_os = "android")]
use crate::platform::android::auth as android_auth;

#[test]
fn android_decode_jni_status_validates_callback_scheme() {
    use android_auth::{STATUS_CANCELLED, STATUS_DONE, STATUS_FAILED, decode_jni_status};
    assert_eq!(
        decode_jni_status(STATUS_DONE, Some("myapp://cb?code=1".into()), "myapp"),
        AuthResult::Done("myapp://cb?code=1".into())
    );
    assert!(matches!(
        decode_jni_status(STATUS_DONE, Some("other://cb".into()), "myapp"),
        AuthResult::Failed(_)
    ));
    assert!(matches!(
        decode_jni_status(STATUS_DONE, None, "myapp"),
        AuthResult::Failed(_)
    ));
    assert_eq!(decode_jni_status(STATUS_CANCELLED, None, "myapp"), AuthResult::Cancelled);
    assert_eq!(
        decode_jni_status(STATUS_FAILED, Some("  no browser ".into()), "myapp"),
        AuthResult::Failed("no browser".into())
    );
    assert!(matches!(
        decode_jni_status(STATUS_FAILED, None, "myapp"),
        AuthResult::Failed(_)
    ));
    assert!(matches!(
        decode_jni_status(99, None, "myapp"),
        AuthResult::Failed(_)
    ));
}
