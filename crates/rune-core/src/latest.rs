//! Latest-wins background requests: a search box or a mention list asks once per keystroke, the
//! work runs off the main thread, and only the newest request's answer lands.

use std::any::Any;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::Waker;
use crate::machine::Attempt;

mod core;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod limiter;

#[cfg(all(test, not(target_arch = "wasm32")))]
use self::core::Schedule;
use self::core::SlotCore;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use self::core::{Dispatch, DrivePlan, SlotOps, WaitingMeta};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use self::core::{WebSlot, WebWork};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use limiter::{Drive, Limiter, shared_limiter};

/// A latest-wins background request. [`request`](Latest::request) runs a closure off the main
/// thread; when it returns and no newer request (or [`cancel`](Latest::cancel)) came in since,
/// its answer lands and the waker fires once, so `poll` runs and [`take`](Latest::take) hands the
/// answer over once. An answer to an older request is dropped, even when it finishes after a
/// newer one: a stale result never replaces a fresh one.
///
/// With [`debounce`](Latest::debounce), a request waits for that long without a newer one before
/// it starts, so typing runs one search per pause rather than one per key.
///
/// Natively, debounced waits schedule on [`task::spawn_after`](crate::task::spawn_after) (the
/// shared lazy timer thread, without parking worker threads) and ready work runs on the shared
/// [`task::spawn`](crate::task::spawn) pool behind a process-wide concurrency cap of four. A
/// request that hasn't started when a newer one comes in never runs; one already running finishes,
/// and its answer is dropped. Only the closure runs off the main thread: the answer reaches the
/// state in `poll`, on the UI thread. On the web, which has no threads, the work runs as
/// [`task::spawn`](crate::task::spawn) work after the debounce, where it can wait on the network.
///
/// Dropping a `Latest` cancels it: nothing it asked for lands or wakes the window afterwards.
/// State outlives a closed window (see `App`), so an app that wants a close to stop
/// its requests calls `cancel` from `App::on_close`.
///
/// ```no_run
/// # mod rune {
/// #     pub use rune_core::{Latest, tok::TextStyle};
/// #     pub struct Cx<S>(std::marker::PhantomData<S>);
/// #     pub struct Tx;
/// #     impl Tx { pub fn instant(&mut self) {} }
/// #     #[derive(Default)] pub struct TextEdit { pub text: String }
/// #     pub struct El;
/// #     impl El {
/// #         pub fn on_edit<S>(self, _: impl Fn(&mut S) -> &mut TextEdit) -> Self { self }
/// #         pub fn on_input_change<S>(self, _: impl Fn(&mut S, &mut Tx)) -> Self { self }
/// #         pub fn child(self, _: El) -> Self { self }
/// #         pub fn children(self, _: impl IntoIterator<Item = El>) -> Self { self }
/// #     }
/// #     pub fn col() -> El { El }
/// #     pub fn text(_: impl Into<String>) -> El { El }
/// #     pub fn text_input(_: &TextEdit, _: TextStyle) -> El { El }
/// #     pub struct AppSpec<S> {
/// #         pub setup: Option<fn(&mut S, rune_core::Waker)>,
/// #         pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
/// #         pub init: fn() -> S,
/// #         pub view: fn(&S, &mut Cx<S>) -> El,
/// #     }
/// #     impl<S> AppSpec<S> {
/// #         pub fn new(_: &str, _: (f32, f32), init: fn() -> S, view: fn(&S, &mut Cx<S>) -> El) -> Self {
/// #             Self { setup: None, poll: None, init, view }
/// #         }
/// #     }
/// #     pub fn run<S>(_: AppSpec<S>) {}
/// # }
/// use std::time::Duration;
/// use rune::{AppSpec, Cx, El, Latest, TextEdit, TextStyle, Tx, col, text, text_input};
///
/// #[derive(Default)]
/// struct Search { query: TextEdit, hits: Vec<String>, results: Latest<Vec<String>> }
///
/// // Built in `init`, so the debounce is set once; `setup` attaches the waker.
/// fn init() -> Search {
///     Search { results: Latest::default().debounce(Duration::from_millis(60)), ..Search::default() }
/// }
///
/// fn find(query: &str) -> Vec<String> { // blocking IO: an index, a socket, a database
///     vec![format!("{query}.md")]
/// }
///
/// fn view(s: &Search, _: &mut Cx<Search>) -> El {
///     let field = text_input(&s.query, TextStyle::new(14.0, 400.0))
///         .on_edit(|s: &mut Search| &mut s.query)
///         .on_input_change(|s: &mut Search, _| {
///             s.results.request(s.query.text.clone(), |q| find(&q));
///         });
///     col().child(field).children(s.hits.iter().map(|h| text(h.clone())))
/// }
///
/// fn main() {
///     rune::run(AppSpec {
///         // The waker runs `poll` when an answer lands.
///         setup: Some(|s: &mut Search, waker| s.results.set_waker(waker)),
///         // True only when an answer landed, so an idle window draws nothing.
///         poll: Some(|s: &mut Search, _, tx: &mut Tx| {
///             let Some(hits) = s.results.take() else { return false };
///             s.hits = hits;
///             tx.instant();
///             true
///         }),
///         ..AppSpec::new("Search", (480.0, 640.0), init, view)
///     });
/// }
/// ```
///
/// ## Drop timing and expensive answers (native)
///
/// `Latest` always releases its slot lock before running any destructor, so a slow or panicking
/// `Drop` never stalls or poisons the slot. Natively, the thread that runs a destructor depends
/// on the request's state:
///
/// - **Calling thread (synchronously):** [`request`](Latest::request),
///   [`request_opt`](Latest::request_opt), [`request_if_changed`](Latest::request_if_changed),
///   [`cancel`](Latest::cancel), and dropping the `Latest` drop any landed-but-untaken answer,
///   any queued or debounced job that has not started yet (its closure and captured input), and
///   any replaced [`request_if_changed`](Latest::request_if_changed) key before returning.
/// - **Worker thread:** a request already running when cancelled, superseded, or dropped finishes
///   on its worker, and its discarded answer drops on that worker thread outside the slot lock.
/// - **App-owned values:** once [`take`](Latest::take) hands an answer to `poll`, replacing or
///   clearing that state later also drops it on the UI thread.
///
/// Synchronous destruction is kept as the default because drop ordering and drop panics are
/// observable and small answers avoid extra synchronization. On the web (`wasm32-unknown-unknown`)
/// there are no OS threads, so all drops run on the main thread.
///
/// When `T` is expensive to destroy (such as a large `Vec<String>` or `TreeModel`), opt into
/// bounded background disposal by wrapping `T` in [`task::DeferDrop`](crate::task::DeferDrop)
/// (or [`task::DropQueue::defer`](crate::task::DropQueue::defer) for a custom bound). It borrows
/// one worker from the shared [`task::spawn`](crate::task::spawn) pool only while items are
/// pending (running any hook registered with [`task::on_idle`](crate::task::on_idle) after
/// [`task::IDLE`](crate::task::IDLE) of quiet, at most once per
/// [`task::IDLE_MIN_GAP`](crate::task::IDLE_MIN_GAP), and on worker exit after work). If disposal
/// falls behind and `bound` values are already queued behind the one currently being dropped,
/// overflow values drop synchronously on the caller instead of blocking or growing memory without
/// limit:
///
/// ```
/// # use std::sync::{Arc, mpsc};
/// # use std::time::Duration;
/// use rune_core::{Latest, task::{DeferDrop, DropQueue}};
///
/// let drops = DropQueue::new(2);
/// let (wake_tx, wake_rx) = mpsc::channel();
/// let results = Latest::new(Arc::new(move || { wake_tx.send(()).ok(); }));
///
/// // 1. Superseding an unread answer: `Latest` drops the old `DeferDrop` on the caller,
/// //    which hands the inner `Vec<String>` to the bounded disposal worker.
/// let d = drops.clone();
/// results.request("a", move |q| d.defer(vec![q.to_owned(); 1024]));
/// wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
/// results.request("b", |q| DeferDrop::new(vec![q.to_owned(); 1024]));
/// wake_rx.recv_timeout(Duration::from_secs(5)).unwrap();
///
/// // 2. App-owned value: `take()` keeps the wrapper, so overwriting or dropping it later
/// //    in `poll` offloads its destructor through the same bounded queue.
/// let mut shown: Option<DeferDrop<Vec<String>>> = results.take();
/// assert_eq!(shown.as_deref().map(Vec::len), Some(1024));
/// shown = None;
/// # drop(shown);
///
/// // 3. Already-running job: cancelling while it runs lets the worker drop `DeferDrop`
/// //    directly on that worker without consuming a disposal-queue slot.
/// let (started_tx, started_rx) = mpsc::channel();
/// let (go_tx, go_rx) = mpsc::channel();
/// results.request("c", move |q| {
///     started_tx.send(()).ok();
///     go_rx.recv().ok();
///     DeferDrop::new(vec![q.to_owned(); 1024])
/// });
/// started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
/// results.cancel();
/// go_tx.send(()).ok();
/// ```
pub struct Latest<T: Send + 'static> {
    inner: Arc<Inner<T>>,
    debounce: Duration,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    limiter: Arc<Limiter>,
}

pub(crate) struct Inner<T> {
    slot: Mutex<Slot<T>>,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    landed: std::sync::Condvar,
}

struct Slot<T> {
    request: Request<T>,
    core: SlotCore,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl<T> std::ops::Deref for Slot<T> {
    type Target = SlotCore;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl<T> std::ops::DerefMut for Slot<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

/// The newest request: an answer lands only while this still holds its attempt.
enum Request<T> {
    /// Nothing pending: the newest request landed (its answer, until taken), returned
    /// nothing, panicked or was cancelled.
    Settled(Option<T>),
    /// Waiting out its debounce or queued on the concurrency limiter.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Waiting(Job<T>),
    /// Running. On the web the task that holds the work also waits out the debounce, so a
    /// request is `Running` from the start.
    Running(Attempt),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl<T> Request<T> {
    fn waiting_meta(&self) -> Option<WaitingMeta> {
        match self {
            Request::Waiting(job) => Some(WaitingMeta { attempt: job.attempt, due: job.due }),
            _ => None,
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct Job<T> {
    attempt: Attempt,
    due: crate::time::Instant,
    work: Box<dyn FnOnce() -> Option<T> + Send>,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
impl<T: Send + 'static> Inner<T> {
    fn handle_submit_failure(
        self: &Arc<Self>,
        failed_epoch: u64,
        failed_attempt: Option<Attempt>,
        limiter: &Arc<Limiter>,
    ) {
        self::core::handle_submit_failure(self, failed_epoch, failed_attempt, limiter);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl<T: Send + 'static> SlotOps for Arc<Inner<T>> {
    fn clone_drive(&self) -> Arc<dyn Drive> {
        Arc::<Inner<T>>::clone(self)
    }

    fn with_slot(&self, f: &mut dyn FnMut(&mut SlotCore, Option<WaitingMeta>) -> bool) {
        let (old_key, old_request) = {
            let mut slot = guard(&self.slot);
            let s = &mut *slot;
            let waiting = s.request.waiting_meta();
            if f(&mut s.core, waiting) {
                s.cancel()
            } else {
                (None, Request::Settled(None))
            }
        };
        self::core::drop_key(old_key);
        drop(old_request);
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl<T: Send + 'static> Drive for Inner<T> {
    fn on_debounce(self: Arc<Self>, timer_gen: u64, limiter: &Arc<Limiter>) {
        self::core::on_debounce(&self, timer_gen, limiter);
    }

    fn drive(self: Arc<Self>, limiter: &Arc<Limiter>) {
        let step = {
            let mut slot = guard(&self.slot);
            let s = &mut *slot;
            match s.core.plan_drive(s.request.waiting_meta()) {
                DrivePlan::Idle => return,
                DrivePlan::Reschedule { delay, epoch, attempt } => {
                    Err((attempt, Dispatch::After(delay, epoch)))
                }
                DrivePlan::Start => {
                    let Some(job) = s.start() else { return };
                    Ok(job)
                }
            }
        };
        let job = match step {
            Ok(job) => job,
            Err((attempt, dispatch)) => {
                self::core::dispatch_enqueue(&self, limiter, attempt, dispatch, None);
                return;
            }
        };
        // A panic prints through the hook and settles the request; the worker carries on.
        let mut work = Some(job.work);
        let mut answer = None;
        let ok = self::core::run_quietly(&mut || {
            if let Some(f) = work.take() {
                answer = f();
            }
        });
        self.land(job.attempt, if ok { Ok(answer) } else { Err(()) });
    }

    fn abort_queued(self: Arc<Self>) {
        self::core::abort_queued(&self);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
struct WebTask<T, F> {
    inner: Arc<Inner<T>>,
    work: F,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl<T: Send + 'static, F: FnOnce() -> Option<T> + Send + 'static> WebWork for WebTask<T, F> {
    fn run(self: Box<Self>, attempt: Attempt) {
        let WebTask { inner, work } = *self;
        let mut work = Some(work);
        inner.run_web(attempt, &mut || work.take().and_then(|f| f()));
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl<T: Send + 'static> WebSlot for Inner<T> {
    fn abort_attempt(&self, attempt: Attempt) {
        let (dropped_key, dropped_request) = {
            let mut slot = guard(&self.slot);
            if slot.runs(attempt) {
                slot.cancel()
            } else {
                (None, Request::Settled(None))
            }
        };
        self::core::drop_key(dropped_key);
        drop(dropped_request);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl<T: Send + 'static> Inner<T> {
    #[inline(never)]
    fn run_web(&self, attempt: Attempt, work: &mut dyn FnMut() -> Option<T>) {
        if !guard(&self.slot).runs(attempt) {
            return;
        }
        let mut answer = None;
        let ok = self::core::run_quietly(&mut || answer = work());
        self.land(attempt, if ok { Ok(answer) } else { Err(()) });
    }
}

impl<T> Slot<T> {
    fn new(waker: Option<Waker>) -> Self {
        Slot {
            request: Request::Settled(None),
            core: SlotCore::new(waker),
        }
    }

    /// Whether `attempt` is the newest request and still running, so its answer may land.
    fn runs(&self, attempt: Attempt) -> bool {
        matches!(self.request, Request::Running(a) if a == attempt)
    }

    /// A request that supersedes every earlier one, waiting until `due`; any answer not yet
    /// taken is returned for the caller to drop once the slot is unlocked.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn wait(&mut self, due: crate::time::Instant, work: Box<dyn FnOnce() -> Option<T> + Send>) -> Request<T> {
        let attempt = self.core.seq.next();
        std::mem::replace(&mut self.request, Request::Waiting(Job { attempt, due, work }))
    }

    /// A request that supersedes every earlier one and runs in a task that holds its work.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn run(&mut self) -> (Attempt, Request<T>) {
        let attempt = self.core.seq.next();
        (attempt, std::mem::replace(&mut self.request, Request::Running(attempt)))
    }

    /// Drops the newest request, running or not; any stored key and answer not yet taken are
    /// returned for the caller to drop once the slot is unlocked.
    fn cancel(&mut self) -> (Option<Box<dyn Any + Send>>, Request<T>) {
        (self.core.key.take(), std::mem::replace(&mut self.request, Request::Settled(None)))
    }

    /// Starts the waiting request: its job, which now runs as `Running`.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn start(&mut self) -> Option<Job<T>> {
        match std::mem::replace(&mut self.request, Request::Settled(None)) {
            Request::Waiting(job) => {
                self.request = Request::Running(job.attempt);
                Some(job)
            }
            other => {
                self.request = other;
                None
            }
        }
    }

    /// A request's outcome. Settles it if it's still the newest, returning the waker to call
    /// when an answer landed and any superseded answer to drop once unlocked; a panic or a
    /// `None` settles with nothing to land.
    fn land(&mut self, attempt: Attempt, out: Result<Option<T>, ()>) -> (Option<Waker>, Option<T>) {
        let answer = out.ok().flatten();
        let running = self.runs(attempt);
        let waker = self.core.record_landing(running, answer.is_some());
        if !running {
            return (None, answer);
        }
        self.request = Request::Settled(answer);
        (waker, None)
    }
}

/// A slot's guard, recovered after a user key or answer panicked while dropping under it: the
/// panic was the app's, and every later request, take, cancel and drop still runs.
#[inline(never)]
fn guard<T>(slot: &Mutex<Slot<T>>) -> std::sync::MutexGuard<'_, Slot<T>> {
    slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl<T: Send + 'static> Default for Latest<T> {
    /// A `Latest` with no waker: answers land, and wait for the next `poll` that something else
    /// brings. State built in `init` starts with this; `setup` attaches the waker with
    /// [`set_waker`](Latest::set_waker).
    fn default() -> Self {
        Self::with(None)
    }
}

impl<T: Send + 'static> Latest<T> {
    /// A `Latest` that calls `waker` once each time an answer lands: the one `AppSpec::setup`
    /// hands over, or `Arc::new(move || handle.wake())` with an `AppHandle`.
    pub fn new(waker: Waker) -> Self {
        Self::with(Some(waker))
    }

    #[inline(never)]
    fn with(waker: Option<Waker>) -> Self {
        let inner = Arc::new(Inner {
            slot: Mutex::new(Slot::new(waker)),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            landed: std::sync::Condvar::new(),
        });
        Latest {
            inner,
            debounce: Duration::ZERO,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            limiter: shared_limiter(),
        }
    }

    /// A `Latest` on its own concurrency limiter, for tests that check bounds and refusal recovery.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn on(limiter: Arc<Limiter>, waker: Option<Waker>) -> Self {
        let mut latest = Self::with(waker);
        latest.limiter = limiter;
        latest
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn pending_due(&self) -> Option<crate::time::Instant> {
        match &guard(&self.inner.slot).request {
            Request::Waiting(job) => Some(job.due),
            _ => None,
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn land_probe(&self) -> LandProbe<T> {
        LandProbe(self.inner.clone())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn wait_landings(&self, target: usize) {
        self.land_probe().wait(target);
    }

    /// Starts each request only after `wait` passes with no newer one. Zero (the default) starts
    /// it at once.
    pub fn debounce(mut self, wait: Duration) -> Self {
        self.debounce = wait;
        self
    }

    /// Attaches or replaces the waker, for a `Latest` built in `init` (with
    /// [`default`](Latest::default) and [`debounce`](Latest::debounce)) that gets its waker in
    /// `AppSpec::setup`. Pending requests, an answer not yet taken, the debounce and the key
    /// of [`request_if_changed`](Latest::request_if_changed) all stay. A request that lands
    /// after the call wakes the new waker.
    pub fn set_waker(&self, waker: Waker) {
        let old = guard(&self.inner.slot).core.waker.replace(waker);
        self::core::drop_waker(old);
    }

    /// Asks for `work(input)` off the main thread, superseding every earlier request: their
    /// answers, landed or not, are dropped unless taken already. Forgets the key of
    /// [`request_if_changed`](Latest::request_if_changed).
    ///
    /// Natively, after releasing the slot lock, any replaced key, unstarted waiting job, or
    /// landed-but-untaken answer drops synchronously on the calling thread; an already-running
    /// job drops its discarded answer on its worker thread (see [`Latest`] for opt-in bounded
    /// background disposal of expensive answers).
    pub fn request<K: Send + 'static>(&self, input: K, work: impl FnOnce(K) -> T + Send + 'static) {
        self.enqueue_unkeyed(self.box_work(move || Some(work(input))));
    }

    /// [`request`](Latest::request) for work that may have nothing to say: when `work` returns
    /// `None`, nothing lands and the waker doesn't fire, so `poll` doesn't run for it. The
    /// request still supersedes the older ones (with the same drop timing as
    /// [`request`](Latest::request)), so their answers stay dropped, and it stops being
    /// [pending](Latest::is_pending).
    pub fn request_opt<K: Send + 'static>(&self, input: K, work: impl FnOnce(K) -> Option<T> + Send + 'static) {
        self.enqueue_unkeyed(self.box_work(move || work(input)));
    }

    /// [`request`](Latest::request) for calling from `poll`, or any place that runs more often
    /// than the input changes: does nothing when `key` equals the key of the last request that
    /// was made this way, so work already running isn't restarted and its debounce isn't
    /// pushed back. Otherwise it runs `work` with a clone of `key`, which is also remembered.
    ///
    /// Compared with `==`, so `K` needs `PartialEq`; the stored clone (along with any superseded
    /// unstarted job or untaken answer) drops synchronously on the calling thread outside the
    /// slot lock when replaced by a newer request. The key is forgotten by
    /// [`request`](Latest::request), [`request_opt`](Latest::request_opt) and
    /// [`cancel`](Latest::cancel), so the same key asks again after one of them. It is kept when
    /// the work panics, returns nothing, or lands: an unchanged key is never asked twice.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rune_core::Latest;
    /// # struct Query { text: String }
    /// # struct Index;
    /// # impl Index { fn search(&self, q: &str) -> Vec<String> { vec![q.to_owned()] } }
    /// # struct State { query: Query, results: Latest<Vec<String>> }
    /// # let s = State { query: Query { text: "hi".into() }, results: Latest::default() };
    /// # let index = Arc::new(Index);
    /// // poll: runs every frame the query could have changed.
    /// s.results.request_if_changed(&s.query.text, move |q| index.search(&q));
    /// ```
    pub fn request_if_changed<K: Clone + PartialEq + Send + 'static>(
        &self,
        key: &K,
        work: impl FnOnce(K) -> T + Send + 'static,
    ) {
        let slot = guard(&self.inner.slot);
        if slot.core.key.as_ref().and_then(|k| k.downcast_ref::<K>()).is_some_and(|last| last == key) {
            return;
        }
        let input = key.clone();
        self.enqueue(slot, Some(Box::new(key.clone())), self.box_work(move || Some(work(input))));
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    fn box_work(&self, work: impl FnOnce() -> Option<T> + Send + 'static) -> Box<dyn FnOnce() -> Option<T> + Send> {
        Box::new(work)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    fn box_work(&self, work: impl FnOnce() -> Option<T> + Send + 'static) -> Box<dyn WebWork> {
        Box::new(WebTask { inner: Arc::clone(&self.inner), work })
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline(never)]
    fn enqueue_unkeyed(&self, work: Box<dyn FnOnce() -> Option<T> + Send>) {
        let slot = guard(&self.inner.slot);
        self.enqueue(slot, None, work);
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline(never)]
    fn enqueue_unkeyed(&self, work: Box<dyn WebWork>) {
        let slot = guard(&self.inner.slot);
        self.enqueue(slot, None, work);
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline(never)]
    fn enqueue(
        &self,
        mut slot: std::sync::MutexGuard<'_, Slot<T>>,
        key: Option<Box<dyn Any + Send>>,
        work: Box<dyn FnOnce() -> Option<T> + Send>,
    ) {
        let plan = slot.core.plan_enqueue(key, self.debounce);
        let old_request = std::mem::replace(
            &mut slot.request,
            Request::Waiting(Job { attempt: plan.attempt, due: plan.due, work }),
        );
        drop(slot);
        self::core::dispatch_enqueue(&self.inner, &self.limiter, plan.attempt, plan.dispatch, plan.old_key);
        drop(old_request);
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline(never)]
    fn enqueue(
        &self,
        mut slot: std::sync::MutexGuard<'_, Slot<T>>,
        key: Option<Box<dyn Any + Send>>,
        work: Box<dyn WebWork>,
    ) {
        let old_key = std::mem::replace(&mut slot.core.key, key);
        let (attempt, old_request) = slot.run();
        drop(slot);
        let handle: Arc<Inner<T>> = Arc::clone(&self.inner);
        self::core::spawn_web(self.debounce, attempt, handle, work, old_key);
        drop(old_request);
    }

    /// The newest request's answer, once: `Some` the first time after it lands, then `None`
    /// until another does. Call it from `poll` and return whether it gave one.
    pub fn take(&self) -> Option<T> {
        match &mut guard(&self.inner.slot).request {
            Request::Settled(answer) => answer.take(),
            _ => None,
        }
    }

    /// Whether the newest request is still waiting out its debounce or running: its answer
    /// hasn't landed, and it wasn't cancelled.
    ///
    /// Becomes `false` as soon as the worker lands an answer in the slot, before `poll` has
    /// consumed it with [`take`](Latest::take). Use [`has_ready`](Latest::has_ready) to check
    /// for a landed-but-untaken answer, or [`is_busy`](Latest::is_busy) for a single-lock check
    /// that stays `true` until the answer is both landed and taken.
    pub fn is_pending(&self) -> bool {
        !matches!(guard(&self.inner.slot).request, Request::Settled(_))
    }

    /// Whether an answer to the newest request has landed in the slot and has not yet been
    /// consumed by [`take`](Latest::take).
    ///
    /// Read-only: does not consume or clone the answer. Returns `false` while a request is still
    /// [pending](Latest::is_pending), after [`take`](Latest::take) or [`cancel`](Latest::cancel),
    /// or when the newest request panicked or returned `None` from
    /// [`request_opt`](Latest::request_opt).
    pub fn has_ready(&self) -> bool {
        matches!(guard(&self.inner.slot).request, Request::Settled(Some(_)))
    }

    /// Whether the newest request is still [pending](Latest::is_pending) or has a landed answer
    /// waiting to be consumed by [`take`](Latest::take) ([`has_ready`](Latest::has_ready)).
    ///
    /// Checked under a single slot lock, so it never flickers `false` between a worker landing
    /// an answer and `poll` taking it, or when a newer request supersedes an untaken answer.
    /// Use `!latest.is_busy()` in headless `App::settle_ready` predicates (and loading UI) so
    /// capture waits until the newest request has both completed and been applied by `poll`.
    pub fn is_busy(&self) -> bool {
        !matches!(guard(&self.inner.slot).request, Request::Settled(None))
    }

    /// Drops every request and any answer not yet taken, releasing the slot lock first.
    ///
    /// Natively, any stored key, unstarted waiting job, or landed-but-untaken answer drops
    /// synchronously on the calling thread before `cancel` returns; a request already running
    /// finishes on its worker and drops its discarded answer there (see [`Latest`] for opt-in
    /// bounded background disposal of expensive answers).
    pub fn cancel(&self) {
        let (old_key, old_request) = guard(&self.inner.slot).cancel();
        self::core::drop_key(old_key);
        drop(old_request);
    }
}

impl<T: Send + 'static> Drop for Latest<T> {
    /// Cancels the slot, clears the waker, and releases the slot lock before dropping any stored
    /// key, unstarted waiting job, or landed-but-untaken answer synchronously on the calling
    /// thread (see [`Latest`] for opt-in bounded background disposal).
    fn drop(&mut self) {
        let (old_key, old_request, waker) = {
            let mut slot = guard(&self.inner.slot);
            let (old_key, old_request) = slot.cancel();
            let waker = slot.core.waker.take();
            (old_key, old_request, waker)
        };
        self::core::drop_key(old_key);
        drop(old_request);
        self::core::drop_waker(waker);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
struct LandProbe<T>(Arc<Inner<T>>);

#[cfg(all(test, not(target_arch = "wasm32")))]
impl<T> LandProbe<T> {
    fn wait(&self, target: usize) {
        let mut slot = guard(&self.0.slot);
        while slot.core.landings < target {
            slot = self.0.landed.wait(slot).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl<T> Inner<T> {
    /// A request's outcome: its answer lands, waking once, if it's still the newest; a panic or
    /// a `None` settles it with nothing to land, and no wake.
    fn land(&self, attempt: Attempt, out: Result<Option<T>, ()>) {
        let (waker, mut stale) = {
            let mut slot = guard(&self.slot);
            let res = slot.land(attempt, out);
            #[cfg(all(test, not(target_arch = "wasm32")))]
            self.landed.notify_all();
            res
        };
        self::core::finish_land(&mut || drop(stale.take()), waker);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod drop_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod refusal_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
