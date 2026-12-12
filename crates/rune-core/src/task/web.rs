//! The web's stand-in for threads: queued work and served channels run on the main thread.
//!
//! With [`start_runners`] (from a JSPI export) they run on 16 fibers partitioned into 12 shared
//! runners and 4 foreground-reserve runners: each fiber's work may [`wait`] on a promise, which
//! suspends that fiber alone while frames, input and the other fibers go on. Background work
//! ([`queue_background`]) runs only on the 12 shared fibers so slow background requests never
//! starve foreground work or served channels. Without JSPI they run from a timer task, a few
//! milliseconds at a time, unable to wait. Either way the queue is never borrowed while work
//! runs, so work may queue more.

#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
use std::cell::Cell;
use std::cell::RefCell;
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
use std::task::{Poll, Waker};
use std::time::Duration;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
use super::queue::web_lanes::{
    FOREGROUND_RESERVE, FiberKind, IdleFibers, SHARED_RUNNERS, StepItem,
};
use super::queue::web_lanes::{Lane, LaneQueues};

type Work = Box<dyn FnOnce() + Send>;
type Drain = Box<dyn FnMut() -> Served + Send>;

/// What one drain of a served channel found.
pub(super) enum Served {
    /// Nothing waiting (it may have taken some first).
    Idle,
    /// Its handler broke, or every sender is gone: it's dropped.
    Done,
}

/// The longest a timer task or a fiber runs work before it lets the page draw and take input.
const SLICE: Duration = Duration::from_millis(8);

/// A served channel's place in the queue.
enum Slot {
    Ready(Drain),
    /// A fiber is draining it now.
    Out,
    /// Its handler broke, or every sender is gone.
    Gone,
}

#[derive(Default)]
struct Queue {
    lanes: LaneQueues<Work>,
    /// Served channels.
    drains: Vec<Slot>,
    /// A timer task is set and hasn't run yet (without fibers).
    scheduled: bool,
    /// The fibers, once started; idle shared and foreground-reserve fibers wait here to be woken.
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    fibers: Option<IdleFibers<Waker>>,
}

thread_local! {
    static QUEUE: RefCell<Queue> = RefCell::default();
    /// Work is running on a fiber now (not suspended): only then may it wait.
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    static IN_WORK: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn queue(work: Work) {
    QUEUE.with(|q| q.borrow_mut().lanes.push_foreground(work));
    schedule(Lane::Foreground);
}

pub(super) fn queue_background(work: Work) {
    QUEUE.with(|q| q.borrow_mut().lanes.push_background(work));
    schedule(Lane::Background);
}

pub(super) fn queue_after(delay: Duration, work: Work) {
    let callback = Closure::once_into_js(move || queue(work));
    set_timeout(callback.unchecked_ref(), delay);
}

pub(super) fn serve(drain: Drain) {
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        q.drains.push(Slot::Ready(drain));
        q.lanes.drains_due = true;
    });
    schedule(Lane::Foreground);
}

/// After a batch of events (or an immediate `Queue::send`): the served channels get a look, when
/// there are any.
pub(super) fn pump() {
    let due = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        q.lanes.drains_due |= !q.drains.is_empty();
        q.lanes.drains_due
    });
    if due {
        schedule(Lane::Foreground);
    }
}

/// Gets what's waiting run: an idle fiber woken for `lane`, or one timer task set. With every
/// eligible fiber busy, nothing: each looks at the queue again before it rests.
fn schedule(lane: Lane) {
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        enum Then {
            Wake(Waker),
            Timer,
            Nothing,
        }
        let then = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            if let Some(idle) = &mut q.fibers {
                return idle.pop_for(lane).map_or(Then::Nothing, Then::Wake);
            }
            if std::mem::replace(&mut q.scheduled, true) {
                Then::Nothing
            } else {
                Then::Timer
            }
        });
        match then {
            Then::Wake(fiber) => fiber.wake(),
            Then::Timer => {
                let callback = Closure::once_into_js(run);
                set_timeout(callback.unchecked_ref(), Duration::ZERO);
            }
            Then::Nothing => {}
        }
    }
    #[cfg(any(target_feature = "atomics", not(feature = "jspi")))]
    {
        let _ = lane;
        let start_timer = QUEUE.with(|q| !std::mem::replace(&mut q.borrow_mut().scheduled, true));
        if start_timer {
            let callback = Closure::once_into_js(run);
            set_timeout(callback.unchecked_ref(), Duration::ZERO);
        }
    }
}

pub(super) fn start_runners() {
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        let started = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            if q.fibers.is_some() {
                return false;
            }
            q.fibers = Some(IdleFibers::default());
            true
        });
        if started {
            // Spawned from a JSPI context, each fiber's polls are entered as promising: its work
            // can wait. 12 shared fibers serve drains, foreground, and background work; 4
            // foreground-reserve fibers serve drains and foreground work only.
            for _ in 0..SHARED_RUNNERS {
                wasm_bindgen_futures::spawn_local(fiber(FiberKind::Shared));
            }
            for _ in 0..FOREGROUND_RESERVE {
                wasm_bindgen_futures::spawn_local(fiber(FiberKind::Foreground));
            }
        }
    }
}

pub(super) fn can_wait() -> bool {
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        IN_WORK.get()
    }
    #[cfg(any(target_feature = "atomics", not(feature = "jspi")))]
    {
        false
    }
}

pub(super) fn wait(promise: &js_sys::Promise) -> Option<Result<JsValue, JsValue>> {
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        if !IN_WORK.get() {
            return None;
        }
        // While this fiber is suspended the page runs other code, which is not task work.
        IN_WORK.set(false);
        #[allow(deprecated)]
        let settled = js_sys::futures::jspi_block_on_promise(promise);
        IN_WORK.set(true);
        Some(settled)
    }
    #[cfg(any(target_feature = "atomics", not(feature = "jspi")))]
    {
        let _ = promise;
        None
    }
}

pub(super) fn sleep(wait_for: Duration) {
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        let timer = js_sys::Promise::new(&mut |resolve, _| {
            if let Some(window) = web_sys::window() {
                window
                    .set_timeout_with_callback_and_timeout_and_arguments_0(
                        &resolve,
                        millis(wait_for),
                    )
                    .ok();
            }
        });
        drop(wait(&timer));
    }
    #[cfg(any(target_feature = "atomics", not(feature = "jspi")))]
    {
        let _ = wait_for;
    }
}

/// One fiber: takes what's waiting for `kind`, a slice at a time, and rests when there's nothing.
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
async fn fiber(kind: FiberKind) {
    loop {
        let start = crate::time::now();
        while start.elapsed() < SLICE {
            if !step(kind) {
                rest(kind).await;
                break;
            }
        }
        if start.elapsed() >= SLICE {
            yield_to_page().await;
        }
    }
}

/// Runs one piece of what's waiting for `kind`: served channels when due, then foreground work,
/// and (for shared fibers only) background work. False when there was nothing eligible.
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
fn step(kind: FiberKind) -> bool {
    let next = QUEUE.with(|q| q.borrow_mut().lanes.pop_for_fiber(kind));
    match next {
        StepItem::Drains => {
            IN_WORK.set(true);
            drain_all();
            IN_WORK.set(false);
            true
        }
        StepItem::Work(work) => {
            IN_WORK.set(true);
            work();
            IN_WORK.set(false);
            // What the work fed a served channel gets a look next.
            QUEUE.with(|q| {
                let mut q = q.borrow_mut();
                q.lanes.drains_due |= !q.drains.is_empty();
            });
            true
        }
        StepItem::Empty => false,
    }
}

/// Waits to be woken by `schedule`.
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
fn rest(kind: FiberKind) -> impl std::future::Future<Output = ()> {
    let mut parked = false;
    std::future::poll_fn(move |cx| {
        if parked {
            return Poll::Ready(());
        }
        parked = true;
        QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            if let Some(idle) = &mut q.fibers {
                idle.park(kind, cx.waker().clone());
            }
        });
        Poll::Pending
    })
}

/// Lets the page draw and take input before the fiber goes on.
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
fn yield_to_page() -> impl std::future::Future<Output = ()> {
    let mut set = false;
    std::future::poll_fn(move |cx| {
        if set {
            return Poll::Ready(());
        }
        set = true;
        let waker = cx.waker().clone();
        let callback = Closure::once_into_js(move || waker.wake());
        set_timeout(callback.unchecked_ref(), Duration::ZERO);
        Poll::Pending
    })
}

/// Without fibers: drains the served channels and runs queued work (foreground before background)
/// until both are empty or the slice is spent; what's left gets another task.
fn run() {
    QUEUE.with(|q| q.borrow_mut().scheduled = false);
    let start = crate::time::now();
    loop {
        drain_all();
        let next = QUEUE.with(|q| q.borrow_mut().lanes.pop_timer_slice());
        let Some(work) = next else { break };
        work();
        if start.elapsed() >= SLICE {
            break;
        }
    }
    drain_all();
    if let Some(lane) = QUEUE.with(|q| q.borrow().lanes.next_pending_lane()) {
        schedule(lane);
    }
}

fn drain_all() {
    let count = QUEUE.with(|q| q.borrow().drains.len());
    for i in 0..count {
        let Some(mut drain) = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            match q.drains.get_mut(i) {
                Some(slot @ Slot::Ready(_)) => match std::mem::replace(slot, Slot::Out) {
                    Slot::Ready(drain) => Some(drain),
                    _ => None,
                },
                _ => None,
            }
        }) else {
            continue;
        };
        let served = drain();
        QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            if let Some(slot) = q.drains.get_mut(i) {
                *slot = match served {
                    Served::Idle => Slot::Ready(drain),
                    Served::Done => Slot::Gone,
                };
            }
        });
    }
    // Slots move only while none is out: a fiber running a drain puts it back by its place.
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if !q.drains.iter().any(|s| matches!(s, Slot::Out)) {
            q.drains.retain(|s| matches!(s, Slot::Ready(_)));
        }
    });
}

fn millis(d: Duration) -> i32 {
    d.as_millis().min(i32::MAX as u128) as i32
}

fn set_timeout(callback: &js_sys::Function, delay: Duration) {
    if let Some(window) = web_sys::window() {
        window
            .set_timeout_with_callback_and_timeout_and_arguments_0(callback, millis(delay))
            .ok();
    }
}
