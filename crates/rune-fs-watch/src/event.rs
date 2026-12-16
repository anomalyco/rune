//! Event, mode, and error types emitted by [`crate::Watcher`] and [`crate::PollWatcher`].

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Whether a registered directory watch descends into subdirectories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecursiveMode {
    /// Watch the directory and all non-symlink descendant subdirectories.
    Recursive,
    /// Watch only the given path and its direct children.
    NonRecursive,
}

/// Coarse category of a filesystem notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A file or directory was created.
    Create,
    /// File contents or metadata changed.
    Modify,
    /// A file or directory was removed.
    Remove,
    /// A file or directory was renamed or moved.
    Rename,
    /// A backend-specific event such as queue overflow or unmount.
    Other,
}

impl EventKind {
    /// Returns `true` for [`Self::Create`].
    #[inline]
    pub fn is_create(self) -> bool {
        matches!(self, Self::Create)
    }

    /// Returns `true` for [`Self::Modify`] and [`Self::Rename`].
    ///
    /// Renames report `true` to match `notify`'s `Modify(Name(_))` classification so atomic
    /// write-and-rename editor saves trigger modification checks.
    #[inline]
    pub fn is_modify(self) -> bool {
        matches!(self, Self::Modify | Self::Rename)
    }

    /// Returns `true` for [`Self::Remove`].
    #[inline]
    pub fn is_remove(self) -> bool {
        matches!(self, Self::Remove)
    }

    /// Returns `true` for [`Self::Rename`].
    #[inline]
    pub fn is_rename(self) -> bool {
        matches!(self, Self::Rename)
    }

    /// Returns `true` for [`Self::Other`].
    #[inline]
    pub fn is_other(self) -> bool {
        matches!(self, Self::Other)
    }
}

/// A filesystem change notification delivered to a watcher callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    /// Coarse category of the change.
    pub kind: EventKind,
    /// Affected paths (empty when signaling a queue-overflow rescan).
    pub paths: Vec<PathBuf>,
    /// Set when the OS queue overflowed and callers must perform a full rescan.
    pub rescan: bool,
}

/// Alias matching `notify::Event` for callers migrating to `rune-fs-watch`.
pub type Event = WatchEvent;

impl WatchEvent {
    /// Constructs an event for `kind` covering `paths`.
    pub fn new(kind: EventKind, paths: Vec<PathBuf>) -> Self {
        Self {
            kind,
            paths,
            rescan: false,
        }
    }

    /// Constructs a rescan-required event (e.g. after `IN_Q_OVERFLOW` or buffer overflow).
    pub fn rescan() -> Self {
        Self {
            kind: EventKind::Other,
            paths: Vec::new(),
            rescan: true,
        }
    }

    /// Overrides the [`Self::rescan`] flag on this event.
    pub fn with_rescan(mut self, rescan: bool) -> Self {
        self.rescan = rescan;
        self
    }

    /// Returns `true` when callers should rescan watched roots because events may have been lost.
    #[inline]
    pub fn need_rescan(&self) -> bool {
        self.rescan || self.kind.is_other()
    }
}

/// Error returned by watcher setup, registration, and OS backend reads.
#[derive(Debug)]
pub enum Error {
    /// Underlying operating-system I/O failure.
    Io(io::Error),
    /// The path passed to `unwatch` is not currently registered.
    WatchNotFound(Box<Path>),
    /// Backend lifecycle or configuration failure.
    Generic(Box<str>),
}

/// Convenience result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Wraps an [`io::Error`].
    pub fn io(err: io::Error) -> Self {
        Self::Io(err)
    }

    /// Creates a [`Self::WatchNotFound`] error for `path`.
    pub fn watch_not_found(path: &Path) -> Self {
        Self::WatchNotFound(Box::from(path))
    }

    /// Creates a [`Self::Generic`] error from `msg`.
    pub fn generic(msg: impl Into<String>) -> Self {
        Self::Generic(msg.into().into_boxed_str())
    }

    /// Returns the underlying [`io::Error`] when this is [`Self::Io`].
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io(err) => Some(err),
            Self::WatchNotFound(_) | Self::Generic(_) => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "filesystem watch I/O error: {err}"),
            Self::WatchNotFound(path) => write!(f, "no watch registered for {}", path.display()),
            Self::Generic(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::WatchNotFound(_) | Self::Generic(_) => None,
        }
    }
}
