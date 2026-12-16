//! Script, BCP-47 language tag, generic family, and font attribute value types.

use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Script(pub [u8; 4]);

impl Script {
    #[inline]
    pub const fn from_bytes(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }

    #[inline]
    pub const fn to_bytes(self) -> [u8; 4] {
        self.0
    }

    #[inline]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }
}

impl fmt::Debug for Script {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Script").field(&self.as_str().unwrap_or("????")).finish()
    }
}

impl From<[u8; 4]> for Script {
    #[inline]
    fn from(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseLanguageError {
    InvalidLanguage,
    InvalidScript,
    InvalidRegion,
    InvalidSubtag,
}

impl fmt::Display for ParseLanguageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidLanguage => "invalid language subtag",
            Self::InvalidScript => "invalid script subtag",
            Self::InvalidRegion => "invalid region subtag",
            Self::InvalidSubtag => "invalid language tag subtag",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ParseLanguageError {}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Language([u8; 12]);

impl Language {
    pub const UND: Self = Self(*b"und\0\0\0\0\0\0\0\0\0");

    pub fn parse(s: &str) -> Result<Self, ParseLanguageError> {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.len() > 12 || !trimmed.is_ascii() {
            return Err(ParseLanguageError::InvalidLanguage);
        }
        let mut buf = [0u8; 12];
        for (i, b) in trimmed.bytes().enumerate() {
            buf[i] = if b == b'_' { b'-' } else { b.to_ascii_lowercase() };
        }
        Ok(Self(buf))
    }

    pub fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(self.0.len());
        std::str::from_utf8(&self.0[..len]).unwrap_or("und")
    }

    pub fn language(&self) -> &str {
        self.as_str().split('-').next().unwrap_or("und")
    }

    pub fn script(&self) -> Option<&str> {
        self.as_str().split('-').skip(1).find(|p| p.len() == 4)
    }

    pub fn region(&self) -> Option<&str> {
        self.as_str().split('-').skip(1).find(|p| p.len() == 2 || p.len() == 3)
    }
}

impl FromStr for Language {
    type Err = ParseLanguageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct FallbackKey {
    script: Script,
    locale: Option<Language>,
}

impl FallbackKey {
    #[inline]
    pub fn new(script: impl Into<Script>, locale: Option<&Language>) -> Self {
        Self { script: script.into(), locale: locale.copied() }
    }

    #[inline]
    pub const fn script(&self) -> Script {
        self.script
    }

    #[inline]
    pub const fn locale(&self) -> Option<Language> {
        self.locale
    }

    #[inline]
    pub fn locale_str(&self) -> Option<&str> {
        self.locale.as_ref().map(Language::as_str)
    }

    #[inline]
    pub const fn is_default(&self) -> bool {
        self.locale.is_none()
    }

    #[inline]
    pub const fn is_tracked(&self) -> bool {
        self.locale.is_some()
    }
}

impl From<Script> for FallbackKey {
    #[inline]
    fn from(script: Script) -> Self {
        Self { script, locale: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum GenericFamily {
    Serif = 0,
    SansSerif = 1,
    Monospace = 2,
    Cursive = 3,
    Fantasy = 4,
    SystemUi = 5,
    UiSerif = 6,
    UiSansSerif = 7,
    UiMonospace = 8,
    UiRounded = 9,
    Emoji = 10,
    Math = 11,
    FangSong = 12,
}

impl GenericFamily {
    pub const COUNT: usize = 13;

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FontWeight(f32);

impl FontWeight {
    pub const NORMAL: Self = Self(400.0);
    pub const BOLD: Self = Self(700.0);

    #[inline]
    pub const fn new(value: f32) -> Self {
        Self(value)
    }

    #[inline]
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for FontWeight {
    #[inline]
    fn default() -> Self {
        Self::NORMAL
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FontWidth(f32);

impl FontWidth {
    pub const NORMAL: Self = Self(1.0);

    #[inline]
    pub const fn from_ratio(ratio: f32) -> Self {
        Self(ratio)
    }

    #[inline]
    pub const fn ratio(self) -> f32 {
        self.0
    }

    #[inline]
    pub const fn percentage(self) -> f32 {
        self.0 * 100.0
    }
}

impl Default for FontWidth {
    #[inline]
    fn default() -> Self {
        Self::NORMAL
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique(Option<f32>),
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Synthesis {
    pub vars: [([u8; 4], f32); 3],
    pub len: u8,
    pub embolden: bool,
    pub skew: i8,
}

impl Synthesis {
    #[inline]
    pub fn variation_settings(&self) -> &[([u8; 4], f32)] {
        &self.vars[..usize::from(self.len).min(self.vars.len())]
    }

    #[inline]
    pub const fn embolden(&self) -> bool {
        self.embolden
    }

    #[inline]
    pub const fn skew(&self) -> Option<f32> {
        if self.skew == 0 { None } else { Some(self.skew as f32) }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Attributes {
    pub width: FontWidth,
    pub style: FontStyle,
    pub weight: FontWeight,
}

impl Attributes {
    #[inline]
    pub const fn new(width: FontWidth, style: FontStyle, weight: FontWeight) -> Self {
        Self { width, style, weight }
    }
}
