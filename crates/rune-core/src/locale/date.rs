//! Locale-derived short numeric date formatting and parsing ([`DateOrder`], [`DateSep`],
//! [`DateFieldFormat`]).

use core::fmt;

use super::tag::{is_bidi_mark, likely_region, lower2, parse_tag, upper2};

/// Segment order for date fields and date-time controls.
///
/// Defaults to [`DateOrder::Ymd`] (`YYYY-MM-DD`) to avoid `MM/DD` vs `DD/MM` ambiguity; call
/// [`DateOrder::from_locale`] to pick a locale-appropriate order from a BCP 47 tag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DateOrder {
    /// ISO order: `YYYY-MM-DD`.
    #[default]
    Ymd,
    /// Month-day-year order: `MM/DD/YYYY`.
    Mdy,
    /// Day-month-year order: `DD/MM/YYYY`.
    Dmy,
}

impl DateOrder {
    /// Chooses a conventional date segment order from a BCP 47 or POSIX locale tag via
    /// [`DateFieldFormat::from_locale`]. Unrecognized or empty tags fall back to [`DateOrder::Ymd`].
    pub fn from_locale(locale: &str) -> DateOrder {
        DateFieldFormat::from_locale(locale).order()
    }

    /// The default visual separator placed between date segments for this order.
    pub const fn separator(self) -> &'static str {
        match self {
            DateOrder::Ymd => "-",
            DateOrder::Mdy | DateOrder::Dmy => "/",
        }
    }
}

/// Zero-allocation inline UTF-8 separator literal (up to 15 bytes) stored inside
/// [`DateFieldFormat`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DateSep {
    bytes: [u8; 15],
    len: u8,
}

impl DateSep {
    /// Maximum UTF-8 byte length stored inline.
    pub const MAX_LEN: usize = 15;
    /// Empty separator (`""`).
    pub const EMPTY: Self = Self { bytes: [0; Self::MAX_LEN], len: 0 };

    /// Copies up to [`Self::MAX_LEN`] bytes of `s`, truncating cleanly on a UTF-8 character
    /// boundary when longer.
    pub const fn new(s: &str) -> Self {
        let src = s.as_bytes();
        let mut len = if src.len() > Self::MAX_LEN { Self::MAX_LEN } else { src.len() };
        while len > 0 && len < src.len() && (src[len] & 0xC0) == 0x80 {
            len -= 1;
        }
        let mut bytes = [0u8; Self::MAX_LEN];
        let mut i = 0;
        while i < len {
            bytes[i] = src[i];
            i += 1;
        }
        Self { bytes, len: len as u8 }
    }

    /// Borrowed UTF-8 slice of this separator.
    pub const fn as_str(&self) -> &str {
        match core::str::from_utf8(self.bytes.split_at(self.len as usize).0) {
            Ok(s) => s,
            Err(_) => "",
        }
    }

    /// Length in UTF-8 bytes.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether this separator is empty.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a `'static` string slice when this separator matches a standard built-in literal
    /// (for backwards-compatible `Fn(&'static str)` separator renderers).
    pub fn as_static_str(&self) -> Option<&'static str> {
        match self.as_str() {
            "" => Some(""),
            "-" => Some("-"),
            "/" => Some("/"),
            "." => Some("."),
            ". " => Some(". "),
            " " => Some(" "),
            "," => Some(","),
            ", " => Some(", "),
            "年" => Some("年"),
            "月" => Some("月"),
            "日" => Some("日"),
            _ => None,
        }
    }
}

impl Default for DateSep {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl AsRef<str> for DateSep {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for DateSep {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl fmt::Display for DateSep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for DateSep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Complete short numeric date format: segment order, per-gap separators, optional trailing
/// literal (such as `"."` in Hungarian, Korean, and Croatian), and month/day zero-padding rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DateFieldFormat {
    order: DateOrder,
    separators: [DateSep; 2],
    trailing: DateSep,
    pad_month: bool,
    pad_day: bool,
}

impl Default for DateFieldFormat {
    fn default() -> Self {
        Self::iso()
    }
}

impl DateFieldFormat {
    /// ISO 8601 format (`YYYY-MM-DD`, padded, `"-"` separators, no trailing literal).
    pub const fn iso() -> Self {
        Self::custom(DateOrder::Ymd, "-", "-", "", true, true)
    }

    /// Default format for `order`: `YYYY-MM-DD` for `Ymd`, `MM/DD/YYYY` for `Mdy`, `DD/MM/YYYY`
    /// for `Dmy` (zero-padded).
    pub const fn from_order(order: DateOrder) -> Self {
        let sep = order.separator();
        Self::custom(order, sep, sep, "", true, true)
    }

    /// Constructs a fully customized [`DateFieldFormat`].
    pub const fn custom(
        order: DateOrder,
        sep0: &str,
        sep1: &str,
        trailing: &str,
        pad_month: bool,
        pad_day: bool,
    ) -> Self {
        Self {
            order,
            separators: [DateSep::new(sep0), DateSep::new(sep1)],
            trailing: DateSep::new(trailing),
            pad_month,
            pad_day,
        }
    }

    /// Sets both gap separators to `sep` and clears any trailing literal.
    pub const fn with_separator(mut self, sep: &str) -> Self {
        let s = DateSep::new(sep);
        self.separators = [s, s];
        self.trailing = DateSep::EMPTY;
        self
    }

    /// Sets both gap separators and the trailing literal explicitly.
    pub const fn with_separators(mut self, separators: [&str; 2], trailing: &str) -> Self {
        self.separators = [DateSep::new(separators[0]), DateSep::new(separators[1])];
        self.trailing = DateSep::new(trailing);
        self
    }

    /// Sets the optional trailing literal drawn after the third segment.
    pub const fn with_trailing(mut self, trailing: &str) -> Self {
        self.trailing = DateSep::new(trailing);
        self
    }

    /// Sets whether single-digit months and days are zero-padded to two digits.
    pub const fn with_padding(mut self, pad_month: bool, pad_day: bool) -> Self {
        self.pad_month = pad_month;
        self.pad_day = pad_day;
        self
    }

    /// Segment order (`Ymd`, `Mdy`, or `Dmy`).
    pub const fn order(self) -> DateOrder {
        self.order
    }

    /// Gap separator literal at `index` (`0` between first and second segment, `1` between second
    /// and third segment; returns `""` for out-of-range indices).
    pub const fn separator(&self, index: usize) -> &str {
        match index {
            0 => self.separators[0].as_str(),
            1 => self.separators[1].as_str(),
            _ => "",
        }
    }

    /// Optional trailing literal drawn after the third segment (for example `"."` in `hu-HU`).
    pub const fn trailing(&self) -> &str {
        self.trailing.as_str()
    }

    /// Whether single-digit months are zero-padded (`"03"` vs `"3"`).
    pub const fn pad_month(self) -> bool {
        self.pad_month
    }

    /// Whether single-digit days are zero-padded (`"09"` vs `"9"`).
    pub const fn pad_day(self) -> bool {
        self.pad_day
    }

    /// Derives a CLDR short numeric [`DateFieldFormat`] from a BCP 47 or POSIX locale tag,
    /// returning `None` for empty, `"C"`, `"POSIX"`, or unrecognized tags.
    pub fn try_from_locale(locale: &str) -> Option<Self> {
        let tag = parse_tag(locale)?;
        let lang = lower2(tag.lang);
        if lang == Some(*b"en") && matches!(tag.region, Some("001" | "150")) {
            // CLDR `en-001` (World) and its child `en-150` (Europe) override `en` (`M/d/y`)
            // with `dd/MM/y` instead of inheriting `en`'s likely region `US`.
            return Some(Self::custom(DateOrder::Dmy, "/", "/", "", true, true));
        }
        // Only ISO 3166-1 alpha-2 regions map directly below; 3-digit UN M.49 numeric region
        // subtags (such as `419` in `es-419` or `001` in `ar-001`) fall back to the primary
        // language's likely region instead of collapsing `try_from_locale` to `None` (ISO).
        let region = tag
            .region
            .and_then(upper2)
            .or_else(|| likely_region(tag.lang, tag.script).and_then(upper2));

        if let Some(l) = lang {
            // Language-specific overrides where language governs separator/padding within a region.
            match (&l, region.as_ref()) {
                (b"cs" | b"sk" | b"sl", _) => {
                    return Some(Self::custom(DateOrder::Dmy, ". ", ". ", "", false, false));
                }
                (b"hr", _) => return Some(Self::custom(DateOrder::Dmy, ". ", ". ", ".", true, true)),
                (b"sr" | b"bs", _) => {
                    return Some(Self::custom(DateOrder::Dmy, ". ", ". ", ".", false, false));
                }
                (b"hu", _) => return Some(Self::custom(DateOrder::Ymd, ". ", ". ", ".", true, true)),
                (b"ko", _) => {
                    return Some(Self::custom(DateOrder::Ymd, ". ", ". ", ".", false, false));
                }
                (b"fi", _) => return Some(Self::custom(DateOrder::Dmy, ".", ".", "", false, false)),
                (b"nl", Some(b"NL")) | (b"nl", None) => {
                    return Some(Self::custom(DateOrder::Dmy, "-", "-", "", false, false));
                }
                (b"de", _) => return Some(Self::custom(DateOrder::Dmy, ".", ".", "", true, true)),
                (b"sv" | b"lt" | b"mn", _) => return Some(Self::iso()),
                (b"fr", Some(b"CA")) => return Some(Self::iso()),
                (b"fr", Some(b"CH")) => {
                    return Some(Self::custom(DateOrder::Dmy, ".", ".", "", true, true));
                }
                (b"it", Some(b"CH")) => {
                    return Some(Self::custom(DateOrder::Dmy, ".", ".", "", true, true));
                }
                (b"ja", _) => return Some(Self::custom(DateOrder::Ymd, "/", "/", "", true, true)),
                (b"zh", Some(b"HK" | b"MO")) => {
                    return Some(Self::custom(DateOrder::Dmy, "/", "/", "", false, false));
                }
                (b"zh", _) => return Some(Self::custom(DateOrder::Ymd, "/", "/", "", false, false)),
                (b"eu", _) => return Some(Self::custom(DateOrder::Ymd, "/", "/", "", false, false)),
                _ => {}
            }
        }

        let reg = region?;
        Some(match &reg {
            b"US" | b"PH" | b"FM" | b"MH" | b"PW" => {
                Self::custom(DateOrder::Mdy, "/", "/", "", false, false)
            }
            b"CA" | b"SE" | b"LT" | b"MN" => Self::iso(),
            b"HU" => Self::custom(DateOrder::Ymd, ". ", ". ", ".", true, true),
            b"KR" => Self::custom(DateOrder::Ymd, ". ", ". ", ".", false, false),
            b"JP" => Self::custom(DateOrder::Ymd, "/", "/", "", true, true),
            b"CN" | b"TW" => Self::custom(DateOrder::Ymd, "/", "/", "", false, false),
            b"CZ" | b"SK" | b"SI" => Self::custom(DateOrder::Dmy, ". ", ". ", "", false, false),
            b"HR" => Self::custom(DateOrder::Dmy, ". ", ". ", ".", true, true),
            b"RS" | b"BA" => Self::custom(DateOrder::Dmy, ". ", ". ", ".", false, false),
            b"NL" => Self::custom(DateOrder::Dmy, "-", "-", "", false, false),
            b"FI" => Self::custom(DateOrder::Dmy, ".", ".", "", false, false),
            b"DE" | b"AT" | b"CH" | b"LI" | b"DK" | b"NO" | b"IS" | b"PL" | b"RU" | b"UA"
            | b"BY" | b"KZ" | b"RO" | b"BG" | b"TR" | b"EE" | b"LV" | b"AZ" | b"GE" | b"AM"
            | b"UZ" | b"MK" | b"AL" => Self::custom(DateOrder::Dmy, ".", ".", "", true, true),
            b"AU" | b"ES" | b"HK" | b"MO" => {
                Self::custom(DateOrder::Dmy, "/", "/", "", false, false)
            }
            _ => Self::custom(DateOrder::Dmy, "/", "/", "", true, true),
        })
    }

    /// Derives a CLDR short numeric [`DateFieldFormat`] from a BCP 47 or POSIX locale tag.
    ///
    /// Empty, `"C"`, `"POSIX"`, or unrecognized tags fall back to [`Self::iso`].
    pub fn from_locale(locale: &str) -> Self {
        Self::try_from_locale(locale).unwrap_or_else(Self::iso)
    }

    /// Formats a civil `(year, month, day)` triple according to this format.
    pub fn format_ymd(&self, year: i32, month: u8, day: u8) -> String {
        let mut out = String::with_capacity(20);
        match self.order {
            DateOrder::Ymd => {
                push_year(&mut out, year);
                out.push_str(self.separator(0));
                push_two_digit(&mut out, month, self.pad_month);
                out.push_str(self.separator(1));
                push_two_digit(&mut out, day, self.pad_day);
            }
            DateOrder::Mdy => {
                push_two_digit(&mut out, month, self.pad_month);
                out.push_str(self.separator(0));
                push_two_digit(&mut out, day, self.pad_day);
                out.push_str(self.separator(1));
                push_year(&mut out, year);
            }
            DateOrder::Dmy => {
                push_two_digit(&mut out, day, self.pad_day);
                out.push_str(self.separator(0));
                push_two_digit(&mut out, month, self.pad_month);
                out.push_str(self.separator(1));
                push_year(&mut out, year);
            }
        }
        out.push_str(self.trailing());
        out
    }

    /// Parses a civil `(year, month, day)` triple from `raw`, bounded to `<= 64` bytes, stripping
    /// Unicode BiDi marks, and accepting either this format's literals or ISO `YYYY-MM-DD`.
    pub fn parse_ymd(&self, raw: &str) -> Option<(i32, u8, u8)> {
        if raw.len() > 64 {
            return None;
        }
        let mut buf = [0u8; 64];
        let mut len = 0usize;
        for ch in raw.chars() {
            if is_bidi_mark(ch) {
                continue;
            }
            let mut enc = [0u8; 4];
            let s = ch.encode_utf8(&mut enc);
            if len + s.len() > buf.len() {
                return None;
            }
            buf[len..len + s.len()].copy_from_slice(s.as_bytes());
            len += s.len();
        }
        let cleaned = core::str::from_utf8(&buf[..len]).ok()?.trim();
        if cleaned.is_empty() {
            return None;
        }
        self.parse_formatted(cleaned).or_else(|| parse_iso_ymd(cleaned))
    }

    fn parse_formatted(&self, s: &str) -> Option<(i32, u8, u8)> {
        let (p0, rest) = take_digits(s)?;
        let rest = consume_sep(rest, self.separator(0))?;
        let (p1, rest) = take_digits(rest)?;
        let rest = consume_sep(rest, self.separator(1))?;
        let (p2, rest) = take_digits(rest)?;
        let rest = rest.trim();
        let trail = self.trailing().trim();
        if !rest.is_empty() && (trail.is_empty() || rest != trail) {
            return None;
        }
        let (y_s, m_s, d_s) = match self.order {
            DateOrder::Ymd => (p0, p1, p2),
            DateOrder::Mdy => (p2, p0, p1),
            DateOrder::Dmy => (p2, p1, p0),
        };
        validate_ymd_parts(y_s, m_s, d_s)
    }
}

fn push_year(out: &mut String, year: i32) {
    let y = year.clamp(0, 9999) as u32;
    out.push((b'0' + ((y / 1000) % 10) as u8) as char);
    out.push((b'0' + ((y / 100) % 10) as u8) as char);
    out.push((b'0' + ((y / 10) % 10) as u8) as char);
    out.push((b'0' + (y % 10) as u8) as char);
}

fn push_two_digit(out: &mut String, value: u8, pad: bool) {
    let v = value.min(99);
    if v >= 10 {
        out.push((b'0' + v / 10) as char);
        out.push((b'0' + v % 10) as char);
    } else {
        if pad {
            out.push('0');
        }
        out.push((b'0' + v) as char);
    }
}

fn take_digits(s: &str) -> Option<(&str, &str)> {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    (end > 0).then(|| s.split_at(end))
}

fn consume_sep<'a>(s: &'a str, sep: &str) -> Option<&'a str> {
    if sep.is_empty() {
        return Some(s);
    }
    let trimmed_sep = sep.trim();
    if trimmed_sep.is_empty() {
        let rest = s.trim_start();
        return (rest.len() < s.len()).then_some(rest);
    }
    let rest = s.trim_start().strip_prefix(trimmed_sep)?;
    Some(rest.trim_start())
}

fn parse_iso_ymd(s: &str) -> Option<(i32, u8, u8)> {
    let (y_s, rest) = s.split_once('-')?;
    let (m_s, d_s) = rest.split_once('-')?;
    validate_ymd_parts(y_s.trim(), m_s.trim(), d_s.trim())
}

fn validate_ymd_parts(y_s: &str, m_s: &str, d_s: &str) -> Option<(i32, u8, u8)> {
    if y_s.len() != 4 || !(1..=2).contains(&m_s.len()) || !(1..=2).contains(&d_s.len()) {
        return None;
    }
    if !y_s.bytes().all(|b| b.is_ascii_digit())
        || !m_s.bytes().all(|b| b.is_ascii_digit())
        || !d_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: i32 = y_s.parse().ok()?;
    let month: u8 = m_s.parse().ok()?;
    let day: u8 = d_s.parse().ok()?;
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    (1..=max_day).contains(&day).then_some((year, month, day))
}