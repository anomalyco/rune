//! Inline scanners for backticks, autolinks, raw HTML, bare URLs, and optional math.
//!
//! All scanners pair with [`FailCache`] and [`BacktickIndex`] to guarantee linear-time
//! behavior on adversarial inputs lacking closing delimiters.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::blocks::html::{TagScan, find_bytes, scan_close_tag, scan_open_tag_cached};
use crate::event::LinkType;
use crate::options::Options;
use crate::util::{SWAR_HI, SWAR_LO, SWAR_LO7, SWAR_SPACE, eq_byte, is_ascii_ws};

const TRIG_ALWAYS: u8 = 1 << 0;
const TRIG_STRIKE: u8 = 1 << 1;
const TRIG_MATH: u8 = 1 << 2;
const TRIG_AUTOLINK: u8 = 1 << 3;
const TRIG_SMART: u8 = 1 << 4;
const SEGMAP_TRIG_MASK: u8 = TRIG_ALWAYS | TRIG_STRIKE | TRIG_MATH;

/// Conservative per-byte mask of bytes that can alter a contiguous inline slice in
/// `parse_segmap`, `emit::emit_plain`, `emit::emit_text_segment`, or `util::replace_nul`.
///
/// Non-ASCII UTF-8 bytes (`0x80..=0xFF`) never trigger inline parsing, bare-URL detection,
/// smart punctuation, or NUL replacement, so they stay `0`.
pub(super) const PLAIN_TRIGGERS: [u8; 256] = {
    let mut t = [0u8; 256];
    let always = b"\0\n!&*<[\\]_`";
    let mut i = 0;
    while i < always.len() {
        t[always[i] as usize] |= TRIG_ALWAYS;
        i += 1;
    }
    t[b'~' as usize] |= TRIG_STRIKE;
    t[b'$' as usize] |= TRIG_MATH;
    // Every `scan::scan_bare_url` match (`http://`, `https://`, `www.`) requires at least one
    // `.` (both `www.` itself and `scan_gfm_domain`'s `seg_count >= 2` check). Keep this in
    // sync with `emit::emit_plain` and `scan::scan_bare_url` if email or other scheme
    // autolinks are added.
    t[b'.' as usize] |= TRIG_AUTOLINK;
    // `emit::emit_text_segment` rewrites only `...` and `--` runs when smart punctuation is on.
    t[b'.' as usize] |= TRIG_SMART;
    t[b'-' as usize] |= TRIG_SMART;
    t
};

/// Returns the active [`PLAIN_TRIGGERS`] bitmask for `options`.
#[inline]
pub(super) const fn plain_trigger_mask(options: Options) -> u8 {
    let mut mask = TRIG_ALWAYS;
    if options.contains(Options::ENABLE_STRIKETHROUGH) {
        mask |= TRIG_STRIKE;
    }
    if options.contains(Options::ENABLE_MATH) {
        mask |= TRIG_MATH;
    }
    if options.bare_autolinks() {
        mask |= TRIG_AUTOLINK;
    }
    if options.contains(Options::ENABLE_SMART_PUNCTUATION) {
        mask |= TRIG_SMART;
    }
    mask
}

/// Returns `true` only when every byte in `chunk` is guaranteed to have `PLAIN_TRIGGERS[b] == 0`.
///
/// Accepts ASCII space (`0x20`), `0x2F..=0x5A` excluding `<` (`0x3C`), `0x61..=0x7D`, and all
/// non-ASCII UTF-8 bytes (`0x80..=0xFF`). Every add operates on `lo7` (`<= 0x7F` per lane) so
/// no lane can carry into its neighbor; `high` sets bit 7 for non-ASCII lanes.
#[inline]
const fn chunk_is_plain_safe(chunk: [u8; 8]) -> bool {
    let w = u64::from_ne_bytes(chunk);
    let high = w & SWAR_HI;
    let lo7 = w & SWAR_LO7;
    let is_space = !(lo7 ^ SWAR_SPACE).wrapping_add(SWAR_LO7);
    let not_lt = (lo7 ^ (SWAR_LO * (b'<' as u64))).wrapping_add(SWAR_LO7);
    let ge_2f = lo7.wrapping_add(SWAR_LO * (0x80 - 0x2f));
    let lt_5b = !lo7.wrapping_add(SWAR_LO * (0x80 - 0x5b));
    let ge_61 = lo7.wrapping_add(SWAR_LO * (0x80 - 0x61));
    let lt_7e = !lo7.wrapping_add(SWAR_LO * (0x80 - 0x7e));
    let safe = high | is_space | (ge_2f & lt_5b & not_lt) | (ge_61 & lt_7e);
    (safe & SWAR_HI) == SWAR_HI
}

/// Returns the offset of the first byte in `bytes` matching `PLAIN_TRIGGERS[b] & mask != 0`.
#[inline]
pub(super) fn find_plain_trigger(bytes: &[u8], mask: u8) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        if !chunk_is_plain_safe(*chunk) {
            let base = idx * 8;
            for (lane, &b) in chunk.iter().enumerate() {
                if PLAIN_TRIGGERS[b as usize] & mask != 0 {
                    return Some(base + lane);
                }
            }
        }
    }
    let base = chunks.len() * 8;
    for (lane, &b) in tail.iter().enumerate() {
        if PLAIN_TRIGGERS[b as usize] & mask != 0 {
            return Some(base + lane);
        }
    }
    None
}

#[inline]
const fn is_segmap_special(b: u8) -> bool {
    b != 0 && PLAIN_TRIGGERS[b as usize] & SEGMAP_TRIG_MASK != 0
}

/// Returns the number of leading bytes in `bytes` with no dispatch arm in `parse_segmap`.
#[inline]
pub(super) fn skip_non_segmap_special(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        if !chunk_is_plain_safe(*chunk) {
            let base = idx * 8;
            for (lane, &b) in chunk.iter().enumerate() {
                if is_segmap_special(b) {
                    return base + lane;
                }
            }
        }
    }
    let base = chunks.len() * 8;
    for (lane, &b) in tail.iter().enumerate() {
        if is_segmap_special(b) {
            return base + lane;
        }
    }
    bytes.len()
}

/// Monotonic failure watermarks preventing repeated scans to EOF when a closer is absent.
#[derive(Default, PartialEq, Eq)]
pub(super) struct FailCache {
    pub(super) no_angle_close: usize,
    pub(super) no_link_angle_close: usize,
    pub(super) no_comment_close: usize,
    pub(super) no_pi_close: usize,
    pub(super) no_cdata_close: usize,
    pub(super) no_single_quote: usize,
    pub(super) no_double_quote: usize,
    pub(super) no_single_dollar: usize,
    pub(super) no_double_dollar: usize,
    pub(super) no_close_paren: usize,
    pub(super) no_close_bracket: usize,
}

impl FailCache {
    /// Resets every watermark to `0` so the cache can be reused for the next inline span.
    #[inline]
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(super) fn is_clean(&self) -> bool {
        *self == Self::default()
    }
}

const SMALL_BACKTICK_MAX: usize = 32;
const _: () = assert!(SMALL_BACKTICK_MAX <= u32::BITS as usize);

/// Monotonic backtick-closer index backed by inline fixed-size arrays for run lengths
/// `1..=32` (zero heap allocation in the common case), falling back to a single lazily
/// built `BTreeMap` only when a run longer than 32 backticks is queried.
///
/// Callers must pass monotonically non-decreasing `open_end` offsets positioned directly
/// after a maximal backtick run within the same `bytes` slice.
#[derive(Default)]
pub(super) struct BacktickIndex {
    small_cursor: [usize; SMALL_BACKTICK_MAX],
    small_last: [usize; SMALL_BACKTICK_MAX],
    /// Bitmask of `0..SMALL_BACKTICK_MAX` slots written since the last [`Self::clear`].
    small_dirty: u32,
    scanned_to_eof: bool,
    overflow_built: bool,
    overflow: BTreeMap<usize, (usize, Vec<(usize, usize)>)>,
}

impl BacktickIndex {
    /// Resets only the slots touched during the previous inline span (plus EOF/overflow flags).
    #[inline]
    pub(super) fn clear(&mut self) {
        let mut bits = self.small_dirty;
        while bits != 0 {
            let idx = bits.trailing_zeros() as usize;
            self.small_cursor[idx] = 0;
            self.small_last[idx] = 0;
            bits &= bits - 1;
        }
        self.small_dirty = 0;
        self.scanned_to_eof = false;
        if self.overflow_built {
            self.overflow.clear();
            self.overflow_built = false;
        }
    }

    #[cfg(test)]
    pub(super) fn is_clean(&self) -> bool {
        self.small_cursor == [0; SMALL_BACKTICK_MAX]
            && self.small_last == [0; SMALL_BACKTICK_MAX]
            && self.small_dirty == 0
            && !self.scanned_to_eof
            && !self.overflow_built
            && self.overflow.is_empty()
    }

    pub(super) fn find_close(
        &mut self,
        bytes: &[u8],
        open_end: usize,
        len: usize,
    ) -> Option<(usize, usize)> {
        if len == 0 || open_end >= bytes.len() {
            return None;
        }
        if len <= SMALL_BACKTICK_MAX {
            let idx = len - 1;
            if self.scanned_to_eof && self.small_last[idx] < open_end {
                return None;
            }
            let scan_from = open_end.max(self.small_cursor[idx]);
            let mut i = scan_from;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let start = i;
                    while i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    }
                    let run_len = i - start;
                    if run_len <= SMALL_BACKTICK_MAX {
                        let r_idx = run_len - 1;
                        if start > self.small_last[r_idx] {
                            self.small_last[r_idx] = start;
                            self.small_dirty |= 1u32 << r_idx;
                        }
                    }
                    if run_len == len {
                        self.small_cursor[idx] = start;
                        self.small_dirty |= 1u32 << idx;
                        return Some((start, i));
                    }
                } else {
                    i += 1;
                }
            }
            self.small_cursor[idx] = bytes.len();
            self.small_dirty |= 1u32 << idx;
            if scan_from == open_end {
                self.scanned_to_eof = true;
            }
            return None;
        }
        if !self.overflow_built {
            self.overflow_built = true;
            let mut i = open_end;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let start = i;
                    while i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    }
                    let run_len = i - start;
                    if run_len <= SMALL_BACKTICK_MAX {
                        let r_idx = run_len - 1;
                        if start > self.small_last[r_idx] {
                            self.small_last[r_idx] = start;
                            self.small_dirty |= 1u32 << r_idx;
                        }
                    } else {
                        self.overflow
                            .entry(run_len)
                            .or_insert_with(|| (0, Vec::new()))
                            .1
                            .push((start, i));
                    }
                } else {
                    i += 1;
                }
            }
            self.scanned_to_eof = true;
        }
        let (cursor, list) = self.overflow.get_mut(&len)?;
        while *cursor < list.len() && list[*cursor].0 < open_end {
            *cursor += 1;
        }
        list.get(*cursor).copied()
    }
}

/// Scans a CommonMark §6.5 URI or email autolink starting at `buf[start] == '<'`.
/// Returns `(link_type, inner_start, inner_end, total_end)`.
pub(super) fn scan_autolink(
    buf: &str,
    start: usize,
    cache: &mut FailCache,
) -> Option<(LinkType, usize, usize, usize)> {
    let bytes = buf.as_bytes();
    if start < cache.no_angle_close || bytes.get(start) != Some(&b'<') {
        return None;
    }
    let inner_start = start + 1;
    let mut i = inner_start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'>' {
            break;
        }
        if b <= 0x20 || b == 0x7F || b == b'<' {
            return None;
        }
        i += 1;
    }
    if i >= bytes.len() {
        cache.no_angle_close = bytes.len();
        return None;
    }
    let inner = &bytes[inner_start..i];
    if is_uri_autolink(inner) {
        return Some((LinkType::Autolink, inner_start, i, i + 1));
    }
    if is_email_autolink(inner) {
        return Some((LinkType::Email, inner_start, i, i + 1));
    }
    None
}

fn is_uri_autolink(inner: &[u8]) -> bool {
    let Some(colon) = inner.iter().position(|&b| b == b':') else {
        return false;
    };
    if colon < 2 || colon > 32 || !inner[0].is_ascii_alphabetic() {
        return false;
    }
    inner[1..colon]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

fn is_email_autolink(inner: &[u8]) -> bool {
    let Some(at) = inner.iter().position(|&b| b == b'@') else {
        return false;
    };
    if at == 0 || at + 1 >= inner.len() {
        return false;
    }
    let local = &inner[..at];
    let domain = &inner[at + 1..];
    if !local.iter().all(|&b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'/'
                    | b'='
                    | b'?'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'{'
                    | b'|'
                    | b'}'
                    | b'~'
                    | b'-'
            )
    }) {
        return false;
    }
    for label in domain.split(|&b| b == b'.') {
        if label.is_empty()
            || label.len() > 63
            || label[0] == b'-'
            || label[label.len() - 1] == b'-'
            || !label
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

/// Scans a CommonMark §6.6 raw inline HTML construct starting at `buf[start] == '<'`.
/// Returns the exclusive end offset in `buf`.
pub(super) fn scan_inline_html(buf: &str, start: usize, cache: &mut FailCache) -> Option<usize> {
    let bytes = buf.as_bytes();
    if start < cache.no_angle_close || bytes.get(start) != Some(&b'<') {
        return None;
    }
    let rest = &bytes[start..];
    if rest.starts_with(b"<!--") {
        // CommonMark 0.31.2 §6.6: `<!-->`, `<!--->`, or `<!--` not immediately followed
        // by `>` or `->` (both handled above), ending at the first `-->` (inner `--`
        // and nested `<!--` are permitted).
        if rest.starts_with(b"<!-->") {
            return Some(start + 5);
        }
        if rest.starts_with(b"<!--->") {
            return Some(start + 6);
        }
        if start < cache.no_comment_close {
            return None;
        }
        let Some(rel) = find_bytes(&rest[4..], b"-->") else {
            cache.no_comment_close = bytes.len();
            return None;
        };
        return Some(start + 4 + rel + 3);
    }
    if rest.starts_with(b"<?") {
        if start < cache.no_pi_close {
            return None;
        }
        let Some(rel) = find_bytes(&rest[2..], b"?>") else {
            cache.no_pi_close = bytes.len();
            return None;
        };
        return Some(start + 2 + rel + 2);
    }
    if rest.starts_with(b"<![CDATA[") {
        if start < cache.no_cdata_close {
            return None;
        }
        let Some(rel) = find_bytes(&rest[9..], b"]]>") else {
            cache.no_cdata_close = bytes.len();
            return None;
        };
        return Some(start + 9 + rel + 3);
    }
    if rest.len() >= 3 && rest[1] == b'!' && rest[2].is_ascii_alphabetic() {
        let Some(rel) = rest[2..].iter().position(|&b| b == b'>') else {
            cache.no_angle_close = bytes.len();
            return None;
        };
        return Some(start + 2 + rel + 1);
    }
    if rest.starts_with(b"</") {
        return scan_close_tag(rest).map(|len| start + len);
    }
    match scan_open_tag_cached(
        rest,
        start < cache.no_single_quote,
        start < cache.no_double_quote,
    ) {
        TagScan::Matched(len) => Some(start + len),
        TagScan::NoMatch => None,
        TagScan::EofAngle { saw_gt_in_quote } => {
            if !saw_gt_in_quote {
                cache.no_angle_close = bytes.len();
            }
            None
        }
        TagScan::EofSingleQuote => {
            cache.no_single_quote = bytes.len();
            None
        }
        TagScan::EofDoubleQuote => {
            cache.no_double_quote = bytes.len();
            None
        }
    }
}

/// Monotonic per-token cache for [`scan_bare_url`], avoiding repeated rescans across
/// failed candidates within the same whitespace/`<`-delimited token without hiding a
/// valid later candidate after an invalid prefix (such as `http://(https://ok.example`).
#[derive(Default)]
pub(super) struct BareUrlCache {
    slice_end: usize,
    token_end: usize,
    min_url_end: usize,
    bad_domain_end: usize,
}

enum DomainScan {
    Valid,
    Invalid(usize),
}

/// Returns the offset of the first `h`, `H`, `w`, or `W` byte in `bytes`, if any.
#[inline]
pub(super) fn find_bare_url_lead(bytes: &[u8]) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let lower = u64::from_le_bytes(*chunk) | SWAR_SPACE;
        let mask = eq_byte(lower, b'h') | eq_byte(lower, b'w');
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    for (lane, &b) in tail.iter().enumerate() {
        if matches!(b, b'h' | b'H' | b'w' | b'W') {
            return Some(base + lane);
        }
    }
    None
}

/// Scans a GFM §6.9 bare URL (`http://`, `https://`, or `www.`) at `start` within
/// `slice[..end]`. Returns `(url_end, prepend_http)`.
pub(super) fn scan_bare_url(
    slice: &str,
    start: usize,
    end: usize,
    cache: &mut BareUrlCache,
) -> Option<(usize, bool)> {
    let bytes = slice.as_bytes();
    if start > 0 {
        let prev = bytes[start - 1];
        if !is_ascii_ws(prev) && !matches!(prev, b'(' | b'*' | b'_' | b'~' | b'[') {
            return None;
        }
    }
    let rest = &bytes[start..end];
    let (prefix_len, prepend_http) = if rest.len() > 8
        && rest[..8].eq_ignore_ascii_case(b"https://")
    {
        (8, false)
    } else if rest.len() > 7 && rest[..7].eq_ignore_ascii_case(b"http://") {
        (7, false)
    } else if rest.len() > 4 && rest[..4].eq_ignore_ascii_case(b"www.") {
        (4, true)
    } else {
        return None;
    };
    let host_start = start + prefix_len;
    if cache.slice_end != end || start >= cache.token_end {
        let mut i = host_start;
        while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b'<' {
            i += 1;
        }
        cache.slice_end = end;
        cache.token_end = i;
        cache.min_url_end = trim_unconditional_tail(bytes, start, i);
        cache.bad_domain_end = 0;
    }
    let token_end = cache.token_end;
    let min_url_end = cache.min_url_end;
    if host_start >= min_url_end || host_start < cache.bad_domain_end {
        return None;
    }
    match scan_gfm_domain(bytes, host_start, min_url_end) {
        DomainScan::Valid => {}
        DomainScan::Invalid(fail_at) => {
            cache.bad_domain_end = fail_at;
            return None;
        }
    }
    let url_end = trim_url_tail(bytes, start, token_end);
    if url_end <= host_start {
        return None;
    }
    Some((url_end, prepend_http))
}

fn trim_unconditional_tail(bytes: &[u8], start: usize, mut end: usize) -> usize {
    while end > start {
        match bytes[end - 1] {
            b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b')' | b']' => end -= 1,
            b';' => {
                let mut k = end - 1;
                while k > start && bytes[k - 1].is_ascii_alphanumeric() {
                    k -= 1;
                }
                if k > start && k < end - 1 && bytes[k - 1] == b'&' {
                    end = k - 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    end
}

fn trim_url_tail(bytes: &[u8], start: usize, mut end: usize) -> usize {
    let mut paren_counts: Option<(usize, usize)> = None;
    let mut bracket_counts: Option<(usize, usize)> = None;
    loop {
        if end <= start {
            return end;
        }
        match bytes[end - 1] {
            b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' => end -= 1,
            ch @ (b')' | b']') => {
                let (open, counts) = if ch == b')' {
                    (b'(', &mut paren_counts)
                } else {
                    (b'[', &mut bracket_counts)
                };
                let (opens, closes) = counts.get_or_insert_with(|| {
                    let mut o = 0usize;
                    let mut c = 0usize;
                    for &b in &bytes[start..end] {
                        if b == open {
                            o += 1;
                        } else if b == ch {
                            c += 1;
                        }
                    }
                    (o, c)
                });
                if *closes > *opens {
                    *closes -= 1;
                    end -= 1;
                } else {
                    break;
                }
            }
            b';' => {
                let mut k = end - 1;
                while k > start && bytes[k - 1].is_ascii_alphanumeric() {
                    k -= 1;
                }
                if k > start && k < end - 1 && bytes[k - 1] == b'&' {
                    end = k - 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    end
}

fn scan_gfm_domain(bytes: &[u8], start: usize, limit: usize) -> DomainScan {
    let mut seg_count = 0usize;
    let mut last_two_underscore = [false; 2];
    let mut cur_len = 0usize;
    let mut cur_underscore = false;
    let mut i = start;
    while i < limit {
        let b = bytes[i];
        if matches!(b, b'/' | b'?' | b'#' | b':') {
            break;
        }
        if b == b'.' {
            if cur_len == 0 {
                return DomainScan::Invalid(i);
            }
            last_two_underscore[0] = last_two_underscore[1];
            last_two_underscore[1] = cur_underscore;
            seg_count += 1;
            cur_len = 0;
            cur_underscore = false;
        } else if b == b'_' {
            cur_underscore = true;
            cur_len += 1;
        } else if b.is_ascii_alphanumeric() || b == b'-' || b >= 0x80 {
            cur_len += 1;
        } else {
            return DomainScan::Invalid(i);
        }
        i += 1;
    }
    if cur_len == 0 {
        return DomainScan::Invalid(i);
    }
    last_two_underscore[0] = last_two_underscore[1];
    last_two_underscore[1] = cur_underscore;
    seg_count += 1;
    if seg_count >= 2 && !last_two_underscore[0] && !last_two_underscore[1] {
        DomainScan::Valid
    } else {
        DomainScan::Invalid(i)
    }
}

/// Scans `$...$` (inline) or `$$...$$` (display) math when [`crate::Options::ENABLE_MATH`]
/// is enabled. Returns `(is_display, inner_start, inner_end, total_end)`.
pub(super) fn scan_math(
    buf: &str,
    start: usize,
    end: usize,
    cache: &mut FailCache,
) -> Option<(bool, usize, usize, usize)> {
    let bytes = buf.as_bytes();
    if start >= end || bytes[start] != b'$' {
        return None;
    }
    if start + 1 < end && bytes[start + 1] == b'$' {
        if start < cache.no_double_dollar || start + 2 >= end {
            return None;
        }
        if bytes[start + 2] == b'$' {
            return (start + 3 < end && bytes[start + 3] == b'$')
                .then_some((true, start + 2, start + 2, start + 4));
        }
        let mut i = start + 2;
        while i + 1 < end {
            if bytes[i] == b'\\' {
                i += if i + 1 < end && bytes[i + 1].is_ascii() { 2 } else { 1 };
                continue;
            }
            if bytes[i] == b'$' {
                if bytes[i + 1] == b'$' {
                    return Some((true, start + 2, i, i + 2));
                }
                cache.no_double_dollar = cache.no_double_dollar.max(i.saturating_sub(1));
                return None;
            }
            i += 1;
        }
        cache.no_double_dollar = end;
        return None;
    }
    if start < cache.no_single_dollar || start + 1 >= end {
        return None;
    }
    if is_ascii_ws(bytes[start + 1]) {
        return None;
    }
    let mut i = start + 1;
    while i < end {
        if bytes[i] == b'\\' {
            i += if i + 1 < end && bytes[i + 1].is_ascii() { 2 } else { 1 };
            continue;
        }
        if bytes[i] == b'$' {
            if is_ascii_ws(bytes[i - 1]) {
                return None;
            }
            return Some((false, start + 1, i, i + 1));
        }
        i += 1;
    }
    cache.no_single_dollar = end;
    None
}
