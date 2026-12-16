//! Synchronous `poll(2)` multiplexer, [`Wakeup`], and [`wake_channel`] (`WakeSender`/`WakeReceiver`)
//! backed by Linux `eventfd` (or BSD `pipe`) with zero background reactor threads.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{Arc, Mutex};

use rune_core::time::{Instant, now};

use crate::error::{Error, Result};
use crate::sys::{self, POLLERR, POLLHUP, POLLIN, PollEntry, WakeupFd};

/// Pollable cross-thread wakeup signal backed by `eventfd` (Linux) or non-blocking `pipe` (BSD).
#[derive(Debug)]
pub struct Wakeup {
    fd: WakeupFd,
}

impl Wakeup {
    pub fn new() -> io::Result<Self> {
        Ok(Self { fd: WakeupFd::new()? })
    }

    pub fn wake(&self) {
        self.fd.wake();
    }

    pub fn clear(&self) {
        self.fd.clear();
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Non-blocking receive outcome from [`WakeReceiver::try_recv`].
#[derive(Debug, PartialEq, Eq)]
pub enum TryRecv<T> {
    Item(T),
    Empty,
    Closed,
}

struct ChannelState<T> {
    queue: VecDeque<T>,
    senders: usize,
    receiver_alive: bool,
}

struct SharedChannel<T> {
    state: Mutex<ChannelState<T>>,
    wakeup: Wakeup,
}

/// Multi-producer sender half of [`wake_channel`] that wakes any thread sleeping in [`poll_until`].
pub struct WakeSender<T> {
    shared: Arc<SharedChannel<T>>,
}

impl<T> fmt::Debug for WakeSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakeSender").finish_non_exhaustive()
    }
}

impl<T> Clone for WakeSender<T> {
    fn clone(&self) -> Self {
        let mut guard = self.shared.state.lock().unwrap();
        guard.senders += 1;
        drop(guard);
        Self { shared: Arc::clone(&self.shared) }
    }
}

impl<T> Drop for WakeSender<T> {
    fn drop(&mut self) {
        let should_wake = {
            let mut guard = self.shared.state.lock().unwrap();
            guard.senders = guard.senders.saturating_sub(1);
            guard.senders == 0
        };
        if should_wake {
            self.shared.wakeup.wake();
        }
    }
}

impl<T> WakeSender<T> {
    /// Enqueues `item` and wakes the receiver's pollable FD. Returns `Err(item)` if dropped.
    pub fn send(&self, item: T) -> core::result::Result<(), T> {
        {
            let mut guard = self.shared.state.lock().unwrap();
            if !guard.receiver_alive {
                return Err(item);
            }
            guard.queue.push_back(item);
        }
        self.shared.wakeup.wake();
        Ok(())
    }

    /// Alias for [`Self::send`] (unbounded, never blocks).
    pub fn try_send(&self, item: T) -> core::result::Result<(), T> {
        self.send(item)
    }
}

/// Single-consumer receiver half of [`wake_channel`] exposing a `poll(2)`-able file descriptor.
pub struct WakeReceiver<T> {
    shared: Arc<SharedChannel<T>>,
}

impl<T> fmt::Debug for WakeReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakeReceiver").finish_non_exhaustive()
    }
}

impl<T> Drop for WakeReceiver<T> {
    fn drop(&mut self) {
        let mut guard = self.shared.state.lock().unwrap();
        guard.receiver_alive = false;
        guard.queue.clear();
    }
}

impl<T> WakeReceiver<T> {
    /// Drains the wakeup descriptor. Call this BEFORE draining [`Self::try_recv`] to avoid
    /// missing concurrent sends from other threads.
    pub fn clear_wakeup(&self) {
        self.shared.wakeup.clear();
    }

    /// Re-signals the wakeup descriptor so the next [`poll_until`] wakes immediately (e.g.
    /// after draining a bounded batch when more items remain queued).
    pub fn rearm_wakeup(&self) {
        self.shared.wakeup.wake();
    }

    /// Pops the next queued item, or reports [`TryRecv::Empty`] / [`TryRecv::Closed`].
    pub fn try_recv(&self) -> TryRecv<T> {
        let mut guard = self.shared.state.lock().unwrap();
        if let Some(item) = guard.queue.pop_front() {
            TryRecv::Item(item)
        } else if guard.senders == 0 {
            TryRecv::Closed
        } else {
            TryRecv::Empty
        }
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.shared.wakeup.as_fd()
    }
}

/// Creates a multi-producer, single-consumer channel whose receiver wakes a `poll(2)` loop.
pub fn wake_channel<T>() -> io::Result<(WakeSender<T>, WakeReceiver<T>)> {
    let shared = Arc::new(SharedChannel {
        state: Mutex::new(ChannelState {
            queue: VecDeque::new(),
            senders: 1,
            receiver_alive: true,
        }),
        wakeup: Wakeup::new()?,
    });
    Ok((
        WakeSender { shared: Arc::clone(&shared) },
        WakeReceiver { shared },
    ))
}

/// Borrowed descriptor entry passed to [`poll_until`].
#[derive(Clone, Copy, Debug)]
pub struct PollSource<'a> {
    fd: Option<BorrowedFd<'a>>,
    events: i16,
    revents: i16,
}

impl<'a> PollSource<'a> {
    pub fn read(fd: BorrowedFd<'a>) -> Self {
        Self { fd: Some(fd), events: POLLIN, revents: 0 }
    }

    pub fn optional_read(fd: Option<BorrowedFd<'a>>) -> Self {
        Self { fd, events: POLLIN, revents: 0 }
    }

    pub fn is_readable(&self) -> bool {
        (self.revents & (POLLIN | POLLHUP | POLLERR)) != 0
    }

    pub fn is_hup_or_err(&self) -> bool {
        (self.revents & (POLLHUP | POLLERR)) != 0
    }
}

/// Sleeps in `poll(2)` across `sources` until any descriptor becomes ready (`Ok(true)`) or
/// `deadline` expires (`Ok(false)`). Retries transparently on `EINTR`.
pub fn poll_until(sources: &mut [PollSource<'_>], deadline: Option<Instant>) -> Result<bool> {
    let mut entries = [PollEntry { fd: -1, events: 0, revents: 0 }; 8];
    let mut heap_entries = Vec::new();
    let slice: &mut [PollEntry] = if sources.len() <= entries.len() {
        &mut entries[..sources.len()]
    } else {
        heap_entries.resize(sources.len(), PollEntry { fd: -1, events: 0, revents: 0 });
        &mut heap_entries
    };
    for (dst, src) in slice.iter_mut().zip(sources.iter()) {
        dst.fd = src.fd.map_or(-1, |f| f.as_raw_fd());
        dst.events = src.events;
        dst.revents = 0;
    }

    loop {
        let timeout_ms = match deadline {
            None => -1,
            Some(dl) => {
                let cur = now();
                if cur >= dl {
                    for s in sources.iter_mut() {
                        s.revents = 0;
                    }
                    return Ok(false);
                }
                let rem = dl.saturating_duration_since(cur);
                rem.as_millis().clamp(1, i32::MAX as u128) as i32
            }
        };
        match sys::poll_fds(slice, timeout_ms) {
            Ok(ready) => {
                for (dst, src) in sources.iter_mut().zip(slice.iter()) {
                    dst.revents = src.revents;
                }
                return Ok(ready > 0);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e)),
        }
    }
}