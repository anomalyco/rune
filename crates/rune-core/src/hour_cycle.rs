//! System 12-hour vs. 24-hour time preference ([`HourCycle`]), cross-platform format-string
//! parsers, and Android's host-synced hour-cycle store.
//!
//! Shared between `rune`, `rune-headless`, `rune-i18n`, and `rune-kit` so OS preference reads
//! and time-entry controls use one canonical [`HourCycle`] type and agree on every platform's
//! format rules.

use std::sync::atomic::{AtomicU8, Ordering};

/// Clock display and entry cycle (12-hour vs. 24-hour clock).
///
/// Used by `rune::Cx::system_hour_cycle` / `rune::system_hour_cycle` for the user's OS time
/// preference and by segmented time controls (`TimeField`, `DateTimeField`, `TimeWheel`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HourCycle {
    /// 24-hour clock (`00`-`23`, no AM/PM segment).
    #[default]
    H24,
    /// 12-hour clock (`01`-`12` with an AM/PM segment).
    H12,
}

impl HourCycle {
    /// Returns `true` when this cycle uses the 24-hour clock ([`Self::H24`]).
    #[inline]
    pub const fn is_24_hour(self) -> bool {
        matches!(self, Self::H24)
    }

    /// Returns `true` when this cycle uses the 12-hour clock ([`Self::H12`]).
    #[inline]
    pub const fn is_12_hour(self) -> bool {
        matches!(self, Self::H12)
    }

    /// Converts a boolean "uses 24-hour format" flag (such as Android's
    /// `DateFormat.is24HourFormat(context)`) into [`HourCycle`].
    #[inline]
    pub const fn from_is_24_hour(is_24_hour: bool) -> Self {
        if is_24_hour { Self::H24 } else { Self::H12 }
    }
}

/// Scans a single-quoted LDML / Win32 time-format string (where `'...'` encloses literal text
/// and `''` is an escaped literal apostrophe) and returns the first unquoted hour specifier's
/// cycle.
///
/// When `allow_k` is `true` (UTS #35 / Apple `NSDateFormatter` templates), `'H'` and `'k'` map
/// to [`HourCycle::H24`] while `'h'` and `'K'` map to [`HourCycle::H12`]. When `allow_k` is
/// `false` (Windows `LOCALE_STIMEFORMAT`), `'H'` maps to [`HourCycle::H24`] and `'h'` maps to
/// [`HourCycle::H12`].
fn parse_quoted_hour_format(pattern: &str, allow_k: bool) -> Option<HourCycle> {
    let mut in_quote = false;
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if in_quote && chars.peek() == Some(&'\'') {
                // Escaped literal apostrophe (`''`) inside a quoted literal.
                chars.next();
            } else {
                in_quote = !in_quote;
            }
            continue;
        }
        if in_quote {
            continue;
        }
        match ch {
            'H' => return Some(HourCycle::H24),
            'k' if allow_k => return Some(HourCycle::H24),
            'h' => return Some(HourCycle::H12),
            'K' if allow_k => return Some(HourCycle::H12),
            _ => {}
        }
    }
    None
}

/// Parses an Apple `NSDateFormatter.dateFormatFromTemplate("j", ...)` pattern into [`HourCycle`].
///
/// Unquoted `'H'` (`0..=23`) or `'k'` (`1..=24`) yields [`HourCycle::H24`]; unquoted `'h'`
/// (`1..=12`) or `'K'` (`0..=11`) yields [`HourCycle::H12`]. Single-quoted literals (`'H' h:mm`)
/// are ignored. Returns `None` if no unquoted hour pattern character is present.
pub fn from_apple_format_template(pattern: &str) -> Option<HourCycle> {
    parse_quoted_hour_format(pattern, true)
}

/// Parses a Windows `LOCALE_STIMEFORMAT` / `LOCALE_SSHORTTIME` format string into [`HourCycle`].
///
/// Unquoted `'H'` yields [`HourCycle::H24`]; unquoted `'h'` yields [`HourCycle::H12`].
/// Single-quoted literals (`'H' h:mm tt`, `''`) are ignored. Returns `None` if no unquoted hour
/// specifier is present.
pub fn from_windows_time_format(format: &str) -> Option<HourCycle> {
    parse_quoted_hour_format(format, false)
}

/// Parses an ECMA-402 `Intl.DateTimeFormat().resolvedOptions().hourCycle` value
/// (`"h23"` / `"h24"` -> [`HourCycle::H24`], `"h11"` / `"h12"` -> [`HourCycle::H12`]).
pub fn from_intl_hour_cycle(value: &str) -> Option<HourCycle> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("h23") || trimmed.eq_ignore_ascii_case("h24") {
        Some(HourCycle::H24)
    } else if trimmed.eq_ignore_ascii_case("h11") || trimmed.eq_ignore_ascii_case("h12") {
        Some(HourCycle::H12)
    } else {
        None
    }
}

/// Converts an ECMA-402 `Intl.DateTimeFormat().resolvedOptions().hour12` boolean into
/// [`HourCycle`] (`true` -> [`HourCycle::H12`], `false` -> [`HourCycle::H24`]).
#[inline]
pub const fn from_intl_hour12(hour12: bool) -> HourCycle {
    if hour12 { HourCycle::H12 } else { HourCycle::H24 }
}

/// Parses a GNOME / XDG Settings portal `org.gnome.desktop.interface` `clock-format` value
/// (`"24h"` -> [`HourCycle::H24`], `"12h"` -> [`HourCycle::H12`]).
pub fn from_gnome_clock_format(value: &str) -> Option<HourCycle> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("24h") {
        Some(HourCycle::H24)
    } else if trimmed.eq_ignore_ascii_case("12h") {
        Some(HourCycle::H12)
    } else {
        None
    }
}

/// Extracts an explicit BCP 47 Unicode `-u-hc-*` extension hour cycle if present (for example
/// `en-US-u-hc-h23` -> [`HourCycle::H24`], `de-DE-u-hc-h12` -> [`HourCycle::H12`]).
fn unicode_hc_extension(tag: &str) -> Option<HourCycle> {
    let mut parts = tag.split(['-', '_']);
    let mut in_u = false;
    while let Some(part) = parts.next() {
        if !in_u {
            if part.eq_ignore_ascii_case("u") {
                in_u = true;
            }
            continue;
        }
        if part.len() == 1 {
            break;
        }
        if part.eq_ignore_ascii_case("hc") {
            return parts.next().and_then(from_intl_hour_cycle);
        }
    }
    None
}

/// Territories whose CLDR default preferred hour cycle is 12-hour (`h` / `h12`).
///
/// Canada (`CA`) uses 24-hour for French (`fr-CA`) and 12-hour otherwise; handled separately in
/// [`from_locale_tag`].
const H12_REGIONS: &[&str] = &[
    "AU", "BD", "BZ", "CO", "CY", "DM", "EG", "FM", "GD", "GH", "GU", "GY", "HN", "IN", "JM",
    "JO", "KH", "KI", "KN", "KY", "LB", "LC", "LR", "MH", "MO", "MP", "MW", "MY", "NI", "NZ",
    "OM", "PA", "PG", "PH", "PK", "PR", "PW", "SA", "SB", "SD", "SG", "SL", "SO", "SV", "SY",
    "TC", "TT", "UM", "US", "VC", "VG", "VI", "WS", "YE",
];

/// Derives the CLDR default [`HourCycle`] from a BCP 47 or POSIX locale tag (such as
/// `"en_US.UTF-8"`, `"fr-CA"`, `"de_DE@euro"`, or `"en-US-u-hc-h23"`).
///
/// Honors an explicit `-u-hc-*` extension when present; returns `None` for empty, `"C"`, or
/// `"POSIX"` locales so callers can fall back cleanly.
pub fn from_locale_tag(raw: &str) -> Option<HourCycle> {
    let head = raw.split(['.', '@']).next().unwrap_or("").trim();
    if head.is_empty() || head.eq_ignore_ascii_case("C") || head.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    if let Some(ext) = unicode_hc_extension(head) {
        return Some(ext);
    }
    let mut parts = head.split(['-', '_']);
    let lang = parts.next()?;
    let mut region: Option<&str> = None;
    for part in parts {
        if part.len() == 1 {
            // Stop at BCP 47 singleton extensions (`-u-`, `-t-`, `-x-`).
            break;
        }
        if part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            region = Some(part);
            break;
        }
    }
    let Some(region) = region else {
        return Some(HourCycle::H24);
    };
    if region.eq_ignore_ascii_case("CA") {
        return Some(if lang.eq_ignore_ascii_case("fr") { HourCycle::H24 } else { HourCycle::H12 });
    }
    if H12_REGIONS.iter().any(|r| r.eq_ignore_ascii_case(region)) {
        Some(HourCycle::H12)
    } else {
        Some(HourCycle::H24)
    }
}

/// Resolves the [`HourCycle`] implied by POSIX time locale variables (`LC_ALL`, `LC_TIME`,
/// `LANG`) in POSIX precedence order, returning `None` when none specifies a non-`C`/`POSIX`
/// locale.
pub fn from_posix_env(var: impl Fn(&str) -> Option<String>) -> Option<HourCycle> {
    from_posix_env_dyn(&var)
}

fn from_posix_env_dyn(var: &dyn Fn(&str) -> Option<String>) -> Option<HourCycle> {
    for name in ["LC_ALL", "LC_TIME", "LANG"] {
        let Some(raw) = var(name) else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        // In POSIX, an explicit `LC_ALL=C` or `LC_TIME=POSIX` overrides lower-precedence vars.
        let head = trimmed.split(['.', '@']).next().unwrap_or("").trim();
        if head.eq_ignore_ascii_case("C") || head.eq_ignore_ascii_case("POSIX") {
            return None;
        }
        if let Some(cycle) = from_locale_tag(trimmed) {
            return Some(cycle);
        }
    }
    None
}

const ANDROID_UNSET: u8 = 0;
const ANDROID_H12: u8 = 1;
const ANDROID_H24: u8 = 2;

static ANDROID_HOUR_CYCLE: AtomicU8 = AtomicU8::new(ANDROID_UNSET);

/// Stores Android's live 12/24-hour preference in the process-wide atomic store shared across
/// `rune` and `rune-i18n`, returning the stored [`HourCycle`].
#[inline]
pub fn set_android_hour_cycle(cycle: HourCycle) -> HourCycle {
    let encoded = match cycle {
        HourCycle::H12 => ANDROID_H12,
        HourCycle::H24 => ANDROID_H24,
    };
    ANDROID_HOUR_CYCLE.store(encoded, Ordering::Release);
    cycle
}

/// Stores Android's `DateFormat.is24HourFormat(context)` boolean in the process-wide store,
/// returning the resolved [`HourCycle`].
#[inline]
pub fn set_android_is_24_hour(is_24_hour: bool) -> HourCycle {
    set_android_hour_cycle(HourCycle::from_is_24_hour(is_24_hour))
}

/// Snapshot of the latest Android 12/24-hour preference pushed by `RuneView`, or `None` before
/// the first JNI sync.
#[inline]
pub fn android_hour_cycle() -> Option<HourCycle> {
    match ANDROID_HOUR_CYCLE.load(Ordering::Acquire) {
        ANDROID_H12 => Some(HourCycle::H12),
        ANDROID_H24 => Some(HourCycle::H24),
        _ => None,
    }
}

/// Clears the process-wide Android hour-cycle store back to `None` (for tests).
#[inline]
pub fn clear_android_hour_cycle() {
    ANDROID_HOUR_CYCLE.store(ANDROID_UNSET, Ordering::Release);
}

#[cfg(test)]
#[path = "hour_cycle_tests.rs"]
mod tests;
