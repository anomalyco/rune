//! Pure `rune::machine` chunk-loader state machine for lazy WebAssembly code splitting.
//!
//! [`SplitLoader`] deduplicates concurrent callers per logical chunk onto a single fenced in-flight
//! fetch, enforces virtual-clock deadlines ([`DEFAULT_SPLIT_DEADLINE`] by default), validates the
//! loaded chunk's `build_id` against the running main module ([`SplitError::Stale`] on mismatch),
//! and resets failed chunks cleanly so later calls retry.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::machine::{Attempt, Effects, Seq};

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
use core::{future::Future, pin::Pin, task::{Context, Poll}};

use super::error::SplitError;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) use super::web::EnsureLoaded;

/// Default deadline applied to an in-flight split chunk load (15 seconds).
pub const DEFAULT_SPLIT_DEADLINE: Duration = Duration::from_secs(15);

type StaleBuildWaker = Arc<dyn Fn() + Send + Sync>;

static STALE_BUILD_LATCHED: AtomicBool = AtomicBool::new(false);
static STALE_BUILD_WAKER: Mutex<Option<StaleBuildWaker>> = Mutex::new(None);

#[cfg(test)]
pub(crate) static STALE_TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_stale_waker() -> std::sync::MutexGuard<'static, Option<StaleBuildWaker>> {
    STALE_BUILD_WAKER
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

/// Returns `true` once any split chunk load in this process has failed with
/// [`SplitError::Stale`] (for example after a deployment replaced hashed chunks on the server).
///
/// The latch stays `true` until [`reset_stale_build`] is called so apps can render a persistent
/// reload banner even after individual [`super::SplitSlot`]s settle.
#[inline]
pub fn stale_build() -> bool {
    STALE_BUILD_LATCHED.load(Ordering::Acquire)
}

/// Registers a process-wide waker invoked once when [`stale_build`] transitions from `false` to
/// `true`.
///
/// If the stale-build latch is already `true` when this waker is registered, the waker is invoked
/// immediately (strictly outside the internal mutex lock).
pub fn set_stale_build_waker(waker: crate::Waker) {
    let (prev, already_latched) = {
        let mut guard = lock_stale_waker();
        let prev = guard.replace(Arc::clone(&waker));
        let already_latched = STALE_BUILD_LATCHED.load(Ordering::Acquire);
        (prev, already_latched)
    };
    drop(prev);
    if already_latched {
        catch_unwind(AssertUnwindSafe(|| waker())).ok();
    }
}

/// Resets the process-wide stale-build latch to `false` and clears any registered stale-build
/// waker.
pub fn reset_stale_build() {
    let prev = {
        let mut guard = lock_stale_waker();
        STALE_BUILD_LATCHED.store(false, Ordering::Release);
        guard.take()
    };
    drop(prev);
}

/// Latches the process-wide stale-build flag and invokes any registered waker once on the
/// `false -> true` transition, strictly outside the internal mutex lock.
pub(crate) fn note_stale_build() {
    if STALE_BUILD_LATCHED.load(Ordering::Acquire) {
        return;
    }
    let waker = {
        let guard = lock_stale_waker();
        if STALE_BUILD_LATCHED.swap(true, Ordering::AcqRel) {
            return;
        }
        guard.clone()
    };
    if let Some(wake) = waker {
        catch_unwind(AssertUnwindSafe(|| wake())).ok();
    }
}

/// Required length of a split build identifier (16 lowercase ASCII hex characters).
pub const BUILD_ID_LEN: usize = 16;

/// Returns `true` iff `id` is exactly 16 lowercase ASCII hexadecimal characters.
#[inline]
pub fn is_valid_build_id(id: &str) -> bool {
    id.len() == BUILD_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Validates a chunk's reported build identifier under the 16-char lowercase hex contract.
///
/// Both `found` and any present `expected` identifier must satisfy [`is_valid_build_id`] and
/// match; missing, malformed, or mismatched IDs fail closed with [`SplitError::Stale`].
pub fn validate_chunk_build_id(
    expected: Option<&str>,
    found: Option<&str>,
) -> Result<Box<str>, SplitError> {
    let found_str = found.unwrap_or("");
    let expected_str = expected.unwrap_or("");
    if !is_valid_build_id(found_str) {
        return Err(SplitError::stale(expected_str, found_str));
    }
    if let Some(exp) = expected {
        if !is_valid_build_id(exp) || found_str != exp {
            return Err(SplitError::stale(exp, found_str));
        }
    }
    Ok(Box::from(found_str))
}

/// Opaque caller handle used to correlate [`SplitEvent::Request`] with [`SplitEffect::Resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallerId(pub u64);

/// Observable load status of a logical split chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkState {
    /// Not yet loaded, or cleanly reset after a previous failure.
    Unloaded,
    /// A single fetch attempt is in flight with `waiters` concurrent callers attached.
    Loading { attempt: Attempt, waiters: usize },
    /// Loaded and verified against the main build identifier.
    Loaded,
}

#[derive(Debug)]
enum ChunkPhase {
    Loading {
        attempt: Attempt,
        deadline_at: f64,
        waiters: Vec<CallerId>,
    },
    Loaded,
}

/// Inputs that advance [`SplitLoader`].
#[derive(Clone, Debug, PartialEq)]
pub enum SplitEvent {
    /// A caller requested `chunk` at virtual clock time `now` (seconds).
    Request {
        caller: CallerId,
        chunk: Box<str>,
        now: f64,
    },
    /// Background prefetch requested `chunk` at virtual clock time `now` (seconds) without
    /// attaching a foreground waiter.
    Prefetch {
        chunk: Box<str>,
        now: f64,
    },
    /// The transport finished fetching and compiling `chunk` for `attempt` with `build_id`.
    Fetched {
        chunk: Box<str>,
        attempt: Attempt,
        build_id: Box<str>,
    },
    /// The transport reported an error for `attempt`.
    Failed {
        chunk: Box<str>,
        attempt: Attempt,
        error: SplitError,
    },
    /// Virtual clock advanced to `now` (seconds); expires any in-flight chunks past deadline.
    Tick { now: f64 },
}

/// Side effects requested by [`SplitLoader::step`] for the host or browser runtime to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum SplitEffect {
    /// Start a single transport fetch for `chunk`, fenced by `attempt` and due at `deadline_at`.
    StartFetch {
        chunk: Box<str>,
        attempt: Attempt,
        deadline_at: f64,
    },
    /// Schedule a virtual-clock deadline wake for `chunk` at `deadline_at` (seconds).
    WakeAt {
        chunk: Box<str>,
        attempt: Attempt,
        deadline_at: f64,
    },
    /// Deliver the load outcome for `chunk` to a waiting `caller`.
    Resolve {
        caller: CallerId,
        chunk: Box<str>,
        result: Result<(), SplitError>,
    },
}

/// Pure chunk-loader state machine built on [`rune_core::machine`].
///
/// Never reads a system clock; every deadline is tracked in caller-supplied virtual seconds (`f64`).
#[derive(Debug)]
pub struct SplitLoader {
    build_id: Box<str>,
    deadline: Duration,
    seq: Seq,
    next_caller: u64,
    chunks: HashMap<Box<str>, ChunkPhase>,
}

impl SplitLoader {
    /// Creates a new loader expecting chunks built with `build_id` and [`DEFAULT_SPLIT_DEADLINE`].
    pub fn new(build_id: impl Into<Box<str>>) -> Self {
        Self {
            build_id: build_id.into(),
            deadline: DEFAULT_SPLIT_DEADLINE,
            seq: Seq::new(),
            next_caller: 0,
            chunks: HashMap::new(),
        }
    }

    /// Configures the per-load deadline on this loader.
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Updates the deadline applied to subsequent chunk loads.
    pub fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }

    /// Returns the configured per-load deadline.
    pub const fn deadline(&self) -> Duration {
        self.deadline
    }

    /// Returns the main module's expected build identifier.
    pub fn build_id(&self) -> &str {
        &self.build_id
    }

    /// Updates the expected build identifier (used when the browser shell pins the build ID from
    /// the first verified chunk load).
    pub fn set_build_id(&mut self, build_id: impl Into<Box<str>>) {
        self.build_id = build_id.into();
    }

    /// Allocates a fresh [`CallerId`] for a new chunk load request.
    pub fn next_caller(&mut self) -> CallerId {
        self.next_caller = self.next_caller.wrapping_add(1);
        CallerId(self.next_caller)
    }

    /// Returns the current [`ChunkState`] for `chunk`.
    pub fn state(&self, chunk: &str) -> ChunkState {
        match self.chunks.get(chunk) {
            None => ChunkState::Unloaded,
            Some(ChunkPhase::Loaded) => ChunkState::Loaded,
            Some(ChunkPhase::Loading {
                attempt, waiters, ..
            }) => ChunkState::Loading {
                attempt: *attempt,
                waiters: waiters.len(),
            },
        }
    }

    /// Returns `true` when `chunk` is already loaded and verified (O(1) cache lookup).
    pub fn is_loaded(&self, chunk: &str) -> bool {
        matches!(self.chunks.get(chunk), Some(ChunkPhase::Loaded))
    }

    /// Returns the number of chunks currently loaded and cached.
    pub fn loaded_count(&self) -> usize {
        self.chunks
            .values()
            .filter(|phase| matches!(phase, ChunkPhase::Loaded))
            .count()
    }

    /// Returns the number of chunks currently in flight.
    pub fn in_flight_count(&self) -> usize {
        self.chunks
            .values()
            .filter(|phase| matches!(phase, ChunkPhase::Loading { .. }))
            .count()
    }

    /// Returns the earliest in-flight deadline timestamp (seconds), if any chunk is loading.
    pub fn next_deadline(&self) -> Option<f64> {
        self.chunks
            .values()
            .filter_map(|phase| match phase {
                ChunkPhase::Loading { deadline_at, .. } => Some(*deadline_at),
                ChunkPhase::Loaded => None,
            })
            .reduce(f64::min)
    }

    /// Advances the state machine by one [`SplitEvent`] and returns all resulting [`SplitEffect`]s.
    pub fn step(&mut self, event: SplitEvent) -> Effects<SplitEffect> {
        let (effects, saw_stale) = self.step_inner(event);
        if saw_stale {
            note_stale_build();
        }
        effects
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn step_unlatched(&mut self, event: SplitEvent) -> (Effects<SplitEffect>, bool) {
        self.step_inner(event)
    }

    fn step_inner(&mut self, event: SplitEvent) -> (Effects<SplitEffect>, bool) {
        match event {
            SplitEvent::Request { caller, chunk, now } => {
                (self.on_request(caller, chunk, now), false)
            }
            SplitEvent::Prefetch { chunk, now } => (self.on_prefetch(chunk, now), false),
            SplitEvent::Fetched {
                chunk,
                attempt,
                build_id,
            } => self.on_fetched(chunk, attempt, build_id),
            SplitEvent::Failed {
                chunk,
                attempt,
                error,
            } => self.on_failed(chunk, attempt, error),
            SplitEvent::Tick { now } => (self.on_tick(now), false),
        }
    }

    /// Convenience wrapper for [`SplitEvent::Request`].
    pub fn request(
        &mut self,
        caller: CallerId,
        chunk: impl Into<Box<str>>,
        now: f64,
    ) -> Effects<SplitEffect> {
        self.step(SplitEvent::Request {
            caller,
            chunk: chunk.into(),
            now,
        })
    }

    /// Convenience wrapper for [`SplitEvent::Prefetch`].
    ///
    /// Strict O(1) no-op when `chunk` is empty, already loading, or already loaded. Otherwise
    /// starts a single fenced fetch with zero foreground waiters so any subsequent foreground
    /// [`Self::request`] coalesces onto the same in-flight fetch.
    pub fn prefetch(&mut self, chunk: impl AsRef<str>, now: f64) -> Effects<SplitEffect> {
        let name = chunk.as_ref();
        if name.is_empty() || self.chunks.contains_key(name) {
            return Effects::none();
        }
        self.step(SplitEvent::Prefetch {
            chunk: Box::from(name),
            now,
        })
    }

    /// Convenience wrapper for [`SplitEvent::Fetched`].
    pub fn complete(
        &mut self,
        chunk: impl Into<Box<str>>,
        attempt: Attempt,
        build_id: impl Into<Box<str>>,
    ) -> Effects<SplitEffect> {
        self.step(SplitEvent::Fetched {
            chunk: chunk.into(),
            attempt,
            build_id: build_id.into(),
        })
    }

    /// Convenience wrapper for [`SplitEvent::Failed`].
    pub fn fail(
        &mut self,
        chunk: impl Into<Box<str>>,
        attempt: Attempt,
        error: SplitError,
    ) -> Effects<SplitEffect> {
        self.step(SplitEvent::Failed {
            chunk: chunk.into(),
            attempt,
            error,
        })
    }

    /// Convenience wrapper for [`SplitEvent::Tick`].
    pub fn tick(&mut self, now: f64) -> Effects<SplitEffect> {
        self.step(SplitEvent::Tick { now })
    }

    fn on_request(
        &mut self,
        caller: CallerId,
        chunk: Box<str>,
        now: f64,
    ) -> Effects<SplitEffect> {
        if let Some(phase) = self.chunks.get_mut(chunk.as_ref()) {
            return match phase {
                ChunkPhase::Loaded => Effects::one(SplitEffect::Resolve {
                    caller,
                    chunk,
                    result: Ok(()),
                }),
                ChunkPhase::Loading { waiters, .. } => {
                    waiters.push(caller);
                    Effects::none()
                }
            };
        }

        let now = if now.is_finite() { now } else { 0.0 };
        let attempt = self.seq.next();
        let deadline_at = now + self.deadline.as_secs_f64();
        self.chunks.insert(
            chunk.clone(),
            ChunkPhase::Loading {
                attempt,
                deadline_at,
                waiters: vec![caller],
            },
        );
        Effects::two(
            SplitEffect::StartFetch {
                chunk: chunk.clone(),
                attempt,
                deadline_at,
            },
            SplitEffect::WakeAt {
                chunk,
                attempt,
                deadline_at,
            },
        )
    }

    fn on_prefetch(&mut self, chunk: Box<str>, now: f64) -> Effects<SplitEffect> {
        if chunk.is_empty() || self.chunks.contains_key(chunk.as_ref()) {
            return Effects::none();
        }

        let now = if now.is_finite() { now } else { 0.0 };
        let attempt = self.seq.next();
        let deadline_at = now + self.deadline.as_secs_f64();
        self.chunks.insert(
            chunk.clone(),
            ChunkPhase::Loading {
                attempt,
                deadline_at,
                waiters: Vec::new(),
            },
        );
        Effects::two(
            SplitEffect::StartFetch {
                chunk: chunk.clone(),
                attempt,
                deadline_at,
            },
            SplitEffect::WakeAt {
                chunk,
                attempt,
                deadline_at,
            },
        )
    }

    fn on_fetched(
        &mut self,
        chunk: Box<str>,
        attempt: Attempt,
        found_build_id: Box<str>,
    ) -> (Effects<SplitEffect>, bool) {
        let matches_attempt = matches!(
            self.chunks.get(chunk.as_ref()),
            Some(ChunkPhase::Loading { attempt: active, .. }) if *active == attempt
        );
        if !matches_attempt {
            return (Effects::none(), false);
        }

        if is_valid_build_id(&self.build_id)
            && is_valid_build_id(&found_build_id)
            && found_build_id.as_ref() == self.build_id.as_ref()
        {
            let Some(ChunkPhase::Loading { waiters, .. }) =
                self.chunks.insert(chunk.clone(), ChunkPhase::Loaded)
            else {
                return (Effects::none(), false);
            };
            (resolve_all(waiters, &chunk, Ok(())), false)
        } else {
            let Some(ChunkPhase::Loading { waiters, .. }) = self.chunks.remove(chunk.as_ref())
            else {
                return (Effects::none(), false);
            };
            let err = SplitError::Stale {
                expected: self.build_id.clone(),
                found: found_build_id,
            };
            (resolve_all(waiters, &chunk, Err(err)), true)
        }
    }

    fn on_failed(
        &mut self,
        chunk: Box<str>,
        attempt: Attempt,
        error: SplitError,
    ) -> (Effects<SplitEffect>, bool) {
        let matches_attempt = matches!(
            self.chunks.get(chunk.as_ref()),
            Some(ChunkPhase::Loading { attempt: active, .. }) if *active == attempt
        );
        if !matches_attempt {
            return (Effects::none(), false);
        }
        let Some(ChunkPhase::Loading { waiters, .. }) = self.chunks.remove(chunk.as_ref()) else {
            return (Effects::none(), false);
        };
        let is_stale = matches!(error, SplitError::Stale { .. });
        (resolve_all(waiters, &chunk, Err(error)), is_stale)
    }

    fn on_tick(&mut self, now: f64) -> Effects<SplitEffect> {
        if !now.is_finite() {
            return Effects::none();
        }
        let mut expired: Vec<Box<str>> = self
            .chunks
            .iter()
            .filter_map(|(name, phase)| match phase {
                ChunkPhase::Loading { deadline_at, .. } if now >= *deadline_at => {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect();
        if expired.is_empty() {
            return Effects::none();
        }
        // Sort chunk names so multi-chunk expiry order is deterministic regardless of hash seed.
        rune_core::sort::small_sort_unstable_by(&mut expired, |a, b| a < b);

        let mut effects = Effects::none();
        for chunk in expired {
            if let Some(ChunkPhase::Loading { waiters, .. }) = self.chunks.remove(chunk.as_ref()) {
                for caller in waiters {
                    effects.push(SplitEffect::Resolve {
                        caller,
                        chunk: chunk.clone(),
                        result: Err(SplitError::Timeout),
                    });
                }
            }
        }
        effects
    }
}

fn resolve_all(
    waiters: Vec<CallerId>,
    chunk: &str,
    result: Result<(), SplitError>,
) -> Effects<SplitEffect> {
    let mut effects = Effects::none();
    for caller in waiters {
        effects.push(SplitEffect::Resolve {
            caller,
            chunk: Box::from(chunk),
            result: result.clone(),
        });
    }
    effects
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native_ensure {
    use core::{future::Future, pin::Pin, task::{Context, Poll}};
    use super::super::error::SplitError;
    use super::super::hook::{SplitHookFuture, check, is_installed};

    enum State { Init(&'static str), Hook(SplitHookFuture), Done }

    /// Concrete, non-generic future driving [`super::ensure_loaded`] on non-browser targets.
    #[must_use = "futures do nothing unless you `.await` or poll them"]
    pub(in super::super) struct EnsureLoaded(State);

    impl EnsureLoaded {
        pub(in super::super) const fn new(logical_name: &'static str) -> Self {
            Self(State::Init(logical_name))
        }
    }

    impl Future for EnsureLoaded {
        type Output = Result<(), SplitError>;
        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            loop {
                match &mut self.0 {
                    State::Init(name) => {
                        let name = *name;
                        if is_installed() {
                            self.0 = State::Hook(Box::pin(check(name)));
                            continue;
                        }
                        self.0 = State::Done;
                        return Poll::Ready(Ok(()));
                    }
                    State::Hook(fut) => {
                        let polled = fut.as_mut().poll(cx);
                        if polled.is_ready() { self.0 = State::Done; }
                        return polled;
                    }
                    State::Done => panic!("EnsureLoaded polled after completion"),
                }
            }
        }
    }
}
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) use native_ensure::EnsureLoaded;

/// Ensures `logical_name` is loaded before entering a split WebAssembly boundary.
///
/// On `wasm32`, drives [`SplitLoader`] over the browser JS bridge (`window.__runeSplitLoad`).
/// On native targets, checks any installed scoped test hook and returns immediately.
pub async fn ensure_loaded(logical_name: &'static str) -> Result<(), SplitError> {
    EnsureLoaded::new(logical_name).await
}

/// Stack-allocated transfer frame for synchronous multi-argument `#[rune::split]` calls.
#[doc(hidden)]
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[repr(C)]
pub struct __SyncSplitFrame<A, T> {
    /// Initialized by the caller right before `entry` runs; moved out once by `entry`.
    pub args: core::mem::MaybeUninit<A>,
    /// Left uninitialized by the caller; initialized by `entry` before returning.
    pub out: core::mem::MaybeUninit<T>,
}

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
type SyncSplitEntry = unsafe extern "C" fn(*mut core::ffi::c_void) -> *mut core::ffi::c_void;

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[inline(never)]
fn poll_sync_entry(
    load: &mut EnsureLoaded,
    entry: &mut Option<SyncSplitEntry>,
    cx: &mut Context<'_>,
) -> Poll<Result<SyncSplitEntry, SplitError>> {
    match core::task::ready!(Pin::new(load).poll(cx)) {
        Err(err) => { *entry = None; Poll::Ready(Err(err)) }
        Ok(()) => Poll::Ready(Ok(entry.take().expect("sync split future polled after completion"))),
    }
}

/// Concrete future returned by [`__call_sync_split`]; size and alignment do not depend on `T`.
#[doc(hidden)]
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __SyncSplitFuture<T> {
    load: EnsureLoaded,
    entry: Option<SyncSplitEntry>,
    _marker: core::marker::PhantomData<fn() -> T>,
}

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
impl<T> Future for __SyncSplitFuture<T> {
    type Output = Result<T, SplitError>;
    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let entry = match core::task::ready!(poll_sync_entry(&mut this.load, &mut this.entry, cx)) {
            Ok(entry) => core::hint::black_box(entry),
            Err(err) => return Poll::Ready(Err(err)),
        };
        let mut out = core::mem::MaybeUninit::<T>::uninit();
        // SAFETY: load succeeded, `out` is aligned and exclusively writable for `T` (including
        // ZSTs), and `entry` is taken once and promised to initialize `out` without unwinding.
        unsafe { entry(out.as_mut_ptr().cast::<core::ffi::c_void>()); Poll::Ready(Ok(out.assume_init())) }
    }
}

/// Concrete future returned by [`__call_sync_split_args`]; owns unpinned `args` until load settles.
#[doc(hidden)]
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[must_use = "futures do nothing unless you `.await` or poll them"]
pub struct __SyncSplitArgsFuture<A, T> {
    load: EnsureLoaded,
    entry: Option<SyncSplitEntry>,
    args: Option<A>,
    _marker: core::marker::PhantomData<fn() -> T>,
}

// `args` is moved out by value on poll and never structurally pinned, matching `core::future::Ready`.
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
impl<A, T> Unpin for __SyncSplitArgsFuture<A, T> {}

#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
impl<A, T> Future for __SyncSplitArgsFuture<A, T> {
    type Output = Result<T, SplitError>;
    #[allow(unsafe_code)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let entry = match core::task::ready!(poll_sync_entry(&mut this.load, &mut this.entry, cx)) {
            Ok(entry) => core::hint::black_box(entry),
            Err(err) => { this.args = None; return Poll::Ready(Err(err)); }
        };
        let args = this.args.take().expect("sync split args future polled after completion");
        let mut frame = __SyncSplitFrame::<A, T> {
            args: core::mem::MaybeUninit::new(args),
            out: core::mem::MaybeUninit::uninit(),
        };
        // SAFETY: load succeeded, `frame` is aligned and exclusively writable with initialized
        // `args`, and `entry` is taken once and consumes `args` then writes `out` without unwinding.
        unsafe {
            entry(core::ptr::from_mut(&mut frame).cast::<core::ffi::c_void>());
            Poll::Ready(Ok(frame.out.assume_init()))
        }
    }
}

/// Awaits chunk load and calls a zero-arg synchronous split entry writing into a stack slot.
///
/// # Safety
/// `entry` must be the generated zero-arg entrypoint for `T`, initializing `*mut T` without unwinding.
#[doc(hidden)]
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_sync_split<T>(
    logical_name: &'static str,
    entry: unsafe extern "C" fn(*mut core::ffi::c_void) -> *mut core::ffi::c_void,
) -> __SyncSplitFuture<T> {
    __SyncSplitFuture { load: EnsureLoaded::new(logical_name), entry: Some(entry), _marker: core::marker::PhantomData }
}

/// Awaits chunk load and calls a synchronous split entry via a stack [`__SyncSplitFrame`].
///
/// # Safety
/// `entry` must be the generated entrypoint for `(A, T)`, moving `args` out once and writing `out` without unwinding.
#[doc(hidden)]
#[cfg(any(all(target_arch = "wasm32", rune_wasm_split), test))]
#[allow(unsafe_code)]
#[inline]
pub unsafe fn __call_sync_split_args<A, T>(
    logical_name: &'static str,
    args: A,
    entry: unsafe extern "C" fn(*mut core::ffi::c_void) -> *mut core::ffi::c_void,
) -> __SyncSplitArgsFuture<A, T> {
    __SyncSplitArgsFuture {
        load: EnsureLoaded::new(logical_name),
        entry: Some(entry),
        args: Some(args),
        _marker: core::marker::PhantomData,
    }
}