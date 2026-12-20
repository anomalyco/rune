//! Minimal cross-platform filesystem watcher and iterative directory walker.
//!
//! Platform backends:
//! - Linux (`target_os = "linux"`): `inotify` (`IN_NONBLOCK | IN_CLOEXEC`) with recursive
//!   subdirectory watch registration and an `eventfd` wakeup for immediate shutdown.
//! - Windows (`target_os = "windows"`): overlapped `ReadDirectoryChangesW` with a manual-reset
//!   stop event, `WaitForMultipleObjects`, and `CancelIoEx` + `GetOverlappedResult` before
//!   releasing the notification buffer.
//! - macOS (`target_os = "macos"`): `CoreServices` `FSEvents` (`FSEventStream` with
//!   `kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer |
//!   kFSEventStreamCreateFlagWatchRoot`) on a shared serial `libdispatch` queue with
//!   reentrancy-safe synchronous barrier teardown (falls back to [`PollWatcher`] when
//!   [`WatchConfig::follow_symlinks`] is `true`).
//! - Other targets (BSDs, Android, iOS, macOS with `follow_symlinks(true)`, and explicit [`PollWatcher`] /
//!   [`Watcher::new_polling`]): portable interval scanner backed by [`WalkDir`].

mod event;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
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
use std::path::{Component, Path, PathBuf};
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
    let mut normalized = PathBuf::new();
    let mut has_cur_dir = false;
    for component in path.components() {
        if component == Component::CurDir {
            has_cur_dir = true;
        } else {
            normalized.push(component);
        }
    }
    if normalized.as_os_str().is_empty() {
        if has_cur_dir {
            PathBuf::from(".")
        } else {
            path.to_path_buf()
        }
    } else {
        normalized
    }
}

enum Backend {
    #[cfg(target_os = "linux")]
    Linux(linux::LinuxWatcher),
    #[cfg(target_os = "macos")]
    Macos(macos::MacosWatcher),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Watcher),
    Poll(PollWatcher),
}

/// Configuration options for [`Watcher`] and [`PollWatcher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchConfig {
    follow_symlinks: bool,
}

impl WatchConfig {
    /// Creates a default configuration (`follow_symlinks = false`).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            follow_symlinks: false,
        }
    }

    /// Controls whether recursive watches descend into symlinked directories with cycle detection.
    ///
    /// Applies to Linux `inotify` and [`PollWatcher`] backends. On macOS, `FSEvents` does not
    /// traverse directory symlinks, so `follow_symlinks(true)` selects [`PollWatcher`] (and
    /// [`Watcher::is_event_driven`] returns `false`). Windows `ReadDirectoryChangesW` does not
    /// traverse directory symlinks. Defaults to `false`.
    #[inline]
    #[must_use]
    pub const fn follow_symlinks(mut self, yes: bool) -> Self {
        self.follow_symlinks = yes;
        self
    }

    /// Returns `true` when recursive watches follow symlinked directories.
    #[inline]
    #[must_use]
    pub const fn follows_symlinks(self) -> bool {
        self.follow_symlinks
    }
}

/// Cross-platform filesystem watcher using the native OS backend when available and falling back
/// to [`PollWatcher`] elsewhere.
///
/// Dropping a `Watcher` stops delivery, signals its background thread (or drains its OS
/// dispatch queue on macOS), and waits for shutdown to complete before returning.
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
    /// Creates a watcher using `inotify` on Linux, `FSEvents` on macOS, `ReadDirectoryChangesW` on
    /// Windows, and [`PollWatcher`] with [`DEFAULT_POLL_INTERVAL`] on other platforms.
    pub fn new<F>(handler: F) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::with_config(handler, WatchConfig::default())
    }

    /// Creates a watcher backed by the platform's preferred backend with explicit [`WatchConfig`].
    ///
    /// On macOS, enabling [`WatchConfig::follow_symlinks`] selects [`PollWatcher`] with
    /// [`DEFAULT_POLL_INTERVAL`] because `FSEvents` does not descend into symlinked directories.
    pub fn with_config<F>(handler: F, config: WatchConfig) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::new_inner(Box::new(handler), config)
    }

    /// Creates a watcher backed explicitly by [`PollWatcher`] scanning every `interval` (clamped
    /// to at least 1 ms).
    pub fn new_polling<F>(handler: F, interval: Duration) -> Result<Self>
    where
        F: FnMut(Result<WatchEvent>) + Send + 'static,
    {
        Self::new_polling_inner(Box::new(handler), interval, false)
    }

    /// Returns `true` when backed by a native OS event watcher (`inotify` on Linux, `FSEvents` on
    /// macOS, or `ReadDirectoryChangesW` on Windows) rather than [`PollWatcher`].
    #[inline]
    #[must_use]
    pub fn is_event_driven(&self) -> bool {
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::Linux(_) => true,
            #[cfg(target_os = "macos")]
            Backend::Macos(_) => true,
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => true,
            Backend::Poll(_) => false,
        }
    }

    fn new_inner(handler: EventCallback, config: WatchConfig) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            Ok(Self {
                backend: Backend::Linux(linux::LinuxWatcher::new(handler, config.follow_symlinks)?),
            })
        }
        #[cfg(target_os = "macos")]
        {
            if config.follow_symlinks {
                Self::new_polling_inner(handler, DEFAULT_POLL_INTERVAL, true)
            } else {
                Ok(Self {
                    backend: Backend::Macos(macos::MacosWatcher::new(handler)?),
                })
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = config;
            Ok(Self {
                backend: Backend::Win32(win32::Win32Watcher::new(handler)),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            Self::new_polling_inner(handler, DEFAULT_POLL_INTERVAL, config.follow_symlinks)
        }
    }

    fn new_polling_inner(
        handler: EventCallback,
        interval: Duration,
        follow_symlinks: bool,
    ) -> Result<Self> {
        Ok(Self {
            backend: Backend::Poll(PollWatcher::new_inner(handler, interval, follow_symlinks)?),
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
            #[cfg(target_os = "macos")]
            Backend::Macos(inner) => inner.watch(path, mode),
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
            #[cfg(target_os = "macos")]
            Backend::Macos(inner) => inner.unwatch(path),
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
            #[cfg(target_os = "macos")]
            Backend::Macos(_) => "macos-fsevents",
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => "win32-rdcw",
            Backend::Poll(_) => "poll",
        };
        f.debug_struct("Watcher").field("backend", &kind).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_path_strips_cur_dir_and_preserves_dot_and_empty() {
        assert_eq!(normalize_path(Path::new("./dir")), normalize_path(Path::new("dir")));
        assert_eq!(normalize_path(Path::new("./dir")), Path::new("dir"));
        assert_eq!(normalize_path(Path::new("./dir/")), Path::new("dir"));
        assert_eq!(normalize_path(Path::new("./dir/./sub")), Path::new("dir").join("sub"));
        assert_eq!(normalize_path(Path::new("./..")), Path::new(".."));
        assert_eq!(normalize_path(Path::new(".")), Path::new("."));
        assert_eq!(normalize_path(Path::new("./")), Path::new("."));
        assert_eq!(normalize_path(Path::new("././.")), Path::new("."));
        assert_eq!(normalize_path(Path::new("")), Path::new(""));
        #[cfg(unix)]
        {
            assert_eq!(normalize_path(Path::new("/")), Path::new("/"));
            assert_eq!(normalize_path(Path::new("/.")), Path::new("/"));
            assert_eq!(normalize_path(Path::new("/./dir")), Path::new("/dir"));
        }
        #[cfg(windows)]
        {
            assert_eq!(normalize_path(Path::new(r".\dir")), Path::new("dir"));
            assert_eq!(normalize_path(Path::new(r".\.\.")), Path::new("."));
        }
    }
}
