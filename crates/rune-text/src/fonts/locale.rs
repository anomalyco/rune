//! First-party ISO 15924 script tags, stack-inline BCP-47 language tags, script/locale fallback
//! keys, generic family identifiers, and CSS font matching attributes & synthesis.

use std::fmt;
use std::str::FromStr;

/// Four-byte ISO 15924 script tag (for example `*b"Latn"`, `*b"Hani"`, `*b"Arab"`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::Script {
        parley::fontique::Script::from_bytes(self.0)
    }
}

impl fmt::Debug for Script {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_str() {
            Some(s) => write!(f, "Script({s:?})"),
            None => write!(f, "Script({:?})", self.0),
        }
    }
}

impl From<[u8; 4]> for Script {
    #[inline]
    fn from(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }
}

impl From<parley::fontique::Script> for Script {
    #[inline]
    fn from(script: parley::fontique::Script) -> Self {
        Self(script.to_bytes())
    }
}

impl From<Script> for parley::fontique::Script {
    #[inline]
    fn from(script: Script) -> Self {
        script.into_fontique()
    }
}

/// Error returned when parsing a BCP-47 language tag into [`Language`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseLanguageError {
    InvalidLanguage,
    InvalidScript,
    InvalidRegion,
    InvalidSubtag,
}

impl fmt::Display for ParseLanguageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLanguage => "invalid BCP-47 primary language subtag",
            Self::InvalidScript => "invalid BCP-47 script subtag",
            Self::InvalidRegion => "invalid BCP-47 region subtag",
            Self::InvalidSubtag => "invalid BCP-47 trailing subtag",
        })
    }
}

impl std::error::Error for ParseLanguageError {}

/// Stack-inline 12-byte canonical BCP-47 `language[-Script][-REGION]` tag.
///
/// Unused trailing bytes are NUL (`0`), allowing the full 12-byte maximum canonical form
/// (`"yue-Hant-419"`) to fit in exactly 12 bytes with `Copy`, `Eq`, and `Hash`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Language([u8; 12]);

const _: () = assert!(std::mem::size_of::<Language>() == 12);

impl Language {
    pub const UND: Self = Self(*b"und\0\0\0\0\0\0\0\0\0");

    #[inline]
    pub fn parse(s: &str) -> Result<Self, ParseLanguageError> {
        s.parse()
    }

    #[inline]
    fn len(&self) -> usize {
        self.0.iter().position(|&b| b == 0).unwrap_or(12)
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0[..self.len()]).expect("Language bytes are canonical ASCII")
    }

    #[inline]
    pub fn language(&self) -> &str {
        let s = self.as_str();
        s.split_once('-').map_or(s, |(lang, _)| lang)
    }

    pub fn script(&self) -> Option<&str> {
        let (_, rest) = self.as_str().split_once('-')?;
        let part = rest.split_once('-').map_or(rest, |(p, _)| p);
        (part.len() == 4).then_some(part)
    }

    pub fn region(&self) -> Option<&str> {
        let (_, rest) = self.as_str().split_once('-')?;
        match rest.split_once('-') {
            Some((_, reg)) => Some(reg),
            None if rest.len() == 2 || rest.len() == 3 => Some(rest),
            None => None,
        }
    }

    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::Language {
        parley::fontique::Language::parse(self.as_str())
            .expect("canonical Language always parses into fontique::Language")
    }
}

impl FromStr for Language {
    type Err = ParseLanguageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(ParseLanguageError::InvalidLanguage);
        }
        let mut parts = s.split(['-', '_']);
        let lang = parts.next().ok_or(ParseLanguageError::InvalidLanguage)?;
        if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(ParseLanguageError::InvalidLanguage);
        }
        let mut buf = [0u8; 12];
        let mut len = 0usize;
        for &b in lang.as_bytes() {
            buf[len] = b.to_ascii_lowercase();
            len += 1;
        }
        let mut has_script = false;
        let mut has_region = false;
        let mut trailing_only = false;
        for part in parts {
            if part.is_empty() || part.len() > 8 || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(ParseLanguageError::InvalidSubtag);
            }
            let b = part.as_bytes();
            if !trailing_only {
                if !has_script && !has_region && b.len() == 4 && b.iter().all(|c| c.is_ascii_alphabetic()) {
                    buf[len] = b'-';
                    len += 1;
                    buf[len] = b[0].to_ascii_uppercase();
                    len += 1;
                    for &c in &b[1..] {
                        buf[len] = c.to_ascii_lowercase();
                        len += 1;
                    }
                    has_script = true;
                    continue;
                }
                let is_region_alpha = b.len() == 2 && b.iter().all(|c| c.is_ascii_alphabetic());
                let is_region_num = b.len() == 3 && b.iter().all(|c| c.is_ascii_digit());
                if !has_region && (is_region_alpha || is_region_num) {
                    buf[len] = b'-';
                    len += 1;
                    for &c in b {
                        buf[len] = c.to_ascii_uppercase();
                        len += 1;
                    }
                    has_region = true;
                    continue;
                }
                // Reject 3-letter extlang subtags right after language (matches parlance).
                if !has_script && !has_region && b.len() == 3 && b.iter().all(|c| c.is_ascii_alphabetic()) {
                    return Err(ParseLanguageError::InvalidRegion);
                }
                trailing_only = true;
            }
        }
        Ok(Self(buf))
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Language({:?})", self.as_str())
    }
}

impl From<parley::fontique::Language> for Language {
    fn from(lang: parley::fontique::Language) -> Self {
        Self::parse(lang.as_str()).unwrap_or(Self::UND)
    }
}

impl From<Language> for parley::fontique::Language {
    #[inline]
    fn from(lang: Language) -> Self {
        lang.into_fontique()
    }
}

/// Canonical `(script, locale)` fallback selector matching `fontique::FallbackKey` semantics.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FallbackKey {
    script: Script,
    locale: Option<Language>,
    is_default: bool,
    is_tracked: bool,
}

impl FallbackKey {
    pub fn new(script: impl Into<Script>, locale: Option<&Language>) -> Self {
        let script = script.into();
        let (locale, is_default, is_tracked) = match canonical_locale(script, locale) {
            Some((is_default, loc)) => (loc, is_default, true),
            None => (None, true, false),
        };
        Self { script, locale, is_default, is_tracked }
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
        self.is_default
    }

    #[inline]
    pub const fn is_tracked(&self) -> bool {
        self.is_tracked
    }

    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::FallbackKey {
        let lang = self.locale.map(Language::into_fontique);
        parley::fontique::FallbackKey::new(self.script.into_fontique(), lang.as_ref())
    }
}

impl From<Script> for FallbackKey {
    #[inline]
    fn from(script: Script) -> Self {
        Self::new(script, None)
    }
}

fn canonical_locale(script: Script, locale: Option<&Language>) -> Option<(bool, Option<Language>)> {
    let Some(locale) = locale else {
        return Some((true, None));
    };
    let lang = locale.language();
    let region = locale.region().unwrap_or_default();
    let (is_default, token) = match &script.to_bytes() {
        b"Arab" => match (lang, region) {
            ("ar", "") => (true, "ar"),
            ("ar", "IR") => (false, "ar-IR"),
            ("fa", "") => (false, "fa"),
            ("ks", "") => (false, "ks"),
            ("ku", "IQ") => (false, "ku-IQ"),
            ("ku", "IR") => (false, "ku-IR"),
            ("la", "") => (false, "la"),
            ("ota", "") => (false, "ota"),
            ("pa", "PK") => (false, "pa-PK"),
            ("ps", "AF") => (false, "ps-AF"),
            ("ps", "PK") => (false, "ps-PK"),
            ("sd", "") => (false, "sd"),
            ("ug", "") => (false, "ug"),
            ("ur", "") => (false, "ur"),
            _ => return None,
        },
        b"Beng" => match (lang, region) {
            ("bn", "") => (true, "bn"),
            ("as", "") => (false, "as"),
            ("mni", "") => (false, "mni"),
            _ => return None,
        },
        b"Deva" => match (lang, region) {
            ("hi", "") => (true, "hi"),
            ("bh", "") => (false, "bh"),
            ("bho", "") => (false, "bho"),
            ("brx", "") => (false, "brx"),
            ("doi", "") => (false, "doi"),
            ("hne", "") => (false, "hne"),
            ("kok", "") => (false, "kok"),
            ("mai", "") => (false, "mai"),
            ("mr", "") => (false, "mr"),
            ("bne", "") => (false, "bne"),
            ("sa", "") => (false, "sa"),
            ("sat", "") => (false, "sat"),
            _ => return None,
        },
        b"Ethi" => match (lang, region) {
            ("gez", "") => (true, "gez"),
            ("am", "") => (false, "am"),
            ("byn", "") => (false, "byn"),
            ("sid", "") => (false, "sid"),
            ("ti", "ER") => (false, "ti-ER"),
            ("ti", "ET") => (false, "ti-ET"),
            ("tig", "") => (false, "tig"),
            ("wal", "") => (false, "wal"),
            _ => return None,
        },
        b"Hani" => match lang {
            "ja" => (false, "ja"),
            "ko" => (false, "ko"),
            "zh" => match region {
                "HK" => (false, "zh-HK"),
                "TW" => (false, "zh-TW"),
                "MO" => (false, "zh-MO"),
                "SG" => (false, "zh-SG"),
                _ => {
                    if locale.script() == Some("Hant") {
                        (false, "zh-TW")
                    } else {
                        (true, "zh-CN")
                    }
                }
            },
            _ => return None,
        },
        b"Hebr" => match (lang, region) {
            ("he", "") => (true, "he"),
            ("yi", "") => (false, "yi"),
            _ => return None,
        },
        b"Tibt" => match (lang, region) {
            ("bo", "") => (true, "bo"),
            ("dz", "") => (false, "dz"),
            _ => return None,
        },
        _ => return None,
    };
    Some((is_default, Some(Language::parse(token).expect("valid canonical locale"))))
}

/// CSS generic font family categories.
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

    #[inline]
    pub(crate) const fn into_fontique(self) -> parley::fontique::GenericFamily {
        match self {
            Self::Serif => parley::fontique::GenericFamily::Serif,
            Self::SansSerif => parley::fontique::GenericFamily::SansSerif,
            Self::Monospace => parley::fontique::GenericFamily::Monospace,
            Self::Cursive => parley::fontique::GenericFamily::Cursive,
            Self::Fantasy => parley::fontique::GenericFamily::Fantasy,
            Self::SystemUi => parley::fontique::GenericFamily::SystemUi,
            Self::UiSerif => parley::fontique::GenericFamily::UiSerif,
            Self::UiSansSerif => parley::fontique::GenericFamily::UiSansSerif,
            Self::UiMonospace => parley::fontique::GenericFamily::UiMonospace,
            Self::UiRounded => parley::fontique::GenericFamily::UiRounded,
            Self::Emoji => parley::fontique::GenericFamily::Emoji,
            Self::Math => parley::fontique::GenericFamily::Math,
            Self::FangSong => parley::fontique::GenericFamily::FangSong,
        }
    }
}

impl From<parley::fontique::GenericFamily> for GenericFamily {
    #[inline]
    fn from(g: parley::fontique::GenericFamily) -> Self {
        match g {
            parley::fontique::GenericFamily::Serif => Self::Serif,
            parley::fontique::GenericFamily::SansSerif => Self::SansSerif,
            parley::fontique::GenericFamily::Monospace => Self::Monospace,
            parley::fontique::GenericFamily::Cursive => Self::Cursive,
            parley::fontique::GenericFamily::Fantasy => Self::Fantasy,
            parley::fontique::GenericFamily::SystemUi => Self::SystemUi,
            parley::fontique::GenericFamily::UiSerif => Self::UiSerif,
            parley::fontique::GenericFamily::UiSansSerif => Self::UiSansSerif,
            parley::fontique::GenericFamily::UiMonospace => Self::UiMonospace,
            parley::fontique::GenericFamily::UiRounded => Self::UiRounded,
            parley::fontique::GenericFamily::Emoji => Self::Emoji,
            parley::fontique::GenericFamily::Math => Self::Math,
            parley::fontique::GenericFamily::FangSong => Self::FangSong,
        }
    }
}

/// Visual weight of a font face (`1.0..=1000.0`, default `400.0`).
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

    #[inline]
    pub(crate) const fn into_fontique(self) -> parley::fontique::FontWeight {
        parley::fontique::FontWeight::new(self.0)
    }
}

impl Default for FontWeight {
    #[inline]
    fn default() -> Self {
        Self::NORMAL
    }
}

impl From<parley::fontique::FontWeight> for FontWeight {
    #[inline]
    fn from(w: parley::fontique::FontWeight) -> Self {
        Self(w.value())
    }
}

/// Visual width (stretch) of a font face as a ratio (`1.0` = `100%` normal).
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

    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::FontWidth {
        parley::fontique::FontWidth::from_ratio(self.0)
    }
}

impl Default for FontWidth {
    #[inline]
    fn default() -> Self {
        Self::NORMAL
    }
}

impl From<parley::fontique::FontWidth> for FontWidth {
    #[inline]
    fn from(w: parley::fontique::FontWidth) -> Self {
        Self(w.ratio())
    }
}

/// Visual slant style of a font face.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique(Option<f32>),
}

impl FontStyle {
    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::FontStyle {
        match self {
            Self::Normal => parley::fontique::FontStyle::Normal,
            Self::Italic => parley::fontique::FontStyle::Italic,
            Self::Oblique(angle) => parley::fontique::FontStyle::Oblique(angle),
        }
    }
}

impl From<parley::fontique::FontStyle> for FontStyle {
    #[inline]
    fn from(s: parley::fontique::FontStyle) -> Self {
        match s {
            parley::fontique::FontStyle::Normal => Self::Normal,
            parley::fontique::FontStyle::Italic => Self::Italic,
            parley::fontique::FontStyle::Oblique(angle) => Self::Oblique(angle),
        }
    }
}

/// Synthesized variation coordinates and faux bold/oblique flags produced during face matching.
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
        &self.vars[..usize::from(self.len).min(3)]
    }

    #[inline]
    pub const fn embolden(&self) -> bool {
        self.embolden
    }

    #[inline]
    pub const fn skew(&self) -> Option<f32> {
        if self.skew != 0 { Some(self.skew as f32) } else { None }
    }

    #[allow(dead_code)]
    pub(crate) fn from_fontique(s: parley::fontique::Synthesis) -> Self {
        let mut out = Self {
            vars: [([0; 4], 0.0); 3],
            len: 0,
            embolden: s.embolden(),
            skew: s.skew().map_or(0, |d| d.round().clamp(-90.0, 90.0) as i8),
        };
        for &(tag, val) in s.variation_settings().iter().take(3) {
            out.vars[usize::from(out.len)] = (tag.to_be_bytes(), val);
            out.len += 1;
        }
        out
    }
}

/// Requested font matching attributes (`width`, `style`, `weight`).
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

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::Attributes {
        parley::fontique::Attributes::new(
            self.width.into_fontique(),
            self.style.into_fontique(),
            self.weight.into_fontique(),
        )
    }
}

impl From<parley::fontique::Attributes> for Attributes {
    #[inline]
    fn from(a: parley::fontique::Attributes) -> Self {
        Self {
            width: a.width.into(),
            style: a.style.into(),
            weight: a.weight.into(),
        }
    }
}