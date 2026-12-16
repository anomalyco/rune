//! Compact first-party CLDR backend for native and non-browser targets (`0 B` on browser
//! `wasm32-unknown-unknown`, which delegates to the host browser's `Intl.*` APIs).
//!
//! Replaces `icu_decimal`, `icu_list`, `icu_locale`, `icu_plurals`, `icu_provider`,
//! `fixed_decimal`, `writeable`, `ryu`, and `regex-automata` with compact static CLDR tables.

#![forbid(unsafe_code)]

mod lang_subtags;
mod likely;
mod lists;
mod numbers;
mod plurals;

use core::cmp::Ordering;
use core::fmt;

use rune_core::DecimalSymbols;

use crate::{Decimal, PluralCategory};

/// Null-padded lowercase ASCII BCP 47 primary language subtag (2..=3 or 5..=8 bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lang([u8; 8]);

impl Lang {
    pub(crate) const UND: Self = Self(*b"und\0\0\0\0\0");

    pub(super) const fn from_short(b: [u8; 3]) -> Self {
        Self([b[0], b[1], b[2], 0, 0, 0, 0, 0])
    }

    fn from_ascii_lower(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        if bytes.len() > 8 {
            return None;
        }
        let mut out = [0u8; 8];
        for (dst, &src) in out.iter_mut().zip(bytes) {
            *dst = src.to_ascii_lowercase();
        }
        Some(Self(out))
    }

    pub(crate) fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(8);
        core::str::from_utf8(&self.0[..len]).unwrap_or("und")
    }
}

/// Titlecase ASCII ISO 15924 script subtag (4 bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Script(pub(super) [u8; 4]);

impl Script {
    const fn from_bytes(b: [u8; 4]) -> Self {
        Self(b)
    }

    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0).unwrap_or("")
    }
}

/// Null-padded uppercase ASCII ISO 3166-1 alpha-2 or UN M.49 numeric-3 region subtag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Region([u8; 3]);

impl Region {
    pub(super) const fn from_bytes(b: [u8; 3]) -> Self {
        Self(b)
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        let len = if self.0[2] == 0 { 2 } else { 3 };
        &self.0[..len]
    }

    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

/// Null-padded lowercase ASCII `-u-nu-*` numbering system subtag (3..=8 bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
struct NumSys([u8; 8]);

impl NumSys {
    fn from_ascii_lower(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        if !(3..=8).contains(&bytes.len()) {
            return None;
        }
        let mut out = [0u8; 8];
        for (dst, &src) in out.iter_mut().zip(bytes) {
            *dst = src.to_ascii_lowercase();
        }
        Some(Self(out))
    }

    fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(8);
        core::str::from_utf8(&self.0[..len]).unwrap_or("")
    }
}

/// Parsed BCP 47 language identifier plus optional `-u-nu-*` numbering-system preference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocaleId {
    language: Lang,
    script: Option<Script>,
    region: Option<Region>,
    numsys: Option<NumSys>,
}

impl LocaleId {
    pub(crate) const UND: Self = Self {
        language: Lang::UND,
        script: None,
        region: None,
        numsys: None,
    };

    /// Parses a BCP 47 tag (`-` separators only), falling back to `und` when invalid.
    pub(crate) fn parse_or_und(tag: &str) -> Self {
        parse_bcp47(tag).map_or(Self::UND, |(id, _)| id)
    }

    pub(super) fn numsys(&self) -> Option<&str> {
        self.numsys.as_ref().map(NumSys::as_str)
    }

    /// Visits this locale's CLDR language-priority fallback chain (ending with `und`),
    /// stripping the implied script first and honoring explicit CLDR `parentLocales`.
    pub(super) fn for_each_fallback(&self, mut visit: impl FnMut(&str)) {
        let mut lang = self.language;
        let mut script = self.script;
        let mut region = self.region;

        let default_script = region
            .and_then(|r| likely::get_lr(&lang, r))
            .or_else(|| likely::get_l(&lang).map(|(s, _)| s));
        if script == default_script {
            script = None;
        }
        let max_script = script.or(default_script);

        for _ in 0..16 {
            emit_tag(&lang, script, region, &mut visit);
            if lang.as_str() == "und" && script.is_none() && region.is_none() {
                break;
            }
            if let Some((pl, ps, pr)) = parent_override(&lang, script, region) {
                lang = pl;
                script = ps;
                region = pr;
                continue;
            }
            if region.is_some() {
                let lang_default = likely::get_l(&lang).map(|(s, _)| s);
                script = if lang_default != max_script { max_script } else { None };
                region = None;
                continue;
            }
            lang = Lang::UND;
            script = None;
        }
    }

    /// Visits this locale's language-first CLDR plural fallback chain.
    ///
    /// CLDR plural rules are keyed by base language (with only regional/script exceptions such as
    /// `pt-PT` and `kok-Latn`), so non-default scripts such as `sr-Latn` or `sr-ME` fall back to
    /// their base language (`sr`) instead of jumping straight to `und`.
    pub(super) fn for_each_plural_fallback(&self, mut visit: impl FnMut(&str)) {
        let lang = self.language;
        let mut script = self.script;
        let mut region = self.region;

        let default_script = region
            .and_then(|r| likely::get_lr(&lang, r))
            .or_else(|| likely::get_l(&lang).map(|(s, _)| s));
        if script == default_script {
            script = None;
        }
        let max_script = script.or(default_script);

        for _ in 0..8 {
            emit_tag(&lang, script, region, &mut visit);
            if let Some((pl, ps, pr)) = parent_override(&lang, script, region)
                && pl == lang
            {
                script = ps;
                region = pr;
                continue;
            }
            if region.is_some() {
                let lang_default = likely::get_l(&lang).map(|(s, _)| s);
                script = if lang_default != max_script { max_script } else { None };
                region = None;
                continue;
            }
            if script.is_some() {
                script = None;
                continue;
            }
            break;
        }

        if let Some((pl, ps, pr)) = parent_override(&lang, None, None) {
            Self { language: pl, script: ps, region: pr, numsys: None }.for_each_fallback(visit);
        } else if lang.as_str() != "und" {
            visit("und");
        }
    }
}

fn emit_tag(lang: &Lang, script: Option<Script>, region: Option<Region>, visit: &mut impl FnMut(&str)) {
    let mut buf = [0u8; 20];
    let mut pos = 0usize;
    let lb = lang.as_str().as_bytes();
    buf[pos..pos + lb.len()].copy_from_slice(lb);
    pos += lb.len();
    if let Some(s) = script {
        buf[pos] = b'-';
        pos += 1;
        buf[pos..pos + 4].copy_from_slice(&s.0);
        pos += 4;
    }
    if let Some(r) = region {
        let rb = r.as_bytes();
        buf[pos] = b'-';
        pos += 1;
        buf[pos..pos + rb.len()].copy_from_slice(rb);
        pos += rb.len();
    }
    if let Ok(tag) = core::str::from_utf8(&buf[..pos]) {
        visit(tag);
    }
}

impl fmt::Debug for LocaleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.language.as_str())?;
        if let Some(s) = self.script {
            write!(f, "-{}", s.as_str())?;
        }
        if let Some(r) = self.region {
            write!(f, "-{}", r.as_str())?;
        }
        if let Some(nu) = &self.numsys {
            write!(f, "-u-nu-{}", nu.as_str())?;
        }
        Ok(())
    }
}

/// Raw and UTS #35 likely-subtag-maximized subtags for [`crate::negotiate`].
pub(crate) struct ParsedTag {
    pub(crate) raw_language: Lang,
    pub(crate) raw_region: Option<Region>,
    pub(crate) variants: Box<[Box<str>]>,
    pub(crate) max_language: Lang,
    pub(crate) max_script: Option<Script>,
    pub(crate) max_region: Option<Region>,
}

/// Parses a BCP 47 tag (with `-` separators) and applies UTS #35 Add Likely Subtags.
pub(crate) fn parse_maximized_tag(tag: &str) -> Option<ParsedTag> {
    let (id, variants) = parse_bcp47(tag)?;
    let (max_language, max_script, max_region) =
        likely::maximize(id.language, id.script, id.region);
    Some(ParsedTag {
        raw_language: id.language,
        raw_region: id.region,
        variants,
        max_language,
        max_script,
        max_region,
    })
}

/// Compact pre-resolved CLDR formatter indices for one locale (6 bytes, `Copy`, zero locks).
#[derive(Clone, Copy)]
pub(crate) struct Resolved {
    cardinal: u8,
    ordinal: u8,
    sym: u8,
    nu: u8,
    list_and: u8,
    list_or: u8,
}

impl Resolved {
    pub(crate) const ROOT: Self = Self {
        cardinal: plurals::ROOT_CARD,
        ordinal: plurals::ROOT_ORD,
        sym: numbers::ROOT_SYM,
        nu: numbers::LATN_NU,
        list_and: lists::ROOT_AND,
        list_or: lists::ROOT_OR,
    };

    pub(crate) fn for_locale(locale: &LocaleId) -> Self {
        let (sym, nu) = numbers::resolve(locale);
        Self {
            cardinal: plurals::resolve_cardinal(locale),
            ordinal: plurals::resolve_ordinal(locale),
            sym,
            nu,
            list_and: lists::resolve_and(locale),
            list_or: lists::resolve_or(locale),
        }
    }

    #[inline]
    pub(crate) fn plural(self, count: u64) -> PluralCategory {
        plurals::eval_cardinal(self.cardinal, plurals::Operands::from_u64(count))
    }

    #[inline]
    pub(crate) fn plural_decimal(self, count: &Decimal) -> PluralCategory {
        plurals::eval_cardinal(self.cardinal, plurals::Operands::from_decimal(count))
    }

    #[inline]
    pub(crate) fn ordinal(self, count: u64) -> PluralCategory {
        plurals::eval_ordinal(self.ordinal, plurals::Operands::from_u64(count))
    }

    #[inline]
    pub(crate) fn format_decimal(self, value: &Decimal) -> String {
        numbers::format_decimal(self.sym, self.nu, value)
    }

    #[inline]
    pub(crate) fn decimal_symbols(self) -> DecimalSymbols {
        numbers::symbols(self.sym)
    }

    #[inline]
    pub(crate) fn list_and<'a>(self, items: impl Iterator<Item = &'a str>) -> String {
        lists::format_list(false, self.list_and, items)
    }

    #[inline]
    pub(crate) fn list_or<'a>(self, items: impl Iterator<Item = &'a str>) -> String {
        lists::format_list(true, self.list_or, items)
    }
}

/// Binary searches a sorted, offset-indexed ASCII key pool with zero pointer relocations.
pub(super) fn lookup_packed(keys: &[u8], offs: &[u16], vals: &[u8], needle: &[u8]) -> Option<u8> {
    let mut lo = 0usize;
    let mut hi = vals.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = &keys[usize::from(offs[mid])..usize::from(offs[mid + 1])];
        match entry.cmp(needle) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(vals[mid]),
        }
    }
    None
}

/// Explicit CLDR `parentLocales` overrides (all 152 entries).
fn parent_override(
    lang: &Lang,
    script: Option<Script>,
    region: Option<Region>,
) -> Option<(Lang, Option<Script>, Option<Region>)> {
    match (lang.as_str(), script.as_ref().map(Script::as_str), region.as_ref().map(Region::as_str)) {
        (
            "en",
            None,
            Some(
                "150" | "AG" | "AI" | "AU" | "BB" | "BM" | "BS" | "BW" | "BZ" | "CC" | "CK"
                | "CM" | "CX" | "CY" | "DG" | "DM" | "ER" | "FJ" | "FK" | "FM" | "GB" | "GD"
                | "GG" | "GH" | "GI" | "GM" | "GS" | "GY" | "HK" | "ID" | "IE" | "IL" | "IM"
                | "IN" | "IO" | "JE" | "JM" | "KE" | "KI" | "KN" | "KY" | "LC" | "LR" | "LS"
                | "MG" | "MO" | "MS" | "MT" | "MU" | "MV" | "MW" | "MY" | "NA" | "NF" | "NG"
                | "NR" | "NU" | "NZ" | "PG" | "PK" | "PN" | "PW" | "RW" | "SB" | "SC" | "SD"
                | "SG" | "SH" | "SL" | "SS" | "SX" | "SZ" | "TC" | "TK" | "TO" | "TT" | "TV"
                | "TZ" | "UG" | "VC" | "VG" | "VU" | "WS" | "ZA" | "ZM" | "ZW",
            ),
        ) => Some((Lang::from_short(*b"en\0"), None, Some(Region::from_bytes(*b"001")))),
        (
            "en",
            None,
            Some(
                "AT" | "BE" | "CH" | "CZ" | "DE" | "DK" | "EE" | "ES" | "FI" | "FR" | "GE"
                | "HU" | "IT" | "LT" | "LV" | "NL" | "NO" | "PL" | "PT" | "RO" | "SE" | "SI"
                | "SK" | "UA",
            ),
        ) => Some((Lang::from_short(*b"en\0"), None, Some(Region::from_bytes(*b"150")))),
        (
            "es",
            None,
            Some(
                "AR" | "BO" | "BR" | "BZ" | "CL" | "CO" | "CR" | "CU" | "DO" | "EC" | "GT"
                | "HN" | "JP" | "MX" | "NI" | "PA" | "PE" | "PR" | "PY" | "SV" | "US" | "UY"
                | "VE",
            ),
        ) => Some((Lang::from_short(*b"es\0"), None, Some(Region::from_bytes(*b"419")))),
        (
            "pt",
            None,
            Some("AO" | "CH" | "CV" | "FR" | "GQ" | "GW" | "LU" | "MO" | "MZ" | "ST" | "TL"),
        ) => Some((Lang::from_short(*b"pt\0"), None, Some(Region::from_bytes(*b"PT\0")))),
        ("hi", Some("Latn"), None) => {
            Some((Lang::from_short(*b"en\0"), None, Some(Region::from_bytes(*b"IN\0"))))
        }
        ("ht", None, None) => {
            Some((Lang::from_short(*b"fr\0"), None, Some(Region::from_bytes(*b"HT\0"))))
        }
        ("nb" | "nn", None, None) | ("no", None, Some("NO")) => {
            Some((Lang::from_short(*b"no\0"), None, None))
        }
        ("und", Some("Hans" | "Hant"), None) => {
            Some((Lang::UND, Some(Script::from_bytes(*b"Hani")), None))
        }
        ("zh", Some("Hant"), Some("MO")) => Some((
            Lang::from_short(*b"zh\0"),
            Some(Script::from_bytes(*b"Hant")),
            Some(Region::from_bytes(*b"HK\0")),
        )),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum UExtPhase {
    Start,
    Attributes,
    NuKey { count: u8 },
    OtherKey,
}

#[derive(Clone, Copy)]
enum ExtState {
    None,
    Other { expecting_subtag: bool },
    Unicode(UExtPhase),
    PrivateUse { expecting_subtag: bool },
}

fn is_unicode_key(b: &[u8]) -> bool {
    b.len() == 2 && b[0].is_ascii_alphanumeric() && b[1].is_ascii_alphabetic()
}

fn extension_singleton_bit(b: u8) -> Option<u64> {
    let shift = match b.to_ascii_lowercase() {
        b'0'..=b'9' => b.to_ascii_lowercase() - b'0',
        b'a'..=b'w' | b'y'..=b'z' => 10 + (b.to_ascii_lowercase() - b'a'),
        _ => return None,
    };
    Some(1u64 << shift)
}

fn parse_bcp47(tag: &str) -> Option<(LocaleId, Box<[Box<str>]>)> {
    let mut parts = tag.split('-');
    let lang_str = parts.next()?;
    if !(matches!(lang_str.len(), 2..=3 | 5..=8)
        && lang_str.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return None;
    }
    let language = Lang::from_ascii_lower(lang_str)?;
    let mut script: Option<Script> = None;
    let mut region: Option<Region> = None;
    let mut numsys: Option<NumSys> = None;
    let mut nu_seen = false;
    let mut variants: Vec<Box<str>> = Vec::new();
    let mut seen_extensions = 0u64;
    let mut ext = ExtState::None;

    for subtag in parts {
        if subtag.is_empty() || !subtag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let is_private = matches!(ext, ExtState::PrivateUse { .. });
        if subtag.len() == 1 && !is_private {
            if matches!(
                ext,
                ExtState::Other { expecting_subtag: true }
                    | ExtState::Unicode(UExtPhase::Start)
            ) {
                return None;
            }
            let singleton = subtag.as_bytes()[0].to_ascii_lowercase();
            ext = if singleton == b'x' {
                ExtState::PrivateUse { expecting_subtag: true }
            } else {
                let bit = extension_singleton_bit(singleton)?;
                if seen_extensions & bit != 0 {
                    return None;
                }
                seen_extensions |= bit;
                if singleton == b'u' {
                    ExtState::Unicode(UExtPhase::Start)
                } else {
                    ExtState::Other { expecting_subtag: true }
                }
            };
            continue;
        }
        match &mut ext {
            ExtState::PrivateUse { expecting_subtag } => {
                if subtag.len() > 8 {
                    return None;
                }
                *expecting_subtag = false;
                continue;
            }
            ExtState::Other { expecting_subtag } => {
                if !(2..=8).contains(&subtag.len()) {
                    return None;
                }
                *expecting_subtag = false;
                continue;
            }
            ExtState::Unicode(phase) => {
                let sb = subtag.as_bytes();
                if sb.len() == 2 {
                    if !is_unicode_key(sb) {
                        return None;
                    }
                    if subtag.eq_ignore_ascii_case("nu") && !nu_seen {
                        nu_seen = true;
                        *phase = UExtPhase::NuKey { count: 0 };
                    } else {
                        *phase = UExtPhase::OtherKey;
                    }
                } else if (3..=8).contains(&sb.len()) {
                    match phase {
                        UExtPhase::Start | UExtPhase::Attributes => *phase = UExtPhase::Attributes,
                        UExtPhase::NuKey { count } => {
                            *count = count.saturating_add(1);
                            numsys = if *count == 1 { NumSys::from_ascii_lower(subtag) } else { None };
                        }
                        UExtPhase::OtherKey => {}
                    }
                } else {
                    return None;
                }
                continue;
            }
            ExtState::None => {}
        }

        let b = subtag.as_bytes();
        if script.is_none()
            && region.is_none()
            && variants.is_empty()
            && b.len() == 4
            && b.iter().all(u8::is_ascii_alphabetic)
        {
            script = Some(Script([
                b[0].to_ascii_uppercase(),
                b[1].to_ascii_lowercase(),
                b[2].to_ascii_lowercase(),
                b[3].to_ascii_lowercase(),
            ]));
        } else if region.is_none()
            && variants.is_empty()
            && b.len() == 2
            && b.iter().all(u8::is_ascii_alphabetic)
        {
            region = Some(Region([b[0].to_ascii_uppercase(), b[1].to_ascii_uppercase(), 0]));
        } else if region.is_none()
            && variants.is_empty()
            && b.len() == 3
            && b.iter().all(u8::is_ascii_digit)
        {
            region = Some(Region([b[0], b[1], b[2]]));
        } else if (5..=8).contains(&b.len()) || (b.len() == 4 && b[0].is_ascii_digit()) {
            let lower = subtag.to_ascii_lowercase().into_boxed_str();
            if variants.contains(&lower) {
                return None;
            }
            variants.push(lower);
        } else {
            return None;
        }
    }

    if matches!(
        ext,
        ExtState::Other { expecting_subtag: true }
            | ExtState::Unicode(UExtPhase::Start)
            | ExtState::PrivateUse { expecting_subtag: true }
    ) {
        return None;
    }

    rune_core::sort::small_sort_unstable_by(&mut variants, |a, b| a < b);
    let variants = if variants.is_empty() { Box::default() } else { variants.into_boxed_slice() };
    Some((LocaleId { language, script, region, numsys }, variants))
}

#[cfg(test)]
#[path = "cldr_tests.rs"]
mod tests;