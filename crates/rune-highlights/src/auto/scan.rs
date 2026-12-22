//! Token-family scanners and sorted keyword/type/directive tables for [`super`].

use std::num::NonZeroU8;

use crate::Token;

use super::quotes::{char_literal_end_at, is_word_char_before};
use super::{
    AutoRun, BUILTIN_CONSTANTS, BUILTIN_TYPES, CONTROL_KEYWORDS, KEYWORDS, KW_OFFS_DATA, KW_POOL,
    LexCtx, LineState, PREPROC_DIRECTIVES, ScanState, TOK_COMMENT, TOK_COMMENT_DOC, TOK_CONSTANT,
    TOK_CONSTANT_BUILTIN, TOK_FUNCTION, TOK_KEYWORD, TOK_KEYWORD_CONTROL, TOK_TYPE, kw_at,
};

const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;
const SWAR_CASE: u64 = 0x2020_2020_2020_2020u64;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes so
/// callers may negate the mask as well as scan with `trailing_zeros`).
#[inline]
pub(super) const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane lies within `lo..=hi` (`lo <= hi <= 0x7f`),
/// with no cross-lane carry.
#[inline]
const fn in_ascii_range(w: u64, lo: u8, hi: u8) -> u64 {
    let lo7 = w & SWAR_LO7;
    let ge_lo = lo7.wrapping_add(((0x80 - lo) as u64) * SWAR_LO);
    let le_hi = !lo7.wrapping_add(((0x7f - hi) as u64) * SWAR_LO);
    !w & ge_lo & le_hi & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane is not an ASCII identifier continuation byte.
#[inline]
pub(super) const fn non_ascii_ident_mask(w: u64) -> u64 {
    let is_alpha = in_ascii_range(w | SWAR_CASE, b'a', b'z');
    let is_digit = in_ascii_range(w, b'0', b'9');
    let is_under = eq_byte(w, b'_');
    !(is_alpha | is_digit | is_under) & SWAR_HI
}

#[inline]
fn find_stop(bytes: &[u8], word_mask: impl Fn(u64) -> u64, byte_stop: impl Fn(u8) -> bool) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if byte_stop(b) {
            return base + idx;
        }
    }
    bytes.len()
}

/// Returns the offset of the first byte in `bytes` equal to `a` or `b`, or `bytes.len()`.
#[inline]
pub(super) fn find_either_byte(bytes: &[u8], a: u8, b: u8) -> usize {
    find_stop(bytes, |w| eq_byte(w, a) | eq_byte(w, b), |x| x == a || x == b)
}

/// Returns the offset of the first byte in `bytes` that is non-ASCII (`>= 0x80`) or equal to
/// `a` or `b`, or `bytes.len()`.
#[inline]
pub(super) fn skip_ascii_except2(bytes: &[u8], a: u8, b: u8) -> usize {
    find_stop(
        bytes,
        |w| (w & SWAR_HI) | eq_byte(w, a) | eq_byte(w, b),
        |x| x >= 0x80 || x == a || x == b,
    )
}

/// Advances past `bytes[i]` (already checked `< 0x80`) and any following ASCII bytes other than
/// `a` and `b`, clamped so `max_bytes` preemption against `budget_origin` remains exact.
#[inline]
pub(super) fn skip_ascii_except2_bounded(
    bytes: &[u8],
    i: usize,
    budget_origin: usize,
    max_bytes: Option<usize>,
    a: u8,
    b: u8,
) -> usize {
    let len = bytes.len();
    let end = max_bytes.map_or(len, |lim| budget_origin.saturating_add(lim).max(i + 1).min(len));
    i + 1 + skip_ascii_except2(&bytes[i + 1..end], a, b)
}

/// Returns the number of leading ASCII identifier continuation bytes (`[A-Za-z0-9_]`) in `bytes`.
#[inline]
pub(super) fn skip_ascii_ident_tail(bytes: &[u8]) -> usize {
    find_stop(bytes, non_ascii_ident_mask, |x| !is_ascii_ident_continue(x))
}

#[inline]
pub(super) fn push_run(
    out: &mut Option<&mut Vec<AutoRun>>,
    start: usize,
    end: usize,
    token: Token,
) {
    if start >= end || token == Token::NONE {
        return;
    }
    let Some(runs) = out.as_deref_mut() else {
        return;
    };
    let (s, e) = (start as u32, end as u32);
    if let Some(last) = runs.last_mut()
        && last.end == s
        && last.token == token
    {
        last.end = e;
        return;
    }
    runs.push(AutoRun { start: s, end: e, token });
}

#[inline]
pub(super) const fn is_ascii_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub(super) const fn is_ascii_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
pub(super) const fn is_value_end_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b')' | b']')
}

#[inline]
pub(super) fn floor_or_ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

pub(super) fn scan_ascii_or_unicode_ident(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let i = start + 1 + skip_ascii_ident_tail(&bytes[start + 1..]);
    if i < bytes.len() && bytes[i] >= 0x80 {
        return scan_ident_from(line, i);
    }
    i
}

pub(super) fn scan_ident_from(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if is_ascii_ident_continue(b) {
            i += 1 + skip_ascii_ident_tail(&bytes[i + 1..]);
        } else if b >= 0x80 {
            let ch = line[i..].chars().next().unwrap_or('\0');
            if rune_unicode::is_xid_continue(ch) {
                i += ch.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    i
}

#[inline]
pub(super) fn scan_strict_ident(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    if start >= bytes.len() {
        return start;
    }
    let b = bytes[start];
    if is_ascii_ident_start(b) {
        scan_ascii_or_unicode_ident(line, start)
    } else if b >= 0x80 {
        let ch = line[start..].chars().next().unwrap_or('\0');
        if rune_unicode::is_xid_start(ch) {
            scan_ident_from(line, start + ch.len_utf8())
        } else {
            start
        }
    } else {
        start
    }
}

pub(super) fn scan_block_comment(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    mut depth: NonZeroU8,
    doc: bool,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let tok = if doc { TOK_COMMENT_DOC } else { TOK_COMMENT };
    let seg_start = i;
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, tok);
            return (i, ScanState::Line(LineState::BlockComment { depth, doc }));
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth = NonZeroU8::new(depth.get().saturating_add(1)).unwrap_or(NonZeroU8::MAX);
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            if depth.get() == 1 {
                push_run(out, seg_start, i, tok);
                return (i, ScanState::Line(LineState::Normal));
            }
            depth = NonZeroU8::new(depth.get() - 1).unwrap_or(NonZeroU8::MIN);
        } else if bytes[i] < 0x80 {
            i = skip_ascii_except2_bounded(bytes, i, budget_origin, max_bytes, b'/', b'*');
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, tok);
    (len, ScanState::Line(LineState::BlockComment { depth, doc }))
}

const MAX_ATTR_SCAN: usize = 512;
const MAX_ATTR_DEPTH: u32 = 8;

#[inline]
fn can_start_raw_string(line: &str, r_at: usize) -> bool {
    if !is_word_char_before(line, r_at) {
        return true;
    }
    matches!(line.as_bytes()[r_at - 1], b'b' | b'c') && !is_word_char_before(line, r_at - 1)
}

fn scan_attr_raw_string(bytes: &[u8], r_at: usize, limit: usize) -> Option<usize> {
    let mut hashes = 0usize;
    while hashes <= u8::MAX as usize
        && r_at + 1 + hashes < limit
        && bytes[r_at + 1 + hashes] == b'#'
    {
        hashes += 1;
    }
    if hashes > u8::MAX as usize
        || r_at + 1 + hashes >= limit
        || bytes[r_at + 1 + hashes] != b'"'
    {
        return None;
    }
    let mut k = r_at + 2 + hashes;
    #[cfg(test)]
    super::record_scan_ops(hashes + 1);
    while k < limit {
        #[cfg(test)]
        super::record_scan_ops(1);
        if bytes[k] == b'"' {
            let mut got = 0usize;
            while got < hashes && k + 1 + got < limit && bytes[k + 1 + got] == b'#' {
                got += 1;
            }
            #[cfg(test)]
            super::record_scan_ops(got);
            if got == hashes {
                return Some(k + 1 + hashes);
            }
            k += 1 + got;
        } else {
            k += 1;
        }
    }
    Some(limit)
}

pub(super) fn try_hash_attribute(line: &str, i: usize, ctx: &mut LexCtx) -> Option<usize> {
    let bytes = line.as_bytes();
    let bracket_at = if bytes.get(i + 1) == Some(&b'[') {
        i + 1
    } else if bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'[') {
        i + 2
    } else {
        return None;
    };
    let limit = bytes.len().min(i.saturating_add(MAX_ATTR_SCAN));
    let probe_start = (ctx.no_close_bracket_before as usize).max(bracket_at + 1);
    let mut probe = probe_start;
    while probe < limit && bytes[probe] != b']' {
        probe += 1;
    }
    #[cfg(test)]
    super::record_scan_ops(probe.saturating_sub(probe_start));
    ctx.no_close_bracket_before = (ctx.no_close_bracket_before as usize).max(probe) as u32;
    if (ctx.no_close_bracket_before as usize) < limit {
        let mut depth = 1u32;
        let mut j = bracket_at + 1;
        let mut in_str = false;
        while j < limit {
            #[cfg(test)]
            super::record_scan_ops(1);
            let b = bytes[j];
            if in_str {
                if b == b'\\' {
                    j = (j + 2).min(limit);
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'/' if j + 1 < limit && bytes[j + 1] == b'/' => break,
                    b'/' if j + 1 < limit && bytes[j + 1] == b'*' => {
                        let mut cdepth = 1u32;
                        j += 2;
                        while j + 1 < limit && cdepth > 0 {
                            #[cfg(test)]
                            super::record_scan_ops(1);
                            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                                cdepth = cdepth.saturating_add(1);
                                j += 2;
                            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                                cdepth -= 1;
                                j += 2;
                            } else {
                                j += 1;
                            }
                        }
                        if cdepth > 0 {
                            break;
                        }
                        continue;
                    }
                    b'\'' => {
                        if let Some(lit_end) = char_literal_end_at(line, j)
                            && lit_end <= limit
                        {
                            j = lit_end;
                            continue;
                        }
                    }
                    b'r' if can_start_raw_string(line, j) => {
                        if let Some(raw_end) = scan_attr_raw_string(bytes, j, limit) {
                            j = raw_end;
                            continue;
                        }
                    }
                    b'#' if bytes.get(j + 1) == Some(&b'[') => break,
                    b'[' => {
                        depth += 1;
                        if depth > MAX_ATTR_DEPTH {
                            break;
                        }
                    }
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
    }
    let ident_limit = bytes.len().min((bracket_at + 1).saturating_add(MAX_ATTR_SCAN));
    let mut end = bracket_at + 1;
    while end < ident_limit && (is_ascii_ident_continue(bytes[end]) || bytes[end] == b':') {
        end += 1;
    }
    #[cfg(test)]
    super::record_scan_ops(end - (bracket_at + 1));
    Some(end)
}

pub(super) fn try_hex_color(bytes: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
        j += 1;
    }
    if !matches!(j - (i + 1), 3 | 4 | 6 | 8)
        || bytes.get(j).is_some_and(|&b| is_ascii_ident_continue(b))
    {
        return None;
    }
    Some(j)
}

pub(super) fn try_hash_directive(bytes: &[u8], i: usize) -> Option<(usize, bool)> {
    let start = i + 1;
    if !bytes.get(start).is_some_and(|&b| b.is_ascii_lowercase() || b == b'_') {
        return None;
    }
    let mut end = start + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_lowercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_')
    {
        end += 1;
    }
    if bytes.get(end).is_some_and(|&b| is_ascii_ident_continue(b)) {
        return None;
    }
    let word = std::str::from_utf8(&bytes[start..end]).ok()?;
    if PREPROC_DIRECTIVES.contains(word) {
        let is_odin_attr = matches!(
            word,
            "align"
                | "assert"
                | "bounds_check"
                | "caller_location"
                | "config"
                | "force_inline"
                | "force_no_inline"
                | "load"
                | "location"
                | "no_bounds_check"
                | "optional_ok"
                | "packed"
                | "partial"
                | "raw_union"
                | "shared_nil"
                | "simd"
                | "soa"
                | "type"
        );
        return Some((end, is_odin_attr));
    }
    None
}

pub(super) fn scan_number(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut j = start;
    if bytes[start] == b'0'
        && let Some(&prefix) = bytes.get(start + 1)
    {
        match prefix {
            b'x' | b'X' => {
                j += 2;
                while j < len && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_hexdigit) {
                    j += 1;
                    while j < len && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                        j += 1;
                    }
                }
                if matches!(bytes.get(j), Some(&b'p' | &b'P')) {
                    j = consume_exponent(bytes, j);
                }
                return consume_number_suffix(bytes, j);
            }
            b'b' | b'B' => {
                j += 2;
                while j < len && matches!(bytes[j], b'0' | b'1' | b'_') {
                    j += 1;
                }
                return consume_number_suffix(bytes, j);
            }
            b'o' | b'O' => {
                j += 2;
                while j < len && (matches!(bytes[j], b'0'..=b'7') || bytes[j] == b'_') {
                    j += 1;
                }
                return consume_number_suffix(bytes, j);
            }
            _ => {}
        }
    }
    while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
        j += 1;
    }
    if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) {
        j += 1;
        while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
            j += 1;
        }
    }
    if matches!(bytes.get(j), Some(&b'e' | &b'E')) {
        j = consume_exponent(bytes, j);
    }
    consume_number_suffix(bytes, j)
}

fn consume_exponent(bytes: &[u8], exp_at: usize) -> usize {
    let mut k = exp_at + 1;
    if matches!(bytes.get(k), Some(&b'+' | &b'-')) {
        k += 1;
    }
    if !bytes.get(k).is_some_and(u8::is_ascii_digit) {
        return exp_at;
    }
    while k < bytes.len() && (bytes[k].is_ascii_digit() || bytes[k] == b'_') {
        k += 1;
    }
    k
}

#[inline]
fn consume_number_suffix(bytes: &[u8], mut j: usize) -> usize {
    if bytes.get(j).is_some_and(|&b| is_ascii_ident_start(b)) {
        j += 1;
        while j < bytes.len() && is_ascii_ident_continue(bytes[j]) {
            j += 1;
        }
    }
    j
}

#[inline]
pub(super) fn is_call_suffix(bytes: &[u8], end: usize) -> bool {
    match bytes.get(end) {
        Some(&b'(') => true,
        Some(&b':') => bytes[end..].starts_with(b"::<"),
        Some(&b'!') => matches!(bytes.get(end + 1), Some(&b'(' | &b'[' | &b'{' | &b'<')),
        _ => false,
    }
}

const KW_HASH_LEN: usize = 1024;
const KW_HASH_MASK: usize = KW_HASH_LEN - 1;
const KW_HASH_SHIFT: u32 = 64 - KW_HASH_LEN.trailing_zeros();
const KW_MIN_LEN: usize = 2;
const KW_MAX_LEN: usize = 11;
const KW_MAX_PROBE_LIMIT: usize = 8;

const KW_TAG_CONTROL: u16 = 1;
const KW_TAG_CONST_BUILTIN: u16 = 2;
const KW_TAG_KEYWORD: u16 = 3;
const KW_TAG_KEYWORD_FN: u16 = 4;
const KW_TAG_TYPE: u16 = 5;
const KW_TAG_MASK: u16 = 0b111;
const KW_IDX_SHIFT: u32 = 3;

#[inline]
const fn read_u16_le(bytes: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u64
}

#[inline]
const fn read_u32_le(bytes: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as u64
}

#[inline]
const fn read_u64_le(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ])
}

/// Fibonacci hash over the overlapping LE prefix and suffix of a `2..=11`-byte slice, returning a
/// slot index in `0..KW_HASH_LEN`. Caller must ensure `len >= KW_MIN_LEN && start + len <= bytes.len()`.
#[inline]
const fn kw_hash_slot(bytes: &[u8], start: usize, len: usize) -> usize {
    let (lo, hi) = if len >= 8 {
        (read_u64_le(bytes, start), read_u64_le(bytes, start + len - 8))
    } else if len >= 4 {
        (read_u32_le(bytes, start), read_u32_le(bytes, start + len - 4))
    } else {
        (read_u16_le(bytes, start), read_u16_le(bytes, start + len - 2))
    };
    let mixed = lo ^ hi.rotate_left(31) ^ ((len as u64) << 56);
    (mixed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> KW_HASH_SHIFT) as usize
}

const fn pool_bytes_eq(pool: &[u8], a_start: usize, b_start: usize, len: usize) -> bool {
    let mut k = 0;
    while k < len {
        if pool[a_start + k] != pool[b_start + k] {
            return false;
        }
        k += 1;
    }
    true
}

const fn pool_eq_lit(pool: &[u8], start: usize, len: usize, lit: &[u8]) -> bool {
    if len != lit.len() {
        return false;
    }
    let mut k = 0;
    while k < len {
        if pool[start + k] != lit[k] {
            return false;
        }
        k += 1;
    }
    true
}

const fn kw_tag_for(pool: &[u8], idx: usize, start: usize, len: usize) -> u16 {
    if idx < BUILTIN_CONSTANTS.start {
        KW_TAG_CONTROL
    } else if idx < KEYWORDS.start {
        KW_TAG_CONST_BUILTIN
    } else if idx < BUILTIN_TYPES.start {
        let is_fn_def = pool_eq_lit(pool, start, len, b"def")
            || pool_eq_lit(pool, start, len, b"fn")
            || pool_eq_lit(pool, start, len, b"fun")
            || pool_eq_lit(pool, start, len, b"func")
            || pool_eq_lit(pool, start, len, b"function")
            || pool_eq_lit(pool, start, len, b"macro")
            || pool_eq_lit(pool, start, len, b"proc")
            || pool_eq_lit(pool, start, len, b"sub");
        if is_fn_def { KW_TAG_KEYWORD_FN } else { KW_TAG_KEYWORD }
    } else {
        KW_TAG_TYPE
    }
}

const fn build_kw_hash() -> ([u16; KW_HASH_LEN], usize) {
    assert!(KW_HASH_LEN.is_power_of_two());
    assert!(CONTROL_KEYWORDS.end == BUILTIN_CONSTANTS.start);
    assert!(BUILTIN_CONSTANTS.end == KEYWORDS.start);
    assert!(KEYWORDS.end == BUILTIN_TYPES.start);
    assert!(BUILTIN_TYPES.end < (1usize << (16 - KW_IDX_SHIFT)));
    assert!(BUILTIN_TYPES.end - CONTROL_KEYWORDS.start < KW_HASH_LEN);

    let pool = KW_POOL.as_bytes();
    let mut table = [0u16; KW_HASH_LEN];
    let mut max_probe = 0usize;
    let mut idx = CONTROL_KEYWORDS.start;
    while idx < BUILTIN_TYPES.end {
        let start = KW_OFFS_DATA[idx] as usize;
        let len = (KW_OFFS_DATA[idx + 1] as usize) - start;
        assert!(len >= KW_MIN_LEN && len <= KW_MAX_LEN);
        let packed = ((idx as u16) << KW_IDX_SHIFT) | kw_tag_for(pool, idx, start, len);
        assert!(packed != 0);

        let mut slot = kw_hash_slot(pool, start, len);
        let mut probe = 1usize;
        loop {
            let existing = table[slot];
            if existing == 0 {
                table[slot] = packed;
                break;
            }
            let prev_idx = (existing >> KW_IDX_SHIFT) as usize;
            let prev_start = KW_OFFS_DATA[prev_idx] as usize;
            let prev_len = (KW_OFFS_DATA[prev_idx + 1] as usize) - prev_start;
            assert!(prev_len != len || !pool_bytes_eq(pool, prev_start, start, len));
            slot = (slot + 1) & KW_HASH_MASK;
            probe += 1;
            assert!(probe <= KW_MAX_PROBE_LIMIT);
        }
        if probe > max_probe {
            max_probe = probe;
        }
        idx += 1;
    }
    (table, max_probe)
}

const KW_HASH_BUILD: ([u16; KW_HASH_LEN], usize) = build_kw_hash();
/// Compile-time open-addressed keyword table (`2 KiB`) over `KW_OFFS[23..272]`.
/// Each non-zero slot packs `(kw_idx << 3) | tag`; `0` marks an empty slot.
pub(super) const KW_HASH: [u16; 1024] = KW_HASH_BUILD.0;
#[cfg(test)]
pub(super) const KW_HASH_MAX_PROBE: usize = KW_HASH_BUILD.1;
// Single `.rodata` copy for runtime lookups (matches `langs.rs`).
static KW_HASH_TABLE: [u16; 1024] = KW_HASH;

const _: () = {
    assert!(KW_HASH_BUILD.1 >= 1 && KW_HASH_BUILD.1 <= KW_MAX_PROBE_LIMIT);
};

#[inline]
pub(super) fn lookup_keyword(word: &[u8]) -> Option<(Token, bool)> {
    let len = word.len();
    if len < KW_MIN_LEN || len > KW_MAX_LEN {
        return None;
    }
    let mut slot = kw_hash_slot(word, 0, len);
    loop {
        let entry = KW_HASH_TABLE[slot];
        if entry == 0 {
            return None;
        }
        let kw_idx = (entry >> KW_IDX_SHIFT) as usize;
        if kw_at(kw_idx).as_bytes() == word {
            return Some(match entry & KW_TAG_MASK {
                KW_TAG_CONTROL => (TOK_KEYWORD_CONTROL, false),
                KW_TAG_CONST_BUILTIN => (TOK_CONSTANT_BUILTIN, false),
                KW_TAG_KEYWORD => (TOK_KEYWORD, false),
                KW_TAG_KEYWORD_FN => (TOK_KEYWORD, true),
                _ => (TOK_TYPE, false),
            });
        }
        slot = (slot + 1) & KW_HASH_MASK;
    }
}

pub(super) fn classify_ident(
    word: &str,
    line_bytes: &[u8],
    end: usize,
    ctx: LexCtx,
) -> (Token, bool) {
    let wb = word.as_bytes();
    if ctx.after_dot {
        if word == "await" {
            return (TOK_KEYWORD_CONTROL, false);
        }
        if is_call_suffix(line_bytes, end) {
            return (TOK_FUNCTION, false);
        }
        if let Some(tok) = classify_ident_case(wb) {
            return (tok, false);
        }
        return (Token::NONE, false);
    }
    if let Some(hit) = lookup_keyword(wb) {
        return hit;
    }
    if let Some(tok) = classify_ident_case(wb) {
        return (tok, false);
    }
    if ctx.after_fn_kw || is_call_suffix(line_bytes, end) {
        return (TOK_FUNCTION, false);
    }
    (Token::NONE, false)
}

/// Classifies an ASCII-initial identifier (`wb[0]` is `[A-Za-z_]`) as a `SCREAMING_SNAKE`
/// constant or `PascalCase` type in one byte pass.
#[inline]
pub(super) fn classify_ident_case(wb: &[u8]) -> Option<Token> {
    if wb.len() < 2 {
        return None;
    }
    let first_upper = wb[0].is_ascii_uppercase();
    if !first_upper && wb[0] != b'_' {
        return None;
    }
    let mut has_upper = first_upper;
    let mut has_lower = false;
    let mut all_const_chars = true;
    for &b in &wb[1..] {
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_lowercase() {
            has_lower = true;
            all_const_chars = false;
        } else if !b.is_ascii_digit() && b != b'_' {
            all_const_chars = false;
        }
    }
    if all_const_chars && has_upper {
        Some(TOK_CONSTANT)
    } else if first_upper && has_lower {
        Some(TOK_TYPE)
    } else {
        None
    }
}
