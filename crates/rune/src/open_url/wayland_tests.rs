use std::ffi::OsStr;
use std::time::Duration;

use crate::machine::Attempt;
use crate::open_url::OpenUrlError;
use crate::{Env, Runtime, el};

use super::{
    EXTERNAL_TOKEN_TIMEOUT, ExternalLinkEffect, ExternalLinkEvent, ExternalLinkQueue, MAX_IN_FLIGHT,
    build_xdg_open_command,
};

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
