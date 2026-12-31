//! Off-thread completion guard and pending-callback coordinator for asynchronous
//! `Tx::open_url_then` launches (used on Unix desktop so portal and `xdg-open` waits never block
//! the UI thread).

use std::sync::{Arc, Mutex};

use super::{OpenUrlError, OpenedFn};

/// Thread-safe, one-shot completion guard invoked from a background URL-launcher worker with the
/// outcome of an outgoing link open.
///
/// Dropping the guard without calling [`Self::send`] delivers
/// `Err(OpenUrlError::Failed("open request cancelled"))` and wakes the host so callbacks are
/// never leaked.
#[doc(hidden)]
pub struct OpenUrlReply {
    send: Option<Box<dyn FnOnce(Result<(), OpenUrlError>) + Send + 'static>>,
}

impl OpenUrlReply {
    /// Wraps a one-shot reply closure in a drop-safe guard.
    pub fn new(send: impl FnOnce(Result<(), OpenUrlError>) + Send + 'static) -> Self {
        Self { send: Some(Box::new(send)) }
    }

    /// Delivers `result` once and disarms the [`Drop`] fallback.
    pub fn send(mut self, result: Result<(), OpenUrlError>) {
        if let Some(f) = self.send.take() {
            f(result);
        }
    }
}

impl Drop for OpenUrlReply {
    fn drop(&mut self) {
        if let Some(f) = self.send.take() {
            f(Err(OpenUrlError::Failed("open request cancelled".into())));
        }
    }
}

/// Runtime-side coordinator mapping in-flight off-thread `open_url_then` launches to their
/// single-take UI-thread callbacks.
#[doc(hidden)]
#[derive(Default)]
pub struct OpenUrlPending {
    next_id: u64,
    callbacks: Vec<(u64, OpenedFn)>,
    completed: Arc<Mutex<Vec<(u64, Result<(), OpenUrlError>)>>>,
    wake: Option<rune_core::Waker>,
}

impl OpenUrlPending {
    pub fn set_waker(&mut self, wake: rune_core::Waker) {
        self.wake = Some(wake);
    }

    pub fn register(&mut self, f: OpenedFn) -> (u64, OpenUrlReply) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.callbacks.push((id, f));
        let completed = Arc::clone(&self.completed);
        let wake = self.wake.clone();
        let reply = OpenUrlReply::new(move |result| {
            completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((id, result));
            if let Some(wake) = wake {
                wake();
            }
        });
        (id, reply)
    }

    pub fn take_callback(&mut self, id: u64) -> Option<OpenedFn> {
        let pos = self.callbacks.iter().position(|(k, _)| *k == id)?;
        Some(self.callbacks.remove(pos).1)
    }

    /// Removes a pending callback and discards any already-queued completion for `id`.
    pub fn cancel(&mut self, id: u64) -> Option<OpenedFn> {
        let cb = self.take_callback(id);
        let mut guard = self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.is_empty() {
            guard.retain(|(k, _)| *k != id);
        }
        cb
    }

    pub fn has_completed(&self) -> bool {
        !self.callbacks.is_empty()
            && !self
                .completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
    }

    pub fn drain_completed(
        &mut self,
        mut push: impl FnMut(OpenedFn, Result<(), OpenUrlError>),
    ) -> bool {
        if self.callbacks.is_empty() {
            return false;
        }
        let done = {
            let mut guard = self
                .completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };
        let mut any = false;
        for (id, result) in done {
            if let Some(f) = self.take_callback(id) {
                push(f, result);
                any = true;
            }
        }
        any
    }
}
