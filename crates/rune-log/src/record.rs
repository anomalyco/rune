use core::fmt;

use crate::Level;

/// Metadata about a log message, passed to [`Log::enabled`](crate::Log::enabled) and embedded in
/// each [`Record`].
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Metadata<'a> {
    level: Level,
    target: &'a str,
}

impl<'a> Metadata<'a> {
    #[inline]
    pub(crate) const fn new(level: Level, target: &'a str) -> Self {
        Self { level, target }
    }

    /// Returns a new [`MetadataBuilder`].
    #[must_use]
    #[inline]
    pub const fn builder() -> MetadataBuilder<'a> {
        MetadataBuilder::new()
    }

    /// Returns the verbosity level of the message.
    #[must_use]
    #[inline]
    pub const fn level(&self) -> Level {
        self.level
    }

    /// Returns the target of the log directive.
    #[must_use]
    #[inline]
    pub const fn target(&self) -> &'a str {
        self.target
    }
}

/// Builder for [`Metadata`].
///
/// Defaults to [`Level::Info`] and an empty target.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MetadataBuilder<'a> {
    metadata: Metadata<'a>,
}

impl<'a> MetadataBuilder<'a> {
    /// Creates a new [`MetadataBuilder`].
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            metadata: Metadata {
                level: Level::Info,
                target: "",
            },
        }
    }

    /// Sets the verbosity level.
    #[inline]
    pub fn level(&mut self, arg: Level) -> &mut Self {
        self.metadata.level = arg;
        self
    }

    /// Sets the target name.
    #[inline]
    pub fn target(&mut self, target: &'a str) -> &mut Self {
        self.metadata.target = target;
        self
    }

    /// Builds and returns the [`Metadata`].
    #[must_use]
    #[inline]
    pub const fn build(&self) -> Metadata<'a> {
        Metadata {
            level: self.metadata.level,
            target: self.metadata.target,
        }
    }
}

impl Default for MetadataBuilder<'_> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MaybeStaticStr<'a> {
    Static(&'static str),
    Borrowed(&'a str),
}

impl<'a> MaybeStaticStr<'a> {
    #[inline]
    const fn get(self) -> &'a str {
        match self {
            Self::Static(s) => s,
            Self::Borrowed(s) => s,
        }
    }

    #[inline]
    const fn get_static(self) -> Option<&'static str> {
        match self {
            Self::Static(s) => Some(s),
            Self::Borrowed(_) => None,
        }
    }
}

/// The payload of a log message passed to [`Log::log`](crate::Log::log).
#[derive(Clone, Debug)]
pub struct Record<'a> {
    metadata: Metadata<'a>,
    args: fmt::Arguments<'a>,
    module_path: Option<MaybeStaticStr<'a>>,
    file: Option<MaybeStaticStr<'a>>,
    line: Option<u32>,
}

impl<'a> Record<'a> {
    #[inline]
    pub(crate) const fn from_parts(
        metadata: Metadata<'a>,
        args: fmt::Arguments<'a>,
        module_path: &'static str,
        file: &'static str,
        line: u32,
    ) -> Self {
        Self {
            metadata,
            args,
            module_path: Some(MaybeStaticStr::Static(module_path)),
            file: Some(MaybeStaticStr::Static(file)),
            line: Some(line),
        }
    }

    /// Returns a new [`RecordBuilder`].
    #[must_use]
    #[inline]
    pub fn builder() -> RecordBuilder<'a> {
        RecordBuilder::new()
    }

    /// Returns the formatted message payload.
    #[must_use]
    #[inline]
    pub const fn args(&self) -> &fmt::Arguments<'a> {
        &self.args
    }

    /// Returns the metadata describing this record.
    #[must_use]
    #[inline]
    pub const fn metadata(&self) -> &Metadata<'a> {
        &self.metadata
    }

    /// Returns the verbosity level of the message.
    #[must_use]
    #[inline]
    pub const fn level(&self) -> Level {
        self.metadata.level()
    }

    /// Returns the target of the log directive.
    #[must_use]
    #[inline]
    pub const fn target(&self) -> &'a str {
        self.metadata.target()
    }

    /// Returns the module path of the message, if available.
    #[must_use]
    #[inline]
    pub fn module_path(&self) -> Option<&'a str> {
        self.module_path.map(MaybeStaticStr::get)
    }

    /// Returns the `'static` module path of the message, if recorded as a static string.
    #[must_use]
    #[inline]
    pub fn module_path_static(&self) -> Option<&'static str> {
        self.module_path.and_then(MaybeStaticStr::get_static)
    }

    /// Returns the source file containing the message, if available.
    #[must_use]
    #[inline]
    pub fn file(&self) -> Option<&'a str> {
        self.file.map(MaybeStaticStr::get)
    }

    /// Returns the `'static` source file path of the message, if recorded as a static string.
    #[must_use]
    #[inline]
    pub fn file_static(&self) -> Option<&'static str> {
        self.file.and_then(MaybeStaticStr::get_static)
    }

    /// Returns the source line containing the message, if available.
    #[must_use]
    #[inline]
    pub const fn line(&self) -> Option<u32> {
        self.line
    }
}

/// Builder for [`Record`].
///
/// Defaults to [`Level::Info`], an empty target, empty message arguments, and no location fields.
#[derive(Clone, Debug)]
pub struct RecordBuilder<'a> {
    record: Record<'a>,
}

impl<'a> RecordBuilder<'a> {
    /// Creates a new [`RecordBuilder`].
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self {
            record: Record {
                metadata: Metadata::builder().build(),
                args: core::format_args!(""),
                module_path: None,
                file: None,
                line: None,
            },
        }
    }

    /// Sets the formatted message payload.
    #[inline]
    pub fn args(&mut self, args: fmt::Arguments<'a>) -> &mut Self {
        self.record.args = args;
        self
    }

    /// Replaces the record's [`Metadata`].
    #[inline]
    pub fn metadata(&mut self, metadata: Metadata<'a>) -> &mut Self {
        self.record.metadata = metadata;
        self
    }

    /// Sets the verbosity level on the record's metadata.
    #[inline]
    pub fn level(&mut self, level: Level) -> &mut Self {
        self.record.metadata.level = level;
        self
    }

    /// Sets the target on the record's metadata.
    #[inline]
    pub fn target(&mut self, target: &'a str) -> &mut Self {
        self.record.metadata.target = target;
        self
    }

    /// Sets the module path.
    #[inline]
    pub fn module_path(&mut self, path: Option<&'a str>) -> &mut Self {
        self.record.module_path = path.map(MaybeStaticStr::Borrowed);
        self
    }

    /// Sets the module path from a `'static` string.
    #[inline]
    pub fn module_path_static(&mut self, path: Option<&'static str>) -> &mut Self {
        self.record.module_path = path.map(MaybeStaticStr::Static);
        self
    }

    /// Sets the source file path.
    #[inline]
    pub fn file(&mut self, file: Option<&'a str>) -> &mut Self {
        self.record.file = file.map(MaybeStaticStr::Borrowed);
        self
    }

    /// Sets the source file path from a `'static` string.
    #[inline]
    pub fn file_static(&mut self, file: Option<&'static str>) -> &mut Self {
        self.record.file = file.map(MaybeStaticStr::Static);
        self
    }

    /// Sets the source line number.
    #[inline]
    pub fn line(&mut self, line: Option<u32>) -> &mut Self {
        self.record.line = line;
        self
    }

    /// Builds and returns the [`Record`].
    #[must_use]
    #[inline]
    pub fn build(&self) -> Record<'a> {
        self.record.clone()
    }
}

impl Default for RecordBuilder<'_> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}
