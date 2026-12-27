//! First-party WHATWG / UTS #46 (Unicode 18.0.0) `domain to ASCII` processing.
//!
//! Implements nontransitional UTS #46 §4.1–§4.2 with:
//! - `CheckHyphens = false` (still rejecting `xn--` labels that decode to `xn--...`),
//! - `CheckBidi = true` (RFC 5893 §2),
//! - `CheckJoiners = true` (RFC 5892 Appendix A.1/A.2 ContextJ),
//! - `Transitional_Processing = false`,
//! - `IgnoreInvalidPunycode = false`,
//! - `UseSTD3ASCIIRules = be_strict`, and `VerifyDnsLength = be_strict`.

mod punycode;
mod tables;
#[cfg(test)]
mod tests;

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use rune_unicode::{BidiClass, GeneralCategory, bidi_class, canonical_combining_class, general_category, to_nfc};

use crate::error::ParseError;
use crate::host::is_forbidden_domain_byte;
use tables::{JOINING_RANGES, MAP_POOL, UTS46_KEYS, UTS46_VALS};

const ACE_PREFIX: &str = "xn--";
const VIRAMA_CCC: u8 = 9;
const MAX_DNS_LABEL_LEN: usize = 63;
const MAX_DNS_DOMAIN_LEN: usize = 253;

const KIND_VALID: u32 = 0;
const KIND_DISALLOWED: u32 = 1;
const KIND_IGNORED: u32 = 2;
const KIND_ALT_UPPER: u32 = 3;
const KIND_DELTA: u32 = 4;
const KIND_CONST: u32 = 5;
const KIND_STR: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapping {
    Valid,
    Disallowed,
    Ignored,
    Char(char),
    Str(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JoiningType {
    NonJoining,
    JoinCausing,
    DualJoining,
    LeftJoining,
    RightJoining,
    Transparent,
}

/// Returns `true` if any `.`-separated label in `ascii` begins with `xn--` (ASCII case-insensitive).
#[inline]
pub(crate) fn has_ace_prefix(ascii: &[u8]) -> bool {
    let mut start = 0usize;
    let len = ascii.len();
    loop {
        if len - start >= 4
            && (ascii[start] | 0x20) == b'x'
            && (ascii[start + 1] | 0x20) == b'n'
            && ascii[start + 2] == b'-'
            && ascii[start + 3] == b'-'
        {
            return true;
        }
        match ascii[start..].iter().position(|&b| b == b'.') {
            Some(rel) => start += rel + 1,
            None => return false,
        }
    }
}

#[inline]
fn lookup_mapping(ch: char) -> Mapping {
    let cp = ch as u32;
    if cp < 0x80 {
        return if ch.is_ascii_uppercase() {
            Mapping::Char((cp as u8 + 32) as char)
        } else {
            Mapping::Valid
        };
    }
    let pos = UTS46_KEYS.partition_point(|&k| (k & 0x001F_FFFF) <= cp);
    let Some(idx) = pos.checked_sub(1) else {
        return Mapping::Disallowed;
    };
    let key = UTS46_KEYS[idx];
    let val = UTS46_VALS[idx];
    let start = key & 0x001F_FFFF;
    let kind = (key >> 21) & 0x7;
    let hi = key >> 24;
    match kind {
        KIND_VALID => Mapping::Valid,
        KIND_DISALLOWED => Mapping::Disallowed,
        KIND_IGNORED => Mapping::Ignored,
        KIND_ALT_UPPER => {
            if ((cp - start) & 1) == 0 {
                char::from_u32(cp + 1).map_or(Mapping::Disallowed, Mapping::Char)
            } else {
                Mapping::Valid
            }
        }
        KIND_DELTA => {
            let base = u32::from(val) | (hi << 16);
            base.checked_add(cp - start)
                .and_then(char::from_u32)
                .map_or(Mapping::Disallowed, Mapping::Char)
        }
        KIND_CONST => {
            let target = u32::from(val) | (hi << 16);
            char::from_u32(target).map_or(Mapping::Disallowed, Mapping::Char)
        }
        KIND_STR => {
            let off = usize::from(val);
            let len = hi as usize;
            let Some(bytes) = off.checked_add(len).and_then(|end| MAP_POOL.get(off..end)) else {
                return Mapping::Disallowed;
            };
            str::from_utf8(bytes).map_or(Mapping::Disallowed, Mapping::Str)
        }
        _ => Mapping::Disallowed,
    }
}

#[inline]
fn is_std3_ascii(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
}

#[inline]
fn is_valid_label_char(ch: char, be_strict: bool) -> bool {
    if ch.is_ascii() {
        let b = ch as u8;
        if b == b'.' {
            return false;
        }
        if be_strict {
            return is_std3_ascii(b);
        }
        return !b.is_ascii_uppercase();
    }
    matches!(lookup_mapping(ch), Mapping::Valid)
}

fn joining_type(ch: char) -> JoiningType {
    let cp = ch as u32;
    let pos = JOINING_RANGES.partition_point(|&e| (e & 0x001F_FFFF) <= cp);
    if let Some(idx) = pos.checked_sub(1) {
        let entry = JOINING_RANGES[idx];
        let lo = entry & 0x001F_FFFF;
        let len_m1 = (entry >> 21) & 0xFF;
        if cp <= lo + len_m1 {
            return match entry >> 29 {
                1 => JoiningType::JoinCausing,
                2 => JoiningType::DualJoining,
                3 => JoiningType::LeftJoining,
                4 => JoiningType::RightJoining,
                5 => JoiningType::Transparent,
                _ => JoiningType::NonJoining,
            };
        }
    }
    match general_category(ch) {
        GeneralCategory::NonspacingMark
        | GeneralCategory::EnclosingMark
        | GeneralCategory::Format => JoiningType::Transparent,
        _ => JoiningType::NonJoining,
    }
}

/// Validates RFC 5892 Appendix A.1 (`U+200C` ZWNJ) and A.2 (`U+200D` ZWJ) ContextJ rules.
fn check_joiners(label: &str) -> bool {
    if !label.contains(['\u{200C}', '\u{200D}']) {
        return true;
    }
    let chars: Vec<char> = label.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '\u{200D}' => {
                if i == 0 || canonical_combining_class(chars[i - 1]) != VIRAMA_CCC {
                    return false;
                }
            }
            '\u{200C}' => {
                if i > 0 && canonical_combining_class(chars[i - 1]) == VIRAMA_CCC {
                    continue;
                }
                let prev_ok = chars[..i]
                    .iter()
                    .rev()
                    .map(|&c| joining_type(c))
                    .find(|&jt| jt != JoiningType::Transparent)
                    .is_some_and(|jt| {
                        matches!(jt, JoiningType::LeftJoining | JoiningType::DualJoining)
                    });
                if !prev_ok {
                    return false;
                }
                let next_ok = chars[i + 1..]
                    .iter()
                    .map(|&c| joining_type(c))
                    .find(|&jt| jt != JoiningType::Transparent)
                    .is_some_and(|jt| {
                        matches!(jt, JoiningType::RightJoining | JoiningType::DualJoining)
                    });
                if !next_ok {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

#[inline]
fn is_bidi_trigger(ch: char) -> bool {
    !ch.is_ascii()
        && matches!(
            bidi_class(ch),
            BidiClass::RightToLeft | BidiClass::ArabicLetter | BidiClass::ArabicNumber
        )
}

/// Validates a single non-empty Unicode label against the RFC 5893 §2 Bidi Rule.
fn check_bidi_label(label: &str) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    let first_bc = bidi_class(first);
    match first_bc {
        BidiClass::RightToLeft | BidiClass::ArabicLetter => {
            let mut has_en = false;
            let mut has_an = false;
            let mut last_non_nsm = first_bc;
            for ch in chars {
                let bc = bidi_class(ch);
                match bc {
                    BidiClass::RightToLeft
                    | BidiClass::ArabicLetter
                    | BidiClass::EuropeanSeparator
                    | BidiClass::CommonSeparator
                    | BidiClass::EuropeanTerminator
                    | BidiClass::OtherNeutral
                    | BidiClass::BoundaryNeutral => last_non_nsm = bc,
                    BidiClass::EuropeanNumber => {
                        has_en = true;
                        last_non_nsm = bc;
                    }
                    BidiClass::ArabicNumber => {
                        has_an = true;
                        last_non_nsm = bc;
                    }
                    BidiClass::NonspacingMark => {}
                    _ => return false,
                }
            }
            if has_en && has_an {
                return false;
            }
            matches!(
                last_non_nsm,
                BidiClass::RightToLeft
                    | BidiClass::ArabicLetter
                    | BidiClass::EuropeanNumber
                    | BidiClass::ArabicNumber
            )
        }
        BidiClass::LeftToRight => {
            let mut last_non_nsm = first_bc;
            for ch in chars {
                let bc = bidi_class(ch);
                match bc {
                    BidiClass::LeftToRight
                    | BidiClass::EuropeanNumber
                    | BidiClass::EuropeanSeparator
                    | BidiClass::CommonSeparator
                    | BidiClass::EuropeanTerminator
                    | BidiClass::OtherNeutral
                    | BidiClass::BoundaryNeutral => last_non_nsm = bc,
                    BidiClass::NonspacingMark => {}
                    _ => return false,
                }
            }
            matches!(last_non_nsm, BidiClass::LeftToRight | BidiClass::EuropeanNumber)
        }
        _ => false,
    }
}

/// Validates UTS #46 §4.1 criteria V1–V7 on a single Unicode label (with `CheckHyphens = false`).
fn validate_label(label: &str, check_nfc: bool, be_strict: bool) -> bool {
    let Some(first) = label.chars().next() else {
        return true;
    };
    // V2 (when CheckHyphens = false): a validated label must not begin with "xn--".
    if label.starts_with(ACE_PREFIX) {
        return false;
    }
    // V5: must not begin with a combining mark (Mn, Mc, or Me).
    if general_category(first).is_mark() {
        return false;
    }
    // V4 & V6: no U+002E and every scalar must have UTS #46 status `valid` (nontransitional).
    if !label.chars().all(|ch| is_valid_label_char(ch, be_strict)) {
        return false;
    }
    // V1: must be in NFC (already guaranteed for labels not decoded from Punycode).
    if check_nfc && to_nfc(label).as_ref() != label {
        return false;
    }
    // V7: ContextJ (ZWNJ / ZWJ).
    check_joiners(label)
}

/// Checks UTS #46 §4.2 `VerifyDnsLength` (1..=253 total excluding trailing root dot, 1..=63/label).
fn verify_dns_length(ascii: &str) -> bool {
    let trimmed = ascii.strip_suffix('.').unwrap_or(ascii);
    if trimmed.is_empty() || trimmed.len() > MAX_DNS_DOMAIN_LEN {
        return false;
    }
    trimmed
        .split('.')
        .all(|label| !label.is_empty() && label.len() <= MAX_DNS_LABEL_LEN)
}

/// Converts a percent-decoded UTF-8 domain into its WHATWG ASCII form (UTS #46 `ToASCII`).
///
/// When `be_strict` is `false` (WHATWG URL host parsing), `UseSTD3ASCIIRules` and
/// `VerifyDnsLength` are disabled, and WHATWG forbidden domain code points are rejected after
/// mapping and NFC normalization with [`ParseError::InvalidDomainCharacter`]. When `be_strict` is
/// `true`, STD3 ASCII rules and DNS length limits (1–63 per label, 1–253 total) are also enforced.
pub(crate) fn domain_to_ascii(domain: &str, be_strict: bool) -> Result<String, ParseError> {
    // Step 1: Map.
    let mut mapped = String::with_capacity(domain.len());
    for ch in domain.chars() {
        match lookup_mapping(ch) {
            Mapping::Valid => mapped.push(ch),
            Mapping::Ignored => {}
            Mapping::Disallowed => return Err(ParseError::IdnaError),
            Mapping::Char(c) => mapped.push(c),
            Mapping::Str(s) => mapped.push_str(s),
        }
    }

    // Step 2: Normalize to NFC.
    let normalized = to_nfc(&mapped);
    if normalized.is_empty() {
        return Err(ParseError::EmptyHost);
    }

    // Reject WHATWG forbidden domain code points produced directly, by percent-decoding, or by
    // UTS #46 mapping. Checked after NFC so sequences such as `<` + U+0338 first compose to `≮`.
    if normalized
        .bytes()
        .any(|b| b.is_ascii() && is_forbidden_domain_byte(b))
    {
        return Err(ParseError::InvalidDomainCharacter);
    }

    // Steps 3–4: Break on U+002E, decode/validate each label, and assemble the ASCII result.
    let mut unicode_labels: Vec<Cow<'_, str>> = Vec::new();
    let mut is_bidi_domain = false;
    let mut out = String::with_capacity(normalized.len());

    for (idx, label) in normalized.split('.').enumerate() {
        if idx > 0 {
            out.push('.');
        }
        if let Some(rest) = label.strip_prefix(ACE_PREFIX) {
            if !rest.is_ascii() {
                return Err(ParseError::IdnaError);
            }
            let decoded = punycode::decode(rest).map_err(|()| ParseError::IdnaError)?;
            // An A-label must decode to at least one non-ASCII scalar (rejects `xn--`, `xn--abc-`).
            if decoded.is_ascii() {
                return Err(ParseError::IdnaError);
            }
            if !validate_label(&decoded, true, be_strict) {
                return Err(ParseError::IdnaError);
            }
            if !is_bidi_domain && decoded.chars().any(is_bidi_trigger) {
                is_bidi_domain = true;
            }
            unicode_labels.push(Cow::Owned(decoded));
            out.push_str(label);
        } else if label.is_ascii() {
            if be_strict && !label.bytes().all(is_std3_ascii) {
                return Err(ParseError::IdnaError);
            }
            unicode_labels.push(Cow::Borrowed(label));
            out.push_str(label);
        } else {
            if !validate_label(label, false, be_strict) {
                return Err(ParseError::IdnaError);
            }
            if !is_bidi_domain && label.chars().any(is_bidi_trigger) {
                is_bidi_domain = true;
            }
            out.push_str(ACE_PREFIX);
            punycode::encode_into(label, &mut out).map_err(|()| ParseError::IdnaError)?;
            unicode_labels.push(Cow::Borrowed(label));
        }
    }

    // V8: If any label makes this a Bidi domain, every non-empty label must satisfy RFC 5893 §2.
    if is_bidi_domain && !unicode_labels.iter().all(|l| check_bidi_label(l)) {
        return Err(ParseError::IdnaError);
    }

    if be_strict && !verify_dns_length(&out) {
        return Err(ParseError::IdnaError);
    }

    Ok(out)
}
