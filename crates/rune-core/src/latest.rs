//! Latest-wins background requests: a search box or a mention list asks once per keystroke, the
//! work runs off the main thread, and only the newest request's answer lands.

use std::any::Any;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::Waker;
use crate::machine::{Attempt, Seq};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod pool;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use pool::Pool;

/// A latest-wins background request. [`request`](Latest::request) runs a closure off the main
/// thread; when it returns and no newer request (or [`cancel`](Latest::cancel)) came in since,
/// its answer lands and the waker fires once, so `poll` runs and [`take`](Latest::take) hands the
/// answer over once. An answer to an older request is dropped, even when it finishes after a
/// newer one: a stale result never replaces a fresh one.
///
/// With [`debounce`](Latest::debounce), a request waits for that long without a newer one before
/// it starts, so typing runs one search per pause rather than one per key.
///
/// The work runs on a small pool of worker threads shared by every `Latest` in the process (at
/// most four, which exit after ten idle seconds), not a thread per request. A request that
/// hasn't started when a newer one comes in never runs; one already running finishes, and its
/// answer is dropped. Only the closure runs off the main thread: the answer reaches the state
/// in `poll`, on the UI thread. On the web, which has no threads, the work runs as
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
pub struct Latest<T: Send + 'static> {
    inner: Arc<Inner<T>>,
    debounce: Duration,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pool: Arc<Pool>,
}

pub(crate) struct Inner<T> {
    slot: Mutex<Slot<T>>,
    /// Wakes a worker waiting out a debounce when a newer request or a cancel replaces its job.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    changed: Condvar,
}

struct Slot<T> {
    /// Issues each request's attempt, so an answer to an older one never matches.
    seq: Seq,
    request: Request<T>,
    /// A pool task is queued or waiting out a debounce for this slot, and starts whatever is
    /// `Waiting` when it comes due, so a newer request needs no task of its own. Outlives the
    /// request it was submitted for: a cancel leaves the task to wake and find nothing.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    driven: bool,
    /// The key of the last `request_if_changed`; any other request or a cancel clears it.
    key: Option<Box<dyn Any + Send>>,
    /// None once the `Latest` drops, so nothing wakes after.
    waker: Option<Waker>,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    landings: usize,
}

/// The newest request: an answer lands only while this still holds its attempt.
enum Request<T> {
    /// Nothing pending: the newest request landed (its answer, until taken), returned
    /// nothing, panicked or was cancelled.
    Settled(Option<T>),
    /// Waiting out its debounce; a pool task starts it when it comes due.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Waiting(Job<T>),
    /// Running. On the web the task that holds the work also waits out the debounce, so a
    /// request is `Running` from the start.
    Running(Attempt),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct Job<T> {
    attempt: Attempt,
    due: crate::time::Instant,
    work: Box<dyn FnOnce() -> Option<T> + Send>,
}

impl<T> Slot<T> {
    fn new(waker: Option<Waker>) -> Self {
        Slot {
            seq: Seq::default(),
            request: Request::Settled(None),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            driven: false,
            key: None,
            waker,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            landings: 0,
        }
    }

    /// Whether `attempt` is the newest request and still running, so its answer may land.
    fn runs(&self, attempt: Attempt) -> bool {
        matches!(self.request, Request::Running(a) if a == attempt)
    }

    /// A request that supersedes every earlier one, waiting until `due`; any answer not yet
    /// taken is returned for the caller to drop once the slot is unlocked.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn wait(&mut self, due: crate::time::Instant, work: Box<dyn FnOnce() -> Option<T> + Send>) -> Request<T> {
        let attempt = self.seq.next();
        std::mem::replace(&mut self.request, Request::Waiting(Job { attempt, due, work }))
    }

    /// A request that supersedes every earlier one and runs in a task that holds its work.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn run(&mut self) -> (Attempt, Request<T>) {
        let attempt = self.seq.next();
        (attempt, std::mem::replace(&mut self.request, Request::Running(attempt)))
    }

    /// Drops the newest request, running or not; any stored key and answer not yet taken are
    /// returned for the caller to drop once the slot is unlocked.
    fn cancel(&mut self) -> (Option<Box<dyn Any + Send>>, Request<T>) {
        (self.key.take(), std::mem::replace(&mut self.request, Request::Settled(None)))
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
        #[cfg(all(test, not(target_arch = "wasm32")))]
        {
            self.landings += 1;
        }
        if !self.runs(attempt) {
            return (None, out.ok().flatten());
        }
        let answer = out.ok().flatten();
        let landed = answer.is_some();
        self.request = Request::Settled(answer);
        (self.waker.clone().filter(|_| landed), None)
    }
}

/// A slot's guard, recovered after a user key or answer panicked while dropping under it: the
/// panic was the app's, and every later request, take, cancel and drop still runs.
fn guard<T>(slot: &Mutex<Slot<T>>) -> std::sync::MutexGuard<'_, Slot<T>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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

    fn with(waker: Option<Waker>) -> Self {
        let inner = Arc::new(Inner {
            slot: Mutex::new(Slot::new(waker)),
            changed: Condvar::new(),
        });
        Latest {
            inner,
            debounce: Duration::ZERO,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            pool: pool::shared(),
        }
    }

    /// A `Latest` on its own pool, for tests that count its threads.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn on(pool: Arc<Pool>, waker: Option<Waker>) -> Self {
        let mut latest = Self::with(waker);
        latest.pool = pool;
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
        let old = guard(&self.inner.slot).waker.replace(waker);
        drop(old);
    }

    /// Asks for `work(input)` off the main thread, superseding every earlier request: their
    /// answers, landed or not, are dropped unless taken already. Forgets the key of
    /// [`request_if_changed`](Latest::request_if_changed).
    pub fn request<K: Send + 'static>(&self, input: K, work: impl FnOnce(K) -> T + Send + 'static) {
        let slot = guard(&self.inner.slot);
        self.enqueue(slot, None, Box::new(move || Some(work(input))));
    }

    /// [`request`](Latest::request) for work that may have nothing to say: when `work` returns
    /// `None`, nothing lands and the waker doesn't fire, so `poll` doesn't run for it. The
    /// request still supersedes the older ones, so their answers stay dropped, and it stops
    /// being [pending](Latest::is_pending).
    pub fn request_opt<K: Send + 'static>(&self, input: K, work: impl FnOnce(K) -> Option<T> + Send + 'static) {
        let slot = guard(&self.inner.slot);
        self.enqueue(slot, None, Box::new(move || work(input)));
    }

    /// [`request`](Latest::request) for calling from `poll`, or any place that runs more often
    /// than the input changes: does nothing when `key` equals the key of the last request that
    /// was made this way, so work already running isn't restarted and its debounce isn't
    /// pushed back. Otherwise it runs `work` with a clone of `key`, which is also remembered.
    ///
    /// Compared with `==`, so `K` needs `PartialEq`; the stored clone is dropped by the next
    /// request. The key is forgotten by [`request`](Latest::request),
    /// [`request_opt`](Latest::request_opt) and [`cancel`](Latest::cancel), so the same key asks
    /// again after one of them. It is kept when the work panics, returns nothing, or lands:
    /// an unchanged key is never asked twice.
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
        if slot.key.as_ref().and_then(|k| k.downcast_ref::<K>()).is_some_and(|last| last == key) {
            return;
        }
        let input = key.clone();
        self.enqueue(slot, Some(Box::new(key.clone())), Box::new(move || Some(work(input))));
    }

    fn enqueue(
        &self,
        mut slot: std::sync::MutexGuard<'_, Slot<T>>,
        key: Option<Box<dyn Any + Send>>,
        work: Box<dyn FnOnce() -> Option<T> + Send>,
    ) {
        // A user key or answer may panic while dropping: replace without dropping it under the
        // lock, so the slot never holds a value that panicked while dropping, and drop it once
        // unlocked.
        let old_key = std::mem::replace(&mut slot.key, key);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            // A debounce past the clock's range waits a year rather than panicking.
            let now = crate::time::now();
            let horizon = std::time::Duration::from_secs(31_536_000);
            let due = now.checked_add(self.debounce).or_else(|| now.checked_add(horizon)).unwrap_or(now);
            let old_request = slot.wait(due, work);
            self.inner.changed.notify_all();
            let submit = !slot.driven;
            if submit { slot.driven = true; }
            drop(slot);
            if submit && !self.pool.submit(self.inner.clone()) {
                // The OS refused a worker: the newest request waits for the next submit.
                guard(&self.inner.slot).driven = false;
            }
            // The new request is queued first: a panicking user Drop can't strand it undriven.
            drop(old_key);
            drop(old_request);
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let (attempt, old_request) = slot.run();
            drop(slot);
            let (inner, debounce) = (self.inner.clone(), self.debounce);
            wasm_bindgen_futures::spawn_local(async move {
                if !debounce.is_zero() {
                    sleep(debounce).await;
                }
                // On the task fibers, where work that waits on the network doesn't hold the page.
                crate::task::spawn("latest", move || {
                    if guard(&inner.slot).runs(attempt) {
                        inner.land(attempt, Ok(work()));
                    }
                }).ok();
            });
            drop(old_key);
            drop(old_request);
        }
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

    /// Drops every request and any answer not yet taken. A request already running finishes
    /// on its worker, but its answer never lands.
    pub fn cancel(&self) {
        let (old_key, old_request) = guard(&self.inner.slot).cancel();
        self.inner.changed.notify_all();
        drop(old_key);
        drop(old_request);
    }
}

impl<T: Send + 'static> Drop for Latest<T> {
    fn drop(&mut self) {
        let (old_key, old_request, waker) = {
            let mut slot = guard(&self.inner.slot);
            let (old_key, old_request) = slot.cancel();
            let waker = slot.waker.take();
            (old_key, old_request, waker)
        };
        self.inner.changed.notify_all();
        drop(old_key);
        drop(old_request);
        drop(waker);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
struct LandProbe<T>(Arc<Inner<T>>);

#[cfg(all(test, not(target_arch = "wasm32")))]
impl<T> LandProbe<T> {
    fn wait(&self, target: usize) {
        let mut slot = guard(&self.0.slot);
        while slot.landings < target {
            slot = self.0.changed.wait(slot).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl<T> Inner<T> {
    /// A request's outcome: its answer lands, waking once, if it's still the newest; a panic or
    /// a `None` settles it with nothing to land, and no wake.
    fn land(&self, attempt: Attempt, out: Result<Option<T>, ()>) {
        let (waker, stale) = {
            let mut slot = guard(&self.slot);
            let res = slot.land(attempt, out);
            #[cfg(all(test, not(target_arch = "wasm32")))]
            self.changed.notify_all();
            res
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(stale))).ok();
        if let Some(wake) = waker {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).ok();
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn sleep(wait: Duration) {
    let ms = wait.as_millis().min(i32::MAX as u128) as i32;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let set = web_sys::window().map(|w| w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms));
        if !matches!(set, Some(Ok(_))) {
            resolve.call0(&wasm_bindgen::JsValue::NULL).ok();
        }
    });
    wasm_bindgen_futures::JsFuture::from(promise).await.ok();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
