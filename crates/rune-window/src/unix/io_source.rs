//! Dynamic external file-descriptor registry multiplexed onto the Unix `libc::poll` loop.
//!
//! Each registered descriptor is duplicated with `BorrowedFd::try_clone_to_owned`
//! (`F_DUPFD_CLOEXEC`) and kept alive via `Arc<OwnedFd>` across any in-flight `poll(2)` call so
//! concurrent removal from another thread can never close or recycle an FD while `poll(2)` reads it.
//! When no source has non-empty interest, [`IoPollState::poll`] takes the stack-allocated
//! [`poll_fds`] fast path with zero locking and zero heap allocation.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::io_source::{IoInterest, IoReadiness, IoSourceEvent, IoSourceId, IoSourceRegistry};
use crate::unix::poll_loop::{PollReady, WakePipe, decode_base_ready, poll_fds, poll_raw};

const SCRATCH_CAP_LIMIT: usize = 64;

struct Entry {
    id: IoSourceId,
    fd: Arc<OwnedFd>,
    interest: IoInterest,
}

struct Inner {
    closed: bool,
    next_id: u64,
    entries: Vec<Entry>,
}

impl Inner {
    #[inline]
    fn any_active(&self) -> bool {
        !self.closed && self.entries.iter().any(|e| !e.interest.is_empty())
    }
}

/// Converts [`IoInterest`] into a `libc::pollfd::events` bitmask.
#[inline]
pub(crate) const fn interest_to_events(interest: IoInterest) -> libc::c_short {
    let mut events: libc::c_short = 0;
    if interest.is_readable() {
        events |= libc::POLLIN;
    }
    if interest.is_writable() {
        events |= libc::POLLOUT;
    }
    events
}

/// Converts a `libc::pollfd::revents` bitmask into [`IoReadiness`].
#[inline]
pub(crate) const fn revents_to_readiness(revents: libc::c_short) -> IoReadiness {
    let mut ready = IoReadiness::EMPTY;
    if (revents & libc::POLLIN) != 0 {
        ready = ready.union(IoReadiness::READABLE);
    }
    if (revents & libc::POLLOUT) != 0 {
        ready = ready.union(IoReadiness::WRITABLE);
    }
    if (revents & libc::POLLHUP) != 0 {
        ready = ready.union(IoReadiness::HANGUP);
    }
    if (revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
        ready = ready.union(IoReadiness::ERROR);
    }
    ready
}

/// Thread-safe registry of duplicated external file descriptors shared with [`IoPollState`].
pub(crate) struct UnixIoRegistry {
    inner: Mutex<Inner>,
    wake_pipe: Arc<WakePipe>,
    has_active: AtomicBool,
}

impl UnixIoRegistry {
    pub(crate) fn new(wake_pipe: Arc<WakePipe>) -> Self {
        Self {
            inner: Mutex::new(Inner { closed: false, next_id: 1, entries: Vec::new() }),
            wake_pipe,
            has_active: AtomicBool::new(false),
        }
    }

    pub(crate) fn register_fd(
        &self,
        fd: BorrowedFd<'_>,
        interest: IoInterest,
    ) -> io::Result<IoSourceId> {
        let owned = fd.try_clone_to_owned()?;
        let id = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                drop(inner);
                drop(owned);
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "event loop closed"));
            }
            let id = IoSourceId(inner.next_id);
            inner.next_id = inner.next_id.wrapping_add(1).max(1);
            inner.entries.push(Entry { id, fd: Arc::new(owned), interest });
            self.has_active.store(inner.any_active(), Ordering::Release);
            id
        };
        if !interest.is_empty() {
            self.wake_pipe.wake();
        }
        Ok(id)
    }

    pub(crate) fn set_interest(&self, id: IoSourceId, interest: IoInterest) -> bool {
        let changed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                return false;
            }
            let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id) else {
                return false;
            };
            if entry.interest == interest {
                false
            } else {
                entry.interest = interest;
                self.has_active.store(inner.any_active(), Ordering::Release);
                true
            }
        };
        if changed {
            self.wake_pipe.wake();
        }
        true
    }

    pub(crate) fn remove(&self, id: IoSourceId) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let pos = inner.entries.iter().position(|e| e.id == id);
            let entry = pos.map(|idx| inner.entries.swap_remove(idx));
            if entry.is_some() {
                self.has_active.store(inner.any_active(), Ordering::Release);
            }
            entry
        };
        let was_present = removed.is_some();
        // Close the duplicated descriptor outside the mutex.
        drop(removed);
        if was_present {
            self.wake_pipe.wake();
        }
        was_present
    }

    pub(crate) fn is_active(&self, id: IoSourceId) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !inner.closed && inner.entries.iter().any(|e| e.id == id)
    }

    pub(crate) fn close(&self) {
        let drained = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            self.has_active.store(false, Ordering::Release);
            core::mem::take(&mut inner.entries)
        };
        drop(drained);
    }

    fn snapshot_into(
        &self,
        snapshot: &mut Vec<(IoSourceId, Arc<OwnedFd>)>,
        pollfds: &mut Vec<libc::pollfd>,
    ) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return;
        }
        for entry in &inner.entries {
            if entry.interest.is_empty() {
                continue;
            }
            pollfds.push(libc::pollfd {
                fd: entry.fd.as_raw_fd(),
                events: interest_to_events(entry.interest),
                revents: 0,
            });
            snapshot.push((entry.id, Arc::clone(&entry.fd)));
        }
    }

    /// Filters newly observed events against live entries and auto-removes any source reporting
    /// `HANGUP` or `ERROR` so level-triggered `poll(2)` cannot busy-spin on a closed descriptor.
    fn collect_ready(
        &self,
        snapshot: &[(IoSourceId, Arc<OwnedFd>)],
        extra_pollfds: &[libc::pollfd],
        out: &mut Vec<IoSourceEvent>,
    ) {
        let mut any_revents = false;
        for pfd in extra_pollfds {
            if pfd.revents != 0 {
                any_revents = true;
                break;
            }
        }
        if !any_revents {
            return;
        }
        let mut retired: Vec<Entry> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                return;
            }
            for ((id, _), pfd) in snapshot.iter().zip(extra_pollfds.iter()) {
                let readiness = revents_to_readiness(pfd.revents);
                if readiness.is_empty() {
                    continue;
                }
                let Some(pos) = inner.entries.iter().position(|e| e.id == *id) else {
                    continue;
                };
                if readiness.is_closed_or_error() {
                    retired.push(inner.entries.swap_remove(pos));
                }
                out.push(IoSourceEvent { id: *id, readiness });
            }
            if !retired.is_empty() {
                self.has_active.store(inner.any_active(), Ordering::Release);
            }
        }
        drop(retired);
    }
}

/// Event-loop-owned scratch buffers and registry handle for multiplexing app I/O sources.
pub(crate) struct IoPollState {
    registry: Arc<UnixIoRegistry>,
    pollfds: Vec<libc::pollfd>,
    snapshot: Vec<(IoSourceId, Arc<OwnedFd>)>,
    ready: Vec<IoSourceEvent>,
}

impl IoPollState {
    pub(crate) fn new(wake_pipe: Arc<WakePipe>) -> Self {
        Self {
            registry: Arc::new(UnixIoRegistry::new(wake_pipe)),
            pollfds: Vec::new(),
            snapshot: Vec::new(),
            ready: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn registry(&self) -> IoSourceRegistry {
        IoSourceRegistry::from_unix(Arc::clone(&self.registry))
    }

    #[cfg_attr(not(any(feature = "wayland", feature = "wayland-core")), allow(dead_code))]
    #[inline]
    pub(crate) fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }

    #[inline]
    pub(crate) fn close(&self) {
        self.registry.close();
    }

    /// Polls `[display_fd, wake_fd, optional extra_fd]` together with any active registered app
    /// descriptors, appending ready app events for [`Self::drain_ready`].
    pub(crate) fn poll(
        &mut self,
        display_fd: RawFd,
        wake_fd: RawFd,
        extra_fd: Option<RawFd>,
        timeout: Option<Duration>,
    ) -> io::Result<PollReady> {
        if !self.registry.has_active.load(Ordering::Acquire) {
            return poll_fds(display_fd, wake_fd, extra_fd, timeout);
        }
        self.poll_with_sources(display_fd, wake_fd, extra_fd, timeout)
    }

    #[inline(never)]
    fn poll_with_sources(
        &mut self,
        display_fd: RawFd,
        wake_fd: RawFd,
        extra_fd: Option<RawFd>,
        timeout: Option<Duration>,
    ) -> io::Result<PollReady> {
        self.pollfds.clear();
        self.snapshot.clear();
        self.pollfds.push(libc::pollfd { fd: display_fd, events: libc::POLLIN, revents: 0 });
        self.pollfds.push(libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 });
        if let Some(fd) = extra_fd {
            self.pollfds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        }
        let base = self.pollfds.len();
        self.registry.snapshot_into(&mut self.snapshot, &mut self.pollfds);

        let res = poll_raw(&mut self.pollfds, timeout);
        if res.is_ok() {
            self.registry.collect_ready(&self.snapshot, &self.pollfds[base..], &mut self.ready);
        }
        let base_ready = res.map(|()| decode_base_ready(&self.pollfds, extra_fd.is_some()));

        // Release snapshot `Arc<OwnedFd>` references immediately so removed/hung-up descriptors
        // close before any event-loop callback runs.
        self.snapshot.clear();
        self.pollfds.clear();
        if self.snapshot.capacity() > SCRATCH_CAP_LIMIT {
            self.snapshot.shrink_to(SCRATCH_CAP_LIMIT);
        }
        if self.pollfds.capacity() > SCRATCH_CAP_LIMIT {
            self.pollfds.shrink_to(SCRATCH_CAP_LIMIT);
        }
        base_ready
    }

    /// Delivers and clears all queued [`IoSourceEvent`]s outside the registry mutex.
    pub(crate) fn drain_ready(&mut self, mut f: impl FnMut(IoSourceEvent)) {
        if self.ready.is_empty() {
            return;
        }
        let mut ready = core::mem::take(&mut self.ready);
        for ev in ready.drain(..) {
            f(ev);
        }
        if ready.capacity() > SCRATCH_CAP_LIMIT {
            ready.shrink_to(SCRATCH_CAP_LIMIT);
        }
        if self.ready.is_empty() && ready.capacity() > self.ready.capacity() {
            self.ready = ready;
        }
    }
}
