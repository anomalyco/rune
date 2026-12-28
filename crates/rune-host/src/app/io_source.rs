//! Event-driven native I/O source registration on [`AppHandle`].
//!
//! Lets apps register external non-blocking file descriptors (such as pipes, PTYs, or sockets)
//! directly with Rune's native event loop so readiness, hangup, and error notifications run on the
//! UI thread without polling timers or dedicated reader threads.
//!
//! Currently backed by the Wayland and X11 `libc::poll` event loops on Linux and BSD. Other
//! platforms return [`IoSourceError::Unsupported`] while running.

use std::error::Error;
use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};
#[cfg(unix)]
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use crate::el::Tx;

use super::AppHandle;

mod hub;
#[cfg(test)]
mod tests;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use hub::{dispatch_event, enter_running};
pub(crate) use hub::remove_for_owner;
use hub::IoSourceHub;
#[cfg(all(unix, not(any(target_os = "ios", target_os = "android"))))]
use hub::global_hub;

/// Returns `true` when this target's native event loop supports [`AppHandle::register_io_source`].
#[inline]
pub const fn io_sources_supported() -> bool {
    cfg!(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android",
            target_os = "redox",
        )),
    ))
}

/// Borrowed native I/O descriptor or handle accepted by [`AppHandle::register_io_source`].
///
/// On Unix, construct from a [`BorrowedFd`](std::os::fd::BorrowedFd) via
/// [`NativeIoSource::from_fd`] or `Into` (for example `pty.as_fd()`). Other platforms can gain
/// constructors (such as Windows waitable handles) without breaking existing callers.
#[derive(Clone, Copy, Debug)]
pub struct NativeIoSource<'a> {
    #[cfg(unix)]
    fd: BorrowedFd<'a>,
    #[cfg(not(unix))]
    _marker: std::marker::PhantomData<&'a ()>,
}

#[cfg(unix)]
impl<'a> NativeIoSource<'a> {
    /// Wraps a borrowed Unix file descriptor.
    #[inline]
    pub const fn from_fd(fd: BorrowedFd<'a>) -> Self {
        Self { fd }
    }

    /// Returns the wrapped borrowed Unix file descriptor.
    #[inline]
    pub const fn as_fd(self) -> BorrowedFd<'a> {
        self.fd
    }
}

#[cfg(unix)]
impl<'a> From<BorrowedFd<'a>> for NativeIoSource<'a> {
    #[inline]
    fn from(fd: BorrowedFd<'a>) -> Self {
        Self::from_fd(fd)
    }
}

/// Readiness events an [`IoSourceHandle`] asks the native event loop to watch for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct IoInterest(u8);

impl IoInterest {
    /// Watch for no events (paused). A paused source is omitted from the OS poll set so it cannot
    /// wake the event loop until [`IoSourceHandle::set_interest`] re-enables it.
    pub const NONE: Self = Self(0);
    /// Watch for readable readiness (`POLLIN`).
    pub const READ: Self = Self(1 << 0);
    /// Watch for writable readiness (`POLLOUT`).
    ///
    /// Because `poll(2)` is level-triggered, writable readiness fires on every turn while buffer
    /// space remains. Clear `WRITE` via [`IoControl::set_interest`] or
    /// [`IoSourceHandle::set_interest`] once your outgoing buffer is drained.
    pub const WRITE: Self = Self(1 << 1);
    /// Watch for both readable and writable readiness.
    pub const READ_WRITE: Self = Self(Self::READ.0 | Self::WRITE.0);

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

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `self` with all flags in `other` cleared.
    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl BitOr for IoInterest {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl BitOrAssign for IoInterest {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for IoInterest {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for IoInterest {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Readiness conditions reported to an [`AppHandle::register_io_source`] callback.
///
/// Multiple flags can be set at once (for example, both [`Self::READABLE`] and [`Self::HANGUP`]
/// when a child process writes its final bytes and closes its end of a pipe or PTY).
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

    /// Constructs an [`IoReadiness`] keeping only known bits.
    #[inline]
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & (Self::READABLE.0 | Self::WRITABLE.0 | Self::HANGUP.0 | Self::ERROR.0))
    }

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

    /// Returns `true` when either [`Self::HANGUP`] or [`Self::ERROR`] is set.
    #[inline]
    pub const fn is_closed_or_error(self) -> bool {
        (self.0 & (Self::HANGUP.0 | Self::ERROR.0)) != 0
    }

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for IoReadiness {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl BitOrAssign for IoReadiness {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for IoReadiness {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for IoReadiness {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Next registration action returned by an I/O source callback via [`IoControl`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IoAction {
    /// Keep the source registered with its current [`IoInterest`].
    #[default]
    Keep,
    /// Keep the source registered and replace its [`IoInterest`].
    SetInterest(IoInterest),
    /// Unregister the source and close Rune's duplicated descriptor.
    Remove,
}

/// Outcome returned by an [`AppHandle::register_io_source`] callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoControl {
    /// Whether the callback changed state that views read, requesting a redraw (matching
    /// [`AppHandle::update_if`]).
    pub changed: bool,
    /// Next registration state for the source. Ignored once [`IoReadiness::HANGUP`] or
    /// [`IoReadiness::ERROR`] is reported, which always unregisters the source to prevent
    /// level-triggered busy-spinning.
    pub action: IoAction,
}

impl IoControl {
    /// Keep the source registered without requesting a redraw.
    pub const KEEP: Self = Self { changed: false, action: IoAction::Keep };
    /// Keep the source registered and request a redraw.
    pub const REDRAW: Self = Self { changed: true, action: IoAction::Keep };
    /// Unregister the source without requesting a redraw.
    pub const REMOVE: Self = Self { changed: false, action: IoAction::Remove };
    /// Unregister the source and request a redraw.
    pub const REMOVE_AND_REDRAW: Self = Self { changed: true, action: IoAction::Remove };

    /// Keep the source registered, requesting a redraw when `changed` is `true`.
    #[inline]
    pub const fn keep(changed: bool) -> Self {
        Self { changed, action: IoAction::Keep }
    }

    /// Replace the source's [`IoInterest`], requesting a redraw when `changed` is `true`.
    #[inline]
    pub const fn set_interest(interest: IoInterest, changed: bool) -> Self {
        Self { changed, action: IoAction::SetInterest(interest) }
    }

    /// Unregister the source, requesting a redraw when `changed` is `true`.
    #[inline]
    pub const fn remove(changed: bool) -> Self {
        Self { changed, action: IoAction::Remove }
    }
}

/// Why [`AppHandle::register_io_source`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IoSourceError {
    /// The active platform or event-loop backend does not support native I/O sources.
    Unsupported,
    /// The app's native event loop is not running (not started yet, headless, or already closed).
    NotRunning,
    /// The operating system failed to duplicate or register the descriptor.
    Os(String),
}

impl fmt::Display for IoSourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("native I/O sources are not supported on this platform"),
            Self::NotRunning => f.write_str("native event loop is not running"),
            Self::Os(msg) => write!(f, "failed to register native I/O source: {msg}"),
        }
    }
}

impl Error for IoSourceError {}

/// RAII handle returned by [`AppHandle::register_io_source`].
///
/// Dropping this handle (or calling [`Self::remove`]) unregisters the source from the native event
/// loop and closes Rune's duplicated descriptor. Any already-queued readiness notification for the
/// removed source becomes a no-op. Safe to move, update, and drop from any thread.
#[must_use = "dropping IoSourceHandle immediately unregisters the I/O source"]
pub struct IoSourceHandle {
    hub: Weak<IoSourceHub>,
    generation: u64,
    id: u64,
    alive: Arc<AtomicBool>,
}

impl IoSourceHandle {
    /// Replaces the watched [`IoInterest`] and wakes the event loop if it changed.
    ///
    /// Returns `false` if the source was already removed or the event loop has exited.
    pub fn set_interest(&self, interest: IoInterest) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        self.hub
            .upgrade()
            .is_some_and(|hub| hub.set_interest(self.generation, self.id, interest))
    }

    /// Returns `true` while this source remains registered.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Unregisters this source immediately and closes Rune's duplicated descriptor.
    #[inline]
    pub fn remove(self) {
        drop(self);
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl fmt::Debug for IoSourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IoSourceHandle")
            .field("id", &self.id)
            .field("active", &self.is_active())
            .finish()
    }
}

impl Drop for IoSourceHandle {
    fn drop(&mut self) {
        if self.alive.swap(false, Ordering::AcqRel)
            && let Some(hub) = self.hub.upgrade()
        {
            hub.remove(self.generation, self.id);
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<IoSourceHandle>();
};

impl<S: 'static> AppHandle<S> {
    /// Registers an external non-blocking native I/O source with the running event loop so
    /// `on_ready` runs on the UI thread whenever the descriptor becomes ready.
    ///
    /// While no registered source is ready, an idle event loop sleeps in the OS wait call with no
    /// polling timer or background reader thread.
    ///
    /// # Ownership and lifetime
    ///
    /// On Unix, Rune duplicates `source` with close-on-exec semantics (`F_DUPFD_CLOEXEC`), so the
    /// caller keeps owning its original descriptor and closing it early cannot cause Rune to poll a
    /// recycled descriptor. If you watch the *write* end of a pipe and want the peer to observe
    /// EOF, drop or [`remove`](IoSourceHandle::remove) the returned [`IoSourceHandle`] as well as
    /// your own descriptor.
    ///
    /// Dropping the returned [`IoSourceHandle`], returning [`IoAction::Remove`], or closing the
    /// owning app unregisters the source and closes Rune's duplicate.
    ///
    /// # Readiness and hangup/error
    ///
    /// `on_ready` runs on the UI thread and must perform only non-blocking I/O. Return
    /// [`IoControl::REDRAW`] (or `changed: true`) when visible state changed, matching
    /// [`Self::update_if`]. Because `poll(2)` is level-triggered, clear [`IoInterest::WRITE`]
    /// once outgoing data is drained. When [`IoReadiness::HANGUP`] or [`IoReadiness::ERROR`] is
    /// reported, Rune delivers that notification once and automatically unregisters the source to
    /// prevent busy-spinning; drain any remaining readable bytes inside `on_ready`.
    ///
    /// # Platform support
    ///
    /// Supported on Linux and BSD (Wayland and X11). Other platforms return
    /// [`IoSourceError::Unsupported`] while running, and [`IoSourceError::NotRunning`] before the
    /// native event loop starts or after the app closes.
    pub fn register_io_source<'a>(
        &self,
        source: impl Into<NativeIoSource<'a>>,
        interest: IoInterest,
        on_ready: impl FnMut(&mut S, IoReadiness, &mut Tx) -> IoControl + Send + 'static,
    ) -> Result<IoSourceHandle, IoSourceError> {
        #[cfg(all(unix, not(any(target_os = "ios", target_os = "android"))))]
        {
            let source = source.into();
            global_hub().register_with(
                &self.shared,
                interest,
                Box::new(on_ready),
                |backend, i| backend.register_fd(source.fd, i),
            )
        }
        #[cfg(not(all(unix, not(any(target_os = "ios", target_os = "android")))))]
        {
            drop((source.into(), interest, on_ready));
            if !self.shared.core.is_running() {
                Err(IoSourceError::NotRunning)
            } else {
                Err(IoSourceError::Unsupported)
            }
        }
    }
}
