//! Bounded, thread-safe, re-entrancy-safe event queue shared between [`crate::EmbedState`] and
//! [`crate::EmbedHandle`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::types::EmbedEvent;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
static NEXT_QUEUE_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
type LocalCallback = std::rc::Rc<std::cell::RefCell<Box<dyn FnMut(EmbedEvent) + 'static>>>;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
thread_local! {
    static LOCAL_CALLBACKS: std::cell::RefCell<rustc_hash::FxHashMap<u64, LocalCallback>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
}

type SharedCallback = Arc<Mutex<dyn FnMut(EmbedEvent) + Send + 'static>>;

struct Inner {
    max_events: usize,
    buffered: VecDeque<EmbedEvent>,
    dropped: u64,
    callback: Option<SharedCallback>,
}

/// Shared FIFO sink for [`EmbedEvent`]s emitted by Rune input and layout handlers.
///
/// When an event callback is installed, events are delivered synchronously without holding the
/// queue mutex (preventing deadlocks if the callback queries or updates the host). If a callback
/// triggers a re-entrant event while already running, that event is buffered instead of blocking.
/// When no callback is installed, events accumulate in a bounded ring up to `max_events`, dropping
/// the oldest entry and incrementing [`Self::dropped`] when full.
pub(crate) struct EventQueue {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
    id: u64,
    inner: Mutex<Inner>,
}

impl EventQueue {
    pub(crate) fn new(max_events: usize) -> Self {
        Self {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
            id: NEXT_QUEUE_ID.fetch_add(1, Ordering::Relaxed),
            inner: Mutex::new(Inner {
                max_events,
                buffered: VecDeque::new(),
                dropped: 0,
                callback: None,
            }),
        }
    }

    /// Registers a `Send` callback invoked immediately for each emitted event.
    ///
    /// Replaces any previously installed callback. Previously buffered events remain queued until
    /// [`Self::drain`] is called.
    pub(crate) fn set_callback(&self, cb: impl FnMut(EmbedEvent) + Send + 'static) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
        self.clear_local_callback();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.callback = Some(Arc::new(Mutex::new(cb)));
    }

    /// Removes any installed event callback so subsequent events buffer for [`Self::drain`].
    pub(crate) fn clear_callback(&self) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
        self.clear_local_callback();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.callback = None;
    }

    /// Registers a main-thread `!Send` callback on `wasm32` (such as a `js_sys::Function`) while
    /// keeping `EventQueue` `Send + Sync` without `unsafe`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
    pub(crate) fn set_local_callback(&self, cb: impl FnMut(EmbedEvent) + 'static) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.callback = None;
        }
        let wrapped: LocalCallback = std::rc::Rc::new(std::cell::RefCell::new(Box::new(cb)));
        LOCAL_CALLBACKS.with(|map| {
            map.borrow_mut().insert(self.id, wrapped);
        });
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
    pub(crate) fn clear_local_callback(&self) {
        if let Ok(removed) = LOCAL_CALLBACKS.try_with(|map| map.borrow_mut().remove(&self.id)) {
            drop(removed);
        }
    }

    pub(crate) fn push(&self, event: EmbedEvent) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
        {
            let local = LOCAL_CALLBACKS
                .try_with(|map| map.borrow().get(&self.id).cloned())
                .ok()
                .flatten();
            if let Some(cb) = local {
                if let Ok(mut f) = cb.try_borrow_mut() {
                    f(event);
                    return;
                }
                self.buffer(event);
                return;
            }
        }

        let callback = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cb) = &inner.callback {
                Arc::clone(cb)
            } else {
                Self::buffer_locked(&mut inner, event);
                return;
            }
        };

        match callback.try_lock() {
            Ok(mut f) => f(event),
            Err(std::sync::TryLockError::Poisoned(err)) => {
                let mut f = err.into_inner();
                f(event);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                // Re-entrant emit while the callback is already running on the same thread:
                // buffer instead of deadlocking.
                self.buffer(event);
            }
        }
    }

    pub(crate) fn drain(&self) -> Vec<EmbedEvent> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.buffered.drain(..).collect()
    }

    pub(crate) fn dropped(&self) -> u64 {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.dropped
    }

    fn buffer(&self, event: EmbedEvent) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::buffer_locked(&mut inner, event);
    }

    fn buffer_locked(inner: &mut Inner, event: EmbedEvent) {
        if inner.max_events == 0 {
            inner.dropped = inner.dropped.saturating_add(1);
            return;
        }
        if inner.buffered.len() >= inner.max_events {
            inner.buffered.pop_front();
            inner.dropped = inner.dropped.saturating_add(1);
        }
        inner.buffered.push_back(event);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "wasm"))]
impl Drop for EventQueue {
    fn drop(&mut self) {
        self.clear_local_callback();
    }
}
