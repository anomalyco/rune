//! Shared bounded, cancellable pipe reader and Unix pipe/thread-join primitives for Wayland
//! data transfers (`wl_data_offer.receive`, `zwp_primary_selection_offer_v1.receive`, etc.).
//!
//! The read loop (`read_bounded`) is pure and cross-platform so timeouts, size bounds,
//! cancellation, and `EINTR`/`WouldBlock` retries run unit tests on every host. The Unix
//! `poll(2)`/`read(2)` driver and `make_pipe` / `CancelToken` / `DoneFlag` helpers live in
//! `unix` on all Unix targets (Linux and macOS).

use std::time::Duration;

use rune_core::time::Instant;

/// Converts a non-zero remaining duration into a positive millisecond timeout for `poll(2)`,
/// rounding sub-millisecond remainders up to 1 ms and clamping to `i32::MAX`.
pub fn timeout_ms(remaining: Duration) -> i32 {
    let millis = remaining.as_millis();
    let rounded = if !remaining.subsec_nanos().is_multiple_of(1_000_000) {
        millis.saturating_add(1)
    } else {
        millis
    };
    rounded.clamp(1, i32::MAX as u128) as i32
}

/// Result of a bounded Wayland transfer pipe read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Pipe reached EOF within the caller's byte limit.
    Bytes(Vec<u8>),
    /// Peer wrote more than the caller's byte limit; the pipe was closed early.
    TooLarge,
    /// Peer did not finish writing before the deadline.
    TimedOut,
    /// Pipe creation, worker spawn, or read failed.
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll {
    Readable,
    Cancelled,
    TimedOut,
    Interrupted,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Bytes(usize),
    Eof,
    WouldBlock,
    Interrupted,
    Error,
}

pub trait Driver {
    fn now(&mut self) -> Instant;
    fn cancelled(&self) -> bool;
    fn poll(&mut self, timeout_ms: i32) -> Poll;
    fn read(&mut self, buf: &mut [u8]) -> Read;
}

/// Reads up to `max_bytes` from `driver` within `timeout`. Returns `None` when cancelled,
/// `Some(ReadOutcome::TooLarge)` as soon as the peer sends byte `max_bytes + 1`, and
/// `Some(ReadOutcome::TimedOut)` when `timeout` elapses before EOF.
pub fn read_bounded<D: Driver>(
    driver: &mut D,
    max_bytes: usize,
    timeout: Duration,
) -> Option<ReadOutcome> {
    if timeout.is_zero() {
        return if driver.cancelled() { None } else { Some(ReadOutcome::TimedOut) };
    }
    let start = driver.now();
    let deadline = start.checked_add(timeout);
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if driver.cancelled() {
            return None;
        }
        let poll_ms = match deadline {
            Some(dl) => {
                let remaining = dl.saturating_duration_since(driver.now());
                if remaining.is_zero() {
                    return Some(ReadOutcome::TimedOut);
                }
                timeout_ms(remaining)
            }
            None => i32::MAX,
        };
        match driver.poll(poll_ms) {
            Poll::Cancelled => return None,
            Poll::Interrupted => continue,
            Poll::TimedOut => {
                if deadline.is_some_and(|dl| driver.now() >= dl) {
                    return Some(ReadOutcome::TimedOut);
                }
                continue;
            }
            Poll::Error => return Some(ReadOutcome::Error),
            Poll::Readable => loop {
                if driver.cancelled() {
                    return None;
                }
                if deadline.is_some_and(|dl| driver.now() >= dl) {
                    return Some(ReadOutcome::TimedOut);
                }
                let budget = max_bytes - out.len();
                let cap = budget.saturating_add(1).min(chunk.len());
                match driver.read(&mut chunk[..cap]) {
                    Read::Bytes(0) | Read::Eof => return Some(ReadOutcome::Bytes(out)),
                    Read::Bytes(n) => {
                        if n > cap {
                            return Some(ReadOutcome::Error);
                        }
                        if n > budget {
                            return Some(ReadOutcome::TooLarge);
                        }
                        out.extend_from_slice(&chunk[..n]);
                    }
                    Read::WouldBlock => break,
                    Read::Interrupted => continue,
                    Read::Error => return Some(ReadOutcome::Error),
                }
            },
        }
    }
}

/// Like [`read_bounded`], except `idle_timeout` resets whenever at least one byte arrives (so a
/// slow-but-active peer is not cut off prematurely) and an optional `ext_cancel` flag stops the
/// read early (polling in at most 50 ms slices when attached).
pub fn read_bounded_idle<D: Driver>(
    driver: &mut D,
    max_bytes: usize,
    idle_timeout: Duration,
    ext_cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Option<ReadOutcome> {
    let is_cancelled = |d: &D| {
        d.cancelled() || ext_cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire))
    };
    if idle_timeout.is_zero() {
        return if is_cancelled(driver) { None } else { Some(ReadOutcome::TimedOut) };
    }
    let mut deadline = driver.now().checked_add(idle_timeout);
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if is_cancelled(driver) {
            return None;
        }
        let mut poll_ms = match deadline {
            Some(dl) => {
                let remaining = dl.saturating_duration_since(driver.now());
                if remaining.is_zero() {
                    return Some(ReadOutcome::TimedOut);
                }
                timeout_ms(remaining)
            }
            None => i32::MAX,
        };
        if ext_cancel.is_some() {
            poll_ms = poll_ms.min(50);
        }
        match driver.poll(poll_ms) {
            Poll::Cancelled => return None,
            Poll::Interrupted => continue,
            Poll::TimedOut => {
                if is_cancelled(driver) {
                    return None;
                }
                if deadline.is_some_and(|dl| driver.now() >= dl) {
                    return Some(ReadOutcome::TimedOut);
                }
                continue;
            }
            Poll::Error => return Some(ReadOutcome::Error),
            Poll::Readable => loop {
                if is_cancelled(driver) {
                    return None;
                }
                if deadline.is_some_and(|dl| driver.now() >= dl) {
                    return Some(ReadOutcome::TimedOut);
                }
                let budget = max_bytes - out.len();
                let cap = budget.saturating_add(1).min(chunk.len());
                match driver.read(&mut chunk[..cap]) {
                    Read::Bytes(0) | Read::Eof => return Some(ReadOutcome::Bytes(out)),
                    Read::Bytes(n) => {
                        if n > cap {
                            return Some(ReadOutcome::Error);
                        }
                        if n > budget {
                            return Some(ReadOutcome::TooLarge);
                        }
                        out.extend_from_slice(&chunk[..n]);
                        deadline = driver.now().checked_add(idle_timeout);
                    }
                    Read::WouldBlock => break,
                    Read::Interrupted => continue,
                    Read::Error => return Some(ReadOutcome::Error),
                }
            },
        }
    }
}

#[cfg(unix)]
pub mod unix {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::{Driver, Poll, Read, ReadOutcome, read_bounded};

    /// Bound on joining a signalled watch or pipe worker thread during teardown.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub const THREAD_JOIN_BOUND: Duration = Duration::from_millis(500);

    /// Completion signal paired with a `JoinHandle` so teardown can do a real bounded join.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[derive(Clone)]
    pub struct DoneFlag(Arc<(Mutex<bool>, Condvar)>);

    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    impl DoneFlag {
        pub fn new() -> (Self, Self) {
            let inner = Arc::new((Mutex::new(false), Condvar::new()));
            (Self(inner.clone()), Self(inner))
        }

        pub fn mark_done(&self) {
            let (lock, cond) = &*self.0;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cond.notify_all();
        }

        pub fn is_done(&self) -> bool {
            *self.0.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        pub fn wait_bound(&self, bound: Duration) -> bool {
            let (lock, cond) = &*self.0;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cond
                .wait_timeout_while(guard, bound, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
            *guard
        }
    }

    /// Marks `DoneFlag` on drop so the signal fires even if the worker thread unwinds.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub struct SignalOnDrop(pub DoneFlag);

    impl Drop for SignalOnDrop {
        fn drop(&mut self) {
            self.0.mark_done();
        }
    }

    /// Waits up to `bound` for `done` to fire, then performs a real `JoinHandle::join`.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub fn join_bounded(
        handle: std::thread::JoinHandle<()>,
        done: &DoneFlag,
        bound: Duration,
    ) -> bool {
        if done.wait_bound(bound) {
            handle.join().ok();
            true
        } else {
            false
        }
    }

    /// Non-blocking fd that wakes `poll(2)` immediately on stop/cancel: `eventfd` on Linux, or a
    /// self-pipe on other Unix targets.
    pub struct StopSignal {
        #[cfg(target_os = "linux")]
        fd: OwnedFd,
        #[cfg(not(target_os = "linux"))]
        read: OwnedFd,
        #[cfg(not(target_os = "linux"))]
        write: OwnedFd,
    }

    impl StopSignal {
        #[allow(unsafe_code)]
        pub fn new() -> Option<Self> {
            #[cfg(target_os = "linux")]
            {
                // SAFETY: creates a fresh close-on-exec, non-blocking eventfd.
                let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
                if fd < 0 {
                    return None;
                }
                // SAFETY: `fd` is a newly created descriptor owned exclusively by `StopSignal`.
                Some(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
            }
            #[cfg(not(target_os = "linux"))]
            {
                let mut fds = [0 as RawFd; 2];
                // SAFETY: creates a fresh pipe pair; flags are applied immediately below.
                if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
                    return None;
                }
                for fd in fds {
                    // SAFETY: `fd` was just returned by `pipe`.
                    unsafe {
                        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                        libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
                    }
                }
                // SAFETY: both descriptors are newly created and owned exclusively by `StopSignal`.
                let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                Some(Self { read, write })
            }
        }

        #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))), allow(dead_code))]
        #[allow(unsafe_code)]
        pub fn drain(&self) {
            let fd = self.poll_fd();
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: `fd` is an open non-blocking descriptor owned by `self` and `buf` is writable.
                let ret = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if ret <= 0 {
                    break;
                }
            }
        }

        pub fn poll_fd(&self) -> RawFd {
            #[cfg(target_os = "linux")]
            {
                self.fd.as_raw_fd()
            }
            #[cfg(not(target_os = "linux"))]
            {
                self.read.as_raw_fd()
            }
        }

        #[allow(unsafe_code)]
        pub fn signal(&self) {
            #[cfg(target_os = "linux")]
            let (fd, buf) = (self.fd.as_raw_fd(), 1u64.to_ne_bytes());
            #[cfg(not(target_os = "linux"))]
            let (fd, buf) = (self.write.as_raw_fd(), [1u8]);
            loop {
                // SAFETY: `fd` is an open non-blocking descriptor owned by `self` and `buf` is valid.
                let ret = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
                if ret >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }

    /// Cancellation handle shared between a controller and one pipe-reader worker thread.
    pub struct CancelToken {
        cancelled: AtomicBool,
        signal: StopSignal,
    }

    impl CancelToken {
        pub fn new() -> Option<Self> {
            Some(Self {
                cancelled: AtomicBool::new(false),
                signal: StopSignal::new()?,
            })
        }

        pub fn cancel(&self) {
            self.cancelled.store(true, Ordering::Release);
            self.signal.signal();
        }

        pub fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }

        /// The descriptor a `poll(2)` waits on to wake promptly when cancelled.
        pub fn poll_fd(&self) -> RawFd {
            self.signal.poll_fd()
        }
    }

    struct FdPipeDriver<'a> {
        fd: RawFd,
        cancel: &'a CancelToken,
    }

    impl Driver for FdPipeDriver<'_> {
        fn now(&mut self) -> rune_core::time::Instant {
            rune_core::time::now()
        }

        fn cancelled(&self) -> bool {
            self.cancel.is_cancelled()
        }

        #[allow(unsafe_code)]
        fn poll(&mut self, timeout_ms: i32) -> Poll {
            let mut pfds = [
                libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.cancel.signal.poll_fd(), events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: both descriptors are open for the duration of this `poll` call.
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
            if ret < 0 {
                return if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    Poll::Interrupted
                } else {
                    Poll::Error
                };
            }
            if ret == 0 {
                return Poll::TimedOut;
            }
            if pfds[1].revents != 0 || self.cancel.is_cancelled() {
                return Poll::Cancelled;
            }
            if pfds[0].revents & libc::POLLNVAL != 0 {
                return Poll::Error;
            }
            if pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                return Poll::Readable;
            }
            Poll::Error
        }

        #[allow(unsafe_code)]
        fn read(&mut self, buf: &mut [u8]) -> Read {
            // SAFETY: `self.fd` is a live open non-blocking descriptor and `buf` is writable.
            let ret = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if ret > 0 {
                Read::Bytes(ret as usize)
            } else if ret == 0 {
                Read::Eof
            } else {
                match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::WouldBlock => Read::WouldBlock,
                    std::io::ErrorKind::Interrupted => Read::Interrupted,
                    _ => Read::Error,
                }
            }
        }
    }

    /// Reads from a non-blocking `OwnedFd` up to `max_bytes` within `timeout`, aborting early if
    /// `cancel` fires. Closes `fd` on return.
    pub fn read_fd_bounded(
        fd: OwnedFd,
        cancel: &CancelToken,
        max_bytes: usize,
        timeout: Duration,
    ) -> Option<ReadOutcome> {
        let mut driver = FdPipeDriver { fd: fd.as_raw_fd(), cancel };
        read_bounded(&mut driver, max_bytes, timeout)
    }

    /// Like [`read_fd_bounded`], resetting `idle_timeout` on every non-empty read and checking an
    /// optional external cancellation flag.
    pub fn read_fd_bounded_idle(
        fd: OwnedFd,
        cancel: &CancelToken,
        max_bytes: usize,
        idle_timeout: Duration,
        ext_cancel: Option<&AtomicBool>,
    ) -> Option<ReadOutcome> {
        let mut driver = FdPipeDriver { fd: fd.as_raw_fd(), cancel };
        super::read_bounded_idle(&mut driver, max_bytes, idle_timeout, ext_cancel)
    }

    /// Creates a close-on-exec pipe whose read end is non-blocking and whose write end stays
    /// blocking for compatibility with Wayland sources that write synchronously.
    #[allow(unsafe_code)]
    pub fn make_pipe() -> Option<(OwnedFd, OwnedFd)> {
        let mut fds = [0 as RawFd; 2];
        #[cfg(target_os = "linux")]
        {
            // SAFETY: creates a fresh close-on-exec pipe pair.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
                return None;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: creates a fresh pipe pair; FD_CLOEXEC is applied immediately below.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
                return None;
            }
            for fd in fds {
                // SAFETY: `fd` was just returned by `pipe`.
                unsafe {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
        }
        // SAFETY: `fds[0]` is the read end we own exclusively.
        let flags = unsafe { libc::fcntl(fds[0], libc::F_GETFL) };
        // SAFETY: `fds[0]` is the read end we own exclusively.
        let set_ok = flags >= 0 && unsafe { libc::fcntl(fds[0], libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0;
        if !set_ok {
            // SAFETY: both descriptors were just created above and are not yet wrapped in `OwnedFd`.
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return None;
        }
        // SAFETY: both descriptors are newly created and owned exclusively here.
        unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
    }

    /// Running bounded pipe-reader worker thread paired with its cancellation token and
    /// completion signal.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub struct ActiveReader {
        cancel: Arc<CancelToken>,
        done: DoneFlag,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    impl ActiveReader {
        /// Spawns a named background reader thread reading `read_fd` up to `max_bytes` within
        /// `timeout`, invoking `on_complete` when the read finishes without being cancelled.
        pub fn spawn(
            name: &str,
            read_fd: OwnedFd,
            cancel: Arc<CancelToken>,
            max_bytes: usize,
            timeout: Duration,
            on_complete: impl FnOnce(ReadOutcome) + Send + 'static,
        ) -> Option<Self> {
            let (done, signal_done) = DoneFlag::new();
            let worker_cancel = Arc::clone(&cancel);
            let thread = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let outcome = {
                        let _signal = SignalOnDrop(signal_done);
                        read_fd_bounded(read_fd, &worker_cancel, max_bytes, timeout)
                    };
                    if let Some(outcome) = outcome {
                        on_complete(outcome);
                    }
                })
                .ok()?;
            Some(Self {
                cancel,
                done,
                thread: Some(thread),
            })
        }

        /// Like [`Self::spawn`], resetting `idle_timeout` on every non-empty read so a slow but
        /// active peer is not cut off prematurely.
        pub fn spawn_idle(
            name: &str,
            read_fd: OwnedFd,
            cancel: Arc<CancelToken>,
            max_bytes: usize,
            idle_timeout: Duration,
            on_complete: impl FnOnce(ReadOutcome) + Send + 'static,
        ) -> Option<Self> {
            let (done, signal_done) = DoneFlag::new();
            let worker_cancel = Arc::clone(&cancel);
            let thread = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let outcome = {
                        let _signal = SignalOnDrop(signal_done);
                        read_fd_bounded_idle(read_fd, &worker_cancel, max_bytes, idle_timeout, None)
                    };
                    if let Some(outcome) = outcome {
                        on_complete(outcome);
                    }
                })
                .ok()?;
            Some(Self {
                cancel,
                done,
                thread: Some(thread),
            })
        }

        pub fn cancel(&self) {
            self.cancel.cancel();
        }

        pub fn is_done(&self) -> bool {
            self.done.is_done()
        }

        pub fn cancel_and_join(self) {
            self.cancel.cancel();
            self.join();
        }

        pub fn join(mut self) {
            if let Some(thread) = self.thread.take() {
                let _ = join_bounded(thread, &self.done, THREAD_JOIN_BOUND);
            }
        }

        pub fn cancel_and_join_all(readers: impl IntoIterator<Item = Self>) {
            let readers: Vec<Self> = readers.into_iter().collect();
            for reader in &readers {
                reader.cancel.cancel();
            }
            for reader in readers {
                reader.join();
            }
        }

        pub fn reap_done(readers: &mut Vec<Self>) {
            let mut i = 0;
            while i < readers.len() {
                if readers[i].done.is_done() {
                    readers.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
        }
    }

    impl Drop for ActiveReader {
        fn drop(&mut self) {
            if self.thread.is_some() {
                self.cancel.cancel();
            }
        }
    }
}

/// Dispatches all already-queued events on `queue` without reading the display socket, ignoring
/// unknown-opcode `BadMessage`s and returning `false` on a backend error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub fn drain_queue<S>(queue: &mut rune_wayland::EventQueue<S>, state: &mut S) -> bool {
    loop {
        match queue.dispatch_pending(state) {
            Ok(0) => return true,
            Ok(_) | Err(rune_wayland::DispatchError::BadMessage { .. }) => {}
            Err(_) => return false,
        }
    }
}
