//! Native event-loop I/O source registration types and backend handle.

use std::fmt;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::BorrowedFd;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox",
    )),
    any(feature = "wayland", feature = "wayland-core", feature = "x11"),
))]
use std::sync::Arc;

/// Opaque identifier of a registered native I/O source within an [`IoSourceRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IoSourceId(pub u64);

/// Readiness events requested when registering or updating a native I/O source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct IoInterest(u8);

impl IoInterest {
    /// Watch for no readiness events (paused).
    pub const NONE: Self = Self(0);
    /// Watch for readable readiness.
    pub const READ: Self = Self(1 << 0);
    /// Watch for writable readiness.
    pub const WRITE: Self = Self(1 << 1);
    /// Watch for both readable and writable readiness.
    pub const READ_WRITE: Self = Self(Self::READ.0 | Self::WRITE.0);

    /// Constructs an [`IoInterest`] keeping only known bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::READ_WRITE.0)
    }

    /// Returns the raw bitmask.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no readiness events are requested.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when readable readiness is requested.
    #[inline]
    pub const fn is_readable(self) -> bool {
        (self.0 & Self::READ.0) != 0
    }

    /// Returns `true` when writable readiness is requested.
    #[inline]
    pub const fn is_writable(self) -> bool {
        (self.0 & Self::WRITE.0) != 0
    }
}

/// Readiness flags reported for a registered native I/O source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct IoReadiness(u8);

impl IoReadiness {
    /// No readiness flags set.
    pub const EMPTY: Self = Self(0);
    /// The descriptor is readable.
    pub const READABLE: Self = Self(1 << 0);
    /// The descriptor is writable.
    pub const WRITABLE: Self = Self(1 << 1);
    /// The peer closed its end of the descriptor (`POLLHUP`).
    pub const HANGUP: Self = Self(1 << 2);
    /// An error or invalid-descriptor condition occurred (`POLLERR` / `POLLNVAL`).
    pub const ERROR: Self = Self(1 << 3);

    /// Returns the raw bitmask.
    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no readiness flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when [`Self::READABLE`] is set.
    #[inline]
    pub const fn is_readable(self) -> bool {
        (self.0 & Self::READABLE.0) != 0
    }

    /// Returns `true` when [`Self::WRITABLE`] is set.
    #[inline]
    pub const fn is_writable(self) -> bool {
        (self.0 & Self::WRITABLE.0) != 0
    }

    /// Returns `true` when [`Self::HANGUP`] is set.
    #[inline]
    pub const fn is_hangup(self) -> bool {
        (self.0 & Self::HANGUP.0) != 0
    }

    /// Returns `true` when [`Self::ERROR`] is set.
    #[inline]
    pub const fn is_error(self) -> bool {
        (self.0 & Self::ERROR.0) != 0
    }

    /// Returns `true` when [`Self::HANGUP`] or [`Self::ERROR`] is set.
    #[inline]
    pub const fn is_closed_or_error(self) -> bool {
        (self.0 & (Self::HANGUP.0 | Self::ERROR.0)) != 0
    }

    /// Combines two readiness masks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Readiness notification delivered via [`ApplicationHandler::io_source_event`].
///
/// [`ApplicationHandler::io_source_event`]: crate::event_loop::ApplicationHandler::io_source_event
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoSourceEvent {
    /// Registered source identifier.
    pub id: IoSourceId,
    /// Observed readiness flags.
    pub readiness: IoReadiness,
}

/// Thread-safe handle for registering external I/O descriptors with a running
/// [`EventLoop`](crate::event_loop::EventLoop).
#[derive(Clone)]
pub struct IoSourceRegistry {
    #[cfg(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        any(feature = "wayland", feature = "wayland-core", feature = "x11"),
    ))]
    inner: Arc<crate::unix::io_source::UnixIoRegistry>,
    #[cfg(not(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        any(feature = "wayland", feature = "wayland-core", feature = "x11"),
    )))]
    _private: (),
}

impl fmt::Debug for IoSourceRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IoSourceRegistry").finish_non_exhaustive()
    }
}

impl IoSourceRegistry {
    #[cfg(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
        any(feature = "wayland", feature = "wayland-core", feature = "x11"),
    ))]
    #[inline]
    pub(crate) fn from_unix(inner: Arc<crate::unix::io_source::UnixIoRegistry>) -> Self {
        Self { inner }
    }

    /// Duplicates `fd` with close-on-exec semantics and registers it with the event loop.
    #[cfg(unix)]
    pub fn register_fd(&self, fd: BorrowedFd<'_>, interest: IoInterest) -> io::Result<IoSourceId> {
        #[cfg(all(
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        {
            self.inner.register_fd(fd, interest)
        }
        #[cfg(not(all(
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        )))]
        {
            let _ = (fd, interest);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native I/O sources are not supported on this backend",
            ))
        }
    }

    /// Replaces the watched [`IoInterest`] for `id`, returning `false` if no longer active.
    pub fn set_interest(&self, id: IoSourceId, interest: IoInterest) -> bool {
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        {
            self.inner.set_interest(id, interest)
        }
        #[cfg(not(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        )))]
        {
            let _ = (id, interest);
            false
        }
    }

    /// Unregisters `id` and drops its duplicated descriptor, returning `true` if it was active.
    pub fn remove(&self, id: IoSourceId) -> bool {
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        {
            self.inner.remove(id)
        }
        #[cfg(not(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        )))]
        {
            let _ = id;
            false
        }
    }

    /// Returns `true` while `id` remains registered and the event loop has not closed.
    pub fn is_active(&self, id: IoSourceId) -> bool {
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        {
            self.inner.is_active(id)
        }
        #[cfg(not(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        )))]
        {
            let _ = id;
            false
        }
    }

    /// Closes the registry, rejecting future registrations and dropping all owned descriptors.
    pub fn close(&self) {
        #[cfg(all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ))]
        self.inner.close();
    }
}
