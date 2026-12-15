//! Deterministic headless control and call recording for `#[rune::split]` boundaries.
//!
//! On native targets, `#[rune::split]` functions normally execute their bodies immediately through
//! [`rune::split::hook::dispatch`]. This module installs a thread-scoped async split hook so
//! headless [`rune::Runtime`] tests can hold split points pending, inject typed [`SplitError`]
//! failures, release held calls, and assert which logical split chunks a flow touched — all on the
//! headless virtual clock with zero browser or wall-clock sleeps.
//!
//! ```no_run
//! use rune_headless::split::{self, SplitError};
//!
//! let _scope = split::scope();
//! split::hold("inspector");
//! // Drive your Runtime view while `"inspector"` stays pending...
//! split::fail("inspector", SplitError::Fetch(503));
//! // Click Retry in the view, then let the retry finish:
//! split::release("inspector");
//! assert!(split::called("inspector"));
//! assert!(!split::called("unused_admin"));
//! ```

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker as TaskWaker};

use rune::split::hook::{self, SplitHookGuard};

pub use rune::split::SplitError;

struct ParkedSlot {
    result: Option<Result<(), SplitError>>,
    waker: Option<TaskWaker>,
}

struct ParkedCall {
    id: u64,
    slot: Rc<RefCell<ParkedSlot>>,
}

struct SplitController {
    next_id: u64,
    held: HashSet<String>,
    queued_failures: HashMap<String, VecDeque<SplitError>>,
    pending: HashMap<String, VecDeque<ParkedCall>>,
    calls: Vec<&'static str>,
    runtime_waker: Option<rune::Waker>,
    hook_guard: Option<SplitHookGuard>,
}

impl SplitController {
    fn new() -> Self {
        Self {
            next_id: 1,
            held: HashSet::new(),
            queued_failures: HashMap::new(),
            pending: HashMap::new(),
            calls: Vec::new(),
            runtime_waker: None,
            hook_guard: None,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        id
    }

    fn pop_queued_failure(&mut self, name: &str) -> Option<SplitError> {
        let queue = self.queued_failures.get_mut(name)?;
        let err = queue.pop_front();
        if queue.is_empty() {
            self.queued_failures.remove(name);
        }
        err
    }

    fn pop_pending(&mut self, name: &str) -> Option<ParkedCall> {
        let queue = self.pending.get_mut(name)?;
        let call = queue.pop_front();
        if queue.is_empty() {
            self.pending.remove(name);
        }
        call
    }

    fn remove_pending(&mut self, name: &str, id: u64) -> bool {
        let Some(queue) = self.pending.get_mut(name) else {
            return false;
        };
        let Some(pos) = queue.iter().position(|call| call.id == id) else {
            return false;
        };
        queue.remove(pos);
        if queue.is_empty() {
            self.pending.remove(name);
        }
        true
    }

    fn on_call(&mut self, logical_name: &'static str) -> HookCallFuture {
        self.calls.push(logical_name);

        if let Some(err) = self.pop_queued_failure(logical_name) {
            return HookCallFuture::Immediate(Some(Err(err)));
        }

        if self.held.contains(logical_name) {
            let id = self.alloc_id();
            let slot = Rc::new(RefCell::new(ParkedSlot {
                result: None,
                waker: None,
            }));
            self.pending
                .entry(logical_name.to_owned())
                .or_default()
                .push_back(ParkedCall {
                    id,
                    slot: Rc::clone(&slot),
                });
            return HookCallFuture::Parked {
                name: logical_name,
                id,
                slot,
                settled: false,
            };
        }

        HookCallFuture::Immediate(Some(Ok(())))
    }
}

enum HookCallFuture {
    Immediate(Option<Result<(), SplitError>>),
    Parked {
        name: &'static str,
        id: u64,
        slot: Rc<RefCell<ParkedSlot>>,
        settled: bool,
    },
}

impl Future for HookCallFuture {
    type Output = Result<(), SplitError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.get_mut() {
            Self::Immediate(result) => {
                Poll::Ready(result.take().expect("split hook future polled after completion"))
            }
            Self::Parked { slot, settled, .. } => {
                let mut inner = slot.borrow_mut();
                if let Some(result) = inner.result.take() {
                    *settled = true;
                    Poll::Ready(result)
                } else {
                    inner.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }
    }
}

impl Drop for HookCallFuture {
    fn drop(&mut self) {
        if let Self::Parked {
            name,
            id,
            settled: false,
            ..
        } = self
        {
            let name = *name;
            let id = *id;
            let removed = CONTROLLER
                .try_with(|cell| {
                    if let Ok(mut ctrl) = cell.try_borrow_mut() {
                        ctrl.remove_pending(name, id)
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            let _ = removed;
        }
    }
}

thread_local! {
    static CONTROLLER: RefCell<SplitController> = RefCell::new(SplitController::new());
}

fn on_split_call(logical_name: &'static str) -> HookCallFuture {
    CONTROLLER.with(|cell| cell.borrow_mut().on_call(logical_name))
}

fn ensure_hook_installed() {
    let installed = CONTROLLER.with(|cell| cell.borrow().hook_guard.is_some());
    if installed {
        return;
    }
    let guard = hook::install_async(on_split_call);
    let prev = CONTROLLER.with(|cell| cell.borrow_mut().hook_guard.replace(guard));
    drop(prev);
}

/// Thread-scoped RAII guard installed by [`scope`].
///
/// Dropping the guard — including while unwinding from a test panic — calls [`reset`], clearing all
/// held names, queued failures, pending calls, recorded call history, and the active split hook.
pub struct SplitScope {
    _not_send_sync: PhantomData<Rc<()>>,
}

impl fmt::Debug for SplitScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitScope").finish()
    }
}

impl Drop for SplitScope {
    fn drop(&mut self) {
        reset();
    }
}

/// Resets any prior thread-local split state, installs the headless async split hook, and returns
/// a [`SplitScope`] guard that cleans up automatically on drop.
#[must_use = "hold the scope guard for the duration of the test"]
pub fn scope() -> SplitScope {
    reset();
    ensure_hook_installed();
    SplitScope {
        _not_send_sync: PhantomData,
    }
}

/// Holds future calls to `name` in a pending state until settled by [`fail`] or [`release`].
///
/// Calling `hold` while no [`scope`] is active installs the headless split hook automatically.
pub fn hold(name: &str) {
    let needs_hook = CONTROLLER.with(|cell| {
        let mut ctrl = cell.borrow_mut();
        ctrl.held.insert(name.to_owned());
        ctrl.hook_guard.is_none()
    });
    if needs_hook {
        ensure_hook_installed();
    }
}

/// Fails `name` with `error`.
///
/// If a call to `name` is currently parked via [`hold`], settles the oldest live parked call with
/// `Err(error)` and wakes its task waker plus any registered runtime waker outside the controller
/// borrow (leaving `name` held for subsequent retries). Otherwise queues `error` so the next call
/// to `name` fails immediately without running its body.
pub fn fail(name: &str, error: SplitError) {
    let mut pending_err = Some(error);
    let mut settled_call: Option<ParkedCall> = None;
    let mut wake_rt: Option<rune::Waker> = None;

    let needs_hook = CONTROLLER.with(|cell| {
        let mut ctrl = cell.borrow_mut();
        if let Some(call) = ctrl.pop_pending(name) {
            settled_call = Some(call);
            wake_rt = ctrl.runtime_waker.clone();
            false
        } else {
            if let Some(err) = pending_err.take() {
                ctrl.queued_failures
                    .entry(name.to_owned())
                    .or_default()
                    .push_back(err);
            }
            ctrl.hook_guard.is_none()
        }
    });

    if let Some(call) = settled_call {
        let err = pending_err
            .take()
            .expect("error must remain available for live parked call");
        let wake_task = {
            let mut slot = call.slot.borrow_mut();
            slot.result = Some(Err(err));
            slot.waker.take()
        };
        if let Some(waker) = wake_task {
            waker.wake();
        }
        if let Some(waker) = wake_rt {
            waker();
        }
    } else if needs_hook {
        ensure_hook_installed();
    }
}

/// Queues `error` to fail the next call to `name` without disturbing any currently held calls.
pub fn fail_next(name: &str, error: SplitError) {
    let needs_hook = CONTROLLER.with(|cell| {
        let mut ctrl = cell.borrow_mut();
        ctrl.queued_failures
            .entry(name.to_owned())
            .or_default()
            .push_back(error);
        ctrl.hook_guard.is_none()
    });
    if needs_hook {
        ensure_hook_installed();
    }
}

/// Clears the hold on `name`, settles every waiting call to `name` with `Ok(())`, and wakes all
/// waiting task wakers plus any registered runtime waker outside the controller borrow.
pub fn release(name: &str) {
    let (calls, wake_rt) = CONTROLLER.with(|cell| {
        let mut ctrl = cell.borrow_mut();
        ctrl.held.remove(name);
        let calls = ctrl.pending.remove(name).unwrap_or_default();
        let wake_rt = (!calls.is_empty())
            .then(|| ctrl.runtime_waker.clone())
            .flatten();
        (calls, wake_rt)
    });

    let mut task_wakers = Vec::with_capacity(calls.len());
    for call in calls {
        let mut slot = call.slot.borrow_mut();
        slot.result = Some(Ok(()));
        if let Some(waker) = slot.waker.take() {
            task_wakers.push(waker);
        }
    }

    for waker in task_wakers {
        waker.wake();
    }
    if let Some(waker) = wake_rt {
        waker();
    }
}

/// Registers a [`rune::Waker`] invoked whenever [`fail`] or [`release`] settles a parked call.
pub fn set_waker(waker: rune::Waker) {
    let prev = CONTROLLER.with(|cell| cell.borrow_mut().runtime_waker.replace(waker));
    drop(prev);
}

/// Clears any [`rune::Waker`] registered via [`set_waker`].
pub fn clear_waker() {
    let prev = CONTROLLER.with(|cell| cell.borrow_mut().runtime_waker.take());
    drop(prev);
}

/// Returns every logical split-point name called on this thread in invocation order.
pub fn calls() -> Vec<&'static str> {
    CONTROLLER.with(|cell| cell.borrow().calls.clone())
}

/// Drains and returns every logical split-point name called on this thread in invocation order.
pub fn take_calls() -> Vec<&'static str> {
    CONTROLLER.with(|cell| std::mem::take(&mut cell.borrow_mut().calls))
}

/// Clears the recorded split-point call log on this thread.
pub fn clear_calls() {
    CONTROLLER.with(|cell| cell.borrow_mut().calls.clear());
}

/// Returns `true` if `name` has been invoked at least once since the last [`scope`] or
/// [`clear_calls`].
pub fn called(name: &str) -> bool {
    CONTROLLER.with(|cell| cell.borrow().calls.iter().any(|&entry| entry == name))
}

/// Returns how many times `name` has been invoked since the last [`scope`] or [`clear_calls`].
pub fn call_count(name: &str) -> usize {
    CONTROLLER.with(|cell| {
        cell.borrow()
            .calls
            .iter()
            .filter(|&&entry| entry == name)
            .count()
    })
}

/// Returns `true` if `name` is currently held via [`hold`].
pub fn is_held(name: &str) -> bool {
    CONTROLLER.with(|cell| cell.borrow().held.contains(name))
}

/// Returns the number of live parked calls currently waiting on `name`.
pub fn pending_count(name: &str) -> usize {
    CONTROLLER.with(|cell| cell.borrow().pending.get(name).map_or(0, VecDeque::len))
}

/// Resets all thread-local split state and uninstalls the active headless split hook.
pub fn reset() {
    let (old_pending, old_waker, guard) = CONTROLLER
        .try_with(|cell| {
            let Ok(mut ctrl) = cell.try_borrow_mut() else {
                return (HashMap::new(), None, None);
            };
            ctrl.held.clear();
            ctrl.queued_failures.clear();
            ctrl.calls.clear();
            let old_pending = std::mem::take(&mut ctrl.pending);
            let old_waker = ctrl.runtime_waker.take();
            let guard = ctrl.hook_guard.take();
            (old_pending, old_waker, guard)
        })
        .unwrap_or_default();

    // Drop parked futures, user wakers, and the hook guard strictly outside the RefCell borrow.
    drop(old_pending);
    drop(old_waker);
    drop(guard);
}

#[cfg(test)]
mod tests;