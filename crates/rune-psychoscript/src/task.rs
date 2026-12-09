//! Frame-clock task scheduler and async Promise job settlement for PsychoScript sessions.
//!
//! `task.defer` queues callbacks for the end of the current entry / poll; `task.delay` and
//! `task.wait` park callbacks on Rune's frame clock (`rune::time::Instant`, wasm32-safe);
//! host async functions settle their JS `Promise`s via a single pinned `settle(ok, val)` handle
//! and `Session::with_ctx` automatically drains microtask jobs after each callback.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;

use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::bridge::{FnHandle, HostCtx, Session, Val};
use crate::workers::Shared;
use crate::{ErrorKind, ScriptError};

#[derive(Clone, Copy, PartialEq)]
struct Due(f64, u64);

impl Eq for Due {}

impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Due {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0).then(self.1.cmp(&other.1))
    }
}

struct Parked {
    func: FnHandle,
    since: f64,
    is_wait: bool,
}

/// Maximum number of active deferred callbacks run in a single [`drain_defers`] batch.
const DEFER_BATCH_LIMIT: usize = 100_000;

/// Per-VM scheduler shared directly by `Vm` and `HostCtx`.
pub(crate) struct Sched {
    clock: f64,
    read_at: Instant,
    timers: BinaryHeap<Reverse<Due>>,
    parked: FxHashMap<u64, Parked>,
    defers: VecDeque<(u64, FnHandle)>,
    pending_defers: FxHashSet<u64>,
    jobs: FxHashMap<u64, FnHandle>,
    prelude_async: Option<FnHandle>,
    next: u64,
    changed: bool,
    #[cfg(test)]
    defer_batch_limit: usize,
    pub(crate) errors: Vec<ScriptError>,
    pub(crate) shared: Arc<Shared>,
}

impl Sched {
    pub(crate) fn new(shared: Arc<Shared>, clock: f64) -> Self {
        Sched {
            clock,
            read_at: rune::time::now(),
            timers: BinaryHeap::new(),
            parked: FxHashMap::default(),
            defers: VecDeque::new(),
            pending_defers: FxHashSet::default(),
            jobs: FxHashMap::default(),
            prelude_async: None,
            next: 0,
            changed: false,
            #[cfg(test)]
            defer_batch_limit: DEFER_BATCH_LIMIT,
            errors: Vec::new(),
            shared,
        }
    }

    #[cfg(test)]
    fn defer_batch_limit(&self) -> usize {
        self.defer_batch_limit
    }

    pub(crate) fn set_prelude_async(&mut self, func: FnHandle) {
        self.prelude_async = Some(func);
    }

    pub(crate) fn prelude_async(&self) -> Option<FnHandle> {
        self.prelude_async
    }

    pub(crate) fn set_clock(&mut self, clock: f64) {
        self.clock = clock;
        self.read_at = rune::time::now();
    }

    fn now(&self) -> f64 {
        self.clock + self.read_at.elapsed().as_secs_f64()
    }

    fn alloc_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub(crate) fn defer(&mut self, func: FnHandle) -> u64 {
        let id = self.alloc_id();
        self.defers.push_back((id, func));
        self.pending_defers.insert(id);
        self.changed = true;
        id
    }

    pub(crate) fn delay(&mut self, seconds: f64, func: FnHandle, is_wait: bool) -> u64 {
        let id = self.alloc_id();
        let since = self.now();
        let at = since + seconds.max(0.0);
        self.parked.insert(
            id,
            Parked {
                func,
                since,
                is_wait,
            },
        );
        self.timers.push(Reverse(Due(at, id)));
        self.maybe_compact_timers();
        self.changed = true;
        id
    }

    pub(crate) fn cancel(&mut self, id: u64) -> Option<FnHandle> {
        if let Some(p) = self.parked.remove(&id) {
            self.maybe_compact_timers();
            return Some(p.func);
        }
        self.pending_defers.remove(&id);
        None
    }

    pub(crate) fn register_job(&mut self, job_id: u64, settle: FnHandle) {
        self.jobs.insert(job_id, settle);
    }

    pub(crate) fn cancel_job(&mut self, job_id: u64) -> Option<FnHandle> {
        self.jobs.remove(&job_id)
    }

    fn maybe_compact_timers(&mut self) {
        let live = self.parked.len();
        if self.timers.len() > live.saturating_mul(2).saturating_add(64) {
            let parked = &self.parked;
            self.timers
                .retain(|Reverse(Due(_, id))| parked.contains_key(id));
            let cap_limit = self.timers.len().saturating_mul(4).saturating_add(128);
            if self.timers.capacity() > cap_limit {
                self.timers
                    .shrink_to(self.timers.len().saturating_mul(2).saturating_add(64));
            }
        }
    }

    pub(crate) fn trim(&mut self) {
        let parked = &self.parked;
        self.timers
            .retain(|Reverse(Due(_, id))| parked.contains_key(id));
        let tcap = self.timers.len().saturating_mul(2).max(8);
        if self.timers.capacity() > tcap {
            self.timers.shrink_to(tcap);
        }
        let pcap = self.parked.len().saturating_mul(2).max(8);
        if self.parked.capacity() > pcap {
            self.parked.shrink_to(pcap);
        }
        let dcap = self.defers.len().saturating_mul(2).max(8);
        if self.defers.capacity() > dcap {
            self.defers.shrink_to(dcap);
        }
        let pdcap = self.pending_defers.len().saturating_mul(2).max(8);
        if self.pending_defers.capacity() > pdcap {
            self.pending_defers.shrink_to(pdcap);
        }
        let jcap = self.jobs.len().saturating_mul(2).max(8);
        if self.jobs.capacity() > jcap {
            self.jobs.shrink_to(jcap);
        }
        let ecap = self.errors.len().saturating_mul(2).max(4);
        if self.errors.capacity() > ecap {
            self.errors.shrink_to(ecap);
        }
    }

    pub(crate) fn next_deadline(&mut self) -> Option<f64> {
        while let Some(Reverse(Due(at, id))) = self.timers.peek().copied() {
            if self.parked.contains_key(&id) {
                return Some(at);
            }
            self.timers.pop();
        }
        None
    }

    pub(crate) fn has_defers(&self) -> bool {
        !self.defers.is_empty()
    }

    pub(crate) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Removes cancelled entries from `defers` while keeping active entries in FIFO order,
    /// returning the cancelled roots for unpinning outside the scheduler borrow.
    fn take_cancelled_defers(&mut self) -> Vec<psychoscript::Root> {
        if self.defers.len() <= self.pending_defers.len() {
            return Vec::new();
        }
        if self.pending_defers.is_empty() {
            return self.take_all_defers();
        }
        let mut unpin =
            Vec::with_capacity(self.defers.len().saturating_sub(self.pending_defers.len()));
        let pending = &self.pending_defers;
        self.defers.retain(|&(id, func)| {
            if pending.contains(&id) {
                true
            } else {
                unpin.push(func.root());
                false
            }
        });
        unpin
    }

    /// Removes every queued deferred entry (active and cancelled) and returns their roots for
    /// unpinning outside the scheduler borrow.
    fn take_all_defers(&mut self) -> Vec<psychoscript::Root> {
        self.pending_defers.clear();
        self.defers.drain(..).map(|(_, func)| func.root()).collect()
    }

    pub(crate) fn wait_for(&self, deadline: Option<f64>) -> Option<f64> {
        deadline.map(|d| (d - self.now()).max(0.0))
    }

    #[cfg(test)]
    pub(crate) fn timer_heap_len(&self) -> usize {
        self.timers.len()
    }

    #[cfg(test)]
    pub(crate) fn parked_len(&self) -> usize {
        self.parked.len()
    }

    #[cfg(test)]
    pub(crate) fn jobs_len(&self) -> usize {
        self.jobs.len()
    }

    #[cfg(test)]
    pub(crate) fn defers_len(&self) -> usize {
        self.defers.len()
    }

    #[cfg(test)]
    pub(crate) fn pending_defers_len(&self) -> usize {
        self.pending_defers.len()
    }

    #[cfg(test)]
    pub(crate) fn set_defer_batch_limit(&mut self, limit: usize) {
        self.defer_batch_limit = limit;
    }
}

/// Builds the single host-bridge dispatcher function passed to `prelude.js`.
///
/// Opcode mapping (matched by `prelude.js`):
/// - `0`: `defer(fn) -> id`
/// - `1`: `delay(seconds, fn) -> id`
/// - `2`: `wait(seconds, resolve) -> id`
/// - `3`: `cancel(id)`
/// - `4`: `reportError(msg)`
/// - `5`: `log(level, argsArray)`
pub(crate) fn build_host_bridge(
    ctx: &mut HostCtx<'_>,
    log_fn: std::rc::Rc<dyn Fn(crate::LogLevel, String)>,
) -> Val {
    ctx.new_local_fn("__rune_host", move |ctx, args| {
        match args.get(0).as_i32().unwrap_or(-1) {
            0 => {
                let Some(f) = ctx.pin_fn(args.get(1)) else {
                    return Err(ctx.type_error("task.defer needs a function"));
                };
                let Some(sched) = ctx.sched() else {
                    ctx.unpin_fn(f);
                    return Ok(Val::num(0.0));
                };
                let id = sched.borrow_mut().defer(f);
                Ok(Val::num(id as f64))
            }
            1 => {
                let seconds = args.get(1).as_f64().unwrap_or(0.0);
                let Some(f) = ctx.pin_fn(args.get(2)) else {
                    return Err(ctx.type_error("task.delay needs a function"));
                };
                let Some(sched) = ctx.sched() else {
                    ctx.unpin_fn(f);
                    return Ok(Val::num(0.0));
                };
                let id = sched.borrow_mut().delay(seconds, f, false);
                Ok(Val::num(id as f64))
            }
            2 => {
                let seconds = args.get(1).as_f64().unwrap_or(0.0);
                let Some(resolve) = ctx.pin_fn(args.get(2)) else {
                    return Err(ctx.type_error("task.wait needs a resolver"));
                };
                let Some(sched) = ctx.sched() else {
                    ctx.unpin_fn(resolve);
                    return Ok(Val::num(0.0));
                };
                let id = sched.borrow_mut().delay(seconds, resolve, true);
                Ok(Val::num(id as f64))
            }
            3 => {
                let id = args.get(1).as_f64().unwrap_or(0.0) as u64;
                let cancelled = ctx.sched().and_then(|s| s.borrow_mut().cancel(id));
                if let Some(handle) = cancelled {
                    ctx.unpin_fn(handle);
                }
                Ok(Val::UNDEFINED)
            }
            4 => {
                let msg = ctx.format_val(args.get(1));
                if let Some(sched) = ctx.sched() {
                    sched
                        .borrow_mut()
                        .errors
                        .push(ScriptError::new(ErrorKind::Runtime, msg));
                }
                Ok(Val::UNDEFINED)
            }
            5 => {
                let level = match args.get(1).as_i32().unwrap_or(0) {
                    1 => crate::LogLevel::Warn,
                    2 => crate::LogLevel::Error,
                    _ => crate::LogLevel::Info,
                };
                let arr = args.get(2);
                let len = ctx.array_len(arr).unwrap_or(0).min(10_000);
                let mut parts = Vec::with_capacity(len.min(1024));
                for i in 0..len {
                    let v = ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED);
                    parts.push(ctx.format_val(v));
                }
                log_fn(level, parts.join(" "));
                Ok(Val::UNDEFINED)
            }
            _ => {
                debug_assert!(false, "unknown __rune_host op");
                Ok(Val::UNDEFINED)
            }
        }
    })
}

/// Delivers completed host async Promises, due timers, deferred tasks, and JS microtask jobs,
/// running each callback in its own session entry so slice limits reset per callback.
pub(crate) fn poll(session: &mut Session, sched: &RefCell<Sched>, now: f64) -> usize {
    let vm_id = session.vm_id();
    let (done, due) = {
        let mut s = sched.borrow_mut();
        s.clock = now;
        s.read_at = rune::time::now();
        let done: Vec<_> = s
            .shared
            .take_completions_for(vm_id)
            .into_iter()
            .filter_map(|item| Some((s.jobs.remove(&item.id)?, item)))
            .collect();
        let mut due = Vec::new();
        while let Some(Reverse(Due(at, id))) = s.timers.peek().copied() {
            if at > now {
                break;
            }
            s.timers.pop();
            if let Some(p) = s.parked.remove(&id) {
                due.push(p);
            }
        }
        s.maybe_compact_timers();
        (done, due)
    };

    let mut resumed = done.len() + due.len();
    for (settle, item) in done {
        if session.is_fatal() {
            drop(item);
            session.unpin_fn(settle);
            continue;
        }
        run_entry(session, sched, |ctx| {
            let (ok, val) = match &item.outcome {
                Ok(data) => (true, data.to_val(ctx)),
                Err(msg) => (false, ctx.error(msg)),
            };
            drop(item);
            let f = ctx.get_fn(settle);
            let res = ctx.call_fn_val(f, Val::UNDEFINED, &[Val::bool(ok), val]);
            ctx.unpin_fn(settle);
            res
        });
    }

    for p in due {
        if session.is_fatal() {
            session.unpin_fn(p.func);
            continue;
        }
        let elapsed = (now - p.since).max(0.0);
        run_entry(session, sched, |ctx| {
            let f = ctx.get_fn(p.func);
            let res = if p.is_wait {
                ctx.call_fn_val(f, Val::UNDEFINED, &[Val::num(elapsed)])
            } else {
                ctx.call_fn_val(f, Val::UNDEFINED, &[])
            };
            ctx.unpin_fn(p.func);
            res
        });
    }

    resumed += drain_defers(session, sched);
    resumed
}

/// Removes all queued deferred tasks from [`Sched`] and releases their pinned roots.
pub(crate) fn clear_defers(session: &mut Session, sched: &RefCell<Sched>) {
    let roots = sched.borrow_mut().take_all_defers();
    session.unpin_roots(&roots);
}

/// Runs up to the batch limit of queued deferred tasks (with a fresh slice per callback) and
/// drains pending Promise microtasks.
///
/// Active callbacks beyond the batch limit stay queued in FIFO order for subsequent polls so
/// their pinned roots remain valid until executed or cleared on fatal error / teardown.
pub(crate) fn drain_defers(session: &mut Session, sched: &RefCell<Sched>) -> usize {
    #[cfg(test)]
    let limit = sched.borrow().defer_batch_limit();
    #[cfg(not(test))]
    let limit = DEFER_BATCH_LIMIT;
    drain_defers_with_limit(session, sched, limit)
}

fn drain_defers_with_limit(
    session: &mut Session,
    sched: &RefCell<Sched>,
    batch_limit: usize,
) -> usize {
    collect_unhandled_rejections(session, sched);
    if session.is_fatal() {
        clear_defers(session, sched);
        return 0;
    }
    let mut n = 0;
    loop {
        if n >= batch_limit {
            let roots = {
                let mut s = sched.borrow_mut();
                let cancelled = s.take_cancelled_defers();
                if !s.defers.is_empty() {
                    s.changed = true;
                    s.errors.push(defer_batch_overflow_error(batch_limit));
                }
                cancelled
            };
            session.unpin_roots(&roots);
            break;
        }
        let next = {
            let mut s = sched.borrow_mut();
            s.defers
                .pop_front()
                .map(|(id, func)| (func, s.pending_defers.remove(&id)))
        };
        let Some((func, active)) = next else {
            break;
        };
        if !active {
            session.unpin_fn(func);
            continue;
        }
        let mut unpinned = false;
        run_entry(session, sched, |ctx| {
            let f = ctx.get_fn(func);
            let res = ctx.call_fn_val(f, Val::UNDEFINED, &[]);
            ctx.unpin_fn(func);
            unpinned = true;
            res
        });
        if !unpinned {
            session.unpin_fn(func);
        }
        n += 1;
        if session.is_fatal() {
            clear_defers(session, sched);
            break;
        }
    }
    n
}

fn defer_batch_overflow_error(batch_limit: usize) -> ScriptError {
    let message = if batch_limit == DEFER_BATCH_LIMIT {
        "task.defer: more than 100,000 deferred tasks in one batch; remaining tasks deferred to next poll"
            .to_owned()
    } else {
        format!(
            "task.defer: more than {batch_limit} deferred tasks in one batch; remaining tasks deferred to next poll"
        )
    };
    ScriptError::new(ErrorKind::Runtime, message)
}

fn run_entry(
    session: &mut Session,
    sched: &RefCell<Sched>,
    f: impl FnOnce(&mut HostCtx<'_>) -> Result<Val, Val>,
) {
    let entry = session.with_ctx(|ctx| {
        f(ctx)
            .map(|_| ())
            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
    });
    match entry {
        Ok(Ok(())) => {}
        Ok(Err(err)) => record_err(sched, err),
        Err(diag) => record_err(sched, ScriptError::from(diag)),
    }
    collect_unhandled_rejections(session, sched);
}

/// Drains unhandled promise rejections from `session` into `Sched.errors`.
pub(crate) fn collect_unhandled_rejections(session: &mut Session, sched: &RefCell<Sched>) {
    let rejections = session.take_unhandled_rejections();
    if !rejections.is_empty() {
        let mut s = sched.borrow_mut();
        for msg in rejections {
            s.errors.push(ScriptError::new(
                ErrorKind::Runtime,
                format!("Unhandled promise rejection: {msg}"),
            ));
        }
    }
}

fn record_err(sched: &RefCell<Sched>, err: ScriptError) {
    sched.borrow_mut().errors.push(err);
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
