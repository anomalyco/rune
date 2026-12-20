//! Work off the UI thread, the same code on every target: natively a piece runs on one of a few
//! shared threads (`pool`), and a service ([`serve`]) on a thread of its own; on the web, which
//! has no threads, the main thread runs it from a task after the current event, so it never runs
//! inside a frame.
//!
//! On the web the work can wait without blocking the page: after `start_runners` (called from
//! a `#[wasm_bindgen(jspi)]` export), it runs on a few JS Promise Integration fibers, and
//! `wait` suspends the fiber on a promise (a `fetch`, a timer) while frames and input carry on.
//! So blocking code written for a thread (a request, a [`sleep`]) runs unchanged and costs the
//! page nothing while it waits.

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;
use std::time::Duration;

/// How long a thread waits with nothing to do before it tidies up ([`on_idle`]).
pub const IDLE: Duration = Duration::from_secs(10);

/// Minimum gap between two idle tidies on one thread: bursts closer together than this share one
/// tidy once the thread goes quiet, and periodic traffic slower than [`IDLE`] tidies at most once
/// per [`IDLE_MIN_GAP`] instead of after every message.
pub const IDLE_MIN_GAP: Duration = Duration::from_secs(180);

static TIDY: OnceLock<fn()> = OnceLock::new();

/// Sets what a thread that has waited [`IDLE`] with nothing to do runs, once per idle spell (at
/// least [`IDLE_MIN_GAP`] after its previous tidy), before it waits again with no timer: an app's
/// allocator giving back the pages that thread holds free (an allocator's per-thread heap gives
/// back only when its own thread asks). Rune's task and service threads call it when set (and a
/// retiring task-pool worker runs it on its way out whenever it ran work since its last tidy); an
/// app's own long-lived threads call [`idle`]. Threads in an app that never sets a hook arm no
/// tidy timer. The first call wins.
pub fn on_idle(tidy: fn()) {
    TIDY.set(tidy).ok();
}

/// Runs what [`on_idle`] set, on this thread: for a thread of the app's own that has waited
/// [`IDLE`] with nothing to do.
pub fn idle() {
    if let Some(tidy) = TIDY.get() {
        tidy();
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn has_idle() -> bool {
    TIDY.get().is_some()
}

/// Per-thread idle-tidy schedule (`pool` and [`serve`]): explicit two-state machine so a thread
/// never arms a timer before work or without a hook, never purges after every close burst, and
/// still tidies on exit when work ran since its last tidy.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
pub(crate) enum Tidy {
    /// No work ran since the last tidy; `last` is when this thread last ran the hook.
    Idle { last: Option<crate::time::Instant> },
    /// Work ran since the last tidy; run the hook once nothing arrives before `due`
    /// (when a hook is installed), or unconditionally when a pool worker exits.
    Pending {
        last: Option<crate::time::Instant>,
        due: crate::time::Instant,
    },
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Tidy {
    pub(crate) const fn new() -> Self {
        Self::Idle { last: None }
    }

    pub(crate) fn on_work_with(
        self,
        now: crate::time::Instant,
        idle: Duration,
        min_gap: Duration,
    ) -> Self {
        let last = match self {
            Self::Idle { last } | Self::Pending { last, .. } => last,
        };
        let due = last.map_or(now + idle, |prev| (prev + min_gap).max(now + idle));
        Self::Pending { last, due }
    }

    pub(crate) fn on_work(self, now: crate::time::Instant) -> Self {
        self.on_work_with(now, IDLE, IDLE_MIN_GAP)
    }

    pub(crate) fn due(self, has_hook: bool) -> Option<crate::time::Instant> {
        if !has_hook {
            return None;
        }
        match self {
            Self::Idle { .. } => None,
            Self::Pending { due, .. } => Some(due),
        }
    }

    pub(crate) fn wait(self, now: crate::time::Instant, has_hook: bool) -> Option<Duration> {
        self.due(has_hook)
            .map(|due| due.saturating_duration_since(now))
    }

    pub(crate) fn take_due(&mut self, now: crate::time::Instant, has_hook: bool) -> bool {
        if !has_hook {
            return false;
        }
        match *self {
            Self::Pending { due, .. } if now >= due => {
                *self = Self::Idle { last: Some(now) };
                true
            }
            _ => false,
        }
    }

    pub(crate) fn take_on_exit(&mut self, has_hook: bool) -> bool {
        if !has_hook {
            return false;
        }
        match *self {
            Self::Pending { .. } => {
                *self = Self::Idle { last: None };
                true
            }
            Self::Idle { .. } => false,
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
crate::tls::thread_local! {
    static IN_WORKER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct WorkerThreadGuard(bool);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for WorkerThreadGuard {
    fn drop(&mut self) {
        let prev = self.0;
        IN_WORKER_THREAD.try_with(|flag| flag.set(prev)).ok();
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn enter_worker_thread() -> WorkerThreadGuard {
    let prev = IN_WORKER_THREAD
        .try_with(|flag| flag.replace(true))
        .unwrap_or(false);
    WorkerThreadGuard(prev)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub(crate) fn on_worker_thread() -> bool {
    IN_WORKER_THREAD
        .try_with(std::cell::Cell::get)
        .unwrap_or(false)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod pool;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;

mod defer_drop;
pub use defer_drop::{DEFAULT_DEFER_DROP_BOUND, DeferDrop, DropQueue};
mod queue;
pub use queue::{Queue, queue};
mod reply;
pub use reply::{Reply, ReplyError, ReplySender, reply_channel, spawn_reply};

/// Returns `true` when [`spawn`] and [`serve`] run on background OS threads rather than sharing
/// the UI thread (`true` on native targets, `false` on `wasm32-unknown-unknown`).
#[inline]
pub const fn runs_off_thread() -> bool {
    !cfg!(all(target_arch = "wasm32", target_os = "unknown"))
}

/// Sets an explicit idle-worker floor for the shared native task pool
/// (`App::task_pool_keep_threads`), overriding the default policy (up to 2 warm workers that
/// hibernate after 60 s with zero tasks). Passing `0` retires every worker after 10 s; passing
/// `keep > 0` (including `2`) disables hibernation and keeps up to `keep` workers alive
/// indefinitely. Ignored on the web.
#[doc(hidden)]
pub fn set_keep_threads(keep: usize) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pool::set_keep(keep);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = keep;
}

/// Current idle-thread floor of the shared native task pool.
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn keep_threads() -> usize {
    pool::keep()
}

/// Runs `work` off the UI thread: on a shared task thread, which takes `name` as its Windows
/// thread description while it runs, or a task after the current event on the web. Fails only when
/// the system has no thread left to give.
pub fn spawn<'a>(
    name: impl Into<Cow<'a, str>>,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        pool::run(pool::TaskName::from_cow(name.into()), Box::new(work))
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        web::queue(Box::new(work));
        Ok(())
    }
}

/// Runs background `work` off the UI thread: on the shared native task pool natively, or on the
/// web's background lane so slow background jobs (bulk prefetch, asset decode, or indexing) can
/// never saturate the reserved foreground JSPI fibers. Fails only when the system has no thread
/// left to give.
pub fn spawn_background<'a>(
    name: impl Into<Cow<'a, str>>,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        pool::run(pool::TaskName::from_cow(name.into()), Box::new(work))
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        web::queue_background(Box::new(work));
        Ok(())
    }
}

/// [`spawn`] after `delay`: scheduled on one shared lazy timer thread natively (so pending
/// timers do not park pool worker threads), or a timer on the web.
pub fn spawn_after<'a>(
    name: impl Into<Cow<'a, str>>,
    delay: Duration,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        pool::run_after(pool::TaskName::from_cow(name.into()), delay, Box::new(work))
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        web::queue_after(delay, Box::new(work));
        Ok(())
    }
}

/// Serves `rx` off the UI thread: `each` takes every message in order until it breaks or every
/// sender is gone. Natively a thread named `name` waits on `rx`; on the web Rune drains it after
/// each batch of events and after each task, since a page can't wait on a channel.
pub fn serve<T: Send + 'static>(
    name: impl Into<String>,
    rx: Receiver<T>,
    mut each: impl FnMut(T) -> ControlFlow<()> + Send + 'static,
) -> std::io::Result<()> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                use std::sync::mpsc::RecvTimeoutError;
                let _worker_thread = enter_worker_thread();
                let mut tidy = Tidy::new();
                loop {
                    // Without a hook, or before the first message and after a tidy, wait untimed.
                    let got = match tidy.wait(crate::time::now(), has_idle()) {
                        Some(wait) => rx.recv_timeout(wait),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    let message = match got {
                        Ok(message) => message,
                        Err(RecvTimeoutError::Timeout) => {
                            if tidy.take_due(crate::time::now(), has_idle()) {
                                idle();
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    };
                    if each(message).is_break() {
                        return;
                    }
                    tidy = tidy.on_work(crate::time::now());
                }
            })
            .map(drop)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        web::serve(Box::new(move || {
            use std::sync::mpsc::TryRecvError;
            loop {
                match rx.try_recv() {
                    Ok(message) => {
                        if each(message).is_break() {
                            return web::Served::Done;
                        }
                    }
                    Err(TryRecvError::Empty) => return web::Served::Idle,
                    Err(TryRecvError::Disconnected) => return web::Served::Done,
                }
            }
        }));
        Ok(())
    }
}

/// Sleeps `wait`: the thread natively; on the web, the task's fiber (the page carries on), or
/// not at all outside task work, where a page can't wait.
pub fn sleep(wait: Duration) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    std::thread::sleep(wait);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web::sleep(wait);
}

/// Starts the web's task fibers: from here on, task work runs where [`wait`] can suspend it.
/// Call it from a `#[wasm_bindgen(jspi)]` export (an app's entry), before the app runs; outside
/// one — or when the `jspi` feature is disabled or `target_feature = "atomics"` is set — this is
/// a no-op and task work stays on 8 ms timer slices with [`can_wait`] returning `false` and
/// [`wait`] returning `None`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn start_runners() {
    web::start_runners();
}

/// Waits for `promise` from task work without blocking the page: the work's fiber suspends
/// until it settles. `None` where nothing can wait (no runners, or not in task work): the caller
/// does it the blocking way. Ask [`can_wait`] before starting what the promise stands for (a
/// request), so code that can't wait doesn't start it and then do it again the blocking way.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn wait(
    promise: &js_sys::Promise,
) -> Option<Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>> {
    web::wait(promise)
}

/// Runs what's waiting: the platform layer calls this after each batch of events on the web.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn pump() {
    web::pump();
}

/// Whether [`wait`] can suspend here: task work on a fiber.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn can_wait() -> bool {
    web::can_wait()
}

/// Runs a future to completion on the current thread by parking it until woken.
#[inline]
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let mut output = None;
    let mut poll = |cx: &mut std::task::Context<'_>| match fut.as_mut().poll(cx) {
        std::task::Poll::Ready(value) => {
            output = Some(value);
            true
        }
        std::task::Poll::Pending => false,
    };
    block_on_inner(&mut poll);
    output.expect("block_on_inner returns only after poll yields Ready")
}

#[inline(never)]
fn block_on_inner(poll: &mut dyn FnMut(&mut std::task::Context<'_>) -> bool) {
    use std::sync::{Arc, Condvar, Mutex};
    use std::task::{Context, Wake, Waker};

    struct Signal {
        notified: Mutex<bool>,
        condvar: Condvar,
    }

    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            let mut notified = crate::sync::lock_unpoisoned(&self.notified);
            *notified = true;
            self.condvar.notify_one();
        }
    }

    let signal = Arc::new(Signal {
        notified: Mutex::new(false),
        condvar: Condvar::new(),
    });
    let waker = Waker::from(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    while !poll(&mut cx) {
        let mut notified = crate::sync::lock_unpoisoned(&signal.notified);
        while !*notified {
            notified = signal
                .condvar
                .wait(notified)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *notified = false;
    }
}

#[cfg(test)]
mod block_on_tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use super::block_on;

    #[test]
    fn block_on_ready_future_resolves_immediately() {
        assert_eq!(block_on(std::future::ready(42u32)), 42);
    }

    #[test]
    fn block_on_wakes_from_background_thread() {
        struct Threaded {
            done: Arc<AtomicBool>,
            spawned: bool,
        }
        impl Future for Threaded {
            type Output = &'static str;
            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                if self.done.load(Ordering::Acquire) {
                    return Poll::Ready("done");
                }
                if !self.spawned {
                    self.spawned = true;
                    let done = Arc::clone(&self.done);
                    let waker = cx.waker().clone();
                    std::thread::spawn(move || {
                        done.store(true, Ordering::Release);
                        waker.wake();
                    });
                }
                Poll::Pending
            }
        }
        let fut = Threaded {
            done: Arc::new(AtomicBool::new(false)),
            spawned: false,
        };
        assert_eq!(block_on(fut), "done");
    }

    #[test]
    fn block_on_handles_immediate_wake_before_pending_return() {
        struct YieldOnce(bool);
        impl Future for YieldOnce {
            type Output = u8;
            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                if self.0 {
                    Poll::Ready(7)
                } else {
                    self.0 = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            }
        }
        assert_eq!(block_on(YieldOnce(false)), 7);
    }
}
