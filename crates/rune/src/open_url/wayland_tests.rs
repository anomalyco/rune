use std::ffi::OsStr;
use std::time::Duration;

use crate::machine::Attempt;
use crate::open_url::OpenUrlError;
use crate::{Env, Runtime, el};

use super::{
    EXTERNAL_TOKEN_TIMEOUT, ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue, MAX_IN_FLIGHT,
    PortalOpenOutcome, build_xdg_open_command, classify_portal_open_uri_status,
};
#[cfg(unix)]
use super::wait_for_xdg_open;

#[test]
fn token_done_destroys_proxy_and_launches_with_token() {
    let mut q = ExternalLinkQueue::default();
    let t0 = crate::time::now();

    let start = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/1",
        can_request_token: true,
        now: t0,
    });
    assert_eq!(start, vec![ExternalLinkEffect::RequestToken { attempt: Attempt(1) }]);
    assert!(q.has_pending());
    assert_eq!(q.deadline(), Some(t0 + EXTERNAL_TOKEN_TIMEOUT));

    // Ticks before the deadline keep waiting.
    let early = q.step(ExternalLinkEvent::Tick {
        now: t0 + EXTERNAL_TOKEN_TIMEOUT - Duration::from_millis(1),
    });
    assert!(early.is_empty());
    assert_eq!(q.len(), 1);

    // Compositor sends done -> destroys token proxy and launches with the token.
    let done = q.step(ExternalLinkEvent::TokenDone {
        attempt: Attempt(1),
        token: "kwin-token-42".into(),
    });
    assert_eq!(
        done,
        vec![
            ExternalLinkEffect::DestroyToken { attempt: Attempt(1) },
            ExternalLinkEffect::Launch {
                link: "https://example.com/1",
                token: Some("kwin-token-42".into()),
            },
        ]
    );
    assert!(!q.has_pending());
    assert_eq!(q.deadline(), None);

    // Duplicate or stale done never double-launches.
    assert!(
        q.step(ExternalLinkEvent::TokenDone {
            attempt: Attempt(1),
            token: "duplicate".into(),
        })
        .is_empty()
    );
}

#[test]
fn timeout_empty_token_start_failure_and_unavailable_protocol_fall_back_without_dropping_links() {
    let mut q = ExternalLinkQueue::default();
    let t0 = crate::time::now();

    // 1. Unavailable protocol launches immediately without a token.
    assert_eq!(
        q.step(ExternalLinkEvent::Enqueue {
            link: "https://example.com/no-proto",
            can_request_token: false,
            now: t0,
        }),
        vec![ExternalLinkEffect::Launch {
            link: "https://example.com/no-proto",
            token: None,
        }]
    );
    assert!(!q.has_pending());

    // 2. Unanswered token times out at deadline, destroys the token proxy, and still launches.
    let _ = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/timeout",
        can_request_token: true,
        now: t0,
    });
    let timed_out = q.step(ExternalLinkEvent::Tick { now: t0 + EXTERNAL_TOKEN_TIMEOUT });
    assert_eq!(
        timed_out,
        vec![
            ExternalLinkEffect::DestroyToken { attempt: Attempt(1) },
            ExternalLinkEffect::Launch {
                link: "https://example.com/timeout",
                token: None,
            },
        ]
    );
    assert!(!q.has_pending());
    // Late done after timeout is ignored.
    assert!(
        q.step(ExternalLinkEvent::TokenDone {
            attempt: Attempt(1),
            token: "too-late".into(),
        })
        .is_empty()
    );

    // 3. Empty token string destroys proxy and launches without token.
    let _ = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/empty",
        can_request_token: true,
        now: t0,
    });
    assert_eq!(
        q.step(ExternalLinkEvent::TokenDone {
            attempt: Attempt(2),
            token: String::new(),
        }),
        vec![
            ExternalLinkEffect::DestroyToken { attempt: Attempt(2) },
            ExternalLinkEffect::Launch {
                link: "https://example.com/empty",
                token: None,
            },
        ]
    );

    // 4. Fatal wire start failure destroys proxy and launches immediately without token.
    let _ = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/fail",
        can_request_token: true,
        now: t0,
    });
    assert_eq!(
        q.step(ExternalLinkEvent::TokenStartFailed { attempt: Attempt(3) }),
        vec![
            ExternalLinkEffect::DestroyToken { attempt: Attempt(3) },
            ExternalLinkEffect::Launch {
                link: "https://example.com/fail",
                token: None,
            },
        ]
    );
    assert!(!q.has_pending());
}

#[test]
fn flush_all_on_gpu_loss_or_teardown_destroys_every_pending_token_and_launches_fifo() {
    let mut q = ExternalLinkQueue::default();
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(50);

    let _ = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/a",
        can_request_token: true,
        now: t0,
    });
    let _ = q.step(ExternalLinkEvent::Enqueue {
        link: "https://example.com/b",
        can_request_token: true,
        now: t1,
    });
    assert_eq!(q.len(), 2);
    assert_eq!(q.deadline(), Some(t0 + EXTERNAL_TOKEN_TIMEOUT));

    let flushed = q.step(ExternalLinkEvent::FlushAll);
    assert_eq!(
        flushed,
        vec![
            ExternalLinkEffect::DestroyToken { attempt: Attempt(1) },
            ExternalLinkEffect::Launch { link: "https://example.com/a", token: None },
            ExternalLinkEffect::DestroyToken { attempt: Attempt(2) },
            ExternalLinkEffect::Launch { link: "https://example.com/b", token: None },
        ]
    );
    assert!(!q.has_pending());
    assert_eq!(q.deadline(), None);

    // Late replies after FlushAll change nothing.
    assert!(
        q.step(ExternalLinkEvent::TokenDone { attempt: Attempt(1), token: "late".into() })
            .is_empty()
    );
}

#[test]
fn in_flight_cap_prevents_unbounded_tokens_while_still_launching_overflow_links() {
    let mut q = ExternalLinkQueue::default();
    let t0 = crate::time::now();

    for i in 0..MAX_IN_FLIGHT {
        let effects = q.step(ExternalLinkEvent::Enqueue {
            link: i,
            can_request_token: true,
            now: t0,
        });
        assert_eq!(effects, vec![ExternalLinkEffect::RequestToken { attempt: Attempt(i as u32 + 1) }]);
    }
    assert_eq!(q.len(), MAX_IN_FLIGHT);

    // One past the cap launches immediately without a token instead of dropping or growing the queue.
    let overflow = q.step(ExternalLinkEvent::Enqueue {
        link: MAX_IN_FLIGHT,
        can_request_token: true,
        now: t0,
    });
    assert_eq!(overflow, vec![ExternalLinkEffect::Launch { link: MAX_IN_FLIGHT, token: None }]);
    assert_eq!(q.len(), MAX_IN_FLIGHT);
}

#[test]
fn xdg_open_command_sets_token_only_on_child_env_and_never_mutates_process_env() {
    let before = std::env::var_os("XDG_ACTIVATION_TOKEN");

    let with_token = build_xdg_open_command("https://example.com/docs", Some("tok-123"));
    assert_eq!(with_token.get_program(), OsStr::new("xdg-open"));
    let args: Vec<_> = with_token.get_args().collect();
    assert_eq!(args, vec![OsStr::new("https://example.com/docs")]);
    let envs: Vec<_> = with_token.get_envs().collect();
    assert!(
        envs.contains(&(OsStr::new("XDG_ACTIVATION_TOKEN"), Some(OsStr::new("tok-123")))),
        "child env must contain XDG_ACTIVATION_TOKEN: {envs:?}"
    );
    assert!(
        envs.contains(&(OsStr::new("DESKTOP_STARTUP_ID"), None)),
        "child env must remove stale DESKTOP_STARTUP_ID when setting XDG_ACTIVATION_TOKEN: {envs:?}"
    );

    // Empty or absent token removes any inherited XDG_ACTIVATION_TOKEN on the child.
    for empty in [None, Some("")] {
        let without_token = build_xdg_open_command("https://example.com/docs", empty);
        let envs: Vec<_> = without_token.get_envs().collect();
        assert!(
            envs.contains(&(OsStr::new("XDG_ACTIVATION_TOKEN"), None)),
            "child env must remove XDG_ACTIVATION_TOKEN when no fresh token was obtained: {envs:?}"
        );
    }

    // Rune's own process environment is untouched.
    assert_eq!(std::env::var_os("XDG_ACTIVATION_TOKEN"), before);
}

#[test]
fn deferred_open_urls_queue_only_when_native_and_deferred_and_preserve_callbacks() {
    type Seen = Vec<Result<(), OpenUrlError>>;
    let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Headless (open_urls_natively = false) ignores defer_open_urls and keeps recording requests.
    rt.core_mut().host.defer_open_urls = true;
    rt.update(|_, tx| {
        tx.open_url("https://example.com/headless").unwrap();
    });
    assert!(rt.core_mut().host.take_pending_open_urls().is_empty());
    assert_eq!(rt.take_url_requests(), ["https://example.com/headless"]);

    // Live Wayland host (open_urls_natively = true, defer_open_urls = true) queues links for the host.
    rt.core_mut().host.open_urls_natively = true;
    rt.update(|_, tx| {
        tx.open_url_then("https://example.com/wayland", |seen: &mut Seen, res, _| seen.push(res))
            .unwrap();
    });
    let deferred = rt.core_mut().host.take_pending_open_urls();
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].url, "https://example.com/wayland");
    assert!(deferred[0].opened.is_some());
    assert!(rt.take_url_requests().is_empty());

    // Delivering the deferred callback via url_opened wakes the runtime and runs on the next frame.
    let cb = deferred[0].opened.as_ref().unwrap().take().unwrap();
    rt.core_mut().url_opened(cb, Ok(()));
    assert!(rt.keys_queued());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [Ok(())]);

    // Redacted launches preserve redact_logs = true through the deferred Wayland queue.
    rt.update(|_, tx| {
        tx.open_url_redacted("https://auth.example.com/start?state=secret1").unwrap();
        tx.open_url_redacted_then(
            "https://auth.example.com/start?state=secret2",
            |seen: &mut Seen, res, _| seen.push(res),
        )
        .unwrap();
    });
    let redacted_deferred = rt.core_mut().host.take_pending_open_urls();
    assert_eq!(redacted_deferred.len(), 2);
    assert!(redacted_deferred[0].redact_logs);
    assert!(redacted_deferred[0].opened.is_none());
    assert!(redacted_deferred[1].redact_logs);
    assert!(redacted_deferred[1].opened.is_some());
}

#[test]
fn classify_portal_open_uri_status_maps_success_cancel_and_fallback() {
    assert_eq!(classify_portal_open_uri_status(0), PortalOpenOutcome::Opened);
    assert_eq!(classify_portal_open_uri_status(1), PortalOpenOutcome::Cancelled);
    assert_eq!(classify_portal_open_uri_status(2), PortalOpenOutcome::Fallback);
    assert_eq!(classify_portal_open_uri_status(99), PortalOpenOutcome::Fallback);
}

#[cfg(unix)]
fn spawn_sh(script: &str) -> std::process::Child {
    std::process::Command::new("sh")
        .args(["-c", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn sh")
}

#[cfg(unix)]
#[test]
fn wait_for_xdg_open_reports_zero_exit_as_ok() {
    let child = spawn_sh("exit 0");
    assert_eq!(wait_for_xdg_open(child, Duration::from_secs(2)), Ok(()));
}

#[cfg(unix)]
#[test]
fn wait_for_xdg_open_reports_nonzero_exit_and_signal_as_failed() {
    for code in [3, 4] {
        let child = spawn_sh(&format!("exit {code}"));
        let err = wait_for_xdg_open(child, Duration::from_secs(2)).unwrap_err();
        assert_eq!(err, OpenUrlError::Failed(format!("xdg-open exited with status {code}")));
    }

    let signaled = spawn_sh("kill -TERM $$");
    let err = wait_for_xdg_open(signaled, Duration::from_secs(2)).unwrap_err();
    match err {
        OpenUrlError::Failed(msg) => assert!(msg.contains("signal"), "unexpected message: {msg}"),
        other => panic!("expected OpenUrlError::Failed, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn wait_for_xdg_open_treats_still_running_child_as_opened() {
    let child = spawn_sh("sleep 1");
    let start = crate::time::now();
    let res = wait_for_xdg_open(child, Duration::from_millis(60));
    let elapsed = start.elapsed();
    assert_eq!(res, Ok(()));
    assert!(elapsed < Duration::from_millis(800), "wait_for_xdg_open blocked for {elapsed:?}");
}

#[test]
fn async_open_url_delivers_result_wakes_and_handles_drop_and_sync_error() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::open_url::{Link, OpenUrlReply, opened};

    type Seen = Vec<(&'static str, Result<(), OpenUrlError>)>;
    let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    rt.core_mut().host.set_open_url_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let make_link = |url: &str, tag: &'static str| Link {
        url: url.into(),
        same_tab: false,
        in_app: false,
        redact_logs: false,
        opened: Some(opened(move |seen: &mut Seen, res, _| seen.push((tag, res)))),
    };

    // Headless records the URL and queues Ok(()) synchronously without calling the launcher.
    let queued = rt.core_mut().dispatch_open_url_async(
        make_link("https://example.com/headless", "headless"),
        None,
        |_, _, _| panic!("headless must not invoke native launcher"),
    );
    assert!(queued);
    assert_eq!(rt.take_url_requests(), ["https://example.com/headless"]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [("headless", Ok(()))]);
    rt.state.clear();

    // Native async launch waits for the worker reply, wakes, and delivers failure on the next frame.
    rt.core_mut().host.open_urls_natively = true;
    let mut held: Option<OpenUrlReply> = None;
    let mut seen_token = None;
    let queued = rt.core_mut().dispatch_open_url_async(
        make_link("https://example.com/no-browser", "no-browser"),
        Some("tok-9"),
        |_, tok, reply| {
            seen_token = tok.map(str::to_owned);
            held = reply;
            Ok(())
        },
    );
    assert!(!queued);
    assert_eq!(seen_token.as_deref(), Some("tok-9"));
    assert!(!rt.core().has_open_url_results());
    assert!(!rt.keys_queued());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    let fail = OpenUrlError::Failed("xdg-open exited with status 3".into());
    held.take().unwrap().send(Err(fail.clone()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(rt.core().has_open_url_results());
    assert!(rt.keys_queued());
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_open_url_results());
    assert_eq!(rt.state, [("no-browser", Err(fail))]);
    rt.state.clear();

    // Dropping the reply guard without sending reports cancellation instead of leaking the callback.
    let queued = rt.core_mut().dispatch_open_url_async(
        make_link("https://example.com/dropped", "dropped"),
        None,
        |_, _, reply| {
            drop(reply);
            Ok(())
        },
    );
    assert!(!queued);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state,
        [("dropped", Err(OpenUrlError::Failed("open request cancelled".into())))]
    );
    rt.state.clear();

    // Synchronous dispatch error cancels the pending entry and delivers the real error once.
    let sync_err = OpenUrlError::Failed("spawn failed".into());
    let queued = rt.core_mut().dispatch_open_url_async(
        make_link("https://example.com/sync-err", "sync-err"),
        None,
        |_, _, reply| {
            drop(reply);
            Err(sync_err.clone())
        },
    );
    assert!(queued);
    assert!(!rt.core().has_open_url_results());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [("sync-err", Err(sync_err))]);
}
