//! Minimal `libc::poll` multiplexer, non-blocking wake pipe, and `BinaryHeap` timer queue.
//!
//! Replaces `calloop` and `rustix 0.38` for both the Wayland and X11 backends.

#![allow(unsafe_code)]

#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
use std::cmp::{Ordering, Reverse};
#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
use std::collections::{BinaryHeap, HashSet};
use std::io;
use std::os::fd::RawFd;
use std::time::Duration;

#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
use rune_core::time::Instant;

/// Non-blocking, close-on-exec self-pipe used to wake `libc::poll` from another thread.
#[derive(Debug)]
pub(crate) struct WakePipe {
    read_fd: RawFd,
    write_fd: RawFd,
}

impl WakePipe {
    /// Creates a new non-blocking `O_CLOEXEC` wake pipe (using atomic `pipe2` where available).
    pub(crate) fn new() -> io::Result<Self> {
        let mut fds = [0 as libc::c_int; 2];
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
        ))]
        {
            // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe2(2)`.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { read_fd: fds[0], write_fd: fds[1] })
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
        )))]
        {
            // SAFETY: `fds` is a valid 2-element `c_int` array for `pipe(2)`.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let pipe = Self { read_fd: fds[0], write_fd: fds[1] };
            set_nonblock_cloexec(pipe.read_fd)?;
            set_nonblock_cloexec(pipe.write_fd)?;
            Ok(pipe)
        }
    }

    /// Returns the read end descriptor for `libc::poll`.
    #[inline]
    pub(crate) fn read_fd(&self) -> RawFd {
        self.read_fd
    }

    /// Writes a single byte to wake a sleeping poll call (`EAGAIN`/`EWOULDBLOCK` ignored).
    pub(crate) fn wake(&self) {
        let byte: u8 = 1;
        loop {
            // SAFETY: `self.write_fd` is an open pipe fd and `&byte` points to 1 readable byte.
            let n = unsafe { libc::write(self.write_fd, (&byte as *const u8).cast(), 1) };
            if n >= 0 {
                return;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
    }

    /// Drains all queued wake bytes without blocking.
    pub(crate) fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: `self.read_fd` is an open non-blocking pipe fd and `buf` is writable.
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                continue;
            }
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: `read_fd` and `write_fd` are uniquely owned by `WakePipe` and closed once here.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
fn set_nonblock_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a live file descriptor returned by `pipe(2)`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Readiness flags returned by [`poll_fds`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PollReady {
    pub(crate) display_readable: bool,
    pub(crate) display_error: bool,
    pub(crate) wake_readable: bool,
    /// `true` when `extra_fd` reports `POLLIN` or `POLLERR | POLLHUP | POLLNVAL`.
    pub(crate) extra_readable: bool,
}

/// Converts a remaining wait [`Duration`] into a non-negative `libc::poll` millisecond timeout,
/// rounding fractional milliseconds up so `poll(2)` does not wake before the deadline on timeout.
#[inline]
pub(crate) fn duration_to_poll_ms(rem: Duration) -> libc::c_int {
    const MAX_MS: u64 = libc::c_int::MAX as u64;
    let subsec_ms = u64::from(rem.subsec_nanos().div_ceil(1_000_000));
    rem.as_secs()
        .saturating_mul(1_000)
        .saturating_add(subsec_ms)
        .min(MAX_MS) as libc::c_int
}

/// Waits on `[display_fd, wake_fd]` (and optional `extra_fd`, e.g. XIM display) until readable or
/// `timeout` elapses.
pub(crate) fn poll_fds(
    display_fd: RawFd,
    wake_fd: RawFd,
    extra_fd: Option<RawFd>,
    timeout: Option<Duration>,
) -> io::Result<PollReady> {
    let mut fds = [
        libc::pollfd { fd: display_fd, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 },
        libc::pollfd {
            fd: extra_fd.unwrap_or(-1),
            events: if extra_fd.is_some() { libc::POLLIN } else { 0 },
            revents: 0,
        },
    ];
    let count = if extra_fd.is_some() { 3 } else { 2 };
    poll_raw(&mut fds[..count], timeout)?;
    Ok(decode_base_ready(&fds, extra_fd.is_some()))
}

/// Calls `libc::poll` on `fds`, retrying on `EINTR` against a monotonic deadline when `timeout`
/// is `Some`.
pub(crate) fn poll_raw(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> io::Result<()> {
    let nfds = fds.len() as libc::nfds_t;
    let deadline = timeout.and_then(|d| rune_core::time::now().checked_add(d));

    loop {
        let timeout_ms: libc::c_int = match (timeout, deadline) {
            (None, _) => -1,
            (Some(d), None) => duration_to_poll_ms(d),
            (Some(_), Some(dl)) => {
                duration_to_poll_ms(dl.saturating_duration_since(rune_core::time::now()))
            }
        };

        // SAFETY: `fds` is a valid mutable slice of `nfds` initialized `libc::pollfd` entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(());
    }
}

/// Decodes readiness for the leading `[display_fd, wake_fd, optional extra_fd]` entries of `fds`.
#[inline]
pub(crate) fn decode_base_ready(fds: &[libc::pollfd], has_extra: bool) -> PollReady {
    let d_rev = fds[0].revents;
    let w_rev = fds[1].revents;
    let e_rev = if has_extra { fds[2].revents } else { 0 };
    PollReady {
        display_readable: (d_rev & libc::POLLIN) != 0,
        display_error: (d_rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0,
        wake_readable: (w_rev & libc::POLLIN) != 0,
        extra_readable: (e_rev & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0,
    }
}

/// Unique identifier for a scheduled timer in [`TimerQueue`].
#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TimerId(pub(crate) u64);

/// Entry stored in [`TimerQueue`] ordered by earliest deadline.
#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScheduledTimer {
    pub(crate) deadline: Instant,
    pub(crate) id: TimerId,
}

#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
impl Ord for ScheduledTimer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.deadline.cmp(&other.deadline).then_with(|| self.id.cmp(&other.id))
    }
}

#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
impl PartialOrd for ScheduledTimer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Min-heap timer queue with lazy cancellation (used for Wayland key repeat).
#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
#[derive(Debug, Default)]
pub(crate) struct TimerQueue {
    next_id: u64,
    heap: BinaryHeap<Reverse<ScheduledTimer>>,
    cancelled: HashSet<TimerId>,
}

#[cfg(any(feature = "wayland", feature = "wayland-core", test))]
impl TimerQueue {
    /// Schedules a one-shot timer firing at `deadline` and returns its [`TimerId`].
    pub(crate) fn insert(&mut self, deadline: Instant) -> TimerId {
        self.next_id = self.next_id.wrapping_add(1);
        let id = TimerId(self.next_id);
        self.heap.push(Reverse(ScheduledTimer { deadline, id }));
        id
    }

    /// Returns `true` when the timer heap contains no pending (or lazily cancelled) entries.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// Cancels a previously scheduled timer.
    pub(crate) fn cancel(&mut self, id: TimerId) {
        self.cancelled.insert(id);
    }

    /// Discards cancelled entries at the top of the heap and returns the next active deadline.
    pub(crate) fn next_deadline(&mut self) -> Option<Instant> {
        while let Some(&Reverse(top)) = self.heap.peek() {
            if self.cancelled.remove(&top.id) {
                self.heap.pop();
            } else {
                return Some(top.deadline);
            }
        }
        if self.heap.is_empty() {
            self.cancelled.clear();
        }
        None
    }

    /// Clears `out` and pushes all active timer IDs whose deadline is `<= now` in earliest-first
    /// order, reusing caller-owned capacity across poll turns.
    pub(crate) fn pop_due_into(&mut self, now: Instant, out: &mut Vec<TimerId>) {
        out.clear();
        while let Some(&Reverse(top)) = self.heap.peek() {
            if self.cancelled.remove(&top.id) {
                self.heap.pop();
                continue;
            }
            if top.deadline <= now {
                self.heap.pop();
                out.push(top.id);
            } else {
                break;
            }
        }
        if self.heap.is_empty() {
            self.cancelled.clear();
        }
    }

    /// Pops and returns all active timer IDs whose deadline is `<= now`.
    #[cfg(test)]
    pub(crate) fn pop_due(&mut self, now: Instant) -> Vec<TimerId> {
        let mut due = Vec::new();
        self.pop_due_into(now, &mut due);
        due
    }
}

#[cfg(test)]
mod tests {
    use super::{TimerId, TimerQueue};
    use std::time::Duration;

    #[test]
    fn timer_queue_is_empty_pop_due_into_reuses_buf_and_clears_cancelled() {
        let base = rune_core::time::now();
        let mut q = TimerQueue::default();
        assert!(q.is_empty());

        let t2 = q.insert(base + Duration::from_millis(20));
        let t1 = q.insert(base + Duration::from_millis(10));
        let t2b = q.insert(base + Duration::from_millis(20));
        let t3 = q.insert(base + Duration::from_millis(15));
        let t4 = q.insert(base + Duration::from_millis(30));
        assert!(!q.is_empty());
        q.cancel(t3);
        q.cancel(TimerId(999));

        let mut buf = Vec::with_capacity(8);
        buf.push(TimerId(777));
        let (cap, ptr) = (buf.capacity(), buf.as_ptr());

        q.pop_due_into(base + Duration::from_millis(20), &mut buf);
        assert_eq!(buf, [t1, t2, t2b]);
        assert_eq!((buf.capacity(), buf.as_ptr()), (cap, ptr));
        assert!(!q.is_empty());

        q.cancel(t4);
        q.pop_due_into(base + Duration::from_millis(25), &mut buf);
        assert!(buf.is_empty());
        assert_eq!((buf.capacity(), buf.as_ptr()), (cap, ptr));
        assert!(q.is_empty());
        assert!(q.cancelled.is_empty());
    }
}
