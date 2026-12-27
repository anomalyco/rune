//! Frame-clock task scheduler and async Promise job settlement for PsychoScript sessions.
//!
//! `task.defer` queues callbacks for the end of the current entry / poll; `task.delay` and
//! `task.wait` park callbacks on Rune's frame clock (`rune::time::Instant`, wasm32-safe);
//! host async functions settle their JS `Promise`s via a single pinned `settle(ok, val)` handle
//! and `Session::with_ctx` automatically drains microtask jobs after each callback.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune_core::fx::{FxHashMap, FxHashSet};

use crate::bridge::{FnHandle, HostCtx, Session, Val};
use crate::workers::{QueuedCompletion, Shared};
use crate::{ErrorKind, PollBudget, ScriptError};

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

/// How [`Sched`] advances logical time between host clock updates.
#[derive(Clone, Copy)]
enum ClockSource {
    /// Default live-window mode: interpolates real monotonic elapsed time since `read_at`.
    Wall { read_at: Instant },
    /// Authoritative host-clock mode: returns `Sched::clock` verbatim with no wall interpolation.
    Host,
}

/// Per-VM scheduler stored inside `Session` user data.
pub(crate) struct Sched {
    clock: f64,
    clock_source: ClockSource,
    timers: BinaryHeap<Reverse<Due>>,
    parked: FxHashMap<u64, Parked>,
    defers: VecDeque<(u64, FnHandle)>,
    pending_defers: FxHashSet<u64>,
    jobs: FxHashMap<u64, FnHandle>,
    ready_completions: VecDeque<QueuedCompletion>,
    prelude_async: Option<FnHandle>,
    next: u64,
    poll_cursor: u8,
    changed: bool,
    #[cfg(test)]
    #[cfg(feature = "compiler")]
    defer_batch_limit: usize,
    pub(crate) errors: Vec<ScriptError>,
    pub(crate) shared: Arc<Shared>,
}

impl Sched {
    pub(crate) fn new(shared: Arc<Shared>, clock: f64) -> Self {
        Sched {
            clock,
            clock_source: ClockSource::Wall { read_at: rune::time::now() },
            timers: BinaryHeap::new(),
            parked: FxHashMap::default(),
            defers: VecDeque::new(),
            pending_defers: FxHashSet::default(),
            jobs: FxHashMap::default(),
            ready_completions: VecDeque::new(),
            prelude_async: None,
            next: 0,
            poll_cursor: 0,
            changed: false,
            #[cfg(test)]
            #[cfg(feature = "compiler")]
            defer_batch_limit: DEFER_BATCH_LIMIT,
            errors: Vec::new(),
            shared,
        }
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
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
        if let ClockSource::Wall { read_at } = &mut self.clock_source {
            *read_at = rune::time::now();
        }
    }

    pub(crate) fn set_host_clock(&mut self, clock: f64) {
        self.clock = clock;
        self.clock_source = ClockSource::Host;
    }

    pub(crate) fn set_clock_at(&mut self, clock: f64, read_at: Instant) {
        self.clock = clock;
        self.clock_source = ClockSource::Wall { read_at };
    }

    fn now(&self) -> f64 {
        match self.clock_source {
            ClockSource::Wall { read_at } => self.clock + read_at.elapsed().as_secs_f64(),
            ClockSource::Host => self.clock,
        }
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
        self.parked.insert(id, Parked { func, since, is_wait });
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
        if self.timers.is_empty() {
            if self.timers.capacity() > 0 {
                self.timers.shrink_to_fit();
            }
        } else {
            let tcap = self.timers.len().saturating_mul(2).max(8);
            if self.timers.capacity() > tcap {
                self.timers.shrink_to(tcap);
            }
        }
        if self.parked.is_empty() {
            if self.parked.capacity() > 0 {
                self.parked.shrink_to_fit();
            }
        } else {
            let pcap = self.parked.len().saturating_mul(2).max(8);
            if self.parked.capacity() > pcap {
                self.parked.shrink_to(pcap);
            }
        }
        if self.defers.is_empty() {
            if self.defers.capacity() > 0 {
                self.defers.shrink_to_fit();
            }
        } else {
            let dcap = self.defers.len().saturating_mul(2).max(8);
            if self.defers.capacity() > dcap {
                self.defers.shrink_to(dcap);
            }
        }
        if self.pending_defers.is_empty() {
            if self.pending_defers.capacity() > 0 {
                self.pending_defers.shrink_to_fit();
            }
        } else {
            let pdcap = self.pending_defers.len().saturating_mul(2).max(8);
            if self.pending_defers.capacity() > pdcap {
                self.pending_defers.shrink_to(pdcap);
            }
        }
        let jobs = &self.jobs;
        self.ready_completions.retain(|item| jobs.contains_key(&item.id));
        if self.ready_completions.is_empty() {
            if self.ready_completions.capacity() > 0 { self.ready_completions.shrink_to_fit(); }
        } else {
            let rcap = self.ready_completions.len().saturating_mul(2).max(8);
            if self.ready_completions.capacity() > rcap { self.ready_completions.shrink_to(rcap); }
        }
        if self.jobs.is_empty() {
            if self.jobs.capacity() > 0 {
                self.jobs.shrink_to_fit();
            }
        } else {
            let jcap = self.jobs.len().saturating_mul(2).max(8);
            if self.jobs.capacity() > jcap {
                self.jobs.shrink_to(jcap);
            }
        }
        if self.errors.is_empty() {
            if self.errors.capacity() > 0 {
                self.errors.shrink_to_fit();
            }
        } else {
            let ecap = self.errors.len().saturating_mul(2).max(4);
            if self.errors.capacity() > ecap {
                self.errors.shrink_to(ecap);
            }
        }
    }

    /// Lower-bound Rust-heap bytes owned by this scheduler's internal tables (`timers`, `parked`,
    /// `defers`, `pending_defers`, `jobs`, `errors`) plus the boxed `Sched` struct itself.
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.timers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Reverse<Due>>()),
            )
            .saturating_add(
                self.parked
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, Parked)>() + 1),
            )
            .saturating_add(
                self.defers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, FnHandle)>()),
            )
            .saturating_add(
                self.pending_defers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u64>() + 1),
            )
            .saturating_add(
                self.jobs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, FnHandle)>() + 1),
            )
            .saturating_add(
                self.ready_completions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<QueuedCompletion>()),
            )
            .saturating_add(
                self.errors
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ScriptError>()),
            )
            .saturating_add(
                self.errors
                    .iter()
                    .map(|e| e.message.capacity())
                    .sum::<usize>(),
            )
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

    pub(crate) fn has_live_defers(&self) -> bool {
        !self.pending_defers.is_empty()
    }

    pub(crate) fn has_ready_completions(&mut self) -> bool {
        while let Some(front) = self.ready_completions.front() {
            if self.jobs.contains_key(&front.id) {
                return true;
            }
            self.ready_completions.pop_front();
        }
        false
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
    #[cfg(feature = "compiler")]
    pub(crate) fn timer_heap_len(&self) -> usize {
        self.timers.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn parked_len(&self) -> usize {
        self.parked.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn jobs_len(&self) -> usize {
        self.jobs.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn ready_completions_len(&self) -> usize {
        self.ready_completions.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn defers_len(&self) -> usize {
        self.defers.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn pending_defers_len(&self) -> usize {
        self.pending_defers.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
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
                let Some(id) = ctx.with_user_data_mut::<Sched, _>(|s| s.defer(f)) else {
                    ctx.unpin_fn(f);
                    return Ok(Val::num(0.0));
                };
                Ok(Val::num(id as f64))
            }
            1 => {
                let seconds = args.get(1).as_f64().unwrap_or(0.0);
                let Some(f) = ctx.pin_fn(args.get(2)) else {
                    return Err(ctx.type_error("task.delay needs a function"));
                };
                let id = ctx
                    .with_user_data_mut::<Sched, _>(|s| s.delay(seconds, f, false))
                    .unwrap_or(0);
                Ok(Val::num(id as f64))
            }
            2 => {
                let seconds = args.get(1).as_f64().unwrap_or(0.0);
                let Some(resolve) = ctx.pin_fn(args.get(2)) else {
                    return Err(ctx.type_error("task.wait needs a resolver"));
                };
                let id = ctx
                    .with_user_data_mut::<Sched, _>(|s| s.delay(seconds, resolve, true))
                    .unwrap_or(0);
                Ok(Val::num(id as f64))
            }
            3 => {
                let id = args.get(1).as_f64().unwrap_or(0.0) as u64;
                if let Some(Some(handle)) = ctx.with_user_data_mut::<Sched, _>(|s| s.cancel(id)) {
                    ctx.unpin_fn(handle);
                }
                Ok(Val::UNDEFINED)
            }
            4 => {
                let msg = ctx.format_val(args.get(1));
                ctx.with_user_data_mut::<Sched, _>(|s| {
                    s.errors.push(ScriptError::new(ErrorKind::Runtime, msg));
                });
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

#[derive(Clone, Copy, Debug)]
pub(crate) struct PollTracker {
    max_callbacks: Option<usize>,
    max_duration: Option<Duration>,
    started_at: Option<Instant>,
    ran: usize,
}

impl PollTracker {
    pub(crate) fn new(budget: PollBudget) -> Self {
        Self {
            max_callbacks: budget.max_callbacks.map(|n| n.max(1)),
            max_duration: budget.max_duration,
            started_at: budget.max_duration.map(|_| rune::time::now()),
            ran: 0,
        }
    }

    pub(crate) fn can_run(&self) -> bool {
        if self.ran == 0 {
            return true;
        }
        if let Some(max) = self.max_callbacks
            && self.ran >= max
        {
            return false;
        }
        if let (Some(limit), Some(start)) = (self.max_duration, self.started_at)
            && start.elapsed() >= limit
        {
            return false;
        }
        true
    }

    pub(crate) fn record(&mut self) {
        self.ran = self.ran.saturating_add(1);
    }
}

fn drain_completions(session: &mut Session, tracker: &mut PollTracker) -> usize {
    let mut ran = 0;
    while tracker.can_run() {
        let next = session.with_user_data_mut::<Sched, _>(|s| {
            while let Some(item) = s.ready_completions.pop_front() {
                if let Some(settle) = s.jobs.remove(&item.id) {
                    return Some((settle, item));
                }
            }
            None
        });
        let Some(Some((settle, item))) = next else { break };
        let mut unpinned = false;
        run_entry(session, |ctx| {
            let (ok, val) = match &item.outcome {
                Ok(data) => (true, data.to_val(ctx)),
                Err(msg) => (false, ctx.error(msg)),
            };
            drop(item);
            let f = ctx.get_fn(settle);
            let res = ctx.call_fn_val(f, Val::UNDEFINED, &[Val::bool(ok), val]);
            ctx.unpin_fn(settle);
            unpinned = true;
            res
        });
        if !unpinned { session.unpin_fn(settle); }
        tracker.record();
        ran += 1;
        if session.is_fatal() { clear_defers(session); break; }
    }
    ran
}

fn drain_timers(session: &mut Session, now: f64, tracker: &mut PollTracker) -> usize {
    // Snapshot the latest ID so 0-delay timers scheduled mid-drain wait for the next poll.
    let Some(cutoff) = session.with_user_data::<Sched, _>(|s| s.next) else { return 0 };
    let mut deferred = Vec::new();
    let mut ran = 0;
    while tracker.can_run() {
        let next = session.with_user_data_mut::<Sched, _>(|s| {
            while let Some(Reverse(Due(at, id))) = s.timers.peek().copied() {
                if at > now { break; }
                s.timers.pop();
                if id > cutoff {
                    if s.parked.contains_key(&id) { deferred.push(Reverse(Due(at, id))); }
                    continue;
                }
                if let Some(p) = s.parked.remove(&id) { return Some(p); }
            }
            s.maybe_compact_timers();
            None
        });
        let Some(Some(p)) = next else { break };
        let elapsed = (now - p.since).max(0.0);
        let mut unpinned = false;
        run_entry(session, |ctx| {
            let f = ctx.get_fn(p.func);
            let res = if p.is_wait {
                ctx.call_fn_val(f, Val::UNDEFINED, &[Val::num(elapsed)])
            } else {
                ctx.call_fn_val(f, Val::UNDEFINED, &[])
            };
            ctx.unpin_fn(p.func);
            unpinned = true;
            res
        });
        if !unpinned { session.unpin_fn(p.func); }
        tracker.record();
        ran += 1;
        if session.is_fatal() { clear_defers(session); break; }
    }
    if !deferred.is_empty() && !session.is_fatal() {
        session.with_user_data_mut::<Sched, _>(|s| {
            let parked = &s.parked;
            s.timers.extend(deferred.into_iter().filter(|d| parked.contains_key(&d.0.1)));
        });
    }
    ran
}

/// Delivers completed host async Promises, due timers, and deferred tasks within a shared
/// [`PollBudget`], running each callback in its own session entry so slice limits reset per
/// callback. When a poll exhausts its budget with remaining work, the starting queue rotates
/// round-robin (`completions -> timers -> defers`) so sustained load in one queue cannot starve
/// the others, while preserving strict per-queue ordering and resetting to `0` once caught up.
pub(crate) fn poll(session: &mut Session, now: f64, budget: PollBudget) -> usize {
    let vm_id = session.vm_id();
    let Some(start) = session.with_user_data_mut::<Sched, _>(|s| {
        s.set_clock(now);
        for item in s.shared.take_completions_for(vm_id) {
            if s.jobs.contains_key(&item.id) {
                s.ready_completions.push_back(item);
            }
        }
        s.poll_cursor % 3
    }) else {
        return 0;
    };
    if session.is_fatal() {
        clear_defers(session);
        return 0;
    }

    let mut tracker = PollTracker::new(budget);
    let mut resumed = 0;
    for offset in 0..3u8 {
        if !tracker.can_run() { break; }
        resumed += match (start + offset) % 3 {
            0 => drain_completions(session, &mut tracker),
            1 => drain_timers(session, now, &mut tracker),
            _ => drain_defers_inner(session, Some(&mut tracker)),
        };
        if session.is_fatal() { return resumed; }
    }

    session.with_user_data_mut::<Sched, _>(|s| {
        s.maybe_compact_timers();
        let remaining = s.has_ready_completions() || s.has_defers() || s.next_deadline().is_some_and(|at| at <= now);
        if !tracker.can_run() && remaining {
            s.poll_cursor = (start + 1) % 3;
            s.changed = true;
        } else if !remaining {
            s.poll_cursor = 0;
        }
    });
    resumed
}

/// Removes all queued deferred tasks, buffered ready completions, pending async job handles, and
/// parked timers from [`Sched`] (called strictly on fatal error or VM teardown), dropping
/// completion payloads and unpinning every root outside the scheduler borrow.
pub(crate) fn clear_defers(session: &mut Session) {
    let (roots, dropped) = session
        .with_user_data_mut::<Sched, _>(|s| {
            let mut roots = s.take_all_defers();
            let dropped = std::mem::take(&mut s.ready_completions);
            roots.extend(s.jobs.drain().map(|(_, func)| func.root()));
            s.timers.clear();
            roots.extend(s.parked.drain().map(|(_, p)| p.func.root()));
            s.poll_cursor = 0;
            (roots, dropped)
        })
        .unwrap_or_default();
    drop(dropped);
    session.unpin_roots(&roots);
}
/// Runs up to the batch limit of queued deferred tasks (with a fresh slice per callback) and
/// drains pending Promise microtasks.
pub(crate) fn drain_defers(session: &mut Session) -> usize {
    drain_defers_inner(session, None)
}

fn drain_defers_inner(session: &mut Session, budget: Option<&mut PollTracker>) -> usize {
    #[cfg(all(test, feature = "compiler"))]
    let limit = session.with_user_data::<Sched, _>(Sched::defer_batch_limit).unwrap_or(DEFER_BATCH_LIMIT);
    #[cfg(not(all(test, feature = "compiler")))]
    let limit = DEFER_BATCH_LIMIT;
    drain_defers_with_limit(session, limit, budget)
}

fn drain_defers_with_limit(
    session: &mut Session,
    batch_limit: usize,
    mut budget: Option<&mut PollTracker>,
) -> usize {
    collect_unhandled_rejections(session);
    if session.is_fatal() {
        clear_defers(session);
        return 0;
    }
    let mut n = 0;
    loop {
        if budget.as_deref().is_some_and(|b| !b.can_run()) {
            session.with_user_data_mut::<Sched, _>(|s| {
                if s.has_defers() { s.changed = true; }
            });
            break;
        }
        if n >= batch_limit {
            let cancelled = session.with_user_data_mut::<Sched, _>(|s| {
                let cancelled = s.take_cancelled_defers();
                if !s.defers.is_empty() {
                    s.changed = true;
                    s.errors.push(defer_batch_overflow_error(batch_limit));
                }
                cancelled
            });
            if let Some(roots) = cancelled { session.unpin_roots(&roots); }
            break;
        }
        let next = session.with_user_data_mut::<Sched, _>(|s| {
            s.defers.pop_front().map(|(id, func)| (func, s.pending_defers.remove(&id)))
        });
        let Some(Some((func, active))) = next else { break };
        if !active {
            session.unpin_fn(func);
            continue;
        }
        let mut unpinned = false;
        run_entry(session, |ctx| {
            let f = ctx.get_fn(func);
            let res = ctx.call_fn_val(f, Val::UNDEFINED, &[]);
            ctx.unpin_fn(func);
            unpinned = true;
            res
        });
        if !unpinned { session.unpin_fn(func); }
        n += 1;
        if let Some(b) = budget.as_deref_mut() { b.record(); }
        if session.is_fatal() {
            clear_defers(session);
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

fn run_entry(session: &mut Session, f: impl FnOnce(&mut HostCtx<'_>) -> Result<Val, Val>) {
    let entry = session.with_ctx(|ctx| {
        f(ctx)
            .map(|_| ())
            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
    });
    match entry {
        Ok(Ok(())) => {}
        Ok(Err(err)) => record_err(session, err),
        Err(diag) => record_err(session, ScriptError::from(diag)),
    }
    collect_unhandled_rejections(session);
}

/// Drains unhandled promise rejections from `session` into `Sched.errors`.
pub(crate) fn collect_unhandled_rejections(session: &mut Session) {
    let rejections = session.take_unhandled_rejections();
    if !rejections.is_empty() {
        session.with_user_data_mut::<Sched, _>(|s| {
            for msg in rejections {
                let err = format!("Unhandled promise rejection: {msg}");
                s.errors.push(ScriptError::new(ErrorKind::Runtime, err));
            }
        });
    }
}

fn record_err(session: &mut Session, err: ScriptError) {
    session.with_user_data_mut::<Sched, _>(|s| s.errors.push(err));
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "task_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "task_budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "task_clock_tests.rs"]
mod clock_tests;
