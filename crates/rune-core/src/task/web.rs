//! The web's stand-in for threads: queued work and served channels run on the main thread.
//!
//! With [`start_runners`] (from a JSPI export) they run on 16 fibers partitioned into 12 shared
//! runners and 4 foreground-reserve runners: each fiber's work may [`wait`] on a promise, which
//! suspends that fiber alone while frames, input and the other fibers go on. Served channels are
//! claimed individually so one suspended channel never stalls another; background work
//! ([`queue_background`]) runs only on the 12 shared fibers (with bounded fairness against
//! foreground bursts) so slow background requests never starve foreground work or served
//! channels. Without JSPI they run from a timer task, a few milliseconds at a time, unable to
//! wait. Either way the queue is never borrowed while work runs, so work may queue more.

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

#[derive(Default)]
struct Queue {
    lanes: LaneQueues<Work, Drain>,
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
    schedule_n(Lane::Foreground, 1);
}

pub(super) fn queue_background(work: Work) {
    QUEUE.with(|q| q.borrow_mut().lanes.push_background(work));
    schedule_n(Lane::Background, 1);
}

pub(super) fn queue_after(delay: Duration, work: Work) {
    let callback = Closure::once_into_js(move || queue(work));
    set_timeout(callback.unchecked_ref(), delay);
}

pub(super) fn serve(drain: Drain) {
    QUEUE.with(|q| q.borrow_mut().lanes.register_drain(drain));
    schedule_n(Lane::Foreground, 1);
}

/// After a batch of events (or an immediate `Queue::send`): marks all live served channels pending
/// and wakes up to one idle fiber per immediately claimable channel.
pub(super) fn pump() {
    let claimable = QUEUE.with(|q| q.borrow_mut().lanes.mark_all_drains_pending());
    if claimable > 0 {
        schedule_n(Lane::Foreground, claimable);
    }
}

/// Gets what's waiting run: wakes up to `count` idle fibers for `lane`, or sets one timer task
/// when fibers are inactive. With every eligible fiber busy, nothing: each looks at the queue
/// again before it rests.
fn schedule_n(lane: Lane, count: usize) {
    if count == 0 {
        return;
    }
    #[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
    {
        enum Then {
            WakeOne(Waker),
            WakeMany(Vec<Waker>),
            Timer,
            Nothing,
        }
        let then = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            if let Some(idle) = &mut q.fibers {
                if count == 1 {
                    return idle.pop_for(lane).map_or(Then::Nothing, Then::WakeOne);
                }
                let mut wakers = Vec::with_capacity(count);
                for _ in 0..count {
                    let Some(waker) = idle.pop_for(lane) else {
                        break;
                    };
                    wakers.push(waker);
                }
                return match wakers.len() {
                    0 => Then::Nothing,
                    1 => wakers.pop().map_or(Then::Nothing, Then::WakeOne),
                    _ => Then::WakeMany(wakers),
                };
            }
            if std::mem::replace(&mut q.scheduled, true) {
                Then::Nothing
            } else {
                Then::Timer
            }
        });
        match then {
            Then::WakeOne(fiber) => fiber.wake(),
            Then::WakeMany(fibers) => {
                for fiber in fibers {
                    fiber.wake();
                }
            }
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

/// Runs one piece of what's waiting for `kind`: one claimable served channel, else foreground
/// work, and (for shared fibers only, with bounded fairness) background work. False when nothing
/// eligible is ready.
#[cfg(all(not(target_feature = "atomics"), feature = "jspi"))]
fn step(kind: FiberKind) -> bool {
    let next = QUEUE.with(|q| q.borrow_mut().lanes.pop_for_fiber(kind));
    match next {
        StepItem::Drain(idx, mut drain) => {
            IN_WORK.set(true);
            let served = drain();
            IN_WORK.set(false);
            let (requeue, retired) = QUEUE.with(|q| {
                q.borrow_mut()
                    .lanes
                    .finish_drain(idx, drain, matches!(served, Served::Done))
            });
            // Drop any retired handler outside QUEUE's borrow: its destructor may send to a queue.
            drop(retired);
            if requeue {
                schedule_n(Lane::Foreground, 1);
            }
            true
        }
        StepItem::Work(work) => {
            IN_WORK.set(true);
            work();
            IN_WORK.set(false);
            // What the work fed a served channel gets a look next.
            let claimable = QUEUE.with(|q| q.borrow_mut().lanes.mark_all_drains_pending());
            if claimable > 0 {
                schedule_n(Lane::Foreground, claimable);
            }
            true
        }
        StepItem::Empty => false,
    }
}

/// Waits to be woken by `schedule_n`.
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

/// Without fibers: drains claimable served channels and runs queued work (with bounded
/// foreground/background fairness) until empty or the slice is spent; what's left gets another
/// task.
fn run() {
    QUEUE.with(|q| q.borrow_mut().scheduled = false);
    let start = crate::time::now();
    loop {
        drain_claimable(start);
        if start.elapsed() >= SLICE {
            break;
        }
        let next = QUEUE.with(|q| q.borrow_mut().lanes.pop_timer_slice());
        let Some(work) = next else { break };
        work();
        QUEUE.with(|q| {
            let _ = q.borrow_mut().lanes.mark_all_drains_pending();
        });
        if start.elapsed() >= SLICE {
            break;
        }
    }
    drain_claimable(start);
    let next_lane = QUEUE.with(|q| {
        let q = q.borrow();
        if q.lanes.has_claimable_drain() {
            Some(Lane::Foreground)
        } else {
            q.lanes.next_pending_lane()
        }
    });
    if let Some(lane) = next_lane {
        schedule_n(lane, 1);
    }
}

fn drain_claimable(start: crate::time::Instant) {
    loop {
        let Some((idx, mut drain)) = QUEUE.with(|q| q.borrow_mut().lanes.claim_drain()) else {
            break;
        };
        let served = drain();
        let (_requeue, retired) = QUEUE.with(|q| {
            q.borrow_mut()
                .lanes
                .finish_drain(idx, drain, matches!(served, Served::Done))
        });
        drop(retired);
        if start.elapsed() >= SLICE {
            break;
        }
    }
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
