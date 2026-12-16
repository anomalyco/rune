//! Minimal JavaScript `Promise` <-> Rust `Future` bridge for browser `wasm32` targets.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::mem;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use js_sys::Promise;
use wasm_bindgen::{JsValue, closure::Closure};

type JsCb = Closure<dyn FnMut(JsValue)>;
type CbPair = (JsCb, JsCb);
type TaskSlot = (Pin<Box<dyn Future<Output = ()>>>, Arc<TaskWaker>, Waker);

enum Inner {
    /// Promise has not settled and the future is still alive.
    /// `cbs` is `None` only while `Promise::then2` is still executing (synchronous-`.then` guard).
    Pending {
        waker: Option<Waker>,
        cbs: Option<CbPair>,
    },
    /// Promise settled before the final `poll`.
    Ready(Result<JsValue, JsValue>),
    /// Future was dropped before settlement; `cbs` stays alive until JS settles so neither
    /// callback is invoked after being dropped, and both handles are freed on settle.
    Dropped { cbs: Option<CbPair> },
    /// Terminal state: settled and either polled to completion or dropped.
    Done,
}

fn settle(state: &RefCell<Inner>, out: Result<JsValue, JsValue>) {
    let (cbs, waker, dropped_out) = {
        let mut s = state.borrow_mut();
        match mem::replace(&mut *s, Inner::Done) {
            Inner::Pending { waker, cbs } => {
                *s = Inner::Ready(out);
                (cbs, waker, None)
            }
            Inner::Dropped { cbs } => (cbs, None, Some(out)),
            Inner::Ready(prev) => {
                *s = Inner::Ready(prev);
                (None, None, Some(out))
            }
            Inner::Done => (None, None, Some(out)),
        }
    };
    drop((cbs, dropped_out));
    if let Some(w) = waker {
        w.wake();
    }
}

/// A Rust [`Future`] backed by a JavaScript [`Promise`], resolving to `Result<JsValue, JsValue>`.
pub struct JsFuture(Rc<RefCell<Inner>>);

impl fmt::Debug for JsFuture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JsFuture { .. }")
    }
}

impl From<Promise> for JsFuture {
    fn from(promise: Promise) -> Self {
        let state = Rc::new(RefCell::new(Inner::Pending {
            waker: None,
            cbs: None,
        }));
        let (ok_s, err_s) = (Rc::clone(&state), Rc::clone(&state));
        let ok = JsCb::once_assert_unwind_safe(move |v: JsValue| settle(&ok_s, Ok(v)));
        let err = JsCb::once_assert_unwind_safe(move |e: JsValue| settle(&err_s, Err(e)));
        drop(promise.then2(&ok, &err));
        let sync_cbs = {
            let mut s = state.borrow_mut();
            match &mut *s {
                Inner::Pending { cbs, .. } | Inner::Dropped { cbs } => {
                    *cbs = Some((ok, err));
                    None
                }
                Inner::Ready(_) | Inner::Done => Some((ok, err)),
            }
        };
        drop(sync_cbs);
        Self(state)
    }
}

impl Future for JsFuture {
    type Output = Result<JsValue, JsValue>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let prev = {
            let mut s = self.0.borrow_mut();
            match &mut *s {
                Inner::Pending { waker, .. } => {
                    if waker.as_ref().is_none_or(|w| !w.will_wake(cx.waker())) {
                        waker.replace(cx.waker().clone())
                    } else {
                        None
                    }
                }
                Inner::Ready(_) => match mem::replace(&mut *s, Inner::Done) {
                    Inner::Ready(res) => return Poll::Ready(res),
                    _ => None,
                },
                Inner::Dropped { .. } | Inner::Done => None,
            }
        };
        drop(prev);
        Poll::Pending
    }
}

impl Drop for JsFuture {
    fn drop(&mut self) {
        let (waker, result) = {
            let mut s = self.0.borrow_mut();
            match mem::replace(&mut *s, Inner::Done) {
                Inner::Pending { waker, cbs } => {
                    *s = Inner::Dropped { cbs };
                    (waker, None)
                }
                Inner::Ready(res) => (None, Some(res)),
                Inner::Dropped { cbs } => {
                    *s = Inner::Dropped { cbs };
                    (None, None)
                }
                Inner::Done => (None, None),
            }
        };
        drop((waker, result));
    }
}

struct Queue {
    ready: Mutex<VecDeque<u64>>,
    scheduled: AtomicBool,
}

struct TaskWaker {
    id: u64,
    queued: AtomicBool,
    q: Arc<Queue>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            if let Ok(mut r) = self.q.ready.lock() {
                r.push_back(self.id);
            }
            LOCAL
                .try_with(|l| {
                    if Arc::ptr_eq(&l.q, &self.q) {
                        l.schedule();
                    }
                })
                .ok();
        }
    }
}

struct Local {
    next_id: Cell<u64>,
    q: Arc<Queue>,
    tasks: RefCell<crate::FxHashMap<u64, TaskSlot>>,
    p: Promise,
    cb: JsCb,
}

impl Local {
    fn schedule(&self) {
        if !self.q.scheduled.swap(true, Ordering::SeqCst) {
            drop(self.p.then2(&self.cb, &self.cb));
        }
    }

    fn drain(&self) {
        struct Guard<'a>(&'a Local);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.q.scheduled.store(false, Ordering::SeqCst);
                if self.0.q.ready.lock().is_ok_and(|r| !r.is_empty()) {
                    self.0.schedule();
                }
            }
        }
        let _g = Guard(self);
        let n = self.q.ready.lock().map_or(0, |r| r.len());
        for _ in 0..n {
            let Some(id) = self.q.ready.lock().ok().and_then(|mut r| r.pop_front()) else {
                break;
            };
            let Some((mut fut, tw, w)) = self.tasks.borrow_mut().remove(&id) else {
                continue;
            };
            tw.queued.store(false, Ordering::Release);
            if fut.as_mut().poll(&mut Context::from_waker(&w)).is_pending() {
                self.tasks.borrow_mut().insert(id, (fut, tw, w));
            }
        }
    }
}

thread_local! {
    static LOCAL: Local = Local {
        next_id: Cell::new(1),
        q: Arc::new(Queue {
            ready: Mutex::new(VecDeque::new()),
            scheduled: AtomicBool::new(false),
        }),
        tasks: RefCell::new(crate::FxHashMap::default()),
        p: Promise::resolve(&JsValue::UNDEFINED),
        cb: JsCb::own_assert_unwind_safe(|_: JsValue| {
            LOCAL.try_with(Local::drain).ok();
        }),
    };
}

/// Runs a `'static` Rust [`Future`] on the current thread's microtask queue.
pub fn spawn_local<F: Future<Output = ()> + 'static>(future: F) {
    LOCAL.with(|l| {
        let id = l.next_id.get();
        l.next_id.set(id.wrapping_add(1));
        let tw = Arc::new(TaskWaker {
            id,
            queued: AtomicBool::new(true),
            q: Arc::clone(&l.q),
        });
        let w = Waker::from(Arc::clone(&tw));
        l.tasks.borrow_mut().insert(id, (Box::pin(future), tw, w));
        if let Ok(mut r) = l.q.ready.lock() {
            r.push_back(id);
        }
        l.schedule();
    });
}

/// Converts a `'static` Rust [`Future`] into a JavaScript [`Promise`].
pub fn future_to_promise<F: Future<Output = Result<JsValue, JsValue>> + 'static>(
    future: F,
) -> Promise {
    let mut future = Some(future);
    Promise::new(&mut move |resolve, reject| {
        if let Some(future) = future.take() {
            spawn_local(async move {
                match future.await {
                    Ok(v) => drop(resolve.call1(&JsValue::UNDEFINED, &v)),
                    Err(e) => drop(reject.call1(&JsValue::UNDEFINED, &e)),
                }
            });
        }
    })
}
