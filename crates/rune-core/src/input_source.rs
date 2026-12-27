//! Cross-platform active keyboard input source and IME conversion mode snapshot types
//! ([`InputSource`] and [`InputConversionMode`]).
//!
//! Pure data primitives with no OS or windowing dependencies; platform monitors in `rune` populate
//! them and deliver transitions to `Cx::input_source` and `App::on_input_source_change`.

/// Normalized IME conversion sub-mode reported by the host operating system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InputConversionMode {
    /// The platform or active input method does not report a sub-mode (for example when no
    /// editable field currently holds an active IME context, or on platforms without a probe).
    #[default]
    Unknown,
    /// Direct alphanumeric / Latin input (for example an English sub-mode inside a CJK IME, or a
    /// closed/inactive IME).
    Alphanumeric,
    /// Native / composing IME input (for example Pinyin, Kana, or Hangul).
    Native,
}

/// Snapshot of the host OS's active keyboard input source and IME conversion mode.
///
/// Returned by `Cx::input_source` and `Runtime::input_source`, and delivered on transitions to
/// `App::on_input_source_change`.
///
/// ```
/// use rune_core::{InputConversionMode, InputSource};
///
/// assert_eq!(InputSource::default(), InputSource::UNKNOWN);
/// let pinyin = InputSource::new()
///     .with_source_id("com.apple.inputmethod.SCIM.ITABC")
///     .with_language("zh-Hans")
///     .with_ascii_capable(false)
///     .with_uses_ime(true)
///     .with_conversion_mode(InputConversionMode::Native);
/// assert!(pinyin.uses_ime);
/// assert_eq!(pinyin.conversion_mode, InputConversionMode::Native);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct InputSource {
    /// Raw OS input source identifier (for example `com.apple.inputmethod.SCIM.ITABC` on macOS,
    /// a formatted `HKL` such as `0x08040804` on Windows, an Fcitx5/IBus engine name, or an XKB
    /// layout name on Linux/BSD).
    pub source_id: Option<String>,
    /// BCP-47 language tag for the active input source where available (for example `en`,
    /// `en-US`, `zh-Hans`, `ja-JP`, or `ko-KR`).
    pub language: Option<String>,
    /// Whether the active input source is ASCII-capable (for example macOS
    /// `kTISPropertyInputSourceIsASCIICapable`), or `None` when the platform does not report it.
    pub ascii_capable: Option<bool>,
    /// Whether the active input source uses an input method editor (IME) rather than a plain
    /// keyboard layout.
    pub uses_ime: bool,
    /// Normalized IME conversion sub-mode.
    pub conversion_mode: InputConversionMode,
}

impl InputSource {
    /// Default snapshot before a platform monitor reports or on targets without a probe.
    pub const UNKNOWN: Self = Self {
        source_id: None,
        language: None,
        ascii_capable: None,
        uses_ime: false,
        conversion_mode: InputConversionMode::Unknown,
    };

    /// Creates an empty [`InputSource::UNKNOWN`] snapshot.
    #[inline]
    pub const fn new() -> Self {
        Self::UNKNOWN
    }

    /// Sets [`Self::source_id`], normalizing an empty string to `None`.
    #[inline]
    pub fn with_source_id(self, source_id: impl Into<String>) -> Self {
        self.with_source_id_inner(source_id.into())
    }

    fn with_source_id_inner(mut self, source_id: String) -> Self {
        self.source_id = (!source_id.is_empty()).then_some(source_id);
        self
    }

    /// Sets [`Self::language`], normalizing an empty string to `None`.
    #[inline]
    pub fn with_language(self, language: impl Into<String>) -> Self {
        self.with_language_inner(language.into())
    }

    fn with_language_inner(mut self, language: String) -> Self {
        self.language = (!language.is_empty()).then_some(language);
        self
    }

    /// Sets [`Self::ascii_capable`].
    #[inline]
    pub const fn with_ascii_capable(mut self, ascii_capable: bool) -> Self {
        self.ascii_capable = Some(ascii_capable);
        self
    }

    /// Sets [`Self::uses_ime`].
    #[inline]
    pub const fn with_uses_ime(mut self, uses_ime: bool) -> Self {
        self.uses_ime = uses_ime;
        self
    }

    /// Sets [`Self::conversion_mode`].
    #[inline]
    pub const fn with_conversion_mode(mut self, conversion_mode: InputConversionMode) -> Self {
        self.conversion_mode = conversion_mode;
        self
    }

    /// Returns a canonical copy of `self` with empty `source_id` and `language` strings cleared
    /// to `None`.
    pub fn sanitized(mut self) -> Self {
        if self.source_id.as_deref().is_some_and(str::is_empty) {
            self.source_id = None;
        }
        if self.language.as_deref().is_some_and(str::is_empty) {
            self.language = None;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{InputConversionMode, InputSource};

    #[test]
    fn default_and_builders_normalize_empty_strings() {
        assert_eq!(InputSource::default(), InputSource::UNKNOWN);
        assert_eq!(InputSource::new(), InputSource::UNKNOWN);

        let empty = InputSource::new().with_source_id("").with_language("");
        assert_eq!(empty, InputSource::UNKNOWN);

        let mut dirty = InputSource::new();
        dirty.source_id = Some(String::new());
        dirty.language = Some(String::new());
        assert_eq!(dirty.sanitized(), InputSource::UNKNOWN);

        let src = InputSource::new()
            .with_source_id("0x08040804")
            .with_language("zh-CN")
            .with_ascii_capable(false)
            .with_uses_ime(true)
            .with_conversion_mode(InputConversionMode::Native);
        assert_eq!(src.source_id.as_deref(), Some("0x08040804"));
        assert_eq!(src.language.as_deref(), Some("zh-CN"));
        assert_eq!(src.ascii_capable, Some(false));
        assert!(src.uses_ime);
        assert_eq!(src.conversion_mode, InputConversionMode::Native);
    }
}
