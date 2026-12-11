use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{
    LazyCompleter, LazyOptions, LazySlot, LazyView, drive_slot, lazy_el, lazy_state_el,
    retry_slot, start_slot,
};
use crate::{Cx, El, Env, Runtime, Tx, WakeKey, Waker};

const FEATURE_WAKE: WakeKey = WakeKey::new(77);

fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    (
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        wakes,
    )
}

struct FeatureApp {
    slot: LazySlot<String, &'static str>,
    pending: Vec<LazyCompleter<String, &'static str>>,
    starts: usize,
}

impl FeatureApp {
    fn new(options: LazyOptions, waker: Waker) -> Self {
        Self {
            slot: LazySlot::with_waker(options, waker),
            pending: Vec::new(),
            starts: 0,
        }
    }
}

fn feature_view(s: &FeatureApp, _: &mut Cx<FeatureApp>) -> El {
    let body = LazyView::new(&s.slot)
        .idle(|| crate::text("idle").key("status"))
        .loading(|| crate::text("loading").key("status"))
        .failed(|err| {
            crate::col()
                .child(crate::text(format!("error: {err}")).key("status"))
                .child(
                    crate::el()
                        .key("retry")
                        .size(80.0, 28.0)
                        .on_press(|s: &mut FeatureApp, tx: &mut Tx| {
                            retry_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
                                s.starts += 1;
                                s.pending.push(completer);
                            });
                        }),
                )
        })
        .ready(|val| crate::text(format!("ready: {val}")).key("status"))
        .finish();
    crate::col().size(320.0, 120.0).child(body)
}

fn feature_poll(s: &mut FeatureApp, _now: f64, tx: &mut Tx) -> bool {
    drive_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
        s.starts += 1;
        s.pending.push(completer);
    })
}

fn status_text(rt: &Runtime<FeatureApp>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("status"))
        .and_then(|el| el.text)
}

#[test]
fn headless_runtime_idle_loading_ready_has_zero_pending_commits_and_single_wake() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default().with_deadline(Some(Duration::from_secs(2)));
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("idle"));
    assert_eq!(rt.wake_deadline(), None);

    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.state.pending.len(), 1);
    assert_eq!(rt.wake_deadline(), Some(2.0));

    // While loading is in flight and before the deadline, advancing frames triggers zero commits.
    let commits_while_loading = rt.stats.commits;
    rt.frame(0.5);
    rt.frame(0.5);
    assert_eq!(rt.stats.commits, commits_while_loading);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Off-thread completion wakes once; the next frame commits Ready and disarms the deadline.
    let completer = rt.state.pending.pop().expect("in-flight completer");
    assert!(completer.resolve("math-pack".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: math-pack"));
    assert_eq!(rt.stats.commits, commits_while_loading + 1);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn headless_runtime_deadline_timeout_fails_retry_recovers_and_stale_reply_is_ignored() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(0);
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.wake_deadline(), Some(2.0));

    let stale_completer = rt.state.pending.pop().expect("attempt 1 completer");

    // Advance virtual clock past the 2.0 s deadline -> poll times out and transitions to Failed.
    rt.frame(2.5);
    assert_eq!(status_text(&rt).as_deref(), Some("error: lazy load timed out"));
    assert!(rt.state.slot.is_failed());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Click the rendered retry button -> starts attempt 2 and shows Loading again.
    rt.click("retry");
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));
    assert_eq!(rt.state.starts, 2);
    assert!(rt.wake_deadline().is_some());

    // Late reply from superseded attempt 1 is dropped without waking or altering state.
    assert!(!stale_completer.is_current());
    assert!(!stale_completer.resolve("stale-payload".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("loading"));

    // Fresh attempt 2 settles cleanly to Ready.
    let fresh_completer = rt.state.pending.pop().expect("attempt 2 completer");
    assert!(fresh_completer.is_current());
    assert!(fresh_completer.resolve("recovered".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: recovered"));
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

#[test]
fn headless_runtime_bounded_auto_retry_backoff_stays_loading_without_extra_commits() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(1)))
        .with_max_retries(1)
        .with_backoff(Duration::from_millis(500), Duration::from_secs(2));
    let mut rt = Runtime::new(
        FeatureApp::new(opts, waker),
        feature_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(feature_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        let changed = start_slot(&mut s.slot, FEATURE_WAKE, tx, |_, completer| {
            s.starts += 1;
            s.pending.push(completer);
        });
        assert!(changed);
    });
    rt.frame(0.1);
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.wake_deadline(), Some(1.0));

    let commits_loading = rt.stats.commits;

    // Step across the 1.0 s deadline (to t = 1.2): enters 500 ms backoff until t = 1.5, staying
    // Loading with zero extra view commits and zero premature failure wakes.
    rt.frame(1.1);
    assert!(rt.state.slot.is_loading());
    assert!(rt.state.slot.is_waiting_retry());
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.wake_deadline(), Some(1.5));
    assert_eq!(rt.stats.commits, commits_loading);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Advance past t = 1.5 -> automatic retry launches attempt 2 without rebuilding the view.
    rt.frame(0.4);
    assert_eq!(rt.state.starts, 2);
    assert!(!rt.state.slot.is_waiting_retry());
    assert_eq!(rt.stats.commits, commits_loading);

    // Attempt 2 succeeds -> transitions Loading -> Ready with one wake and one view commit.
    let retry_completer = rt.state.pending.pop().expect("retry completer");
    assert!(retry_completer.resolve("retried-ok".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: retried-ok"));
    assert_eq!(rt.stats.commits, commits_loading + 1);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn lazy_el_and_lazy_state_el_only_evaluate_the_active_branch() {
    let placeholder_calls = Cell::new(0usize);
    let failed_calls = Cell::new(0usize);
    let ready_calls = Cell::new(0usize);

    let mut slot: LazySlot<u32, &'static str> = LazySlot::default();
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (1, 0, 0));

    let attempt = slot.load(0.0).started_attempt().expect("attempt");
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 0, 0));

    let failed_step = slot.fail(attempt, "offline", 0.5);
    assert!(failed_step.changed);
    drop(lazy_el(
        &slot,
        || {
            placeholder_calls.set(placeholder_calls.get() + 1);
            crate::text("placeholder")
        },
        |_| {
            failed_calls.set(failed_calls.get() + 1);
            crate::text("failed")
        },
        |_| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text("ready")
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 1, 0));

    let attempt2 = slot.retry(1.0).started_attempt().expect("attempt 2");
    let ready_step = slot.resolve(attempt2, 99);
    assert!(ready_step.changed);
    drop(lazy_state_el(
        slot.state(),
        || crate::text("idle"),
        || crate::text("loading"),
        |_| crate::text("failed"),
        |v| {
            ready_calls.set(ready_calls.get() + 1);
            crate::text(format!("{v}"))
        },
    ));
    assert_eq!((placeholder_calls.get(), failed_calls.get(), ready_calls.get()), (2, 1, 1));
}