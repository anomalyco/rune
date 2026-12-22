//! Safe 8-byte SWAR byte-scanning helpers for streaming Markdown tail analysis.

use crate::search::{eq_byte, read_u64_le};

/// High bit (bit 7) of every byte lane.
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
/// Low seven bits of every byte lane, keeping additions free of cross-lane carry.
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
/// `0x80 - 0x5b` replicated across every lane (`[` is `0x5b`).
const SWAR_GE_LBRACKET: u64 = 0x2525_2525_2525_2525;
/// `0x80 - 0x61` replicated across every lane (`` ` `` is `0x60`).
const SWAR_LT_AFTER_TICK: u64 = 0x1f1f_1f1f_1f1f_1f1f;
/// `0x80 - 0x21` replicated across every lane (`!` is `0x21`, first printable non-space ASCII).
const SWAR_GE_BANG: u64 = 0x5f5f_5f5f_5f5f_5f5f;

/// Whether every byte in `bytes` is a CommonMark blank-line byte (`' '`, `'\t'`, or `'\r'`),
/// rejecting leading non-blank bytes immediately and scanning 8 bytes per word via [`eq_byte`].
#[inline]
pub(super) fn is_cm_blank(bytes: &[u8]) -> bool {
    if bytes.first().is_some_and(|&b| b > b' ') {
        return false;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        if (eq_byte(w, b' ') | eq_byte(w, b'\t') | eq_byte(w, b'\r')) != SWAR_HI {
            return false;
        }
    }
    tail.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r'))
}

/// Whether every byte in `bytes` is a blank-line or blockquote-marker byte (`' '`, `'\t'`, `'\r'`,
/// `'\n'`, or `'>'`), rejecting other leading bytes immediately and scanning 8 bytes per word.
#[inline]
pub(super) fn is_blank_or_quote(bytes: &[u8]) -> bool {
    if bytes.first().is_some_and(|&b| b > b' ' && b != b'>') {
        return false;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        let ok = eq_byte(w, b' ') | eq_byte(w, b'\t') | eq_byte(w, b'\r') | eq_byte(w, b'\n') | eq_byte(w, b'>');
        if ok != SWAR_HI {
            return false;
        }
    }
    tail.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'>'))
}

#[inline]
fn is_unicode_blank(line: &str) -> bool {
    let bytes = line.as_bytes();
    let Some(&first) = bytes.first() else { return true };
    if first > b' ' && first.is_ascii() {
        return false;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    let mut pos = 0usize;
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        let cm_ws = eq_byte(w, b' ') | eq_byte(w, b'\t') | eq_byte(w, b'\r');
        if cm_ws != SWAR_HI {
            pos += ((!cm_ws & SWAR_HI).trailing_zeros() >> 3) as usize;
            let b = bytes[pos];
            return (!b.is_ascii() || char::from(b).is_whitespace()) && line[pos..].trim_start().is_empty();
        }
        pos += 8;
    }
    tail.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r')) || line[pos..].trim_start().is_empty()
}

/// Whether `run` contains a `'\n'`-terminated line that trims to empty (matching
/// `run.split('\n').rev().skip(1).any(|l| l.trim().is_empty())`), scanning newlines backwards via
/// 8-byte SWAR [`super::rfind_nl`].
#[inline]
pub(super) fn has_blank_line_before_last(run: &str) -> bool {
    let bytes = run.as_bytes();
    let mut next = super::rfind_nl(bytes);
    while let Some(nl) = next {
        let prev = super::rfind_nl(&bytes[..nl]);
        if is_unicode_blank(&run[prev.map_or(0, |i| i + 1)..nl]) {
            return true;
        }
        next = prev;
    }
    false
}

/// Whether every byte in `bytes` belongs to a GFM table delimiter row (`|`, `:`, `-`, or `' '`),
/// scanning 8 bytes per word via carry-free [`eq_byte`].
#[inline]
pub(super) fn is_table_delim(bytes: &[u8]) -> bool {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        if (eq_byte(w, b'|') | eq_byte(w, b':') | eq_byte(w, b'-') | eq_byte(w, b' ')) != SWAR_HI {
            return false;
        }
    }
    tail.iter().all(|&b| matches!(b, b'|' | b':' | b'-' | b' '))
}

/// Returns the first index `>= from` where `bytes[idx] == needle`, scanning 8 bytes per word via
/// carry-free [`eq_byte`].
#[inline]
pub(super) fn find_byte(bytes: &[u8], from: usize, needle: u8) -> Option<usize> {
    let slice = bytes.get(from..)?;
    let (chunks, tail) = slice.as_chunks::<8>();
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let mask = eq_byte(u64::from_le_bytes(*chunk), needle);
        if mask != 0 {
            return Some(from + chunk_idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let tail_start = chunks.len() * 8;
    tail.iter().position(|&b| b == needle).map(|off| from + tail_start + off)
}

/// Returns the first index `>= from` where `bytes[idx]` equals `a` or `b`, scanning 8 bytes per
/// word via carry-free [`eq_byte`].
#[inline]
pub(super) fn find_byte2(bytes: &[u8], from: usize, a: u8, b: u8) -> Option<usize> {
    let slice = bytes.get(from..)?;
    let (chunks, tail) = slice.as_chunks::<8>();
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = eq_byte(w, a) | eq_byte(w, b);
        if mask != 0 {
            return Some(from + chunk_idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let tail_start = chunks.len() * 8;
    tail.iter().position(|&c| c == a || c == b).map(|off| from + tail_start + off)
}

/// Counts columns in a pending table header slice after its leading `'|'`, jumping 8 bytes at a
/// time to `'\\'` or `'|'` once a cell contains non-whitespace and skipping 8-byte runs of `' '`
/// while a cell is still blank.
pub(super) fn count_pending_table_cols(inner: &str, max_cols: usize) -> usize {
    let bytes = inner.as_bytes();
    let mut count = 1usize;
    let mut non_ws = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if non_ws {
            let Some(pos) = find_byte2(bytes, i, b'\\', b'|') else { break };
            i = pos;
        } else {
            while i + 8 <= bytes.len() && eq_byte(read_u64_le(&bytes[i..i + 8]), b' ') == SWAR_HI {
                i += 8;
            }
            if i >= bytes.len() {
                break;
            }
        }
        match bytes[i] {
            b'\\' if bytes.get(i + 1).copied() == Some(b'|') => {
                i += 2;
                non_ws = true;
            }
            b'|' if count > max_cols => break,
            b'|' => {
                count += 1;
                non_ws = false;
                i += 1;
            }
            b if b.is_ascii() => {
                if !char::from(b).is_whitespace() {
                    non_ws = true;
                }
                i += 1;
            }
            _ => {
                let Some(ch) = inner[i..].chars().next() else { break };
                if !ch.is_whitespace() {
                    non_ws = true;
                }
                i += ch.len_utf8();
            }
        }
    }
    if !non_ws && inner.trim_end().ends_with('|') {
        count -= 1;
    }
    let cols = count.min(max_cols);
    if cols < 2 { 0 } else { cols }
}

/// Counts consecutive bytes equal to `bytes[from]` starting at `from`, returning `1` immediately
/// for single-byte runs and stepping 8 bytes per word via XOR on longer runs.
#[inline]
pub(super) fn run_len(bytes: &[u8], from: usize) -> usize {
    let Some(&ch) = bytes.get(from) else { return 0 };
    let rest = &bytes[from + 1..];
    if rest.first().copied() != Some(ch) {
        return 1;
    }
    let target = u64::from_le_bytes([ch; 8]);
    let (chunks, tail) = rest.as_chunks::<8>();
    let mut matched = 1usize;
    for chunk in chunks {
        let diff = u64::from_le_bytes(*chunk) ^ target;
        if diff != 0 {
            return matched + (diff.trailing_zeros() >> 3) as usize;
        }
        matched += 8;
    }
    matched + tail.iter().copied().take_while(|&b| b == ch).count()
}

/// Returns the first byte offset `>= from` of a Unicode whitespace character in `s`, scanning
/// printable non-space ASCII runs (`0x21..=0x7f`) 8 bytes per word. `from` must lie on a UTF-8
/// boundary (or `>= s.len()`, returning `None`).
#[inline]
pub(super) fn find_whitespace(s: &str, from: usize) -> Option<usize> {
    let (chunks, _) = s.as_bytes().get(from..)?.as_chunks::<8>();
    let mut pos = from;
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        // Bit 7 is set iff a lane is `<= 0x20` (all ASCII whitespace) or `>= 0x80` (non-ASCII).
        let below_bang = !(w & SWAR_LO7).wrapping_add(SWAR_GE_BANG);
        let mask = (below_bang | w) & SWAR_HI;
        if mask != 0 {
            pos += (mask.trailing_zeros() >> 3) as usize;
            return s[pos..].find(char::is_whitespace).map(|off| pos + off);
        }
        pos += 8;
    }
    s[pos..].find(char::is_whitespace).map(|off| pos + off)
}

/// Returns the first index `>= from` in `bytes` where `close_tail_into` can match a delimiter or
/// URL prefix, or `bytes.len()` if none remains, scanning 8 bytes per word via carry-free SWAR.
///
/// Matches `` \ ` [ ] * _ ~ ``, `ht`/`ww` two-byte prefixes (with cross-word lookahead so single
/// prose `'h'`/`'w'` bytes do not interrupt clean spans), and a final `'!'` (interior `'!'` only
/// matters immediately before `'['`). `STOP_NL` adds `'\n'` and `STOP_PIPE` adds `'|'`.
#[inline]
pub(super) fn next_inline_delim<const STOP_NL: bool, const STOP_PIPE: bool>(
    bytes: &[u8],
    from: usize,
) -> usize {
    if from >= bytes.len() {
        return bytes.len();
    }
    // Exclude the final byte from the SWAR loop so `bytes[pos + 8]` stays in bounds for cross-word
    // `ht`/`ww` checks and a trailing `'!'` is surfaced without testing `'!'` in every word.
    let end = bytes.len() - 1;
    let last = bytes[end];
    let mut pos = from;
    while pos + 8 <= end {
        let w = read_u64_le(&bytes[pos..pos + 8]);
        let next = bytes[pos + 8];
        let lo7 = w & SWAR_LO7;
        // Carry-free range match for `[` (`0x5b`)..=`` ` `` (`0x60`), excluding `^` (`0x5e`).
        let below_61 = !lo7.wrapping_add(SWAR_LT_AFTER_TICK);
        let in_5b_60 = lo7.wrapping_add(SWAR_GE_LBRACKET) & below_61 & !w & SWAR_HI;
        let w_w = eq_byte(w, b'w');
        let ht = eq_byte(w, b'h') & ((eq_byte(w, b't') >> 8) | (u64::from(next == b't') << 63));
        let ww = w_w & ((w_w >> 8) | (u64::from(next == b'w') << 63));
        let mut mask =
            (in_5b_60 & !eq_byte(w, b'^')) | eq_byte(w, b'*') | eq_byte(w, b'~') | ht | ww;
        if STOP_NL {
            mask |= eq_byte(w, b'\n');
        }
        if STOP_PIPE {
            mask |= eq_byte(w, b'|');
        }
        if mask != 0 {
            return pos + (mask.trailing_zeros() >> 3) as usize;
        }
        pos += 8;
    }
    while pos < end {
        let c = bytes[pos];
        let url_pair = (c == b'h' && bytes[pos + 1] == b't') || (c == b'w' && bytes[pos + 1] == b'w');
        if matches!(c, b'\\' | b'`' | b'[' | b']' | b'*' | b'_' | b'~')
            || url_pair
            || (STOP_NL && c == b'\n')
            || (STOP_PIPE && c == b'|')
        {
            return pos;
        }
        pos += 1;
    }
    if matches!(last, b'\\' | b'`' | b'[' | b']' | b'*' | b'_' | b'~' | b'!')
        || (STOP_NL && last == b'\n')
        || (STOP_PIPE && last == b'|')
    {
        return end;
    }
    bytes.len()
}
