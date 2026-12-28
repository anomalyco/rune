//! TCP dialing with RFC 8305 Happy Eyeballs interleaving and staggered fallback.
//!
//! Because `rune-http` is zero-dependency and `#![forbid(unsafe_code)]`, it cannot
//! multiplex non-blocking `connect(2)` sockets with `poll`/`WSAPoll`. Single-address
//! dials run directly on the calling thread; multi-address dials interleave IPv6 and
//! IPv4 candidates and stagger attempts across a small, bounded, idle-retiring worker
//! pool so a blackholed primary address cannot consume the entire connect deadline.

use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::stream::monotonic_now;

/// Minimum non-zero timeout passed to [`TcpStream::connect_timeout`], which panics on zero.
pub(crate) const MIN_CONNECT_TIMEOUT: Duration = Duration::from_millis(1);

/// RFC 8305 §5 recommended Connection Attempt Delay between staggered candidates.
pub(crate) const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

/// Process-wide cap on concurrent background connect worker threads.
const CONNECT_MAX_WORKERS: usize = 8;

/// Per-call cap on concurrent background connect attempts so one host cannot monopolize the pool.
const CONNECT_MAX_IN_FLIGHT: usize = 4;

/// Idle duration before an unused background connect worker exits.
const CONNECT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

static CONNECT_POOL: OnceLock<Arc<ConnectPool>> = OnceLock::new();

fn global_connect_pool() -> &'static Arc<ConnectPool> {
    CONNECT_POOL
        .get_or_init(|| Arc::new(ConnectPool::new(CONNECT_MAX_WORKERS, CONNECT_IDLE_TIMEOUT)))
}

pub(crate) fn remaining_after(deadline: Instant, now: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|d| !d.is_zero())
}

pub(crate) fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Interleaves IPv6 and IPv4 addresses per RFC 8305 §4, keeping the first address's
/// family as primary and preserving relative order within each family.
pub(crate) fn interleave_addrs(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else {
        return Vec::new();
    };
    let primary_is_v6 = first.is_ipv6();
    let mut primary = addrs
        .iter()
        .copied()
        .filter(|addr| addr.is_ipv6() == primary_is_v6);
    let mut secondary = addrs
        .iter()
        .copied()
        .filter(|addr| addr.is_ipv6() != primary_is_v6);
    let mut out = Vec::with_capacity(addrs.len());
    loop {
        match (primary.next(), secondary.next()) {
            (Some(p), Some(s)) => {
                out.push(p);
                out.push(s);
            }
            (Some(p), None) => {
                out.push(p);
                out.extend(primary);
                break;
            }
            (None, Some(s)) => {
                out.push(s);
                out.extend(secondary);
                break;
            }
            (None, None) => break,
        }
    }
    out
}

/// Connects to the first reachable address in `addrs` within `deadline`.
pub(crate) fn connect_addrs(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
) -> Result<TcpStream> {
    let stream = match addrs {
        [] => return Err(finish_connect_error(host, port, None, is_proxy)),
        [addr] => connect_single(host, port, *addr, deadline, is_proxy, &dial_tcp_once)?,
        _ => connect_addrs_with(
            host,
            port,
            addrs,
            deadline,
            is_proxy,
            global_connect_pool(),
            HAPPY_EYEBALLS_DELAY,
            CONNECT_MAX_IN_FLIGHT,
            dial_tcp_once,
        )?,
    };
    stream.set_nodelay(true).ok();
    Ok(stream)
}

fn dial_tcp_once(addr: SocketAddr, timeout: Option<Duration>) -> io::Result<TcpStream> {
    match timeout {
        Some(dur) => TcpStream::connect_timeout(&addr, dur.max(MIN_CONNECT_TIMEOUT)),
        None => TcpStream::connect(addr),
    }
}

fn connect_single<S, F>(
    host: &str,
    port: u16,
    addr: SocketAddr,
    deadline: Option<Instant>,
    is_proxy: bool,
    dial: &F,
) -> Result<S>
where
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<S>,
{
    let timeout = match deadline {
        Some(limit) => {
            let Some(rem) = remaining_after(limit, monotonic_now()) else {
                return Err(timeout_error(host, port));
            };
            Some(rem.max(MIN_CONNECT_TIMEOUT))
        }
        None => None,
    };
    match dial(addr, timeout) {
        Ok(stream) => Ok(stream),
        Err(err) => {
            if err.kind() == io::ErrorKind::TimedOut
                && deadline.is_some_and(|limit| limit <= monotonic_now())
            {
                return Err(timeout_error(host, port));
            }
            Err(finish_connect_error(host, port, Some(err), is_proxy))
        }
    }
}

pub(crate) fn connect_addrs_with<S, F>(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
    pool: &Arc<ConnectPool>,
    delay: Duration,
    max_in_flight: usize,
    dial: F,
) -> Result<S>
where
    S: Send + 'static,
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<S> + Send + Sync + 'static,
{
    match addrs {
        [] => return Err(finish_connect_error(host, port, None, is_proxy)),
        [addr] => return connect_single(host, port, *addr, deadline, is_proxy, &dial),
        _ => {}
    }
    if let Some(limit) = deadline
        && limit <= monotonic_now()
    {
        return Err(timeout_error(host, port));
    }

    let ordered = interleave_addrs(addrs);
    let dial = Arc::new(dial);
    let (tx, rx) = mpsc::channel::<io::Result<S>>();
    let done = Arc::new(AtomicBool::new(false));
    let _done_guard = DoneGuard(&done);

    let mut next_idx = 0usize;
    let mut in_flight = 0usize;
    let mut last_err: Option<io::Error> = None;
    let mut next_launch_at: Option<Instant> = None;

    loop {
        while in_flight > 0 {
            match rx.try_recv() {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(err)) => {
                    in_flight -= 1;
                    last_err = Some(err);
                    // Start the next candidate immediately when an attempt fails.
                    next_launch_at = None;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    in_flight = 0;
                    break;
                }
            }
        }

        let now = monotonic_now();
        if let Some(limit) = deadline
            && now >= limit
        {
            return Err(timeout_error(host, port));
        }

        if next_idx >= ordered.len() && in_flight == 0 {
            return Err(finish_connect_error(host, port, last_err, is_proxy));
        }

        let should_launch = next_idx < ordered.len()
            && (in_flight == 0 || next_launch_at.is_none_or(|at| now >= at));

        if should_launch {
            let addr = ordered[next_idx];
            let remaining_count = ordered.len() - next_idx;

            // Avoid dispatching the final candidate to a worker when nothing else is running.
            if in_flight == 0 && remaining_count == 1 {
                next_idx += 1;
                let timeout = match inline_attempt_timeout(deadline, now, 1, false) {
                    Ok(timeout) => timeout,
                    Err(()) => return Err(timeout_error(host, port)),
                };
                match dial(addr, timeout) {
                    Ok(stream) => return Ok(stream),
                    Err(err) => {
                        last_err = Some(err);
                        next_launch_at = None;
                        continue;
                    }
                }
            }

            if in_flight < max_in_flight {
                let job_dial = Arc::clone(&dial);
                let job_tx = tx.clone();
                let job_done = Arc::clone(&done);
                let run = Box::new(move |execute: bool| {
                    let reply = ReplyGuard { tx: Some(job_tx) };
                    if !execute {
                        reply.send(Err(io::Error::other("connect worker exited")));
                        return;
                    }
                    let timeout = match deadline {
                        Some(limit) => match remaining_after(limit, monotonic_now()) {
                            Some(rem) => Some(rem.max(MIN_CONNECT_TIMEOUT)),
                            None => {
                                reply.send(Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "connect timeout",
                                )));
                                return;
                            }
                        },
                        None => None,
                    };
                    let res = job_dial(addr, timeout);
                    reply.send(res);
                });
                if pool.try_submit(job_done, run) {
                    next_idx += 1;
                    in_flight += 1;
                    let launched_at = monotonic_now();
                    next_launch_at = if next_idx < ordered.len() {
                        let step =
                            stagger_delay(delay, deadline, launched_at, ordered.len() - next_idx);
                        Some(launched_at.checked_add(step).unwrap_or(launched_at))
                    } else {
                        None
                    };
                    continue;
                }
            }

            // Pool is full, thread spawning is unavailable, or this call hit `max_in_flight`.
            // Dial inline with a fair share of the remaining deadline so later candidates still
            // get a chance and in-flight workers can be drained afterward.
            next_idx += 1;
            let timeout =
                match inline_attempt_timeout(deadline, now, remaining_count, in_flight > 0) {
                    Ok(timeout) => timeout,
                    Err(()) => return Err(timeout_error(host, port)),
                };
            match dial(addr, timeout) {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    last_err = Some(err);
                    next_launch_at = None;
                    continue;
                }
            }
        }

        let wait_until = earlier(
            deadline,
            if next_idx < ordered.len() {
                next_launch_at
            } else {
                None
            },
        );
        match wait_until {
            Some(until) => {
                let Some(wait_dur) = remaining_after(until, monotonic_now()) else {
                    continue;
                };
                match rx.recv_timeout(wait_dur) {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(err)) => {
                        in_flight -= 1;
                        last_err = Some(err);
                        next_launch_at = None;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        in_flight = 0;
                    }
                }
            }
            None => match rx.recv() {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(err)) => {
                    in_flight -= 1;
                    last_err = Some(err);
                    next_launch_at = None;
                }
                Err(mpsc::RecvError) => {
                    in_flight = 0;
                }
            },
        }
    }
}

fn stagger_delay(
    base_delay: Duration,
    deadline: Option<Instant>,
    now: Instant,
    remaining_to_start: usize,
) -> Duration {
    let Some(limit) = deadline else {
        return base_delay;
    };
    let Some(rem) = remaining_after(limit, now) else {
        return Duration::ZERO;
    };
    let shares = u32::try_from(remaining_to_start.saturating_add(1)).unwrap_or(u32::MAX);
    base_delay.min((rem / shares).max(MIN_CONNECT_TIMEOUT))
}

fn inline_attempt_timeout(
    deadline: Option<Instant>,
    now: Instant,
    remaining_count: usize,
    has_in_flight: bool,
) -> std::result::Result<Option<Duration>, ()> {
    let Some(limit) = deadline else {
        return Ok(None);
    };
    let Some(rem) = remaining_after(limit, now) else {
        return Err(());
    };
    let shares = remaining_count
        .saturating_add(usize::from(has_in_flight))
        .max(1);
    let shares = u32::try_from(shares).unwrap_or(u32::MAX);
    Ok(Some((rem / shares).max(MIN_CONNECT_TIMEOUT)))
}

fn timeout_error(host: &str, port: u16) -> Error {
    Error::Timeout(format!("connect timeout for {host}:{port}"))
}

fn finish_connect_error(
    host: &str,
    port: u16,
    last_err: Option<io::Error>,
    is_proxy: bool,
) -> Error {
    match last_err {
        Some(err) if err.kind() == io::ErrorKind::TimedOut => timeout_error(host, port),
        Some(err) if is_proxy => {
            Error::ProxyFailed(format!("connect to proxy {host}:{port}: {err}"))
        }
        Some(err) => Error::Connect(format!("{host}:{port}: {err}")),
        None => Error::Connect(format!("{host}:{port}: no addresses tried")),
    }
}

struct DoneGuard<'a>(&'a AtomicBool);

impl Drop for DoneGuard<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct ReplyGuard<S> {
    tx: Option<mpsc::Sender<io::Result<S>>>,
}

impl<S> ReplyGuard<S> {
    fn send(mut self, res: io::Result<S>) {
        if let Some(tx) = self.tx.take() {
            tx.send(res).ok();
        }
    }
}

impl<S> Drop for ReplyGuard<S> {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            tx.send(Err(io::Error::other("connect worker exited"))).ok();
        }
    }
}

struct ConnectJob {
    id: u64,
    done: Arc<AtomicBool>,
    run: Box<dyn FnOnce(bool) + Send>,
}

#[derive(Default)]
struct ConnectPoolState {
    pending: VecDeque<ConnectJob>,
    workers: usize,
    busy_workers: usize,
    next_id: u64,
}

/// Bounded, non-queueing, idle-retiring worker pool for staggered TCP connect attempts.
pub(crate) struct ConnectPool {
    state: Mutex<ConnectPoolState>,
    cv: Condvar,
    max_workers: usize,
    idle_timeout: Duration,
}

impl ConnectPool {
    pub(crate) fn new(max_workers: usize, idle_timeout: Duration) -> Self {
        Self {
            state: Mutex::new(ConnectPoolState::default()),
            cv: Condvar::new(),
            max_workers,
            idle_timeout,
        }
    }

    fn lock(&self) -> MutexGuard<'_, ConnectPoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn worker_count(&self) -> usize {
        self.lock().workers
    }

    /// Dispatches `run` to an idle worker or spawns a new one up to `max_workers`.
    ///
    /// Returns `false` immediately without queueing when all workers are busy or spawning fails
    /// before another worker claims the job.
    fn try_submit(
        self: &Arc<Self>,
        done: Arc<AtomicBool>,
        run: Box<dyn FnOnce(bool) + Send>,
    ) -> bool {
        let (id, spawn) = {
            let mut state = self.lock();
            let needed = state.busy_workers.saturating_add(state.pending.len());
            if state.workers > needed {
                let id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1);
                state.pending.push_back(ConnectJob { id, done, run });
                (id, false)
            } else if state.workers < self.max_workers {
                let id = state.next_id;
                state.next_id = state.next_id.wrapping_add(1);
                state.pending.push_back(ConnectJob { id, done, run });
                state.workers += 1;
                (id, true)
            } else {
                return false;
            }
        };

        if !spawn {
            self.cv.notify_one();
            return true;
        }

        let worker_pool = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("rune-http-connect".to_owned())
            .spawn(move || worker_loop(worker_pool));
        if spawned.is_ok() {
            return true;
        }

        let (reclaimed, notify, drained) = {
            let mut state = self.lock();
            state.workers = state.workers.saturating_sub(1);
            let reclaimed = state
                .pending
                .iter()
                .position(|job| job.id == id)
                .and_then(|pos| state.pending.remove(pos));
            let drained = if state.workers == 0 && !state.pending.is_empty() {
                Some(std::mem::take(&mut state.pending))
            } else {
                None
            };
            let notify = state.workers > 0 && !state.pending.is_empty();
            (reclaimed, notify, drained)
        };
        if notify {
            self.cv.notify_one();
        }
        abort_jobs(drained);
        reclaimed.is_none()
    }

    fn release_worker(&self, was_busy: bool) {
        let (notify, drained) = {
            let mut state = self.lock();
            if was_busy {
                state.busy_workers = state.busy_workers.saturating_sub(1);
            }
            state.workers = state.workers.saturating_sub(1);
            let drained = if state.workers == 0 && !state.pending.is_empty() {
                Some(std::mem::take(&mut state.pending))
            } else {
                None
            };
            let notify = state.workers > 0 && !state.pending.is_empty();
            (notify, drained)
        };
        if notify {
            self.cv.notify_one();
        }
        abort_jobs(drained);
    }
}

fn abort_jobs(drained: Option<VecDeque<ConnectJob>>) {
    let Some(jobs) = drained else {
        return;
    };
    for job in jobs {
        if !job.done.load(Ordering::Acquire) {
            (job.run)(false);
        }
    }
}

struct WorkerGuard {
    pool: Arc<ConnectPool>,
    armed: bool,
    busy: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pool.release_worker(self.busy);
        }
    }
}

fn worker_loop(pool: Arc<ConnectPool>) {
    let mut guard = WorkerGuard {
        pool: Arc::clone(&pool),
        armed: true,
        busy: false,
    };
    let mut idle_deadline: Option<Instant> = None;

    loop {
        let job = {
            let mut state = pool.lock();
            loop {
                if let Some(job) = state.pending.pop_front() {
                    state.busy_workers += 1;
                    guard.busy = true;
                    idle_deadline = None;
                    break job;
                }
                let now = monotonic_now();
                let deadline = *idle_deadline
                    .get_or_insert_with(|| now.checked_add(pool.idle_timeout).unwrap_or(now));
                let Some(wait_dur) = remaining_after(deadline, now) else {
                    state.workers = state.workers.saturating_sub(1);
                    guard.armed = false;
                    return;
                };
                state = match pool.cv.wait_timeout(state, wait_dur) {
                    Ok((state, _)) => state,
                    Err(err) => err.into_inner().0,
                };
            }
        };

        if !job.done.load(Ordering::Acquire) {
            (job.run)(true);
        }

        let mut state = pool.lock();
        state.busy_workers = state.busy_workers.saturating_sub(1);
        guard.busy = false;
    }
}
