//! Fire-and-forget background jobs with an optional one-shot [`Reply`] handle.

use std::borrow::Cow;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use crate::Waker;
use crate::sync::lock_unpoisoned;

/// Why a [`Reply`] ended without producing a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplyError {
    /// The background job panicked before producing a value (on targets where unwinding is
    /// supported).
    Panicked,
    /// The background job ended before delivering a result (for example, if the executor dropped
    /// the job without running it).
    Disconnected,
}

impl fmt::Display for ReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Panicked => f.write_str("background task panicked"),
            Self::Disconnected => f.write_str("background task ended without delivering a reply"),
        }
    }
}

impl std::error::Error for ReplyError {}

enum State<T> {
    /// The job has not delivered a terminal result yet and the [`Reply`] handle is still alive.
    Pending,
    /// The job delivered a terminal result that has not yet been taken.
    Ready(Result<T, ReplyError>),
    /// Either the terminal result was already taken, or the [`Reply`] handle was dropped.
    Closed,
}

struct Slot<T> {
    state: State<T>,
    /// True once [`crate::task::spawn`] succeeded and returned control to [`spawn_reply`]. Guards
    /// against waking on a failed submission while still allowing a running job to wake if it
    /// finishes before [`spawn_reply`] returns.
    submitted: bool,
    wake: Option<Waker>,
}

/// One-shot handle for a background job started with [`spawn_reply`].
///
/// The scheduled job runs once while the process and executor remain alive, even if this handle is
/// dropped before the job starts. Dropping the handle discards any answer (already landed or
/// arriving later) and prevents further wakes.
pub struct Reply<T> {
    inner: Arc<Mutex<Slot<T>>>,
}

impl<T> Reply<T> {
    /// Whether the job has not yet delivered a terminal result.
    ///
    /// Returns `true` while the job is queued or running, and `false` once a value or
    /// [`ReplyError`] has landed (whether or not it has been taken with [`Reply::take`]).
    pub fn is_pending(&self) -> bool {
        matches!(lock_unpoisoned(&self.inner).state, State::Pending)
    }

    /// Takes the job's terminal result once.
    ///
    /// Returns `None` while the job is still pending or after the result has already been taken.
    pub fn take(&mut self) -> Option<Result<T, ReplyError>> {
        let (result, wake) = {
            let mut slot = lock_unpoisoned(&self.inner);
            if matches!(slot.state, State::Pending) {
                return None;
            }
            let result = match std::mem::replace(&mut slot.state, State::Closed) {
                State::Ready(result) => Some(result),
                State::Pending | State::Closed => None,
            };
            (result, slot.wake.take())
        };
        drop_waker(wake);
        result
    }

    /// Marks the paired job as accepted by its scheduler and fires any deferred wake if a result
    /// already landed while submission was still in flight.
    #[doc(hidden)]
    pub fn mark_submitted(&self) {
        let wake = {
            let mut slot = lock_unpoisoned(&self.inner);
            slot.submitted = true;
            if matches!(slot.state, State::Ready(_)) {
                slot.wake.take()
            } else {
                None
            }
        };
        wake_quietly(wake);
    }
}

/// Internal one-shot sender half for a [`Reply`], used by workspace crates such as `rune`'s
/// `ComputeModule`. Dropping without calling [`Self::send`] settles the reply with
/// [`ReplyError::Disconnected`].
#[doc(hidden)]
pub struct ReplySender<T> {
    guard: JobGuard<T>,
}

impl<T> ReplySender<T> {
    /// Delivers `value` to the paired [`Reply`] and invokes its waker if still alive.
    pub fn send(self, value: T) {
        self.guard.deliver(Ok(value));
    }
}

impl<T> fmt::Debug for ReplySender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplySender")
            .field("delivered", &self.guard.delivered)
            .finish()
    }
}

/// Creates a paired one-shot sender and [`Reply`] starting in the unsubmitted state.
///
/// Callers must call [`Reply::mark_submitted`] once scheduling succeeds so that dropping the
/// sender on a failed submission never triggers a spurious wake.
#[doc(hidden)]
pub fn reply_channel<T>(wake: Option<Waker>) -> (ReplySender<T>, Reply<T>) {
    let inner = Arc::new(Mutex::new(Slot {
        state: State::Pending,
        submitted: false,
        wake,
    }));
    let sender = ReplySender {
        guard: JobGuard {
            inner: Arc::clone(&inner),
            delivered: false,
        },
    };
    (sender, Reply { inner })
}

impl<T> fmt::Debug for Reply<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reply")
            .field("pending", &self.is_pending())
            .finish()
    }
}

impl<T> Drop for Reply<T> {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        let (discarded, wake) = {
            let mut slot = lock_unpoisoned(&self.inner);
            let prev = std::mem::replace(&mut slot.state, State::Closed);
            let wake = slot.wake.take();
            (prev, wake)
        };
        drop(discarded);
        drop_waker(wake);
    }
}

/// Guarantees that a scheduled job always settles its [`Slot`] — even if the job is dropped
/// without executing — while avoiding spurious wakes when [`crate::task::spawn`] fails at
/// submission.
struct JobGuard<T> {
    inner: Arc<Mutex<Slot<T>>>,
    delivered: bool,
}

impl<T> JobGuard<T> {
    fn deliver(mut self, result: Result<T, ReplyError>) {
        self.delivered = true;
        deliver_slot(&self.inner, result, true);
    }

    #[cold]
    #[inline(never)]
    fn disconnect(&self) {
        deliver_slot(&self.inner, Err(ReplyError::Disconnected), false);
    }
}

impl<T> Drop for JobGuard<T> {
    #[inline]
    fn drop(&mut self) {
        if !self.delivered {
            self.disconnect();
        }
    }
}

#[inline(never)]
fn drop_waker(wake: Option<Waker>) {
    drop(wake);
}

#[inline(never)]
fn wake_quietly(wake: Option<Waker>) {
    if let Some(wake) = wake {
        catch_unwind(AssertUnwindSafe(|| wake())).ok();
    }
}

#[inline(never)]
fn finish_deliver(has_discarded: bool, drop_discarded: &mut dyn FnMut(), wake: Option<Waker>) {
    if has_discarded {
        catch_unwind(AssertUnwindSafe(drop_discarded)).ok();
    }
    wake_quietly(wake);
}

#[inline(never)]
fn deliver_slot<T>(inner: &Mutex<Slot<T>>, result: Result<T, ReplyError>, ran: bool) {
    let (mut discarded, wake) = {
        let mut slot = lock_unpoisoned(inner);
        match slot.state {
            State::Pending => {
                slot.state = State::Ready(result);
                let wake = if ran || slot.submitted {
                    slot.wake.take()
                } else {
                    None
                };
                (None, wake)
            }
            State::Ready(_) | State::Closed => (Some(result), None),
        }
    };
    finish_deliver(discarded.is_some(), &mut || drop(discarded.take()), wake);
}

/// Runs `work` off the UI thread with [`crate::task::spawn`] and returns a one-shot [`Reply`]
/// handle for its terminal result.
///
/// Unlike [`crate::Latest`], the job lifetime is independent of the [`Reply`] handle: once
/// scheduled, `work` runs once while the process and executor remain alive even if the returned
/// [`Reply`] is dropped before `work` starts. Dropping the handle discards the result and skips
/// waking `wake`.
///
/// When `work` completes (or panics on targets where unwinding is supported) while the [`Reply`]
/// is still alive, the terminal result is stored for a single [`Reply::take`] call and `wake`, if
/// provided, is invoked once. Fails at submission only when [`crate::task::spawn`] cannot schedule
/// the job.
pub fn spawn_reply<'a, T: Send + 'static>(
    name: impl Into<Cow<'a, str>>,
    wake: Option<Waker>,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<Reply<T>> {
    let inner = Arc::new(Mutex::new(Slot {
        state: State::Pending,
        submitted: false,
        wake,
    }));
    let guard = JobGuard {
        inner: Arc::clone(&inner),
        delivered: false,
    };
    super::spawn(name, move || {
        let result = match catch_unwind(AssertUnwindSafe(work)) {
            Ok(value) => Ok(value),
            Err(_) => Err(ReplyError::Panicked),
        };
        guard.deliver(result);
    })?;
    let reply = Reply { inner };
    reply.mark_submitted();
    Ok(reply)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "reply_tests.rs"]
mod tests;
