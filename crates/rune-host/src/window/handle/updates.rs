//! Per-window targeted update routing for [`AppHandle::update_window`](crate::AppHandle::update_window)
//! and [`AppHandle::update_window_if`](crate::AppHandle::update_window_if).

use std::any::Any;
use std::sync::{Arc, Weak};

use crate::app::{Shared, Update};

use super::{NativeWindow, WindowHandle};

/// One type-erased [`Update<S>`] queued before a window's host attached its [`Shared<S>`] sink.
#[doc(hidden)]
pub struct PendingWindowUpdate {
    caller_app_id: u64,
    update: Box<dyn Any + Send>,
}

/// Where [`AppHandle::update_window`](crate::AppHandle::update_window) closures go for one
/// [`WindowHandle`].
#[doc(hidden)]
pub enum WindowUpdateRoute {
    /// Handle created, host sink not yet bound. `owner_app_id` is `Some` when created through
    /// `App::shared_window`, `AppHandle::open_shared_window`, `App::window`, or `open_window`,
    /// and `None` for a `Tx::open_shared_window` handle until the host drains the open request.
    Pending {
        owner_app_id: Option<u64>,
        queued: Vec<PendingWindowUpdate>,
    },
    /// Bound to the window's own [`Shared<S>`] via a type-erased `Weak<Shared<S>>`.
    Bound {
        owner_app_id: u64,
        sink: Box<dyn Any + Send + Sync>,
    },
    /// Permanently closed (via [`WindowHandle::mark_closed`]); further updates drop immediately.
    Closed,
}

impl Default for WindowUpdateRoute {
    fn default() -> Self {
        Self::Pending {
            owner_app_id: None,
            queued: Vec::new(),
        }
    }
}

/// Drops any pending pre-bind updates queued by `caller_app_id` outside the route lock.
pub(crate) fn purge_pending_for(native: &NativeWindow, caller_app_id: u64) {
    let mut rejected = Vec::new();
    {
        let mut route = crate::sync::lock_unpoisoned(&native.updates);
        if let WindowUpdateRoute::Pending { queued, .. } = &mut *route {
            let mut kept = Vec::with_capacity(queued.len());
            for item in queued.drain(..) {
                if item.caller_app_id == caller_app_id {
                    rejected.push(item);
                } else {
                    kept.push(item);
                }
            }
            *queued = kept;
        }
    }
    drop(rejected);
}

impl WindowHandle {
    /// Records the owning app's `SharedCore::id()` on an unbound handle so foreign-app
    /// `AppHandle::update_window` calls are rejected immediately and any earlier mismatched
    /// buffered closures are dropped outside the lock.
    #[inline(never)]
    #[doc(hidden)]
    pub fn set_update_owner(&self, owner_app_id: u64) {
        let mut rejected = Vec::new();
        {
            let mut route = crate::sync::lock_unpoisoned(&self.native.updates);
            if let WindowUpdateRoute::Pending { owner_app_id: slot, queued } = &mut *route
                && slot.is_none()
            {
                *slot = Some(owner_app_id);
                if !queued.is_empty() {
                    let mut kept = Vec::with_capacity(queued.len());
                    for item in queued.drain(..) {
                        if item.caller_app_id == owner_app_id {
                            kept.push(item);
                        } else {
                            rejected.push(item);
                        }
                    }
                    *queued = kept;
                }
            }
        }
        drop(rejected);
    }

    /// Binds this handle to the live window's own [`Shared<S>`] queue and forwards any matching
    /// pre-bind FIFO updates from `owner_app_id`, dropping foreign or mismatched entries outside
    /// the lock.
    #[inline(never)]
    #[doc(hidden)]
    pub fn bind_update_sink<S: 'static>(&self, owner_app_id: u64, target: &Arc<Shared<S>>) {
        if self.is_closed() || target.core.is_closed() {
            self.close_updates();
            return;
        }
        let mut rejected: Vec<Box<dyn Any + Send>> = Vec::new();
        let mut forwarded = false;
        {
            let mut route = crate::sync::lock_unpoisoned(&self.native.updates);
            match &mut *route {
                WindowUpdateRoute::Closed => return,
                WindowUpdateRoute::Pending { owner_app_id: existing, queued } => {
                    let resolved = existing.unwrap_or(owner_app_id);
                    let pending = std::mem::take(queued);
                    *route = WindowUpdateRoute::Bound {
                        owner_app_id: resolved,
                        sink: Box::new(Arc::downgrade(target)),
                    };
                    for item in pending {
                        if item.caller_app_id != resolved || target.core.is_closed() {
                            rejected.push(item.update);
                            continue;
                        }
                        match item.update.downcast::<Update<S>>() {
                            Ok(f) => {
                                target.queue_update(*f);
                                forwarded = true;
                            }
                            Err(other) => rejected.push(other),
                        }
                    }
                }
                WindowUpdateRoute::Bound { sink, .. } => {
                    *sink = Box::new(Arc::downgrade(target));
                }
            }
        }
        drop(rejected);
        if forwarded {
            target.core.wake();
        }
    }

    /// Queues a targeted update from `caller` for this window in FIFO order, waking only this
    /// window once bound. Drops `f` immediately when `caller` or this handle is closed, or when
    /// this handle belongs to a different [`App`](crate::App).
    #[inline(never)]
    #[doc(hidden)]
    pub fn push_window_update<S: 'static>(&self, caller: &Arc<Shared<S>>, f: Update<S>) {
        if caller.core.is_closed() || self.is_closed() {
            drop(f);
            return;
        }
        enum Outcome<S: 'static> {
            Reject(Update<S>),
            Queued(bool),
            Wake(Arc<Shared<S>>),
        }
        let caller_id = caller.core.id();
        let outcome = {
            let mut route = crate::sync::lock_unpoisoned(&self.native.updates);
            if caller.core.is_closed() || self.is_closed() {
                Outcome::Reject(f)
            } else {
                match &mut *route {
                    WindowUpdateRoute::Closed => Outcome::Reject(f),
                    WindowUpdateRoute::Pending { owner_app_id, queued } => {
                        if owner_app_id.is_some_and(|id| id != caller_id) {
                            Outcome::Reject(f)
                        } else {
                            let first_for_caller =
                                !queued.iter().any(|item| item.caller_app_id == caller_id);
                            queued.push(PendingWindowUpdate {
                                caller_app_id: caller_id,
                                update: Box::new(f),
                            });
                            Outcome::Queued(first_for_caller)
                        }
                    }
                    WindowUpdateRoute::Bound { owner_app_id, sink } => {
                        if *owner_app_id != caller_id {
                            Outcome::Reject(f)
                        } else if let Some(target) = sink
                            .downcast_ref::<Weak<Shared<S>>>()
                            .and_then(Weak::upgrade)
                            .filter(|t| !t.core.is_closed())
                        {
                            target.queue_update(f);
                            Outcome::Wake(target)
                        } else {
                            Outcome::Reject(f)
                        }
                    }
                }
            }
        };
        match outcome {
            Outcome::Reject(f) => drop(f),
            Outcome::Queued(true) => caller.track_pending_window_update(&self.native),
            Outcome::Queued(false) => {}
            Outcome::Wake(target) => target.core.wake(),
        }
    }

    /// Permanently closes this handle's targeted update route, dropping any buffered closures
    /// outside the lock.
    #[inline(never)]
    #[doc(hidden)]
    pub fn close_updates(&self) {
        let dropped = std::mem::replace(
            &mut *crate::sync::lock_unpoisoned(&self.native.updates),
            WindowUpdateRoute::Closed,
        );
        drop(dropped);
    }

    /// Number of pre-bind targeted updates currently buffered on this handle.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn pending_update_count(&self) -> usize {
        match &*crate::sync::lock_unpoisoned(&self.native.updates) {
            WindowUpdateRoute::Pending { queued, .. } => queued.len(),
            WindowUpdateRoute::Bound { .. } | WindowUpdateRoute::Closed => 0,
        }
    }
}
