//! Happy Eyeballs (RFC 8305) TCP connection dialing.
//!
//! Interleaves resolved address families (RFC 8305 §4) and staggers concurrent connection
//! attempts by [`CONNECTION_ATTEMPT_DELAY`] (RFC 8305 §5) while preserving the overall
//! connect deadline, zero external dependencies, and `#![forbid(unsafe_code)]`.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::stream::{earlier, monotonic_now, remaining_after};

/// Minimum non-zero timeout passed to `TcpStream::connect_timeout`.
const MIN_CONNECT_TIMEOUT: Duration = Duration::from_millis(1);

/// Recommended Connection Attempt Delay from RFC 8305 §5 (250 ms).
pub(crate) const CONNECTION_ATTEMPT_DELAY: Duration = Duration::from_millis(250);

/// Minimum Connection Attempt Delay from RFC 8305 §5 (10 ms) used when the remaining
/// connect deadline is shorter than `2 * CONNECTION_ATTEMPT_DELAY`.
const MIN_ATTEMPT_DELAY: Duration = Duration::from_millis(10);

/// Maximum distinct addresses retained per address family after RFC 8305 §4 interleaving.
pub(crate) const MAX_ADDRS_PER_FAMILY: usize = 16;

/// Maximum concurrent in-flight connection attempts for a single `connect_addrs` call.
const MAX_CONCURRENT_ATTEMPTS: usize = 8;

/// Process-wide cap on concurrent background dial threads so repeated requests against a
/// blackholed address family cannot accumulate unbounded threads.
const MAX_GLOBAL_DIAL_THREADS: usize = 32;

/// Stack size for short-lived dial worker threads (only wraps `TcpStream::connect_timeout`).
const DIAL_THREAD_STACK_SIZE: usize = 256 * 1024;

static ACTIVE_DIAL_THREADS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(crate) struct DialOptions {
    pub(crate) attempt_delay: Duration,
    pub(crate) max_concurrent: usize,
    pub(crate) max_global_threads: usize,
    pub(crate) global_active: &'static AtomicUsize,
}

impl Default for DialOptions {
    fn default() -> Self {
        Self {
            attempt_delay: CONNECTION_ATTEMPT_DELAY,
            max_concurrent: MAX_CONCURRENT_ATTEMPTS,
            max_global_threads: MAX_GLOBAL_DIAL_THREADS,
            global_active: &ACTIVE_DIAL_THREADS,
        }
    }
}

struct DialPermit {
    counter: &'static AtomicUsize,
}

impl DialPermit {
    fn try_acquire(counter: &'static AtomicUsize, limit: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= limit {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some(Self { counter }),
                Err(actual) => cur = actual,
            }
        }
    }

    fn try_acquire_pair(counter: &'static AtomicUsize, limit: usize) -> Option<(Self, Self)> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            let next = cur.checked_add(2)?;
            if next > limit {
                return None;
            }
            match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Some((Self { counter }, Self { counter })),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for DialPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

struct AttemptReply {
    idx: usize,
    res: io::Result<TcpStream>,
    permit: Option<DialPermit>,
}

struct AttemptReplyGuard {
    idx: usize,
    tx: Option<mpsc::Sender<AttemptReply>>,
    permit: Option<DialPermit>,
}

impl AttemptReplyGuard {
    fn send(mut self, res: io::Result<TcpStream>) {
        if let Some(tx) = self.tx.take() {
            // Recycle the permit back to the coordinator on failure so subsequent addresses
            // in this dial do not starve on the global cap; on success drop it on worker exit.
            let permit = if res.is_err() {
                self.permit.take()
            } else {
                None
            };
            tx.send(AttemptReply {
                idx: self.idx,
                res,
                permit,
            })
            .ok();
        }
    }

    fn cancel(mut self) {
        self.tx = None;
    }
}

impl Drop for AttemptReplyGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // Release the permit before notifying so a worker panic never leaks budget.
            self.permit.take();
            tx.send(AttemptReply {
                idx: self.idx,
                res: Err(io::Error::other("dial worker exited")),
                permit: None,
            })
            .ok();
        }
    }
}

/// Orders candidate addresses per RFC 8305 §4: preserves relative order within each address
/// family (respecting the OS's RFC 6724 sort), removes exact duplicates, bounds each family,
/// and interleaves families starting with the family of `addrs[0]` (First Address Family Count = 1).
pub(crate) fn interleave_addrs(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else {
        return Vec::new();
    };
    let first_is_v6 = first.is_ipv6();
    let mut primary = Vec::with_capacity(addrs.len().min(MAX_ADDRS_PER_FAMILY));
    let mut secondary = Vec::with_capacity(addrs.len().min(MAX_ADDRS_PER_FAMILY));

    for &addr in addrs {
        let bucket = if addr.is_ipv6() == first_is_v6 {
            &mut primary
        } else {
            &mut secondary
        };
        if bucket.len() < MAX_ADDRS_PER_FAMILY && !bucket.contains(&addr) {
            bucket.push(addr);
        }
    }

    let mut ordered = Vec::with_capacity(primary.len() + secondary.len());
    let mut p = primary.into_iter();
    let mut s = secondary.into_iter();
    loop {
        match (p.next(), s.next()) {
            (Some(a), Some(b)) => {
                ordered.push(a);
                ordered.push(b);
            }
            (Some(a), None) => {
                ordered.push(a);
                ordered.extend(p);
                break;
            }
            (None, Some(b)) => {
                ordered.push(b);
                ordered.extend(s);
                break;
            }
            (None, None) => break,
        }
    }
    ordered
}

pub(crate) fn stagger_delay(
    base_delay: Duration,
    deadline: Option<Instant>,
    now: Instant,
) -> Duration {
    match deadline {
        None => base_delay,
        Some(limit) => {
            let Some(rem) = remaining_after(limit, now) else {
                return Duration::ZERO;
            };
            // Use `base_delay` (250 ms per RFC 8305 §5) under normal timeouts. When the
            // remaining connect budget is shorter than `2 * base_delay`, split it so the
            // next address still receives a fair share, down to the RFC 8305 10 ms floor.
            let half = rem / 2;
            let floor = MIN_ATTEMPT_DELAY.min(base_delay);
            base_delay.min(half.max(floor)).min(rem)
        }
    }
}

fn system_dial(addr: SocketAddr, timeout: Option<Duration>) -> io::Result<TcpStream> {
    match timeout {
        Some(dur) => TcpStream::connect_timeout(&addr, dur.max(MIN_CONNECT_TIMEOUT)),
        None => TcpStream::connect(addr),
    }
}

fn finish_stream(stream: TcpStream) -> TcpStream {
    stream.set_nodelay(true).ok();
    stream
}

fn map_connect_error(host: &str, port: u16, is_proxy: bool, last_err: Option<io::Error>) -> Error {
    match last_err {
        Some(err) if err.kind() == io::ErrorKind::TimedOut => {
            Error::Timeout(format!("connect timeout for {host}:{port}"))
        }
        Some(err) if is_proxy => {
            Error::ProxyFailed(format!("connect to proxy {host}:{port}: {err}"))
        }
        Some(err) => Error::Connect(format!("{host}:{port}: {err}")),
        None => Error::Connect(format!("{host}:{port}: no addresses tried")),
    }
}

fn connect_sync_slice<F>(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
    mut last_err: Option<io::Error>,
    dial: &F,
) -> Result<TcpStream>
where
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<TcpStream>,
{
    for (offset, &addr) in addrs.iter().enumerate() {
        let timeout = match deadline {
            Some(limit) => {
                let Some(rem) = remaining_after(limit, monotonic_now()) else {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                };
                let left = (addrs.len() - offset) as u32;
                let slice = if left <= 1 { rem } else { rem / left };
                Some(slice.max(MIN_CONNECT_TIMEOUT))
            }
            None => None,
        };
        match dial(addr, timeout) {
            Ok(stream) => return Ok(finish_stream(stream)),
            Err(err) => {
                if err.kind() == io::ErrorKind::TimedOut
                    && deadline.is_some_and(|limit| limit <= monotonic_now())
                {
                    return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                }
                last_err = Some(err);
            }
        }
    }
    Err(map_connect_error(host, port, is_proxy, last_err))
}

pub(crate) fn connect_addrs(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
) -> Result<TcpStream> {
    connect_addrs_with(
        host,
        port,
        addrs,
        deadline,
        is_proxy,
        DialOptions::default(),
        Arc::new(system_dial),
    )
}

pub(crate) fn connect_addrs_with<F>(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    deadline: Option<Instant>,
    is_proxy: bool,
    opts: DialOptions,
    dial: Arc<F>,
) -> Result<TcpStream>
where
    F: Fn(SocketAddr, Option<Duration>) -> io::Result<TcpStream> + Send + Sync + 'static,
{
    let ordered = interleave_addrs(addrs);
    if ordered.is_empty() {
        return Err(Error::Connect(format!("{host}:{port}: no addresses tried")));
    }
    if ordered.len() == 1 || opts.max_concurrent <= 1 || opts.max_global_threads <= 1 {
        return connect_sync_slice(
            host,
            port,
            &ordered,
            deadline,
            is_proxy,
            None,
            dial.as_ref(),
        );
    }

    // Atomically reserve 2 permits up front (primary + fallback) so concurrent dual-stack calls
    // or lingering stalled workers can never grab the last single permit for `ordered[0]` and
    // starve `ordered[1]` out of the fallback attempt.
    let Some((first_permit, fallback_permit)) =
        DialPermit::try_acquire_pair(opts.global_active, opts.max_global_threads)
    else {
        return connect_sync_slice(
            host,
            port,
            &ordered,
            deadline,
            is_proxy,
            None,
            dial.as_ref(),
        );
    };
    let mut reserved_permits = Vec::with_capacity(2);
    reserved_permits.push(fallback_permit);
    reserved_permits.push(first_permit);

    let (tx, rx) = mpsc::channel::<AttemptReply>();
    let done = Arc::new(AtomicBool::new(false));
    let mut next_idx: usize = 0;
    let mut in_flight: usize = 0;
    let mut next_launch_at: Option<Instant> = None;
    let mut last_err: Option<io::Error> = None;

    loop {
        while let Ok(reply) = rx.try_recv() {
            in_flight = in_flight.saturating_sub(1);
            match reply.res {
                Ok(stream) => {
                    done.store(true, Ordering::Release);
                    drop(reply.permit);
                    drop(reserved_permits);
                    return Ok(finish_stream(stream));
                }
                Err(err) => {
                    last_err = Some(err);
                    if let Some(permit) = reply.permit
                        && next_idx < ordered.len()
                        && reserved_permits.len() < ordered.len() - next_idx
                    {
                        reserved_permits.push(permit);
                    }
                    if in_flight == 0 || reply.idx + 1 == next_idx {
                        next_launch_at = None;
                    }
                }
            }
        }

        let now = monotonic_now();
        if let Some(limit) = deadline
            && now >= limit
        {
            done.store(true, Ordering::Release);
            drop(reserved_permits);
            return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
        }

        let should_launch = next_idx < ordered.len()
            && in_flight < opts.max_concurrent
            && (in_flight == 0 || next_launch_at.is_none_or(|t| now >= t));

        if should_launch {
            let attempt_timeout = match deadline {
                Some(limit) => {
                    let Some(rem) = remaining_after(limit, now) else {
                        done.store(true, Ordering::Release);
                        drop(reserved_permits);
                        return Err(Error::Timeout(format!("connect timeout for {host}:{port}")));
                    };
                    Some(rem.max(MIN_CONNECT_TIMEOUT))
                }
                None => None,
            };

            let addr = ordered[next_idx];
            let permit = reserved_permits
                .pop()
                .or_else(|| DialPermit::try_acquire(opts.global_active, opts.max_global_threads));
            let spawned = if let Some(permit) = permit {
                let idx = next_idx;
                let tx_clone = tx.clone();
                let done_clone = Arc::clone(&done);
                let dial_clone = Arc::clone(&dial);
                thread::Builder::new()
                    .name("rune-http-dial".to_owned())
                    .stack_size(DIAL_THREAD_STACK_SIZE)
                    .spawn(move || {
                        let guard = AttemptReplyGuard {
                            idx,
                            tx: Some(tx_clone),
                            permit: Some(permit),
                        };
                        if done_clone.load(Ordering::Acquire) {
                            guard.cancel();
                            return;
                        }
                        let res = dial_clone(addr, attempt_timeout);
                        if done_clone.load(Ordering::Acquire) {
                            guard.cancel();
                            drop(res);
                            return;
                        }
                        guard.send(res);
                    })
                    .is_ok()
            } else {
                false
            };

            if spawned {
                next_idx += 1;
                in_flight += 1;
                next_launch_at = if next_idx < ordered.len() {
                    now.checked_add(stagger_delay(opts.attempt_delay, deadline, now))
                } else {
                    None
                };
                continue;
            }

            if in_flight == 0 {
                done.store(true, Ordering::Release);
                drop(reserved_permits);
                return connect_sync_slice(
                    host,
                    port,
                    &ordered[next_idx..],
                    deadline,
                    is_proxy,
                    last_err,
                    dial.as_ref(),
                );
            }

            let retry_delay =
                stagger_delay(opts.attempt_delay.max(MIN_ATTEMPT_DELAY), deadline, now);
            next_launch_at = now.checked_add(retry_delay);
        }

        if in_flight == 0 && next_idx >= ordered.len() {
            break;
        }

        let launch_timer = if next_idx < ordered.len() && in_flight < opts.max_concurrent {
            next_launch_at
        } else {
            None
        };
        let wait_until = earlier(deadline, launch_timer);

        let received = match wait_until {
            Some(target) => {
                let Some(wait) = remaining_after(target, monotonic_now()) else {
                    continue;
                };
                match rx.recv_timeout(wait) {
                    Ok(msg) => Some(msg),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(msg) => Some(msg),
                Err(mpsc::RecvError) => break,
            },
        };

        if let Some(reply) = received {
            in_flight = in_flight.saturating_sub(1);
            match reply.res {
                Ok(stream) => {
                    done.store(true, Ordering::Release);
                    drop(reply.permit);
                    drop(reserved_permits);
                    return Ok(finish_stream(stream));
                }
                Err(err) => {
                    last_err = Some(err);
                    if let Some(permit) = reply.permit
                        && next_idx < ordered.len()
                        && reserved_permits.len() < ordered.len() - next_idx
                    {
                        reserved_permits.push(permit);
                    }
                    if in_flight == 0 || reply.idx + 1 == next_idx {
                        next_launch_at = None;
                    }
                }
            }
        }
    }

    done.store(true, Ordering::Release);
    drop(reserved_permits);
    Err(map_connect_error(host, port, is_proxy, last_err))
}
