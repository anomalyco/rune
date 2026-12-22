use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker as TaskWaker};
use std::time::Duration;

use crate::lazy::{LazyError, LazyOptions, LazySlot, LazyState, LazyView, lazy_el};
use crate::{Cx, El, Env, Runtime, Tx, WakeKey, Waker};

use super::error::SplitError;
use super::loader::{
    ChunkState, DEFAULT_SPLIT_DEADLINE, STALE_TEST_LOCK, SplitEffect, SplitLoader,
    reset_stale_build, set_stale_build_waker, stale_build,
};
use super::prefetch::IdlePrefetchQueue;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::prefetch::{chunk_state, is_chunk_loaded, manifest_chunks, prefetch, prefetch_idle};
use super::slot::{
    DEFAULT_SPLIT_MAX_RETRIES, DEFAULT_SPLIT_SLOT_OPTIONS, SplitSlot, slot, slot_with,
};

const MAIN_BUILD: &str = "0123456789abcdef";
const OLD_BUILD: &str = "fedcba9876543210";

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

struct GateInner<T> {
    outcome: Option<Result<T, SplitError>>,
    waker: Option<TaskWaker>,
    polls: usize,
    dropped: bool,
}

struct GateHandle<T>(Rc<RefCell<GateInner<T>>>);

impl<T> Clone for GateHandle<T> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T> GateHandle<T> {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(GateInner {
            outcome: None,
            waker: None,
            polls: 0,
            dropped: false,
        })))
    }

    fn complete(&self, result: Result<T, SplitError>) {
        let waker = {
            let mut inner = self.0.borrow_mut();
            inner.outcome = Some(result);
            inner.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn take_waker(&self) -> Option<TaskWaker> {
        self.0.borrow_mut().waker.take()
    }

    fn polls(&self) -> usize {
        self.0.borrow().polls
    }

    fn is_dropped(&self) -> bool {
        self.0.borrow().dropped
    }
}

struct GateFuture<T> {
    inner: Rc<RefCell<GateInner<T>>>,
    drop_counter: Option<Rc<Cell<usize>>>,
}

impl<T> Future for GateFuture<T> {
    type Output = Result<T, SplitError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut inner = self.inner.borrow_mut();
        inner.polls += 1;
        if let Some(res) = inner.outcome.take() {
            Poll::Ready(res)
        } else {
            inner.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl<T> Drop for GateFuture<T> {
    fn drop(&mut self) {
        self.inner.borrow_mut().dropped = true;
        if let Some(counter) = &self.drop_counter {
            counter.set(counter.get() + 1);
        }
    }
}

struct SplitApp {
    feature: SplitSlot<String>,
    use_lazy_el: bool,
}

fn split_view(s: &SplitApp, _: &mut Cx<SplitApp>) -> El {
    let body = if s.use_lazy_el {
        lazy_el(
            &s.feature,
            || crate::text("placeholder").key("status"),
            |err| crate::text(format!("error: {err}")).key("status"),
            |val| crate::text(format!("ready: {val}")).key("status"),
        )
    } else {
        LazyView::new(&s.feature)
            .idle(|| crate::text("idle").key("status"))
            .loading(|| crate::text("placeholder").key("status"))
            .failed(|err| {
                crate::col()
                    .child(crate::text(format!("error: {err}")).key("status"))
                    .child(
                        crate::el()
                            .key("retry")
                            .size(80.0, 28.0)
                            .on_press(|s: &mut SplitApp, tx: &mut Tx| {
                                s.feature.retry(tx);
                            }),
                    )
            })
            .ready(|val| crate::text(format!("ready: {val}")).key("status"))
            .finish()
    };
    crate::col().size(320.0, 120.0).child(body)
}

fn split_poll(s: &mut SplitApp, _now: f64, tx: &mut Tx) -> bool {
    s.feature.poll(tx)
}

fn status_text(rt: &Runtime<SplitApp>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("status"))
        .and_then(|el| el.text)
}

#[test]
fn default_options_and_auto_minted_wake_keys_are_distinct() {
    assert_eq!(DEFAULT_SPLIT_MAX_RETRIES, 2);
    assert_eq!(
        DEFAULT_SPLIT_SLOT_OPTIONS.deadline,
        Some(DEFAULT_SPLIT_DEADLINE)
    );
    assert_eq!(DEFAULT_SPLIT_SLOT_OPTIONS.max_retries, 2);

    let a = slot(|| async { Ok::<_, SplitError>(1_u32) });
    let b = slot(|| async { Ok::<_, SplitError>(2_u32) });
    assert_ne!(a.wake_key(), b.wake_key());
    assert_ne!(a.wake_key().raw(), 0);
    assert_ne!(b.wake_key().raw(), 0);

    let custom = WakeKey::new(42);
    let c = slot(|| async { Ok::<_, SplitError>(3_u32) }).with_wake_key(custom);
    assert_eq!(c.wake_key(), custom);
}

struct StaleResetGuard;

impl Drop for StaleResetGuard {
    fn drop(&mut self) {
        reset_stale_build();
    }
}

#[test]
fn stale_error_skips_retries_immediately_even_when_max_retries_nonzero() {
    let _stale_lock = STALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_stale_build();
    let _reset = StaleResetGuard;
    let calls = Rc::new(Cell::new(0usize));
    let calls_entry = Rc::clone(&calls);
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(10)))
        .with_max_retries(3)
        .with_backoff(Duration::from_millis(250), Duration::from_secs(2));

    let feature = slot_with(opts, move || {
        calls_entry.set(calls_entry.get() + 1);
        async { Err::<String, SplitError>(SplitError::stale(MAIN_BUILD, OLD_BUILD)) }
    });

    let mut rt = Runtime::new(
        SplitApp {
            feature,
            use_lazy_el: false,
        },
        split_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(split_poll);

    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("idle"));

    rt.update(|s, tx| {
        assert!(s.feature.load(tx));
    });
    assert_eq!(calls.get(), 1);
    assert!(rt.state.feature.is_failed());
    assert!(!rt.state.feature.is_waiting_retry());
    assert_eq!(rt.state.feature.retries_used(), 0);
    assert_eq!(
        rt.state.feature.error(),
        Some(&LazyError::Load(SplitError::stale(MAIN_BUILD, OLD_BUILD)))
    );
    assert_eq!(rt.wake_deadline(), None);

    rt.frame(0.1);
    assert!(
        status_text(&rt)
            .as_deref()
            .is_some_and(|t| t.contains("stale split chunk"))
    );
    // Advancing time triggers no hidden retries.
    rt.frame(5.0);
    assert_eq!(calls.get(), 1);
}

#[test]
fn retryable_errors_use_exponential_backoff_on_tx_clock_for_fetch_compile_and_timeout() {
    let outcomes: Rc<RefCell<VecDeque<Result<String, SplitError>>>> = Rc::new(RefCell::new(
        VecDeque::from([
            Err(SplitError::Fetch(503)),
            Err(SplitError::Compile),
            Err(SplitError::Timeout),
            Ok("inspector-panel".to_owned()),
        ]),
    ));
    let outcomes_entry = Rc::clone(&outcomes);
    let calls = Rc::new(Cell::new(0usize));
    let calls_entry = Rc::clone(&calls);

    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(5)))
        .with_max_retries(3)
        .with_backoff(Duration::from_millis(250), Duration::from_secs(2));

    let feature = slot_with(opts, move || {
        calls_entry.set(calls_entry.get() + 1);
        let next = outcomes_entry
            .borrow_mut()
            .pop_front()
            .expect("scripted outcome");
        async move { next }
    });

    let mut rt = Runtime::new(
        SplitApp {
            feature,
            use_lazy_el: false,
        },
        split_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(split_poll);

    rt.frame(0.0);
    // Attempt 1 fails immediately with Fetch(503) -> backoff 250ms until t = 0.25.
    rt.update(|s, tx| {
        assert!(s.feature.load(tx));
    });
    rt.schedule_pending_wakes();
    assert_eq!(calls.get(), 1);
    assert!(rt.state.feature.is_loading());
    assert!(rt.state.feature.is_waiting_retry());
    assert_eq!(rt.state.feature.retries_used(), 1);
    assert_eq!(rt.wake_deadline(), Some(0.25));

    rt.frame(0.125);
    assert_eq!(status_text(&rt).as_deref(), Some("placeholder"));
    let commits_loading = rt.stats.commits;

    // Advance to t = 0.25 -> Attempt 2 runs, fails with Compile -> backoff 500ms until t = 0.75.
    rt.frame(0.125);
    assert_eq!(calls.get(), 2);
    assert!(rt.state.feature.is_loading());
    assert!(rt.state.feature.is_waiting_retry());
    assert_eq!(rt.state.feature.retries_used(), 2);
    assert_eq!(rt.wake_deadline(), Some(0.75));
    assert_eq!(rt.stats.commits, commits_loading);

    // Advance to t = 0.75 -> Attempt 3 runs, fails with Timeout -> backoff 1000ms until t = 1.75.
    rt.frame(0.5);
    assert_eq!(calls.get(), 3);
    assert!(rt.state.feature.is_loading());
    assert!(rt.state.feature.is_waiting_retry());
    assert_eq!(rt.state.feature.retries_used(), 3);
    assert_eq!(rt.wake_deadline(), Some(1.75));
    assert_eq!(rt.stats.commits, commits_loading);

    // Advance to t = 1.75 -> Attempt 4 runs and resolves immediately to Ready with one view commit.
    rt.frame(1.0);
    assert_eq!(calls.get(), 4);
    assert_eq!(rt.state.feature.value().map(String::as_str), Some("inspector-panel"));
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: inspector-panel"));
    assert_eq!(rt.stats.commits, commits_loading + 1);
}

#[test]
fn placeholder_to_failed_to_retry_to_ready_with_lazy_view_lazy_el_and_waker_bridge() {
    let (waker, wakes) = counting_waker();
    let gates: Rc<RefCell<Vec<GateHandle<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let gates_entry = Rc::clone(&gates);

    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(5)))
        .with_max_retries(0);

    let feature = slot_with(opts, move || {
        let gate = GateHandle::new();
        gates_entry.borrow_mut().push(gate.clone());
        GateFuture {
            inner: gate.0,
            drop_counter: None,
        }
    })
    .with_waker(waker);

    let mut rt = Runtime::new(
        SplitApp {
            feature,
            use_lazy_el: false,
        },
        split_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(split_poll);

    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("idle"));

    // Start load -> polled once immediately -> Pending -> renders placeholder.
    rt.update(|s, tx| {
        assert!(s.feature.load(tx));
    });
    assert_eq!(gates.borrow().len(), 1);
    assert_eq!(gates.borrow()[0].polls(), 1);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("placeholder"));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Attempt 1 fails with Fetch(503) -> wakes app_waker once -> next frame shows error + retry.
    gates.borrow()[0].complete(Err(SplitError::Fetch(503)));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.1);
    assert!(
        status_text(&rt)
            .as_deref()
            .is_some_and(|t| t.contains("HTTP 503"))
    );
    assert!(rt.state.feature.is_failed());
    assert_eq!(rt.wake_deadline(), None);

    // Click Retry button -> starts attempt 2 -> returns to placeholder.
    rt.click("retry");
    assert_eq!(gates.borrow().len(), 2);
    assert_eq!(status_text(&rt).as_deref(), Some("placeholder"));
    assert!(rt.state.feature.is_loading());

    // Attempt 2 resolves -> wakes app_waker once -> transitions cleanly to Ready.
    gates.borrow()[1].complete(Ok("diagnostics-v1".to_owned()));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: diagnostics-v1"));
    assert_eq!(rt.wake_deadline(), None);

    // Switching view to `lazy_el(&s.feature, ...)` also compiles via Deref and renders Ready.
    rt.update(|s, _| s.use_lazy_el = true);
    rt.frame(0.1);
    assert_eq!(status_text(&rt).as_deref(), Some("ready: diagnostics-v1"));

    // Reload replaces the ready value; reset cancels wake and drops in-flight future cleanly.
    rt.update(|s, tx| {
        assert!(s.feature.reload(tx));
    });
    rt.schedule_pending_wakes();
    assert_eq!(gates.borrow().len(), 3);
    assert!(rt.state.feature.is_loading());
    assert!(rt.wake_deadline().is_some());

    let stale_waker = gates.borrow()[2].take_waker().expect("attempt 3 waker");
    rt.update(|s, tx| {
        assert!(s.feature.reset(tx));
    });
    rt.schedule_pending_wakes();
    assert!(gates.borrow()[2].is_dropped());
    assert!(rt.state.feature.is_idle());
    assert_eq!(rt.wake_deadline(), None);

    // Waking a dropped attempt's cloned waker is a no-op (zero spurious app wakes).
    stale_waker.wake();
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

#[test]
fn deadline_timeout_drops_in_flight_future_and_disarms_stale_waker() {
    let (waker, wakes) = counting_waker();
    let drops = Rc::new(Cell::new(0usize));
    let drops_entry = Rc::clone(&drops);
    let gates: Rc<RefCell<Vec<GateHandle<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let gates_entry = Rc::clone(&gates);

    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(0);

    let feature = slot_with(opts, move || {
        let gate = GateHandle::new();
        gates_entry.borrow_mut().push(gate.clone());
        GateFuture {
            inner: gate.0,
            drop_counter: Some(Rc::clone(&drops_entry)),
        }
    })
    .with_waker(waker);

    let mut rt = Runtime::new(
        SplitApp {
            feature,
            use_lazy_el: false,
        },
        split_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(split_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        assert!(s.feature.load(tx));
    });
    assert_eq!(drops.get(), 0);
    let timed_out_waker = gates.borrow()[0].take_waker().expect("attempt 1 waker");

    // Stepping past the 2.0 s deadline times out the slot and drops the hung future immediately.
    rt.frame(2.5);
    assert_eq!(drops.get(), 1);
    assert!(gates.borrow()[0].is_dropped());
    assert_eq!(rt.state.feature.error(), Some(&LazyError::TimedOut));
    assert_eq!(rt.wake_deadline(), None);

    // Late wake from the dropped future does not fire app_waker.
    timed_out_waker.wake();
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // External DerefMut settlement also causes poll() to drop stale in-flight futures cleanly.
    rt.update(|s, tx| {
        s.feature.set_options(LazyOptions::default().with_deadline(Some(Duration::from_secs(10))));
        assert!(s.feature.retry(tx));
        let attempt = s.feature.active_attempt().expect("attempt 2");
        let inner: &mut LazySlot<String, SplitError> = &mut s.feature;
        assert!(inner.resolve(attempt, "direct".to_owned()).changed);
    });
    rt.frame(0.1);
    assert_eq!(drops.get(), 2);
    assert_eq!(rt.state.feature.state(), &LazyState::Ready("direct".to_owned()));
}

#[test]
fn idle_prefetch_queue_deduplicates_and_skips_active_or_loaded_chunks() {
    let mut loader = SplitLoader::new(MAIN_BUILD);
    let mut queue = IdlePrefetchQueue::new();
    assert!(queue.is_empty());

    // Pre-mark one chunk as Loading and one as Loaded.
    let loading_fx = loader.prefetch("loading_chunk", 0.0);
    let _loading_attempt = loading_fx.into_iter().next().expect("start fetch");
    let loaded_fx = loader.prefetch("loaded_chunk", 0.0);
    let loaded_attempt = loaded_fx
        .into_iter()
        .find_map(|e| match e {
            super::loader::SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("loaded attempt");
    let _ = loader.complete("loaded_chunk", loaded_attempt, MAIN_BUILD);

    // Enqueue skips empty, duplicates, Loading, and Loaded chunks.
    let added = queue.enqueue_all(
        [
            "",
            "inspector",
            "charts",
            "inspector",
            "loading_chunk",
            "loaded_chunk",
            "settings",
        ],
        &loader,
    );
    assert_eq!(added, 3);
    assert_eq!(queue.len(), 3);
    assert!(queue.contains("inspector"));
    assert!(queue.contains("charts"));
    assert!(queue.contains("settings"));

    // First pop returns "inspector" in FIFO order.
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("inspector"));
    assert!(!queue.contains("inspector"));

    // Foreground opens "charts" while it is still waiting in the idle queue -> pop_next skips it!
    let caller = loader.next_caller();
    let _ = loader.request(caller, "charts", 1.0);
    assert_eq!(queue.pop_next(&loader).as_deref(), Some("settings"));
    assert_eq!(queue.pop_next(&loader), None);
    assert!(queue.is_empty());

    // Native prefetch helpers are safe no-ops / consistent queries.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        prefetch("inspector");
        prefetch_idle();
        assert!(manifest_chunks().is_empty());
        assert_eq!(chunk_state(""), ChunkState::Unloaded);
        assert!(!is_chunk_loaded(""));
        assert_eq!(chunk_state("inspector"), ChunkState::Loaded);
        assert!(is_chunk_loaded("inspector"));
    }
}

struct DualSplitApp {
    first: SplitSlot<String>,
    second: SplitSlot<String>,
}

fn dual_split_view(_: &DualSplitApp, _: &mut Cx<DualSplitApp>) -> El {
    crate::col().size(200.0, 100.0)
}

fn dual_split_poll(s: &mut DualSplitApp, _now: f64, tx: &mut Tx) -> bool {
    let a = s.first.poll(tx);
    let b = s.second.poll(tx);
    a || b
}

#[test]
fn two_split_slots_hitting_stale_do_not_retry_latch_stale_build_and_fire_waker_once() {
    let _stale_lock = STALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_stale_build();
    let _reset = StaleResetGuard;

    assert!(!stale_build());
    let (stale_waker, stale_wakes) = counting_waker();
    set_stale_build_waker(stale_waker);
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 0);

    let first_calls = Rc::new(Cell::new(0usize));
    let first_gate = GateHandle::<String>::new();
    let second_calls = Rc::new(Cell::new(0usize));
    let second_gate = GateHandle::<String>::new();

    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(10)))
        .with_max_retries(3)
        .with_backoff(Duration::from_millis(100), Duration::from_secs(1));

    let first_calls_entry = Rc::clone(&first_calls);
    let first_gate_entry = first_gate.clone();
    let first = slot_with(opts, move || {
        first_calls_entry.set(first_calls_entry.get() + 1);
        GateFuture {
            inner: Rc::clone(&first_gate_entry.0),
            drop_counter: None,
        }
    });

    let second_calls_entry = Rc::clone(&second_calls);
    let second_gate_entry = second_gate.clone();
    let second = slot_with(opts, move || {
        second_calls_entry.set(second_calls_entry.get() + 1);
        GateFuture {
            inner: Rc::clone(&second_gate_entry.0),
            drop_counter: None,
        }
    });

    let mut rt = Runtime::new(
        DualSplitApp { first, second },
        dual_split_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(dual_split_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        assert!(s.first.load(tx));
        assert!(s.second.load(tx));
    });
    assert!(!stale_build());
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 0);

    // First slot settles with Stale during poll() -> 0 retries, latches stale_build, wakes once.
    first_gate.complete(Err(SplitError::stale(MAIN_BUILD, OLD_BUILD)));
    rt.frame(0.1);
    assert!(rt.state.first.is_failed());
    assert_eq!(rt.state.first.retries_used(), 0);
    assert_eq!(first_calls.get(), 1);
    assert!(stale_build());
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 1);

    // Second slot also settles with Stale (e.g. HTTP 404/410) -> 0 retries, waker still fired once.
    second_gate.complete(Err(SplitError::stale(MAIN_BUILD, "http-404")));
    rt.frame(0.2);
    assert!(rt.state.second.is_failed());
    assert_eq!(rt.state.second.retries_used(), 0);
    assert_eq!(second_calls.get(), 1);
    assert!(stale_build());
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 1);

    // Advancing virtual time triggers zero retries on either slot.
    rt.frame(5.0);
    assert_eq!(first_calls.get(), 1);
    assert_eq!(second_calls.get(), 1);

    // Registering a waker while already latched fires immediately outside the lock (re-entrant safe).
    let late_wakes = Arc::new(AtomicUsize::new(0));
    let late_count = Arc::clone(&late_wakes);
    let late_waker: Waker = Arc::new(move || {
        assert!(stale_build());
        late_count.fetch_add(1, Ordering::SeqCst);
    });
    set_stale_build_waker(late_waker);
    assert_eq!(late_wakes.load(Ordering::SeqCst), 1);

    // Resetting clears the latch and lets SplitLoader::step latch again on Stale (including prefetch).
    reset_stale_build();
    assert!(!stale_build());
    let (loader_waker, loader_wakes) = counting_waker();
    set_stale_build_waker(loader_waker);

    let mut loader = SplitLoader::new(MAIN_BUILD);
    let start_fx: Vec<_> = loader.prefetch("inspector", 0.0).into_iter().collect();
    let attempt = start_fx
        .into_iter()
        .find_map(|fx| match fx {
            SplitEffect::StartFetch { attempt, .. } => Some(attempt),
            _ => None,
        })
        .expect("prefetch attempt");
    let _ = loader.fail("inspector", attempt, SplitError::stale(MAIN_BUILD, "http-410"));
    assert!(stale_build());
    assert_eq!(loader_wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn split_slot_poll_latches_stale_build_when_settled_via_lazy_completer() {
    let _stale_lock = STALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_stale_build();
    let _reset = StaleResetGuard;

    let (stale_waker, stale_wakes) = counting_waker();
    set_stale_build_waker(stale_waker);

    let gate = GateHandle::<String>::new();
    let gate_entry = gate.clone();
    let feature = slot_with(
        LazyOptions::default()
            .with_deadline(Some(Duration::from_secs(10)))
            .with_max_retries(2),
        move || GateFuture {
            inner: Rc::clone(&gate_entry.0),
            drop_counter: None,
        },
    );

    let mut rt = Runtime::new(
        SplitApp {
            feature,
            use_lazy_el: false,
        },
        split_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(split_poll);

    rt.frame(0.0);
    let mut completer = None;
    rt.update(|s, tx| {
        assert!(s.feature.load(tx));
        let attempt = s.feature.active_attempt().expect("active attempt");
        completer = Some(s.feature.completer(attempt));
    });
    assert!(!stale_build());
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 0);

    // Reject via LazyCompleter (bypassing the in-flight future) -> SplitSlot::poll drains it,
    // settles immediately without retrying, latches stale_build(), and fires the waker once.
    assert!(
        completer
            .take()
            .expect("completer")
            .reject(SplitError::stale(MAIN_BUILD, "http-410"))
    );
    rt.frame(0.1);
    assert!(rt.state.feature.is_failed());
    assert_eq!(rt.state.feature.retries_used(), 0);
    assert_eq!(
        rt.state.feature.error(),
        Some(&LazyError::Load(SplitError::stale(MAIN_BUILD, "http-410")))
    );
    assert!(stale_build());
    assert_eq!(stale_wakes.load(Ordering::SeqCst), 1);
    assert!(gate.is_dropped());
}

struct CountedValue {
    text: String,
    drops: Rc<Cell<usize>>,
}

impl Drop for CountedValue {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

struct MixedSplitApp {
    count: SplitSlot<usize>,
    label: SplitSlot<String>,
}

fn mixed_split_view(_: &MixedSplitApp, _: &mut Cx<MixedSplitApp>) -> El {
    crate::col().size(200.0, 100.0)
}

fn mixed_split_poll(s: &mut MixedSplitApp, _now: f64, tx: &mut Tx) -> bool {
    let a = s.count.poll(tx);
    let b = s.label.poll(tx);
    a || b
}

const fn slot_is_clean_idle<T>(inner: &LazySlot<T, SplitError>) -> bool {
    inner.is_idle()
        && inner.active_attempt().is_none()
        && inner.settled_attempt().is_none()
        && inner.next_wake_at().is_none()
        && inner.retries_used() == 0
        && !inner.is_waiting_retry()
}

const fn slot_wake_key_const<T>(target: &SplitSlot<T>) -> WakeKey {
    target.wake_key()
}

#[test]
fn erased_driver_and_raw_slot_cover_distinct_types_retry_disarm_drop_and_const_accessors() {
    const OPTS: LazyOptions = LazyOptions::new()
        .with_deadline(Some(Duration::from_secs(4)))
        .with_max_retries(1)
        .with_backoff(Duration::from_millis(250), Duration::from_secs(1));
    const COUNT_KEY: WakeKey = WakeKey::new(77);

    let (count_waker, count_wakes) = counting_waker();
    let count_gates: Rc<RefCell<Vec<GateHandle<usize>>>> = Rc::new(RefCell::new(Vec::new()));
    let count_gates_in = Rc::clone(&count_gates);
    let count = slot_with(OPTS, move || {
        let gate = GateHandle::new();
        count_gates_in.borrow_mut().push(gate.clone());
        GateFuture { inner: gate.0, drop_counter: None }
    })
    .with_wake_key(COUNT_KEY)
    .with_waker(count_waker);

    let (label_waker1, label_wakes1) = counting_waker();
    let (label_waker2, label_wakes2) = counting_waker();
    let label_drops = Rc::new(Cell::new(0usize));
    let label_drops_in = Rc::clone(&label_drops);
    let label_gates: Rc<RefCell<Vec<GateHandle<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let label_gates_in = Rc::clone(&label_gates);
    let label = slot_with(OPTS, move || {
        let gate = GateHandle::new();
        label_gates_in.borrow_mut().push(gate.clone());
        GateFuture { inner: gate.0, drop_counter: Some(Rc::clone(&label_drops_in)) }
    })
    .with_waker(label_waker1);

    assert!(slot_is_clean_idle(count.as_ref()));
    assert_eq!(slot_wake_key_const(&count), COUNT_KEY);
    assert_eq!(count.options(), OPTS);
    assert!(slot_is_clean_idle(label.as_ref()));
    assert!(format!("{count:?}").contains("SplitSlot"));

    let mut rt = Runtime::new(
        MixedSplitApp { count, label },
        mixed_split_view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(mixed_split_poll);

    rt.frame(0.0);
    let mut stale_completer = None;
    rt.update(|s, tx| {
        assert!(s.count.load(tx));
        assert!(s.label.load(tx));
        let a1 = s.label.active_attempt().expect("label attempt 1");
        stale_completer = Some(s.label.completer(a1));
    });

    // `usize` slot: failure -> backoff -> automatic retry -> ready -> reset.
    count_gates.borrow()[0].complete(Err(SplitError::Fetch(503)));
    assert_eq!(count_wakes.load(Ordering::SeqCst), 1);
    rt.frame(0.25);
    assert!(rt.state.count.is_waiting_retry());
    assert_eq!(rt.state.count.retries_used(), 1);
    assert_eq!(rt.state.count.next_wake_at(), Some(0.5));
    rt.frame(0.25);
    let count_a2 = rt.state.count.active_attempt().expect("count attempt 2");
    count_gates.borrow()[1].complete(Ok(42));
    assert_eq!(count_wakes.load(Ordering::SeqCst), 2);
    rt.frame(0.25);
    assert_eq!(rt.state.count.value(), Some(&42));
    assert_eq!(rt.state.count.settled_attempt(), Some(count_a2));

    // `String` slot: retry drops & disarms stale future/waker/completer; set_waker swaps live wake.
    let stale_waker = label_gates.borrow()[0].take_waker().expect("stale waker");
    rt.update(|s, tx| {
        assert!(!s.label.retry(tx));
        s.label.set_waker(label_waker2);
    });
    assert_eq!(label_drops.get(), 1);
    stale_waker.wake();
    assert_eq!(label_wakes1.load(Ordering::SeqCst), 0);
    let stale_c = stale_completer.take().expect("stale completer");
    assert!(!stale_c.is_current());
    assert!(!stale_c.resolve("stale".to_owned()));

    label_gates.borrow()[1].complete(Ok("ready".to_owned()));
    assert_eq!(label_wakes1.load(Ordering::SeqCst), 0);
    assert_eq!(label_wakes2.load(Ordering::SeqCst), 1);
    rt.frame(0.25);
    assert_eq!(rt.state.label.value().map(String::as_str), Some("ready"));
    assert_eq!(label_drops.get(), 2);

    rt.update(|s, tx| {
        s.label.clear_waker();
        assert!(s.label.reload(tx));
        assert!(s.label.reset(tx));
        assert!(s.count.reset(tx));
    });
    assert_eq!(label_drops.get(), 3);
    assert!(slot_is_clean_idle(rt.state.count.as_ref()));
    assert!(slot_is_clean_idle(rt.state.label.as_ref()));

    // Ready payload drop counter on `LazySlot::reset`.
    let value_drops = Rc::new(Cell::new(0usize));
    let mut raw_slot: LazySlot<CountedValue, SplitError> =
        LazySlot::new(OPTS).with_retry_if(SplitError::is_retryable);
    let attempt = raw_slot.load(0.0).started_attempt().expect("attempt");
    assert!(raw_slot.resolve(attempt, CountedValue { text: "v".to_owned(), drops: Rc::clone(&value_drops) }).changed);
    assert_eq!(raw_slot.value().map(|v| v.text.as_str()), Some("v"));
    assert!(raw_slot.reset().changed);
    assert_eq!(value_drops.get(), 1);
}
