//! Shared non-blocking bounded pipe writer for Wayland data-transfer sources
//! (`wl_data_source.send`, `zwp_primary_selection_source_v1.send`, etc.).
//!
//! Takes raw bytes and an `OwnedFd` and knows nothing about drags or selections. Callers spawn
//! `unix::write_fd_bounded` on a bounded background worker thread (never on the UI thread) with
//! [`PIPE_WRITE_TIMEOUT`] (5 s) and an explicit byte bound (up to [`MAX_PIPE_WRITE_BYTES`], 32 MiB).
//!
//! The loop (`write_bounded`) is pure and cross-platform so every edge case (chunked writes,
//! `EAGAIN`/`WouldBlock`, `EPIPE`, timeout, cancellation, 32 MiB cap) runs headless on every
//! target. The Unix `poll(2)`/`write(2)` driver compiles on all Unix targets (Linux and macOS)
//! so real `pipe(2)` integration tests run on both.

use std::time::Duration;

use rune_core::time::Instant;

/// Default total write deadline before giving up on a stalled drag-target reader.
pub const PIPE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Hard upper bound on a single drag-out pipe transfer (32 MiB).
pub const MAX_PIPE_WRITE_BYTES: usize = 32 * 1024 * 1024;

/// Readiness returned by [`Driver::poll_writable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll {
    Writable,
    PeerClosed,
    Cancelled,
    TimedOut,
    Interrupted,
    Error,
}

/// Result of one non-blocking write step returned by [`Driver::write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    Bytes(usize),
    WouldBlock,
    Interrupted,
    BrokenPipe,
    Error,
}

/// Final status of [`write_bounded`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Complete,
    PeerClosed,
    Cancelled,
    TimedOut,
    TooLarge,
    Error,
}

/// I/O and clock seam for [`write_bounded`].
pub trait Driver {
    fn now(&mut self) -> Instant;
    fn cancelled(&self) -> bool;
    fn poll_writable(&mut self, timeout_ms: i32) -> Poll;
    fn write(&mut self, buf: &[u8]) -> Write;
}

/// Writes `payload` completely through `driver` within `max_bytes` and `timeout`, stopping
/// promptly on cancellation, peer close (`EPIPE` / `POLLERR`), or deadline expiry.
pub fn write_bounded(
    driver: &mut impl Driver,
    payload: &[u8],
    max_bytes: usize,
    timeout: Duration,
) -> WriteOutcome {
    if payload.len() > max_bytes {
        return WriteOutcome::TooLarge;
    }
    if payload.is_empty() {
        return WriteOutcome::Complete;
    }
    if timeout.is_zero() {
        return if driver.cancelled() { WriteOutcome::Cancelled } else { WriteOutcome::TimedOut };
    }
    let start = driver.now();
    let deadline = start.checked_add(timeout);
    let mut offset = 0usize;
    while offset < payload.len() {
        if driver.cancelled() {
            return WriteOutcome::Cancelled;
        }
        let poll_ms = match deadline {
            Some(dl) => {
                let now = driver.now();
                if now >= dl {
                    return WriteOutcome::TimedOut;
                }
                crate::pipe::timeout_ms(dl.saturating_duration_since(now))
            }
            None => i32::MAX,
        };
        match driver.poll_writable(poll_ms) {
            Poll::Writable => {
                if deadline.is_some_and(|dl| driver.now() >= dl) {
                    return WriteOutcome::TimedOut;
                }
                let rem_slice = &payload[offset..];
                match driver.write(rem_slice) {
                    Write::Bytes(0) => return WriteOutcome::Error,
                    Write::Bytes(n) if n > rem_slice.len() => return WriteOutcome::Error,
                    Write::Bytes(n) => offset += n,
                    Write::WouldBlock | Write::Interrupted => {}
                    Write::BrokenPipe => return WriteOutcome::PeerClosed,
                    Write::Error => return WriteOutcome::Error,
                }
            }
            Poll::PeerClosed => return WriteOutcome::PeerClosed,
            Poll::Cancelled => return WriteOutcome::Cancelled,
            Poll::TimedOut => {
                if let Some(dl) = deadline
                    && (poll_ms < i32::MAX || driver.now() >= dl)
                {
                    return WriteOutcome::TimedOut;
                }
            }
            Poll::Interrupted => {}
            Poll::Error => return WriteOutcome::Error,
        }
    }
    WriteOutcome::Complete
}

#[cfg(unix)]
pub mod unix {
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::sync::Arc;
    use std::time::Duration;

    use crate::pipe::unix::{
        CancelToken, DoneFlag, SignalOnDrop, THREAD_JOIN_BOUND, join_bounded,
    };

    use super::{Driver, Poll, Write, WriteOutcome, write_bounded};

    /// The pipe writer shares the pipe reader's cancellation token (its eventfd/pipe wakes
    /// `poll(2)` the same way), so there is one cancel implementation in this platform.
    pub type WriteCancel = CancelToken;

    struct FdWriteDriver<'a> {
        fd: RawFd,
        cancel: &'a CancelToken,
    }

    impl Driver for FdWriteDriver<'_> {
        fn now(&mut self) -> rune_core::time::Instant {
            rune_core::time::now()
        }

        fn cancelled(&self) -> bool {
            self.cancel.is_cancelled()
        }

        #[allow(unsafe_code)]
        fn poll_writable(&mut self, timeout_ms: i32) -> Poll {
            let mut pfds = [
                libc::pollfd { fd: self.fd, events: libc::POLLOUT, revents: 0 },
                libc::pollfd { fd: self.cancel.poll_fd(), events: libc::POLLIN, revents: 0 },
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
            if pfds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                return Poll::PeerClosed;
            }
            if pfds[0].revents & libc::POLLOUT != 0 {
                return Poll::Writable;
            }
            Poll::Error
        }

        #[allow(unsafe_code)]
        fn write(&mut self, buf: &[u8]) -> Write {
            // SAFETY: `self.fd` is an open non-blocking descriptor and `buf` is valid for reading.
            let ret = unsafe { libc::write(self.fd, buf.as_ptr().cast(), buf.len()) };
            if ret >= 0 {
                Write::Bytes(ret as usize)
            } else {
                match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::WouldBlock => Write::WouldBlock,
                    std::io::ErrorKind::Interrupted => Write::Interrupted,
                    std::io::ErrorKind::BrokenPipe => Write::BrokenPipe,
                    _ => Write::Error,
                }
            }
        }
    }

    /// Configures `fd` as non-blocking (and `F_SETNOSIGPIPE` on Apple platforms), writes `payload` up to
    /// `max_bytes` within `timeout`, and closes `fd` when finished or aborted.
    #[allow(unsafe_code)]
    pub fn write_fd_bounded(
        fd: OwnedFd,
        payload: &[u8],
        cancel: &WriteCancel,
        max_bytes: usize,
        timeout: Duration,
    ) -> WriteOutcome {
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is a live open descriptor owned exclusively by `fd`.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            #[cfg(target_vendor = "apple")]
            libc::fcntl(raw, libc::F_SETNOSIGPIPE, 1);
        }
        let mut driver = FdWriteDriver { fd: raw, cancel };
        let outcome = write_bounded(&mut driver, payload, max_bytes, timeout);
        drop(fd);
        outcome
    }

    /// Running bounded pipe-writer worker thread paired with its cancellation token and
    /// completion signal.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    pub struct ActiveWriter {
        cancel: Arc<WriteCancel>,
        done: DoneFlag,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    impl ActiveWriter {
        /// Spawns a named background writer thread writing `payload` to `fd` up to `max_bytes`
        /// within `timeout`, invoking `on_done` once `write_fd_bounded` returns.
        #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
        pub fn spawn<B>(
            name: &str,
            fd: OwnedFd,
            payload: B,
            max_bytes: usize,
            timeout: Duration,
            on_done: impl FnOnce() + Send + 'static,
        ) -> Option<Self>
        where
            B: AsRef<[u8]> + Send + 'static,
        {
            Self::spawn_lazy(name, fd, move || Some(payload), max_bytes, timeout, on_done)
        }

        /// Spawns a named background writer thread that resolves `produce` off the caller thread
        /// before starting the pipe-write `timeout`, then streams the resulting bytes to `fd`. If
        /// cancelled before resolution finishes or if `produce` returns `None`, `fd` is closed
        /// cleanly without writing.
        pub fn spawn_lazy<B>(
            name: &str,
            fd: OwnedFd,
            produce: impl FnOnce() -> Option<B> + Send + 'static,
            max_bytes: usize,
            timeout: Duration,
            on_done: impl FnOnce() + Send + 'static,
        ) -> Option<Self>
        where
            B: AsRef<[u8]> + Send + 'static,
        {
            let cancel = Arc::new(WriteCancel::new()?);
            let worker_cancel = Arc::clone(&cancel);
            let (done, signal_done) = DoneFlag::new();
            let thread = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    {
                        let _signal = SignalOnDrop(signal_done);
                        if !worker_cancel.is_cancelled()
                            && let Some(payload) = produce()
                            && !worker_cancel.is_cancelled()
                        {
                            let _ = write_fd_bounded(
                                fd,
                                payload.as_ref(),
                                &worker_cancel,
                                max_bytes,
                                timeout,
                            );
                        }
                    }
                    on_done();
                })
                .ok()?;
            Some(Self {
                cancel,
                done,
                thread: Some(thread),
            })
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

        pub fn cancel_and_join_all(writers: &mut Vec<Self>) {
            for writer in writers.iter() {
                writer.cancel.cancel();
            }
            for writer in writers.drain(..) {
                writer.join();
            }
        }

        pub fn reap_done(writers: &mut Vec<Self>) {
            let mut i = 0;
            while i < writers.len() {
                if writers[i].done.is_done() {
                    writers.swap_remove(i).join();
                } else {
                    i += 1;
                }
            }
        }
    }

    impl Drop for ActiveWriter {
        fn drop(&mut self) {
            if self.thread.is_some() {
                self.cancel.cancel();
            }
        }
    }
}

#[cfg(test)]
#[path = "pipe_write_tests.rs"]
mod tests;
