use core::cmp::Ordering;
use core::error::Error;
use core::fmt;
use core::str::FromStr;

/// The statically configured maximum log level.
///
/// Controlled by the `max_level_*` and `release_max_level_*` Cargo features, matching the `log`
/// crate's semantics: the most restrictive enabled feature wins, and `release_max_level_*`
/// applies only when `debug_assertions` is disabled. Messages more verbose than this constant
/// are skipped at compile time so format strings and arguments can be stripped from release
/// binaries.
pub const STATIC_MAX_LEVEL: LevelFilter = if cfg!(feature = "max_level_off")
    || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_off"))
{
    LevelFilter::Off
} else if cfg!(feature = "max_level_error")
    || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_error"))
{
    LevelFilter::Error
} else if cfg!(feature = "max_level_warn")
    || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_warn"))
{
    LevelFilter::Warn
} else if cfg!(feature = "max_level_info")
    || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_info"))
{
    LevelFilter::Info
} else if cfg!(feature = "max_level_debug")
    || (!cfg!(debug_assertions) && cfg!(feature = "release_max_level_debug"))
{
    LevelFilter::Debug
} else {
    LevelFilter::Trace
};

/// An enum representing the available verbosity levels of the logger.
///
/// Ordered from least verbose ([`Level::Error`]) to most verbose ([`Level::Trace`]), so a
/// message is enabled whenever `level <= max_level()`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Level {
    /// Designates very serious errors.
    Error = 1,
    /// Designates hazardous situations.
    Warn = 2,
    /// Designates useful information.
    Info = 3,
    /// Designates lower priority information.
    Debug = 4,
    /// Designates very low priority, often extremely verbose, information.
    Trace = 5,
}

impl Level {
    /// Returns the uppercase string representation of this level.
    #[must_use]
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }

    /// Returns the most verbose logging level ([`Level::Trace`]).
    #[must_use]
    #[inline]
    pub const fn max() -> Self {
        Self::Trace
    }

    /// Converts this level into the matching [`LevelFilter`].
    #[must_use]
    #[inline]
    pub const fn to_level_filter(&self) -> LevelFilter {
        match self {
            Self::Error => LevelFilter::Error,
            Self::Warn => LevelFilter::Warn,
            Self::Info => LevelFilter::Info,
            Self::Debug => LevelFilter::Debug,
            Self::Trace => LevelFilter::Trace,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Level {
    type Err = ParseLevelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match LevelFilter::from_str(s)? {
            LevelFilter::Off => Err(ParseLevelError(())),
            LevelFilter::Error => Ok(Self::Error),
            LevelFilter::Warn => Ok(Self::Warn),
            LevelFilter::Info => Ok(Self::Info),
            LevelFilter::Debug => Ok(Self::Debug),
            LevelFilter::Trace => Ok(Self::Trace),
        }
    }
}

impl PartialEq<LevelFilter> for Level {
    #[inline]
    fn eq(&self, other: &LevelFilter) -> bool {
        (*self as u8) == (*other as u8)
    }
}

impl PartialOrd<LevelFilter> for Level {
    #[inline]
    fn partial_cmp(&self, other: &LevelFilter) -> Option<Ordering> {
        Some((*self as u8).cmp(&(*other as u8)))
    }
}

/// An enum representing the available verbosity level filters of the logger.
///
/// Ordered from [`LevelFilter::Off`] (lowest, disables all logging) to [`LevelFilter::Trace`]
/// (highest, enables all levels).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum LevelFilter {
    /// A level lower than all log levels; disables all logging.
    Off = 0,
    /// Corresponds to [`Level::Error`].
    Error = 1,
    /// Corresponds to [`Level::Warn`].
    Warn = 2,
    /// Corresponds to [`Level::Info`].
    Info = 3,
    /// Corresponds to [`Level::Debug`].
    Debug = 4,
    /// Corresponds to [`Level::Trace`].
    Trace = 5,
}

impl LevelFilter {
    /// Returns the uppercase string representation of this level filter.
    #[must_use]
    #[inline]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }

    /// Returns the most verbose logging level filter ([`LevelFilter::Trace`]).
    #[must_use]
    #[inline]
    pub const fn max() -> Self {
        Self::Trace
    }

    /// Converts this filter into the corresponding [`Level`], or `None` for [`LevelFilter::Off`].
    #[must_use]
    #[inline]
    pub const fn to_level(&self) -> Option<Level> {
        match self {
            Self::Off => None,
            Self::Error => Some(Level::Error),
            Self::Warn => Some(Level::Warn),
            Self::Info => Some(Level::Info),
            Self::Debug => Some(Level::Debug),
            Self::Trace => Some(Level::Trace),
        }
    }

    /// Decodes a stored `AtomicU8` discriminant into a [`LevelFilter`].
    #[inline]
    pub(crate) const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Error,
            2 => Self::Warn,
            3 => Self::Info,
            4 => Self::Debug,
            5 => Self::Trace,
            _ => Self::Off,
        }
    }
}

impl fmt::Display for LevelFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for LevelFilter {
    type Err = ParseLevelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("off") {
            Ok(Self::Off)
        } else if s.eq_ignore_ascii_case("error") {
            Ok(Self::Error)
        } else if s.eq_ignore_ascii_case("warn") {
            Ok(Self::Warn)
        } else if s.eq_ignore_ascii_case("info") {
            Ok(Self::Info)
        } else if s.eq_ignore_ascii_case("debug") {
            Ok(Self::Debug)
        } else if s.eq_ignore_ascii_case("trace") {
            Ok(Self::Trace)
        } else {
            Err(ParseLevelError(()))
        }
    }
}

impl From<Level> for LevelFilter {
    #[inline]
    fn from(level: Level) -> Self {
        level.to_level_filter()
    }
}

impl PartialEq<Level> for LevelFilter {
    #[inline]
    fn eq(&self, other: &Level) -> bool {
        (*self as u8) == (*other as u8)
    }
}

impl PartialOrd<Level> for LevelFilter {
    #[inline]
    fn partial_cmp(&self, other: &Level) -> Option<Ordering> {
        Some((*self as u8).cmp(&(*other as u8)))
    }
}

/// The error returned by [`FromStr`] when parsing a [`Level`] or [`LevelFilter`] fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseLevelError(());

impl fmt::Display for ParseLevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("attempted to convert a string that doesn't match an existing log level")
    }
}

impl Error for ParseLevelError {}
