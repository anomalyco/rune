//! Minimal cross-platform filesystem watcher and iterative directory walker.
//!
//! Platform backends:
//! - Linux (`target_os = "linux"`): `inotify` (`IN_NONBLOCK | IN_CLOEXEC`) with recursive
//!   subdirectory watch registration and an `eventfd` wakeup for immediate shutdown.
//! - Windows (`target_os = "windows"`): overlapped `ReadDirectoryChangesW` with a manual-reset
//!   stop event, `WaitForMultipleObjects`, and `CancelIoEx` + `GetOverlappedResult` before
//!   releasing the notification buffer.
//! - Other targets (macOS, BSDs, Android, iOS, and explicit [`PollWatcher`] /
//!   [`Watcher::new_polling`]): portable interval scanner backed by [`WalkDir`].

mod event;
#[cfg(target_os = "linux")]
mod linux;
mod poll;
mod walk;
#[cfg(target_os = "windows")]
mod win32;

pub use crate::event::Error;
pub use crate::event::Event;
pub use crate::event::EventKind;
pub use crate::event::RecursiveMode;
pub use crate::event::Result;
pub use crate::event::WatchEvent;
pub use crate::poll::DEFAULT_POLL_INTERVAL;
pub use crate::poll::PollWatcher;
pub use crate::walk::DEFAULT_MAX_FOLLOW_DEPTH;
pub use crate::walk::DirEntry;
pub use crate::walk::FilterEntry;
pub use crate::walk::IntoIter;
pub use crate::walk::WalkDir;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Monotonic host clock helper (`rune-fs-watch` intentionally does not depend on `rune-core`).
#[allow(clippy::disallowed_methods)]
#[inline]
pub(crate) fn monotonic_now() -> Instant {
    Instant::now()
}

/// Type-erased watcher callback invoked by the active backend thread.
pub(crate) type EventCallback = Box<dyn FnMut(Result<WatchEvent>) + Send + 'static>;

/// Lexically normalizes a path without hitting the filesystem so `unwatch` matches even after
/// the target directory is deleted.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        normalized
    }
}

enum Backend {
    #[cfg(target_os = "linux")]
    Linux(linux::LinuxWatcher),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Watcher),
    Poll(PollWatcher),
}

/// Cross-platform filesystem watcher using the native OS backend when available and falling back
/// to [`PollWatcher`] elsewhere.
///
/// Dropping a `Watcher` signals its background thread to exit immediately and joins it before
/// returning.
pub struct Watcher {
    backend: Backend,
}

/// Alias matching the `notify::RecommendedWatcher` naming convention for callers migrating to
/// `rune-fs-watch`.
pub type RecommendedWatcher = Watcher;

/// Creates a [`RecommendedWatcher`] backed by the platform's preferred backend.
pub fn recommended_watcher<F>(handler: F) -> Result<RecommendedWatcher>
where
    F: FnMut(Result<WatchEvent>) + Send + 'static,
{
    Watcher::new(handler)
}

impl Watcher {
    /// Creates a watcher using `inotify` on Linux, `ReadDirectoryChangesW` on Windows, and
    /// [`PollWatcher`] with [`DEFAULT_POLL_INTERVAL`] on other platforms.
    pub fn new<F>(handler: F) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::new_inner(Box::new(handler))
    }

    /// Creates a watcher backed explicitly by [`PollWatcher`] scanning every `interval` (clamped
    /// to at least 1 ms).
    pub fn new_polling<F>(handler: F, interval: Duration) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::new_polling_inner(Box::new(handler), interval)
    }

    fn new_inner(handler: EventCallback) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Ok(Self {
                backend: Backend::Linux(linux::LinuxWatcher::new(handler)?),
            })
        }
        #[cfg(target_os = "windows")]
        {
            Ok(Self {
                backend: Backend::Win32(win32::Win32Watcher::new(handler)),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Self::new_polling_inner(handler, DEFAULT_POLL_INTERVAL)
        }
    }

    fn new_polling_inner(handler: EventCallback, interval: Duration) -> Result<Self> {
        Ok(Self {
            backend: Backend::Poll(PollWatcher::new_inner(handler, interval)?),
        })
    }

    /// Starts watching `path` with the requested [`RecursiveMode`].
    ///
    /// Returns only after the backend has registered (or baselined) the watch so changes made
    /// immediately afterward are observed.
    pub fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Linux(inner) => inner.watch(path, mode),
            #[cfg(target_os = "windows")]
            Backend::Win32(inner) => inner.watch(path, mode),
            Backend::Poll(inner) => inner.watch(path, mode),
        }
    }

    /// Stops watching a previously registered `path`.
    ///
    /// Returns [`Error::WatchNotFound`] if `path` is not currently registered.
    pub fn unwatch(&mut self, path: &Path) -> Result<()> {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Linux(inner) => inner.unwatch(path),
            #[cfg(target_os = "windows")]
            Backend::Win32(inner) => inner.unwatch(path),
            Backend::Poll(inner) => inner.unwatch(path),
        }
    }
}

impl fmt::Debug for Watcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::Linux(_) => "linux-inotify",
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => "win32-rdcw",
            Backend::Poll(_) => "poll",
        };
        f.debug_struct("Watcher").field("backend", &kind).finish()
    }
}
