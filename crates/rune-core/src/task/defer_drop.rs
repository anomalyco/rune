//! Bounded off-UI destruction for expensive values, modelled on the `defer-drop` crate.
//!
//! Wrapping a value in [`DeferDrop`] keeps normal access through [`Deref`] / [`DerefMut`] while
//! handing its destructor to a bounded serial worker on the shared [`crate::task`] pool when
//! dropped on the UI thread (or any non-worker thread). When already on a Rune task or service
//! worker — such as a cancelled [`Latest`](crate::Latest) job finishing on its worker — or when
//! the bounded queue is full, the value drops inline instead of blocking or growing memory without
//! limit.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};

/// Default maximum number of values queued behind the one currently being dropped on the shared
/// [`DeferDrop`] queue, matching [`Latest`](crate::Latest)'s process-wide concurrency cap of four.
pub const DEFAULT_DEFER_DROP_BOUND: usize = 4;

/// A bounded off-UI disposal queue for [`DeferDrop`] values.
///
/// Natively, each `DropQueue` borrows at most one worker from the shared [`crate::task::spawn`]
/// pool while values are pending (zero permanently parked threads) and returns the worker as soon
/// as the queue drains. Idle/retiring pool workers follow the pool's hibernation policy and run
/// any hook registered with [`crate::task::on_idle`] after [`crate::task::IDLE`] of quiet (at most
/// once per [`crate::task::IDLE_MIN_GAP`], and on worker exit after work).
///
/// If disposal falls behind and `bound` values are already queued behind the one currently being
/// dropped, subsequent drops do not block: they fall back to dropping synchronously on the caller,
/// capping off-thread memory at `bound + 1` values.
///
/// On `wasm32-unknown-unknown`, which has no OS threads, values drop synchronously inline.
#[derive(Clone)]
pub struct DropQueue {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    inner: std::sync::Arc<native::DropQueueInner>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    bound: usize,
}

impl Default for DropQueue {
    fn default() -> Self {
        Self::new(DEFAULT_DEFER_DROP_BOUND)
    }
}

impl fmt::Debug for DropQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropQueue")
            .field("bound", &self.bound())
            .finish()
    }
}

impl DropQueue {
    /// Creates an isolated drop queue holding at most `bound` queued values (clamped to at least
    /// `1`) behind the one currently being dropped.
    pub fn new(bound: usize) -> Self {
        let bound = bound.max(1);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            Self {
                inner: native::DropQueueInner::new(bound),
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Self { bound }
        }
    }

    /// Maximum number of values queued behind the one currently being dropped.
    #[inline]
    pub fn bound(&self) -> usize {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            self.inner.bound()
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            self.bound
        }
    }

    /// Wraps `value` so dropping it on a non-worker thread offloads destruction to this queue.
    #[inline]
    pub fn defer<T: Send + 'static>(&self, value: T) -> DeferDrop<T> {
        DeferDrop {
            value: Some(value),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            queue: Some(std::sync::Arc::clone(&self.inner)),
        }
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) fn set_refuse_spawn(&self, refuse: bool) {
        self.inner.set_refuse_spawn(refuse);
    }
}

/// A wrapper that defers dropping an expensive `T` onto a bounded background worker on native
/// targets, modelled on the `defer-drop` crate.
///
/// Use [`DeferDrop::new`] for Rune's shared bounded queue ([`DEFAULT_DEFER_DROP_BOUND`]), or
/// [`DropQueue::defer`] for an isolated queue with a custom bound:
///
/// - **UI / caller thread:** dropping enqueues `T` onto a serial [`crate::task::spawn`] worker
///   without blocking input or `poll` (skipped at compile time when `!std::mem::needs_drop::<T>()`).
/// - **Rune task or service worker:** dropping runs `T`'s destructor directly on that worker
///   thread without touching the queue (so a cancelled running [`Latest`](crate::Latest) job does
///   not consume disposal capacity).
/// - **Backpressure:** if disposal falls behind and the queue already holds `bound` values behind
///   the one currently being dropped (or worker spawn fails), `T` drops synchronously on the
///   caller instead of blocking or growing an unbounded backlog.
/// - **Web (`wasm32-unknown-unknown`):** there are no OS threads, so `T` drops synchronously
///   inline with zero extra overhead.
///
/// ```
/// use rune_core::task::{DeferDrop, DropQueue};
///
/// let rows = DeferDrop::new(vec!["alpha".to_owned(), "beta".to_owned()]);
/// assert_eq!(rows.len(), 2);
/// drop(rows); // freed off the calling thread natively
///
/// let queue = DropQueue::new(2);
/// let custom = queue.defer(vec![1u32, 2, 3]);
/// assert_eq!(DeferDrop::into_inner(custom), vec![1, 2, 3]);
/// ```
pub struct DeferDrop<T: Send + 'static> {
    value: Option<T>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    queue: Option<std::sync::Arc<native::DropQueueInner>>,
}

impl<T: Send + 'static> DeferDrop<T> {
    /// Wraps `value` using Rune's shared bounded background drop queue
    /// ([`DEFAULT_DEFER_DROP_BOUND`]).
    #[inline]
    pub fn new(value: T) -> Self {
        Self {
            value: Some(value),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            queue: None,
        }
    }

    /// Unwraps the inner value without deferring its drop.
    #[inline]
    pub fn into_inner(mut this: Self) -> T {
        this.value.take().expect("DeferDrop value present until drop")
    }
}

impl<T: Send + 'static> Deref for DeferDrop<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.value.as_ref().expect("DeferDrop value present until drop")
    }
}

impl<T: Send + 'static> DerefMut for DeferDrop<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        self.value.as_mut().expect("DeferDrop value present until drop")
    }
}

impl<T: Send + 'static> AsRef<T> for DeferDrop<T> {
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: Send + 'static> AsMut<T> for DeferDrop<T> {
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        self
    }
}

impl<T: Send + 'static> From<T> for DeferDrop<T> {
    #[inline]
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: Default + Send + 'static> Default for DeferDrop<T> {
    #[inline]
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: Clone + Send + 'static> Clone for DeferDrop<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            value: Some((**self).clone()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            queue: self.queue.clone(),
        }
    }
}

impl<T: fmt::Debug + Send + 'static> fmt::Debug for DeferDrop<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: PartialEq + Send + 'static> PartialEq for DeferDrop<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq + Send + 'static> Eq for DeferDrop<T> {}

impl<T: PartialOrd + Send + 'static> PartialOrd for DeferDrop<T> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: Ord + Send + 'static> Ord for DeferDrop<T> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: Hash + Send + 'static> Hash for DeferDrop<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl<T: Send + 'static> Drop for DeferDrop<T> {
    fn drop(&mut self) {
        let Some(value) = self.value.take() else {
            return;
        };
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !std::mem::needs_drop::<T>() || super::on_worker_thread() {
                drop(value);
                return;
            }
            let queue = self.queue.as_ref().unwrap_or_else(|| native::shared_queue());
            if queue.is_full_fast() {
                drop(value);
                return;
            }
            let boxed: Box<dyn Send> = Box::new(value);
            if let Err(returned) = queue.enqueue(boxed) {
                drop(returned);
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            drop(value);
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use std::collections::VecDeque;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use crate::sync::lock_unpoisoned;

    const IDLE_CAPACITY_CAP: usize = 64;

    struct QueueState {
        pending: VecDeque<Box<dyn Send>>,
        draining: bool,
    }

    pub(super) struct DropQueueInner {
        bound: usize,
        queued: AtomicUsize,
        state: Mutex<QueueState>,
        #[cfg(test)]
        refuse_spawn: std::sync::atomic::AtomicBool,
    }

    pub(super) fn shared_queue() -> &'static Arc<DropQueueInner> {
        static SHARED: OnceLock<Arc<DropQueueInner>> = OnceLock::new();
        SHARED.get_or_init(|| DropQueueInner::new(super::DEFAULT_DEFER_DROP_BOUND))
    }

    impl DropQueueInner {
        pub(super) fn new(bound: usize) -> Arc<Self> {
            Arc::new(Self {
                bound,
                queued: AtomicUsize::new(0),
                state: Mutex::new(QueueState {
                    pending: VecDeque::new(),
                    draining: false,
                }),
                #[cfg(test)]
                refuse_spawn: std::sync::atomic::AtomicBool::new(false),
            })
        }

        #[inline]
        pub(super) fn bound(&self) -> usize {
            self.bound
        }

        #[inline]
        pub(super) fn is_full_fast(&self) -> bool {
            self.queued.load(Ordering::Acquire) >= self.bound
        }

        #[cfg(test)]
        pub(super) fn set_refuse_spawn(&self, refuse: bool) {
            self.refuse_spawn.store(refuse, Ordering::SeqCst);
        }

        fn spawn_drain(self: &Arc<Self>) -> std::io::Result<()> {
            #[cfg(test)]
            if self.refuse_spawn.load(Ordering::SeqCst) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "refused by test",
                ));
            }
            let this = Arc::clone(self);
            crate::task::spawn("defer-drop", move || this.drain())
        }

        #[inline(never)]
        pub(super) fn enqueue(self: &Arc<Self>, value: Box<dyn Send>) -> Result<(), Box<dyn Send>> {
            let need_spawn = {
                let mut state = lock_unpoisoned(&self.state);
                if state.pending.len() >= self.bound {
                    return Err(value);
                }
                let need_spawn = !state.draining;
                if need_spawn {
                    state.draining = true;
                }
                state.pending.push_back(value);
                self.queued.store(state.pending.len(), Ordering::Release);
                need_spawn
            };

            if need_spawn && self.spawn_drain().is_err() {
                let (popped, stranded) = {
                    let mut state = lock_unpoisoned(&self.state);
                    state.draining = false;
                    let popped = state.pending.pop_back();
                    let stranded = if state.pending.is_empty() {
                        VecDeque::new()
                    } else {
                        std::mem::take(&mut state.pending)
                    };
                    self.queued.store(state.pending.len(), Ordering::Release);
                    (popped, stranded)
                };
                for item in stranded {
                    catch_unwind(AssertUnwindSafe(|| drop(item))).ok();
                }
                if let Some(item) = popped {
                    return Err(item);
                }
            }
            Ok(())
        }

        fn drain(self: Arc<Self>) {
            struct DrainGuard {
                inner: Arc<DropQueueInner>,
                armed: bool,
            }
            impl Drop for DrainGuard {
                fn drop(&mut self) {
                    if !self.armed {
                        return;
                    }
                    let has_more = {
                        let mut state = lock_unpoisoned(&self.inner.state);
                        if state.pending.is_empty() {
                            state.draining = false;
                            false
                        } else {
                            true
                        }
                    };
                    if has_more && self.inner.spawn_drain().is_err() {
                        let stranded = {
                            let mut state = lock_unpoisoned(&self.inner.state);
                            state.draining = false;
                            let out = std::mem::take(&mut state.pending);
                            self.inner.queued.store(0, Ordering::Release);
                            out
                        };
                        for item in stranded {
                            catch_unwind(AssertUnwindSafe(|| drop(item))).ok();
                        }
                    }
                }
            }

            let mut guard = DrainGuard {
                inner: Arc::clone(&self),
                armed: true,
            };
            loop {
                let next = {
                    let mut state = lock_unpoisoned(&self.state);
                    match state.pending.pop_front() {
                        Some(item) => {
                            self.queued.store(state.pending.len(), Ordering::Release);
                            item
                        }
                        None => {
                            state.draining = false;
                            if state.pending.capacity() > IDLE_CAPACITY_CAP {
                                state.pending.shrink_to(self.bound.min(IDLE_CAPACITY_CAP));
                            }
                            guard.armed = false;
                            return;
                        }
                    }
                };
                catch_unwind(AssertUnwindSafe(|| drop(next))).ok();
            }
        }
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "defer_drop_tests.rs"]
mod tests;
