//! Non-blocking, panic-safe callback dispatcher shared by the backend thread and the deferred
//! watch reconciler thread.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::EventCallback;
use crate::event::{Result, WatchEvent};

thread_local! {
    /// Address of the [`CallbackDispatcher`] currently executing a user callback on this thread.
    static ACTIVE_DISPATCHER: Cell<usize> = const { Cell::new(0) };
}

struct ActiveDispatcherGuard(usize);

impl ActiveDispatcherGuard {
    fn enter(addr: usize) -> Self {
        Self(ACTIVE_DISPATCHER.with(|cell| cell.replace(addr)))
    }
}

impl Drop for ActiveDispatcherGuard {
    fn drop(&mut self) {
        ACTIVE_DISPATCHER.with(|cell| cell.set(self.0));
    }
}

#[inline]
pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct DispatchInner {
    cb: Option<EventCallback>,
    queued: VecDeque<Result<WatchEvent>>,
    dropped: bool,
}

/// Serializes user callback invocations across the backend thread and the lazy reconciler thread
/// without holding a mutex across the callback or blocking a second emitter.
///
/// If a callback is already in flight on another thread, new items are queued and drained in FIFO
/// order by the active thread. A panicking callback is restored via an RAII guard so subsequent
/// events are not silenced, and reentrant `unwatch` / `Drop` never deadlocks on the callback slot.
pub(crate) struct CallbackDispatcher {
    inner: Mutex<DispatchInner>,
}

struct CallbackRestore<'a> {
    inner: &'a Mutex<DispatchInner>,
    cb: Option<EventCallback>,
}

impl Drop for CallbackRestore<'_> {
    fn drop(&mut self) {
        let Some(cb) = self.cb.take() else {
            return;
        };
        let to_drop = {
            let mut guard = lock_unpoisoned(self.inner);
            if guard.dropped {
                guard.queued.clear();
                Some(cb)
            } else {
                guard.cb = Some(cb);
                None
            }
        };
        drop(to_drop);
    }
}

impl CallbackDispatcher {
    pub(crate) fn new(cb: EventCallback) -> Self {
        Self {
            inner: Mutex::new(DispatchInner {
                cb: Some(cb),
                queued: VecDeque::new(),
                dropped: false,
            }),
        }
    }

    #[inline]
    fn addr(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    #[inline]
    pub(crate) fn is_current_thread_in_callback(&self) -> bool {
        ACTIVE_DISPATCHER.with(|cell| cell.get() == self.addr())
    }

    pub(crate) fn emit(&self, item: Result<WatchEvent>) {
        let (cb, mut current) = {
            let mut guard = lock_unpoisoned(&self.inner);
            if guard.dropped {
                return;
            }
            if let Some(cb) = guard.cb.take() {
                if let Some(first) = guard.queued.pop_front() {
                    guard.queued.push_back(item);
                    (cb, first)
                } else {
                    (cb, item)
                }
            } else {
                guard.queued.push_back(item);
                return;
            }
        };

        let _active = ActiveDispatcherGuard::enter(self.addr());
        let mut restore = CallbackRestore {
            inner: &self.inner,
            cb: Some(cb),
        };
        loop {
            if let Some(cb) = restore.cb.as_mut() {
                cb(current);
            }
            let next = {
                let mut guard = lock_unpoisoned(&self.inner);
                if guard.dropped {
                    guard.queued.clear();
                    None
                } else if let Some(next) = guard.queued.pop_front() {
                    Some(next)
                } else {
                    guard.cb = restore.cb.take();
                    return;
                }
            };
            match next {
                Some(item) => current = item,
                None => return,
            }
        }
    }

    pub(crate) fn mark_dropped(&self) {
        let (cb, queued) = {
            let mut guard = lock_unpoisoned(&self.inner);
            guard.dropped = true;
            (guard.cb.take(), std::mem::take(&mut guard.queued))
        };
        drop(queued);
        drop(cb);
    }
}
