use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker as TaskWaker};
use std::time::Duration;

use rune::lazy::{
    LazyCompleter, LazyError, LazyOptions, LazySlot, LazyView, drive_slot, retry_slot, start_slot,
};
use rune::split::{SplitError, hook};
use rune::{Cx, El, Env, Runtime, Tx, WakeKey, Waker, col, el, text};

use crate::split;

const INSPECTOR_WAKE: WakeKey = WakeKey::new(901);
const PREQUEUED_WAKE: WakeKey = WakeKey::new(902);
const UNWIND_SENTINEL: &str = "intentional split scope unwind";

static PREQUEUED_BODY_RUNS: AtomicUsize = AtomicUsize::new(0);

#[rune::split("inspector")]
async fn load_inspector(target: String) -> String {
    format!("inspector:{target}")
}

#[rune::split("unused_admin")]
async fn load_unused_admin() -> String {
    "admin-console".to_owned()
}

#[rune::split("prequeued")]
async fn load_prequeued_feature() -> String {
    PREQUEUED_BODY_RUNS.fetch_add(1, Ordering::SeqCst);
    "prequeued-ready".to_owned()
}

struct CountingTaskWake(Arc<AtomicUsize>);

impl Wake for CountingTaskWake {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct ReentrantReleaseWake {
    target: &'static str,
    dropped: Arc<AtomicBool>,
}

#[allow(clippy::manual_noop_waker)] // Drop triggers re-entrant split::release.
impl Wake for ReentrantReleaseWake {
    fn wake(self: Arc<Self>) {}
}

impl Drop for ReentrantReleaseWake {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
        split::release(self.target);
    }
}

fn counting_runtime_waker() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    (
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        wakes,
    )
}

fn poll_once<F: Future>(fut: Pin<&mut F>, counter: &Arc<AtomicUsize>) -> Poll<F::Output> {
    let waker = TaskWaker::from(Arc::new(CountingTaskWake(Arc::clone(counter))));
    let mut cx = Context::from_waker(&waker);
    fut.poll(&mut cx)
}

type SplitFuture = Pin<Box<dyn Future<Output = Result<String, SplitError>>>>;

struct InFlightSplit {
    completer: LazyCompleter<String, SplitError>,
    future: SplitFuture,
    task_waker: TaskWaker,
}

struct TestApp {
    inspector: LazySlot<String, SplitError>,
    in_flight: Option<InFlightSplit>,
    starts: usize,
    task_wakes: Arc<AtomicUsize>,
    wake_key: WakeKey,
    use_prequeued: bool,
}

impl TestApp {
    fn new(options: LazyOptions, waker: Waker) -> Self {
        Self {
            inspector: LazySlot::with_waker(options, waker),
            in_flight: None,
            starts: 0,
            task_wakes: Arc::new(AtomicUsize::new(0)),
            wake_key: INSPECTOR_WAKE,
            use_prequeued: false,
        }
    }

    fn new_prequeued(options: LazyOptions, waker: Waker) -> Self {
        Self {
            inspector: LazySlot::with_waker(options, waker),
            in_flight: None,
            starts: 0,
            task_wakes: Arc::new(AtomicUsize::new(0)),
            wake_key: PREQUEUED_WAKE,
            use_prequeued: true,
        }
    }

    fn start(&mut self, tx: &mut Tx) -> bool {
        let mut started = None;
        let changed = start_slot(&mut self.inspector, self.wake_key, tx, |_, completer| {
            started = Some(completer);
        });
        if let Some(completer) = started {
            self.launch(completer);
        }
        changed
    }

    fn retry(&mut self, tx: &mut Tx) -> bool {
        let mut started = None;
        let changed = retry_slot(&mut self.inspector, self.wake_key, tx, |_, completer| {
            started = Some(completer);
        });
        if let Some(completer) = started {
            self.launch(completer);
        }
        changed
    }

    fn drive(&mut self, tx: &mut Tx) -> bool {
        let mut started = None;
        let changed = drive_slot(&mut self.inspector, self.wake_key, tx, |_, completer| {
            started = Some(completer);
        });
        if let Some(completer) = started {
            self.launch(completer);
        }
        changed
    }

    fn launch(&mut self, completer: LazyCompleter<String, SplitError>) {
        self.starts += 1;
        // Dropping any superseded future cancels its parked split entry immediately.
        self.in_flight = None;
        let mut future: SplitFuture = if self.use_prequeued {
            Box::pin(load_prequeued_feature())
        } else {
            Box::pin(load_inspector("scene-1".to_owned()))
        };
        let task_waker = TaskWaker::from(Arc::new(CountingTaskWake(Arc::clone(&self.task_wakes))));
        let mut cx = Context::from_waker(&task_waker);
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(result) => {
                let _accepted = completer.complete(result);
            }
            Poll::Pending => {
                self.in_flight = Some(InFlightSplit {
                    completer,
                    future,
                    task_waker,
                });
            }
        }
    }

    fn poll_in_flight(&mut self) {
        let Some(mut job) = self.in_flight.take() else {
            return;
        };
        if !job.completer.is_current() {
            return;
        }
        let mut cx = Context::from_waker(&job.task_waker);
        match job.future.as_mut().poll(&mut cx) {
            Poll::Ready(result) => {
                let _accepted = job.completer.complete(result);
            }
            Poll::Pending => {
                self.in_flight = Some(job);
            }
        }
    }
}

fn test_view(s: &TestApp, _: &mut Cx<TestApp>) -> El {
    let body = LazyView::new(&s.inspector)
        .idle(|| text("idle").key("status"))
        .loading(|| text("loading inspector...").key("status"))
        .failed(|err| {
            col()
                .child(text(format!("error: {err}")).key("status"))
                .child(
                    el().key("retry")
                        .size(80.0, 28.0)
                        .on_press(|s: &mut TestApp, tx: &mut Tx| {
                            let _changed = s.retry(tx);
                        }),
                )
        })
        .ready(|val| text(format!("ready: {val}")).key("status"))
        .finish();
    col().size(320.0, 120.0).child(body)
}

fn test_poll(s: &mut TestApp, _now: f64, tx: &mut Tx) -> bool {
    s.poll_in_flight();
    let changed = s.drive(tx);
    if s.in_flight
        .as_ref()
        .is_some_and(|job| !job.completer.is_current())
    {
        s.in_flight = None;
    }
    changed
}

fn status_text(rt: &Runtime<TestApp>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("status"))
        .and_then(|el| el.text)
}

#[test]
fn headless_split_held_fail_retry_release_and_call_recording() {
    let _split = split::scope();
    assert!(hook::is_installed());

    let (slot_waker, slot_wakes) = counting_runtime_waker();
    let (split_waker, split_wakes) = counting_runtime_waker();
    split::set_waker(split_waker);
    split::hold("inspector");
    assert!(split::is_held("inspector"));
    assert_eq!(split::pending_count("inspector"), 0);

    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(5)))
        .with_max_retries(0);
    let mut rt = Runtime::new(
        TestApp::new(opts, slot_waker),
        test_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(test_poll);

    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("idle"));
    assert_eq!(rt.wake_deadline(), None);
    assert!(split::calls().is_empty());
    assert!(!split::called("unused_admin"));

    // Open inspector while held -> renders placeholder and parks attempt 1.
    rt.update(|s, tx| {
        assert!(s.start(tx));
    });
    rt.frame(0.25);
    assert_eq!(status_text(&rt).as_deref(), Some("loading inspector..."));
    assert_eq!(rt.state.starts, 1);
    assert_eq!(rt.wake_deadline(), Some(5.0));
    assert_eq!(split::calls(), vec!["inspector"]);
    assert_eq!(split::call_count("inspector"), 1);
    assert!(split::called("inspector"));
    assert!(!split::called("unused_admin"));
    assert_eq!(split::pending_count("inspector"), 1);

    // Advancing frames while held before the deadline triggers zero wasted view commits.
    let commits_while_held = rt.stats.commits;
    rt.frame(0.5);
    rt.frame(0.5);
    assert_eq!(rt.stats.commits, commits_while_held);
    assert_eq!(status_text(&rt).as_deref(), Some("loading inspector..."));
    assert_eq!(split_wakes.load(Ordering::SeqCst), 0);
    assert_eq!(slot_wakes.load(Ordering::SeqCst), 0);

    // Fail the live held call with HTTP 503 while keeping `"inspector"` held for retry.
    split::fail("inspector", SplitError::Fetch(503));
    assert_eq!(split::pending_count("inspector"), 0);
    assert!(split::is_held("inspector"));
    assert_eq!(split_wakes.load(Ordering::SeqCst), 1);
    assert_eq!(rt.state.task_wakes.load(Ordering::SeqCst), 1);

    rt.frame(0.25);
    let failed_text = status_text(&rt).expect("failed status text");
    assert!(
        failed_text.contains("HTTP 503"),
        "expected HTTP 503 in failed text, got {failed_text:?}"
    );
    assert_eq!(
        rt.state.inspector.error(),
        Some(&LazyError::Load(SplitError::Fetch(503)))
    );
    assert_eq!(rt.stats.commits, commits_while_held + 1);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(slot_wakes.load(Ordering::SeqCst), 1);

    // Click Retry while `"inspector"` is still held -> returns to placeholder and parks attempt 2.
    rt.click("retry");
    assert_eq!(status_text(&rt).as_deref(), Some("loading inspector..."));
    assert_eq!(rt.state.starts, 2);
    assert_eq!(split::calls(), vec!["inspector", "inspector"]);
    assert_eq!(split::call_count("inspector"), 2);
    assert_eq!(split::pending_count("inspector"), 1);
    assert!(split::is_held("inspector"));
    assert!(rt.wake_deadline().is_some());

    let commits_retry_held = rt.stats.commits;
    rt.frame(0.25);
    assert_eq!(rt.stats.commits, commits_retry_held);

    // Release `"inspector"` -> clears hold, settles retry, and commits Ready at rest.
    split::release("inspector");
    assert!(!split::is_held("inspector"));
    assert_eq!(split::pending_count("inspector"), 0);
    assert_eq!(split_wakes.load(Ordering::SeqCst), 2);
    assert_eq!(rt.state.task_wakes.load(Ordering::SeqCst), 2);

    rt.frame(0.25);
    assert_eq!(
        status_text(&rt).as_deref(),
        Some("ready: inspector:scene-1")
    );
    assert_eq!(rt.stats.commits, commits_retry_held + 1);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(split::calls(), vec!["inspector", "inspector"]);
    assert_eq!(split::call_count("inspector"), 2);
    assert!(!split::called("unused_admin"));
    assert_eq!(split::call_count("unused_admin"), 0);

    split::clear_waker();
}

#[test]
fn headless_split_virtual_clock_deadline_and_exponential_backoff() {
    let _split = split::scope();
    split::hold("inspector");

    let (slot_waker, slot_wakes) = counting_runtime_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(2)
        .with_backoff(Duration::from_millis(500), Duration::from_secs(2));
    let mut rt = Runtime::new(
        TestApp::new(opts, slot_waker),
        test_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(test_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        assert!(s.start(tx));
    });
    rt.frame(0.0);
    assert_eq!(status_text(&rt).as_deref(), Some("loading inspector..."));
    assert_eq!(rt.wake_deadline(), Some(2.0));
    assert_eq!(split::call_count("inspector"), 1);
    assert_eq!(split::pending_count("inspector"), 1);

    let commits_loading = rt.stats.commits;

    // Advance virtual clock across the 2.0 s deadline: attempt 1 times out, its cancelled future
    // drops from `pending`, and 500 ms backoff arms `wake_deadline == Some(2.5)` with zero commits.
    rt.frame(2.0);
    assert!(rt.state.inspector.is_loading());
    assert!(rt.state.inspector.is_waiting_retry());
    assert_eq!(rt.wake_deadline(), Some(2.5));
    assert_eq!(rt.stats.commits, commits_loading);
    assert_eq!(split::call_count("inspector"), 1);
    assert_eq!(split::pending_count("inspector"), 0);
    assert_eq!(slot_wakes.load(Ordering::SeqCst), 0);

    // Advance 0.5 s virtual backoff: automatic retry launches attempt 2 (deadline 4.5 s).
    rt.frame(0.5);
    assert!(rt.state.inspector.is_loading());
    assert!(!rt.state.inspector.is_waiting_retry());
    assert_eq!(rt.wake_deadline(), Some(4.5));
    assert_eq!(rt.stats.commits, commits_loading);
    assert_eq!(split::call_count("inspector"), 2);
    assert_eq!(split::pending_count("inspector"), 1);

    // Second 2.0 s deadline doubles exponential backoff to 1.0 s (wake_deadline == 5.5 s).
    rt.frame(2.0);
    assert!(rt.state.inspector.is_waiting_retry());
    assert_eq!(rt.wake_deadline(), Some(5.5));
    assert_eq!(rt.stats.commits, commits_loading);
    assert_eq!(split::pending_count("inspector"), 0);

    // Advance 1.0 s virtual backoff: automatic retry launches attempt 3 (deadline 7.5 s).
    rt.frame(1.0);
    assert!(!rt.state.inspector.is_waiting_retry());
    assert_eq!(rt.wake_deadline(), Some(7.5));
    assert_eq!(split::call_count("inspector"), 3);
    assert_eq!(split::pending_count("inspector"), 1);

    // Release `"inspector"` and finish on the next virtual frame without real-time sleep.
    split::release("inspector");
    rt.frame(0.0);
    assert_eq!(
        status_text(&rt).as_deref(),
        Some("ready: inspector:scene-1")
    );
    assert_eq!(rt.stats.commits, commits_loading + 1);
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(slot_wakes.load(Ordering::SeqCst), 1);
    assert!(!split::called("unused_admin"));
}

#[test]
fn prequeued_compile_error_skips_body_without_running_split_fn() {
    PREQUEUED_BODY_RUNS.store(0, Ordering::SeqCst);

    let _split = split::scope();
    assert!(hook::is_installed());

    // Pre-queue a Compile failure before any call starts.
    split::fail("prequeued", SplitError::Compile);

    let (slot_waker, _) = counting_runtime_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(0);
    let mut rt = Runtime::new(
        TestApp::new_prequeued(opts, slot_waker),
        test_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.poll = Some(test_poll);

    rt.frame(0.0);
    rt.update(|s, tx| {
        assert!(s.start(tx));
    });
    rt.frame(0.0);

    assert_eq!(
        rt.state.inspector.error(),
        Some(&LazyError::Load(SplitError::Compile))
    );
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(
        PREQUEUED_BODY_RUNS.load(Ordering::SeqCst),
        0,
        "pre-queued failure must short-circuit before running the split body"
    );
    assert_eq!(split::take_calls(), vec!["prequeued"]);
    assert!(split::calls().is_empty());
}

#[test]
fn split_scope_drop_on_panic_unwind_restores_hook_and_clears_state() {
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _split = split::scope();
        assert!(hook::is_installed());
        split::hold("inspector");
        panic!("{UNWIND_SENTINEL}");
    }));

    let payload = unwind.expect_err("scope unwind test must panic with sentinel");
    let msg = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    assert_eq!(msg, Some(UNWIND_SENTINEL));

    // After unwinding, hook and thread-local controller state are completely restored.
    assert!(!hook::is_installed());
    assert!(!split::is_held("inspector"));
    assert_eq!(split::pending_count("inspector"), 0);
    assert!(split::calls().is_empty());

    // With no hook installed, split functions run directly again.
    let wakes = Arc::new(AtomicUsize::new(0));
    let mut direct = pin!(load_unused_admin());
    assert_eq!(
        poll_once(direct.as_mut(), &wakes),
        Poll::Ready(Ok("admin-console".to_owned()))
    );
}

#[test]
fn reset_settles_and_wakes_surviving_parked_futures() {
    let _split = split::scope();
    let task_wakes = Arc::new(AtomicUsize::new(0));
    let (rt_waker, rt_wakes) = counting_runtime_waker();
    split::set_waker(rt_waker);
    split::hold("inspector");

    let mut held = pin!(load_inspector("after-reset".to_owned()));
    assert_eq!(poll_once(held.as_mut(), &task_wakes), Poll::Pending);
    assert_eq!(split::pending_count("inspector"), 1);

    split::reset();
    assert!(!split::is_held("inspector"));
    assert_eq!(split::pending_count("inspector"), 0);
    assert_eq!(task_wakes.load(Ordering::SeqCst), 1);
    assert_eq!(rt_wakes.load(Ordering::SeqCst), 1);

    // Surviving future must resolve cleanly instead of hanging in Poll::Pending.
    assert_eq!(
        poll_once(held.as_mut(), &task_wakes),
        Poll::Ready(Ok("inspector:after-reset".to_owned()))
    );
}

#[test]
fn poll_drops_replaced_waker_outside_slot_borrow() {
    let _split = split::scope();
    split::hold("inspector");

    let dropped = Arc::new(AtomicBool::new(false));
    let reentrant_waker = TaskWaker::from(Arc::new(ReentrantReleaseWake {
        target: "inspector",
        dropped: Arc::clone(&dropped),
    }));
    let fallback_wakes = Arc::new(AtomicUsize::new(0));

    let mut fut = pin!(load_inspector("reentrant".to_owned()));
    {
        let mut cx = Context::from_waker(&reentrant_waker);
        assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
    }
    drop(reentrant_waker);
    assert!(!dropped.load(Ordering::SeqCst));

    // Polling with a new waker replaces and drops `reentrant_waker`, whose `Drop` re-entrantly
    // calls `split::release("inspector")` without panicking on a double `RefCell` borrow.
    assert_eq!(poll_once(fut.as_mut(), &fallback_wakes), Poll::Pending);
    assert!(dropped.load(Ordering::SeqCst));
    assert!(!split::is_held("inspector"));
    assert_eq!(
        poll_once(fut.as_mut(), &fallback_wakes),
        Poll::Ready(Ok("inspector:reentrant".to_owned()))
    );
}

#[test]
fn cancelled_parked_future_drop_and_fail_next_preserve_queue_integrity() {
    let _split = split::scope();
    let wakes = Arc::new(AtomicUsize::new(0));

    split::hold("inspector");
    {
        let mut cancelled = pin!(load_inspector("cancelled".to_owned()));
        assert_eq!(poll_once(cancelled.as_mut(), &wakes), Poll::Pending);
        assert_eq!(split::pending_count("inspector"), 1);
    }
    // Dropping the pending future removes its parked entry immediately.
    assert_eq!(split::pending_count("inspector"), 0);

    // A later `fail` must queue for the next call rather than being swallowed by the dropped one.
    split::fail("inspector", SplitError::Timeout);
    let mut failed = pin!(load_inspector("after-cancel".to_owned()));
    assert_eq!(
        poll_once(failed.as_mut(), &wakes),
        Poll::Ready(Err(SplitError::Timeout))
    );

    // Park two concurrent calls, verify `fail_next` leaves them parked, then `release` wakes both.
    let mut c1 = pin!(load_inspector("one".to_owned()));
    let mut c2 = pin!(load_inspector("two".to_owned()));
    assert_eq!(poll_once(c1.as_mut(), &wakes), Poll::Pending);
    assert_eq!(poll_once(c2.as_mut(), &wakes), Poll::Pending);
    assert_eq!(split::pending_count("inspector"), 2);

    split::fail_next("inspector", SplitError::Fetch(502));
    assert_eq!(split::pending_count("inspector"), 2);
    let mut c3 = pin!(load_inspector("three".to_owned()));
    assert_eq!(
        poll_once(c3.as_mut(), &wakes),
        Poll::Ready(Err(SplitError::Fetch(502)))
    );
    assert_eq!(split::pending_count("inspector"), 2);

    split::release("inspector");
    assert_eq!(split::pending_count("inspector"), 0);
    assert!(!split::is_held("inspector"));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert_eq!(
        poll_once(c1.as_mut(), &wakes),
        Poll::Ready(Ok("inspector:one".to_owned()))
    );
    assert_eq!(
        poll_once(c2.as_mut(), &wakes),
        Poll::Ready(Ok("inspector:two".to_owned()))
    );

    split::clear_calls();
    assert!(split::calls().is_empty());
}