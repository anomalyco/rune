//! Compact length-prefixed UTF-8 binary wire codec for `spell.wasm` suggestion lists.
//!
//! Format (little-endian):
//! - Empty payload (`0` bytes): zero suggestions.
//! - Non-empty payload: `count: u32`, followed by `count` entries of `(byte_len: u32, utf8_bytes)`.
//!
//! Shared between the browser host (`crates/rune-spell`) and the standalone guest
//! (`tools/spell-wasm`) so bounds, UTF-8, and trailing-byte checks stay strictly aligned.

#![forbid(unsafe_code)]

/// Maximum number of suggestions encoded in a single wire response.
pub(crate) const MAX_SUGGESTIONS: usize = 64;
/// Maximum UTF-8 byte length of a single suggestion on the wire.
pub(crate) const MAX_SUGGESTION_BYTES: usize = 256;
/// Defensive ceiling on total wire bytes returned by `suggest` (`4 + 64 * (4 + 256) = 16,644`,
/// rounded cleanly to 32 KiB).
pub(crate) const MAX_WIRE_BYTES: usize = 32 * 1024;

/// Validation failures returned by [`encode_suggestions`] and [`decode_suggestions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireError {
    Oversized,
    Truncated,
    TooManySuggestions,
    SuggestionTooLong,
    InvalidUtf8,
    TrailingBytes,
}

/// Strictly encodes `items` into `out` using the compact length-prefixed UTF-8 wire format.
/// An empty slice encodes to zero bytes.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn encode_suggestions<S: AsRef<str>>(
    items: &[S],
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    out.clear();
    if items.is_empty() {
        return Ok(());
    }
    if items.len() > MAX_SUGGESTIONS {
        return Err(WireError::TooManySuggestions);
    }
    let mut total = 4usize;
    for item in items {
        let len = item.as_ref().len();
        if len > MAX_SUGGESTION_BYTES {
            return Err(WireError::SuggestionTooLong);
        }
        total = total
            .checked_add(4)
            .and_then(|n| n.checked_add(len))
            .ok_or(WireError::Oversized)?;
        if total > MAX_WIRE_BYTES {
            return Err(WireError::Oversized);
        }
    }
    out.reserve(total);
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for item in items {
        let bytes = item.as_ref().as_bytes();
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    Ok(())
}

/// Encodes up to `max_suggestions` valid suggestions from `items` into `out`, clamping to
/// [`MAX_SUGGESTIONS`], skipping entries longer than [`MAX_SUGGESTION_BYTES`], and stopping
/// cleanly before [`MAX_WIRE_BYTES`]. Returns the encoded byte length (`0` when no suggestion
/// fits).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn encode_suggestions_clamped<S: AsRef<str>>(
    items: &[S],
    max_suggestions: usize,
    out: &mut Vec<u8>,
) -> usize {
    out.clear();
    let cap = max_suggestions.min(MAX_SUGGESTIONS);
    if cap == 0 || items.is_empty() {
        return 0;
    }

    let mut count = 0usize;
    let mut total = 4usize;
    for item in items {
        if count >= cap {
            break;
        }
        let len = item.as_ref().len();
        if len > MAX_SUGGESTION_BYTES {
            continue;
        }
        let Some(next) = total.checked_add(4).and_then(|n| n.checked_add(len)) else {
            break;
        };
        if next > MAX_WIRE_BYTES {
            break;
        }
        total = next;
        count += 1;
    }
    if count == 0 {
        return 0;
    }

    out.reserve(total);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    let mut written = 0usize;
    let mut bytes_written = 4usize;
    for item in items {
        if written >= count {
            break;
        }
        let bytes = item.as_ref().as_bytes();
        if bytes.len() > MAX_SUGGESTION_BYTES {
            continue;
        }
        let Some(next) = bytes_written
            .checked_add(4)
            .and_then(|n| n.checked_add(bytes.len()))
        else {
            break;
        };
        if next > MAX_WIRE_BYTES {
            break;
        }
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        bytes_written = next;
        written += 1;
    }
    out.len()
}

/// Strictly decodes a compact length-prefixed UTF-8 suggestion list from `bytes`.
/// Rejects oversized payloads, truncated headers or entries, excessive counts or entry lengths,
/// invalid UTF-8, and trailing garbage bytes.
pub(crate) fn decode_suggestions(bytes: &[u8]) -> Result<Vec<String>, WireError> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(WireError::Oversized);
    }
    if bytes.len() < 4 {
        return Err(WireError::Truncated);
    }
    let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if count > MAX_SUGGESTIONS {
        return Err(WireError::TooManySuggestions);
    }
    let mut cursor = 4usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if bytes.len() - cursor < 4 {
            return Err(WireError::Truncated);
        }
        let len = u32::from_le_bytes([
            bytes[cursor],
            bytes[cursor + 1],
            bytes[cursor + 2],
            bytes[cursor + 3],
        ]) as usize;
        cursor += 4;
        if len > MAX_SUGGESTION_BYTES {
            return Err(WireError::SuggestionTooLong);
        }
        if bytes.len() - cursor < len {
            return Err(WireError::Truncated);
        }
        let slice = &bytes[cursor..cursor + len];
        let s = core::str::from_utf8(slice).map_err(|_| WireError::InvalidUtf8)?;
        out.push(s.to_owned());
        cursor += len;
    }
    if cursor != bytes.len() {
        return Err(WireError::TrailingBytes);
    }
    Ok(out)
}
