//! Zero-allocation wrapper over POSIX `poll(2)`.

#![allow(unsafe_code)]

use core::fmt;
use core::marker::PhantomData;
use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};
use core::ptr;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

use crate::err::{cv_eintr, cv_neg};

/// Bitmask of POSIX `poll(2)` requested or returned events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct PollFlags(libc::c_short);

impl PollFlags {
    /// No event bits set.
    pub const EMPTY: Self = Self(0);
    /// Data other than high-priority data may be read without blocking (`POLLIN`).
    pub const IN: Self = Self(libc::POLLIN);
    /// High-priority data may be read without blocking (`POLLPRI`).
    pub const PRI: Self = Self(libc::POLLPRI);
    /// Normal data may be written without blocking (`POLLOUT`).
    pub const OUT: Self = Self(libc::POLLOUT);
    /// Error condition on the descriptor (`POLLERR`, output only).
    pub const ERR: Self = Self(libc::POLLERR);
    /// Peer hung up / disconnected (`POLLHUP`, output only).
    pub const HUP: Self = Self(libc::POLLHUP);
    /// Invalid file descriptor (`POLLNVAL`, output only).
    pub const NVAL: Self = Self(libc::POLLNVAL);

    /// Wraps a raw `libc::c_short` event mask.
    #[inline]
    pub const fn from_bits(bits: libc::c_short) -> Self {
        Self(bits)
    }

    /// Returns the raw `libc::c_short` event mask.
    #[inline]
    pub const fn bits(self) -> libc::c_short {
        self.0
    }

    /// Returns `true` when no bits are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit in `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` when any bit in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the bitwise union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the bitwise intersection of `self` and `other`.
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl BitOr for PollFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PollFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for PollFlags {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for PollFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl Not for PollFlags {
    type Output = Self;

    #[inline]
    fn not(self) -> Self {
        Self(!self.0)
    }
}

/// Borrowed `pollfd` entry passed to [`poll`].
///
/// Layout-identical to `libc::pollfd`, so slices pass directly to `libc::poll` with no copying or
/// heap allocation.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct PollFd<'fd> {
    inner: libc::pollfd,
    _marker: PhantomData<Option<BorrowedFd<'fd>>>,
}

impl<'fd> PollFd<'fd> {
    /// Creates an entry watching `fd` for `events`.
    #[inline]
    pub fn new(fd: BorrowedFd<'fd>, events: PollFlags) -> Self {
        Self {
            inner: libc::pollfd {
                fd: fd.as_raw_fd(),
                events: events.bits(),
                revents: 0,
            },
            _marker: PhantomData,
        }
    }

    /// Creates an entry watching `fd` if `Some`, or an ignored (`fd = -1`) slot if `None`.
    #[inline]
    pub fn from_optional(fd: Option<BorrowedFd<'fd>>, events: PollFlags) -> Self {
        match fd {
            Some(fd) => Self::new(fd, events),
            None => Self::ignored(),
        }
    }

    /// Creates an ignored (`fd = -1`) slot that `poll(2)` leaves with `revents = EMPTY`.
    #[inline]
    pub const fn ignored() -> Self {
        Self {
            inner: libc::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            },
            _marker: PhantomData,
        }
    }

    /// Returns the raw file descriptor (or `-1` for an ignored slot).
    #[inline]
    pub const fn raw_fd(&self) -> RawFd {
        self.inner.fd
    }

    /// Returns the requested event mask.
    #[inline]
    pub const fn events(&self) -> PollFlags {
        PollFlags(self.inner.events)
    }

    /// Replaces the requested event mask.
    #[inline]
    pub fn set_events(&mut self, events: PollFlags) {
        self.inner.events = events.bits();
    }

    /// Returns the event mask populated by the most recent [`poll`] call.
    #[inline]
    pub const fn revents(&self) -> PollFlags {
        PollFlags(self.inner.revents)
    }

    /// Clears `revents` back to [`PollFlags::EMPTY`].
    #[inline]
    pub fn clear_revents(&mut self) {
        self.inner.revents = 0;
    }
}

impl fmt::Debug for PollFd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PollFd")
            .field("fd", &self.inner.fd)
            .field("events", &self.events())
            .field("revents", &self.revents())
            .finish()
    }
}

/// Calls `poll(2)` once across `fds` with `timeout_ms` (`< 0` waits indefinitely, `0` returns
/// immediately without blocking).
///
/// Clears each entry's `revents` before calling `poll(2)`. Returns the number of descriptors with
/// non-zero `revents` (`0` on timeout), or `Err` with [`io::ErrorKind::Interrupted`] on `EINTR` so
/// callers managing deadlines can recompute the remaining timeout. Use [`poll_retry`] when
/// retrying transparently on `EINTR` is desired.
pub fn poll(fds: &mut [PollFd<'_>], timeout_ms: libc::c_int) -> io::Result<usize> {
    let nfds = libc::nfds_t::try_from(fds.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "too many descriptors for poll")
    })?;
    for entry in fds.iter_mut() {
        entry.inner.revents = 0;
    }
    let ptr = if fds.is_empty() {
        ptr::null_mut()
    } else {
        fds.as_mut_ptr().cast::<libc::pollfd>()
    };
    // SAFETY: `PollFd` is `#[repr(transparent)]` over `libc::pollfd`, so `ptr` addresses `nfds`
    // initialized `libc::pollfd` structs (or is null when `nfds == 0`).
    let ready = cv_neg(unsafe { libc::poll(ptr, nfds, timeout_ms) })?;
    Ok(ready as usize)
}

/// Calls [`poll`], retrying transparently while it fails with [`io::ErrorKind::Interrupted`].
///
/// For finite positive `timeout_ms`, each retry restarts the full `timeout_ms` duration; callers
/// needing an exact wall/monotonic deadline should loop around [`poll`] with a recomputed
/// remaining timeout instead.
#[inline]
pub fn poll_retry(fds: &mut [PollFd<'_>], timeout_ms: libc::c_int) -> io::Result<usize> {
    cv_eintr(|| poll(fds, timeout_ms))
}
