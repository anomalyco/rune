//! Non-generic scheduling, debounce, epoch, limiter, and waker state machine backing `Latest<T>`.
//!
//! Keeping these transitions out of generic `Latest<T>` / `Inner<T>` avoids monomorphizing the
//! timer, retry, abort, panic-catching, and web-spawn state machines for every result type `T`
//! while leaving `Request<T>` typed inline inside `Slot<T>` (zero extra heap allocations, zero
//! `unsafe`).

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use crate::Waker;
use crate::machine::{Attempt, Seq};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::limiter::{Drive, Limiter};

/// Explicit driver schedule for a native `Slot`: tracks whether a debounce timer (with its
/// generation token and wake time) or a ready limiter task is currently driving the slot so an
/// earlier/immediate submission can invalidate a stale long timer immediately.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
pub(super) enum Schedule {
    /// No timer or limiter task is driving this slot.
    Idle,
    /// A debounce timer with generation `epoch` is armed to fire at `due`.
    Debouncing { epoch: u64, due: crate::time::Instant },
    /// A ready-to-run task with generation `epoch` is queued on the concurrency limiter.
    Queued { epoch: u64 },
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Schedule {
    fn has_epoch(self, target: u64) -> bool {
        matches!(self, Self::Debouncing { epoch, .. } | Self::Queued { epoch } if epoch == target)
    }
}

/// `T`-independent metadata projected from a waiting `Request<T>`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy)]
pub(super) struct WaitingMeta {
    pub(super) attempt: Attempt,
    pub(super) due: crate::time::Instant,
}

/// Limiter action returned by scheduling transitions to execute once the slot lock is dropped.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) enum Dispatch {
    None,
    Now(u64),
    After(Duration, u64),
}

/// Result of planning a native enqueue under the slot lock.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) struct EnqueuePlan {
    pub(super) old_key: Option<Box<dyn Any + Send>>,
    pub(super) attempt: Attempt,
    pub(super) due: crate::time::Instant,
    pub(super) dispatch: Dispatch,
}

/// Decision produced when a queued worker begins driving a native slot.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) enum DrivePlan {
    Idle,
    Start,
    Reschedule { delay: Duration, epoch: u64, attempt: Attempt },
}

/// Stack-borrowed access to a typed `Arc<Inner<T>>` slot without boxing `Request<T>`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) trait SlotOps {
    fn clone_drive(&self) -> Arc<dyn Drive>;
    /// Runs `f` under the recovered slot mutex with `SlotCore` and any waiting job's metadata.
    /// When `f` returns `true`, cancels the slot's key and request and drops both outside the lock.
    fn with_slot(&self, f: &mut dyn FnMut(&mut SlotCore, Option<WaitingMeta>) -> bool);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const _: Option<&dyn SlotOps> = None;

/// Type-erased web task wrapper replacing the per-request closure box on browser `wasm32`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) trait WebWork: Send {
    fn run(self: Box<Self>, attempt: Attempt);
}

/// Type-erased cancellation hook invoked if `task::spawn` refuses a browser `wasm32` request.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) trait WebSlot: Send + Sync {
    fn abort_attempt(&self, attempt: Attempt);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const _: Option<&dyn WebWork> = None;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const _: Option<&dyn WebSlot> = None;

/// Non-generic scheduling and deduplication state stored inline inside `Slot<T>`.
pub(super) struct SlotCore {
    /// Issues each request's attempt, so an answer to an older one never matches.
    pub(super) seq: Seq,
    /// Current native timer/queue driver state.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) schedule: Schedule,
    /// Monotonic generation counter invalidating superseded debounce timers.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    timer_gen: u64,
    /// The key of the last `request_if_changed`; any other request or a cancel clears it.
    pub(super) key: Option<Box<dyn Any + Send>>,
    /// None once the `Latest` drops, so nothing wakes after.
    pub(super) waker: Option<Waker>,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) landings: usize,
}

impl SlotCore {
    #[inline(never)]
    pub(super) fn new(waker: Option<Waker>) -> Self {
        Self {
            seq: Seq::default(),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            schedule: Schedule::Idle,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            timer_gen: 0,
            key: None,
            waker,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            landings: 0,
        }
    }

    /// Advances the monotonic schedule generation counter and returns the new epoch.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) fn next_epoch(&mut self) -> u64 {
        self.timer_gen = self.timer_gen.wrapping_add(1);
        self.timer_gen
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn settle_if_waiting(&mut self, is_waiting: bool) -> bool {
        self.schedule = Schedule::Idle;
        is_waiting
    }

    /// Replaces `key`, issues the next attempt, computes the clamped due instant, and updates
    /// `schedule` under the slot lock. Returns the superseded key for dropping after dispatch and
    /// once unlocked.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline(never)]
    pub(super) fn plan_enqueue(
        &mut self,
        key: Option<Box<dyn Any + Send>>,
        debounce: Duration,
    ) -> EnqueuePlan {
        // A user key or answer may panic while dropping: replace without dropping it under the
        // lock, so the slot never holds a value that panicked while dropping, and drop it once
        // unlocked.
        let old_key = std::mem::replace(&mut self.key, key);
        // A debounce past the clock's range waits a year rather than panicking.
        let now = crate::time::now();
        let horizon = Duration::from_secs(31_536_000);
        let due = now.checked_add(debounce).or_else(|| now.checked_add(horizon)).unwrap_or(now);
        let delay = due.saturating_duration_since(now);
        let attempt = self.seq.next();
        let dispatch = if delay.is_zero() {
            if matches!(self.schedule, Schedule::Queued { .. }) {
                Dispatch::None
            } else {
                let epoch = self.next_epoch();
                self.schedule = Schedule::Queued { epoch };
                Dispatch::Now(epoch)
            }
        } else {
            match self.schedule {
                Schedule::Queued { .. } => Dispatch::None,
                Schedule::Debouncing { due: armed, .. } if armed <= due => Dispatch::None,
                Schedule::Idle | Schedule::Debouncing { .. } => {
                    let epoch = self.next_epoch();
                    self.schedule = Schedule::Debouncing { epoch, due };
                    Dispatch::After(delay, epoch)
                }
            }
        };
        EnqueuePlan { old_key, attempt, due, dispatch }
    }

    /// Computes how a queued worker should proceed for `waiting` under the slot lock.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline(never)]
    pub(super) fn plan_drive(&mut self, waiting: Option<WaitingMeta>) -> DrivePlan {
        let Some(waiting) = waiting else {
            if matches!(self.schedule, Schedule::Queued { .. }) {
                self.schedule = Schedule::Idle;
            }
            return DrivePlan::Idle;
        };
        let now = crate::time::now();
        if waiting.due > now {
            let epoch = self.next_epoch();
            self.schedule = Schedule::Debouncing { epoch, due: waiting.due };
            DrivePlan::Reschedule { delay: waiting.due - now, epoch, attempt: waiting.attempt }
        } else {
            self.schedule = Schedule::Idle;
            DrivePlan::Start
        }
    }

    /// Records a landing attempt and returns a cloned waker when the active request landed `Some`.
    #[inline(never)]
    pub(super) fn record_landing(&mut self, running: bool, has_answer: bool) -> Option<Waker> {
        #[cfg(all(test, not(target_arch = "wasm32")))]
        {
            self.landings += 1;
        }
        if running && has_answer {
            self.waker.clone()
        } else {
            None
        }
    }
}

/// Submits a planned native dispatch to `limiter` outside the slot lock, then drops `old_key`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline(never)]
pub(super) fn dispatch_enqueue(
    ops: &dyn SlotOps,
    limiter: &Arc<Limiter>,
    attempt: Attempt,
    dispatch: Dispatch,
    old_key: Option<Box<dyn Any + Send>>,
) {
    match dispatch {
        Dispatch::None => {}
        Dispatch::Now(epoch) => {
            if !limiter.submit_now(epoch, ops.clone_drive()) {
                handle_submit_failure(ops, epoch, Some(attempt), limiter);
            }
        }
        Dispatch::After(wait, epoch) => {
            if !limiter.submit_after(wait, epoch, ops.clone_drive()) {
                handle_submit_failure(ops, epoch, Some(attempt), limiter);
            }
        }
    }
    // The new request is queued first: a panicking user Drop can't strand it undriven.
    drop(old_key);
}

/// Recovers a slot after `limiter.submit_now` / `submit_after` fails, retrying once if a newer
/// request piggybacked onto `failed_epoch`, or settling to `Idle` otherwise.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline(never)]
pub(super) fn handle_submit_failure(
    ops: &dyn SlotOps,
    failed_epoch: u64,
    failed_attempt: Option<Attempt>,
    limiter: &Arc<Limiter>,
) {
    let mut retry = Dispatch::None;
    ops.with_slot(&mut |core, waiting| {
        if !core.schedule.has_epoch(failed_epoch) {
            return false;
        }
        let piggybacked_due = waiting
            .filter(|w| failed_attempt.is_some_and(|a| w.attempt != a))
            .map(|w| w.due);
        if let Some(due) = piggybacked_due {
            let now = crate::time::now();
            let epoch = core.next_epoch();
            if due <= now {
                core.schedule = Schedule::Queued { epoch };
                retry = Dispatch::Now(epoch);
            } else {
                core.schedule = Schedule::Debouncing { epoch, due };
                retry = Dispatch::After(due - now, epoch);
            }
            false
        } else {
            core.settle_if_waiting(waiting.is_some())
        }
    });
    let (epoch, submitted) = match retry {
        Dispatch::None => return,
        Dispatch::Now(epoch) => (epoch, limiter.submit_now(epoch, ops.clone_drive())),
        Dispatch::After(delay, epoch) => (epoch, limiter.submit_after(delay, epoch, ops.clone_drive())),
    };
    if submitted {
        return;
    }
    ops.with_slot(&mut |core, waiting| {
        if !core.schedule.has_epoch(epoch) {
            return false;
        }
        core.settle_if_waiting(waiting.is_some())
    });
}

/// Handles a debounce timer firing for `timer_gen`, either re-arming or running due work inline.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline(never)]
pub(super) fn on_debounce(ops: &dyn SlotOps, timer_gen: u64, limiter: &Arc<Limiter>) {
    enum Action {
        Ignore,
        Reschedule { delay: Duration, attempt: Attempt },
        RunInline(u64),
    }
    let mut action = Action::Ignore;
    ops.with_slot(&mut |core, waiting| {
        if !matches!(core.schedule, Schedule::Debouncing { epoch, .. } if epoch == timer_gen) {
            return false;
        }
        let Some(waiting) = waiting else {
            core.schedule = Schedule::Idle;
            return false;
        };
        let now = crate::time::now();
        if waiting.due > now {
            core.schedule = Schedule::Debouncing { epoch: timer_gen, due: waiting.due };
            action = Action::Reschedule { delay: waiting.due - now, attempt: waiting.attempt };
        } else {
            let epoch = core.next_epoch();
            core.schedule = Schedule::Queued { epoch };
            action = Action::RunInline(epoch);
        }
        false
    });
    match action {
        Action::Ignore => {}
        Action::Reschedule { delay, attempt } => {
            if !limiter.submit_after(delay, timer_gen, ops.clone_drive()) {
                handle_submit_failure(ops, timer_gen, Some(attempt), limiter);
            }
        }
        Action::RunInline(epoch) => limiter.run_due_inline(epoch, ops.clone_drive()),
    }
}

/// Aborts a queued slot when the limiter cannot keep a drainer alive.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline(never)]
pub(super) fn abort_queued(ops: &dyn SlotOps) {
    ops.with_slot(&mut |core, waiting| {
        if !matches!(core.schedule, Schedule::Queued { .. }) {
            return false;
        }
        core.settle_if_waiting(waiting.is_some())
    });
}

/// Runs `f` inside `catch_unwind`, returning `true` when it completed without panicking.
#[inline(never)]
pub(super) fn run_quietly(f: &mut dyn FnMut()) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok()
}

/// Drops a stale answer via `drop_stale` and fires `waker`, swallowing panics from either.
#[inline(never)]
pub(super) fn finish_land(drop_stale: &mut dyn FnMut(), waker: Option<Waker>) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(drop_stale)).ok();
    if let Some(wake) = waker {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).ok();
    }
}

/// Out-of-line drop helper for type-erased deduplication keys.
#[inline(never)]
pub(super) fn drop_key(key: Option<Box<dyn Any + Send>>) {
    drop(key);
}

/// Out-of-line drop helper for optional wakers.
#[inline(never)]
pub(super) fn drop_waker(waker: Option<Waker>) {
    drop(waker);
}

/// Schedules a browser `wasm32` request after `debounce` on a single monomorphized future, then
/// drops `old_key`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline(never)]
pub(super) fn spawn_web(
    debounce: Duration,
    attempt: Attempt,
    slot: Arc<dyn WebSlot>,
    work: Box<dyn WebWork>,
    old_key: Option<Box<dyn Any + Send>>,
) {
    crate::web_promise::spawn_local(async move {
        if !debounce.is_zero() {
            sleep(debounce).await;
        }
        // On the task fibers, where work that waits on the network doesn't hold the page.
        if crate::task::spawn("latest", move || work.run(attempt)).is_err() {
            slot.abort_attempt(attempt);
        }
    });
    drop(old_key);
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
    crate::web_promise::JsFuture::from(promise).await.ok();
}
