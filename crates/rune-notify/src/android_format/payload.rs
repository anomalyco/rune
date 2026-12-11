//! Versioned length-prefixed tap payload encoding and strict decoding for Android `Intent` extras.

use std::fmt::Write as _;

use super::{MAX_INFO_ENTRIES, MAX_PAYLOAD_BYTES, PAYLOAD_VERSION_PREFIX};
use crate::Click;

/// Encodes `(id, info)` into a versioned, lossless length-prefixed UTF-8 payload string suitable
/// for an Android `Intent` string extra:
/// `rn1:<id_len>:<id><entry_count>:<k0_len>:<k0><v0_len>:<v0>...`
///
/// Returns `None` if `info` exceeds [`MAX_INFO_ENTRIES`] or the serialized byte length would
/// exceed [`MAX_PAYLOAD_BYTES`].
pub(crate) fn encode_payload(id: &str, info: &[(String, String)]) -> Option<String> {
    if info.len() > MAX_INFO_ENTRIES {
        return None;
    }
    let mut out = String::with_capacity(
        PAYLOAD_VERSION_PREFIX.len()
            .saturating_add(id.len())
            .saturating_add(32),
    );
    out.push_str(PAYLOAD_VERSION_PREFIX);
    push_len_prefixed(&mut out, id)?;
    push_count(&mut out, info.len())?;
    for (k, v) in info {
        push_len_prefixed(&mut out, k)?;
        push_len_prefixed(&mut out, v)?;
    }
    Some(out)
}

/// Decimal digit count of `n`, so a length prefix is bounds-checked before it is written in
/// place (no temporary `String` per prefix).
const fn decimal_len(n: usize) -> usize {
    match n.checked_ilog10() {
        Some(d) => d as usize + 1,
        None => 1,
    }
}

fn push_count(out: &mut String, n: usize) -> Option<()> {
    if out.len().checked_add(decimal_len(n))?.checked_add(1)? > MAX_PAYLOAD_BYTES {
        return None;
    }
    write!(out, "{n}:").ok()
}

fn push_len_prefixed(out: &mut String, s: &str) -> Option<()> {
    let total = out
        .len()
        .checked_add(decimal_len(s.len()))?
        .checked_add(1)?
        .checked_add(s.len())?;
    if total > MAX_PAYLOAD_BYTES {
        return None;
    }
    write!(out, "{}:", s.len()).ok()?;
    out.push_str(s);
    Some(())
}

/// Decodes a payload produced by [`encode_payload`], strictly validating version prefix, size and
/// entry-count limits, ASCII decimal lengths, UTF-8 boundaries, and zero trailing bytes.
pub(crate) fn decode_payload(raw: &str) -> Option<Click> {
    if raw.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let mut rest = raw.strip_prefix(PAYLOAD_VERSION_PREFIX)?;
    let (id, after_id) = take_len_prefixed(rest)?;
    rest = after_id;
    let (count, after_count) = take_decimal_prefix(rest)?;
    if count > MAX_INFO_ENTRIES {
        return None;
    }
    rest = after_count;
    let mut info = Vec::with_capacity(count);
    for _ in 0..count {
        let (key, after_key) = take_len_prefixed(rest)?;
        let (value, after_val) = take_len_prefixed(after_key)?;
        info.push((key.to_owned(), value.to_owned()));
        rest = after_val;
    }
    if !rest.is_empty() {
        return None;
    }
    Some(Click { id: id.to_owned(), info })
}

fn take_decimal_prefix(s: &str) -> Option<(usize, &str)> {
    let colon = s.find(':')?;
    let digits = &s[..colon];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = digits.parse::<usize>().ok()?;
    Some((value, &s[colon + 1..]))
}

fn take_len_prefixed(s: &str) -> Option<(&str, &str)> {
    let (len, rest) = take_decimal_prefix(s)?;
    if len > rest.len() || !rest.is_char_boundary(len) {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}
