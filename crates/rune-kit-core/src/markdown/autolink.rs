//! Bare GFM autolinks (`https://…`, `http://…`, `www.…`) found in inline text.

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::*;
use crate::search::eq_byte;

/// Maximum entries retained per scratch buffer after an active thread trim hook fires.
const ACTIVE_TRIM_CAP: usize = 32;
/// Maximum entries retained per scratch buffer between calls in steady state.
const MAX_RETAINED_CAP: usize = 256;

/// Reusable scratch buffers for [`autolink_inline`], avoiding per-block heap allocations when
/// scanning inline text that contains candidate URL anchors.
#[derive(Default)]
struct AutolinkScratch {
    excluded: Vec<(usize, usize)>,
    merged_ex: Vec<(usize, usize)>,
    found: Vec<(usize, usize, String)>,
}

rune_core::tls::thread_local! {
    static AUTOLINK_SCRATCH: RefCell<Option<AutolinkScratch>> = const { RefCell::new(None) };
    static AUTOLINK_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static AUTOLINK_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_vec<T>(buf: &mut Vec<T>, max_cap: usize) -> bool {
    buf.clear();
    if buf.capacity() > max_cap {
        buf.shrink_to(max_cap);
        if buf.capacity() > max_cap {
            *buf = Vec::new();
        }
    }
    buf.capacity() > 0
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut AutolinkScratch, max_cap: usize) -> bool {
    let keep_excluded = clear_and_cap_vec(&mut scratch.excluded, max_cap);
    let keep_merged = clear_and_cap_vec(&mut scratch.merged_ex, max_cap);
    let keep_found = clear_and_cap_vec(&mut scratch.found, max_cap);
    keep_excluded || keep_merged || keep_found
}

fn park_scratch(scratch: AutolinkScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    AUTOLINK_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && AUTOLINK_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_autolink_scratch() {
    let epoch = AUTOLINK_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let taken = AUTOLINK_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let Some(mut scratch) = taken else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_autolink_scratch() {
    AUTOLINK_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = AUTOLINK_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_autolink_scratch);
    register_thread_rest_hook(release_autolink_scratch);
}

struct AutolinkScratchGuard {
    scratch: AutolinkScratch,
    rest_epoch: u64,
}

impl Drop for AutolinkScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if AUTOLINK_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        // Clear `found` before parking so no owned `String` heap buffers remain pinned in TLS.
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`AutolinkScratch`] taken from this thread's slot, or a fresh fallback
/// when entered re-entrantly, under borrow contention, or during TLS teardown.
fn with_autolink_scratch<R>(f: impl FnOnce(&mut AutolinkScratch) -> R) -> R {
    if !AUTOLINK_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = AUTOLINK_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = AUTOLINK_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = AutolinkScratchGuard { scratch, rest_epoch };
    debug_assert!(guard.scratch.excluded.is_empty());
    debug_assert!(guard.scratch.merged_ex.is_empty());
    debug_assert!(guard.scratch.found.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

/// Returns the smallest index in `start..end` where `bytes` holds `b':'`, or also `b'.'` when
/// `include_dot` is `true`, scanning 8 bytes per word via carry-free [`eq_byte`].
#[inline]
fn find_next_anchor(bytes: &[u8], start: usize, end: usize, include_dot: bool) -> Option<usize> {
    let (chunks, tail) = bytes[start..end].as_chunks::<8>();
    let mut base = start;
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        let mask = if include_dot { eq_byte(w, b':') | eq_byte(w, b'.') } else { eq_byte(w, b':') };
        if mask != 0 {
            return Some(base + (mask.trailing_zeros() >> 3) as usize);
        }
        base += 8;
    }
    for (offset, &b) in tail.iter().enumerate() {
        if b == b':' || (include_dot && b == b'.') {
            return Some(base + offset);
        }
    }
    None
}

/// If `bytes[pos] == b':'` anchors an ASCII case-insensitive `https://` or `http://` prefix wholly
/// within `min_start..limit` (with `pos >= min_start`), returns `(prefix_start, prefix_len)`.
#[inline]
fn match_http_at(bytes: &[u8], pos: usize, min_start: usize, limit: usize) -> Option<(usize, usize)> {
    if pos + 3 > limit || bytes[pos + 1] != b'/' || bytes[pos + 2] != b'/' {
        return None;
    }
    let avail = pos - min_start;
    if avail >= 5 && bytes[pos - 5..pos].eq_ignore_ascii_case(b"https") {
        return Some((pos - 5, 8));
    }
    if avail >= 4 && bytes[pos - 4..pos].eq_ignore_ascii_case(b"http") {
        return Some((pos - 4, 7));
    }
    None
}

/// If `bytes[pos]` (`b':'` or `b'.'`) anchors `https://`, `http://`, or lowercase `www.` wholly
/// within `min_start..limit` (with `pos >= min_start`), returns `(prefix_start, prefix_len, is_www)`.
#[inline]
fn match_bare_at(bytes: &[u8], pos: usize, min_start: usize, limit: usize) -> Option<(usize, usize, bool)> {
    if bytes[pos] == b':' {
        let (start, len) = match_http_at(bytes, pos, min_start, limit)?;
        return Some((start, len, false));
    }
    if pos - min_start >= 3 && bytes[pos - 3..pos] == *b"www" {
        return Some((pos - 3, 4, true));
    }
    None
}

/// Single-pass SWAR pre-scan returning `(has_http, has_www)` over `bytes`.
///
/// Stops as soon as an ASCII case-insensitive `http://` or `https://` is found, or as soon as
/// lowercase `www.` is found when `check_http_too` is `false`.
fn scan_anchor_hints(bytes: &[u8], check_www: bool, check_http_too: bool) -> (bool, bool) {
    let len = bytes.len();
    let min_len = if check_www { 4 } else { 7 };
    if len < min_len {
        return (false, false);
    }
    let mut scan_pos = if check_www { 3 } else { 4 };
    let mut has_www = false;
    while scan_pos < len {
        let want_dot = check_www && !has_www;
        let scan_end = if want_dot { len } else { len.saturating_sub(2) };
        if scan_pos >= scan_end {
            break;
        }
        let Some(pos) = find_next_anchor(bytes, scan_pos, scan_end, want_dot) else {
            break;
        };
        if bytes[pos] == b':' {
            if match_http_at(bytes, pos, 0, len).is_some() {
                return (true, has_www);
            }
        } else if pos >= 3 && bytes[pos - 3..pos] == *b"www" {
            if !check_http_too {
                return (false, true);
            }
            has_www = true;
        }
        scan_pos = pos + 1;
    }
    (false, has_www)
}

/// Scans `inl.text` for bare GFM autolinks in prose (`autolink_prose`) and HTTP(S) URLs inside
/// inline code spans (`autolink_code`), wiring matches into `inl.links` and `inl.spans`.
pub(super) fn autolink_inline(
    inl: &mut Inline,
    image_ranges: &[(usize, usize)],
    autolink_prose: bool,
    autolink_code: bool,
) {
    if !autolink_prose && !autolink_code {
        return;
    }
    let (has_http, has_www) = scan_anchor_hints(inl.text.as_bytes(), autolink_prose, autolink_code);
    if !has_http && !has_www {
        return;
    }

    with_autolink_scratch(|scratch| {
        if autolink_prose {
            scratch.excluded.extend(
                inl.spans
                    .iter()
                    .filter(|(_, _, st)| matches!(st, Style::Code | Style::CodePad | Style::Link | Style::Math))
                    .map(|&(a, b, _)| (a as usize, b as usize))
                    .chain(image_ranges.iter().copied()),
            );
            if scratch.excluded.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut scratch.excluded, |a, b| a.0 < b.0);
            }

            let mut cursor = 0;
            for &(ex_a, ex_b) in &scratch.excluded {
                if cursor < ex_a {
                    scan_bare_urls(&inl.text, cursor, ex_a, &mut scratch.found);
                }
                cursor = cursor.max(ex_b);
            }
            if cursor < inl.text.len() {
                scan_bare_urls(&inl.text, cursor, inl.text.len(), &mut scratch.found);
            }
        }

        if autolink_code && has_http && inl.spans.iter().any(|&(_, _, st)| st == Style::Code) {
            scratch.excluded.clear();
            scratch.excluded.extend(
                inl.spans
                    .iter()
                    .filter(|(_, _, st)| matches!(st, Style::Link | Style::Math))
                    .map(|&(a, b, _)| (a as usize, b as usize))
                    .chain(image_ranges.iter().copied()),
            );
            if scratch.excluded.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut scratch.excluded, |a, b| a.0 < b.0);
            }
            scratch.merged_ex.reserve(scratch.excluded.len());
            for &(ea, eb) in &scratch.excluded {
                match scratch.merged_ex.last_mut() {
                    Some(last) if ea <= last.1 => last.1 = last.1.max(eb),
                    _ => scratch.merged_ex.push((ea, eb)),
                }
            }

            for &(a32, b32, st) in &inl.spans {
                if st != Style::Code {
                    continue;
                }
                let (a, b) = (a32 as usize, b32 as usize);
                if a >= b || b > inl.text.len() {
                    continue;
                }
                let idx = scratch.merged_ex.partition_point(|&(ea, _)| ea < b);
                if idx > 0 && a < scratch.merged_ex[idx - 1].1 {
                    continue;
                }
                scan_code_urls(&inl.text, a, b, &mut scratch.found);
            }
        }

        if scratch.found.is_empty() {
            return;
        }
        let need_sort = !inl.links.is_empty() || scratch.found.len() > 1;
        for (start, end, dest) in scratch.found.drain(..) {
            if push_span(&mut inl.spans, start, end, Style::Link) {
                inl.links.push((start, end, dest));
            }
        }
        if need_sort {
            rune_core::sort::small_sort_unstable_by(&mut inl.links, |a, b| (a.0, a.1) < (b.0, b.1));
            // Keep `Style::Link` spans in `inl.spans` ordered by start byte to match `inl.links`.
            let mut k = 0;
            for sp in &mut inl.spans {
                if matches!(sp.2, Style::Link) && k < inl.links.len() {
                    if let (Ok(a), Ok(b)) = (u32::try_from(inl.links[k].0), u32::try_from(inl.links[k].1)) {
                        (sp.0, sp.1) = (a, b);
                    }
                    k += 1;
                }
            }
        }
    });
}

fn scan_bare_urls(text: &str, seg_start: usize, seg_end: usize, out: &mut Vec<(usize, usize, String)>) {
    let bytes = text.as_bytes();
    let mut cursor = seg_start;
    let mut scan_pos = seg_start + 3;
    while scan_pos < seg_end {
        let Some(pos) = find_next_anchor(bytes, scan_pos, seg_end, true) else {
            break;
        };
        let Some((i, prefix_len, is_www)) = match_bare_at(bytes, pos, cursor, seg_end) else {
            scan_pos = pos + 1;
            continue;
        };
        if !valid_autolink_prev(&text[..i], is_www) {
            cursor = i + prefix_len;
            scan_pos = cursor + 3;
            continue;
        }
        let rest = &text[i..seg_end];
        let raw_len = rest.find(is_url_terminator).unwrap_or(rest.len());
        let mut end = i + raw_len;
        trim_gfm_autolink(text, i, prefix_len, &mut end);
        let matched = &text[i..end];
        if valid_autolink_domain(&matched[prefix_len..], is_www) {
            let dest = if is_www { ["http://", matched].concat() } else { matched.to_owned() };
            out.push((i, end, dest));
            cursor = end;
        } else {
            cursor = i + prefix_len;
        }
        scan_pos = cursor + 3;
    }
}

/// Whether `before` allows a bare autolink to start immediately after it.
///
/// Rejects incomplete Markdown inline link/image destinations (`](`, `](<`) so streaming prefixes
/// stay plain until their closing `)` arrives, rejects ASCII word prefixes before `http(s)://`,
/// and rejects identifier/domain/email/path prefixes before `www.`. Non-ASCII characters (including
/// CJK text, fullwidth brackets, and typographic quotes) and ASCII prose punctuation (`:`, `=`,
/// `"`, `'`, `(`, `[`, `{`, etc.) are allowed.
fn valid_autolink_prev(before: &str, is_www: bool) -> bool {
    if before.ends_with("](") || before.ends_with("](<") {
        return false;
    }
    let Some(&prev) = before.as_bytes().last() else {
        return true;
    };
    if is_www {
        !prev.is_ascii_alphanumeric() && !matches!(prev, b'_' | b'.' | b'@' | b'/')
    } else {
        !prev.is_ascii_alphanumeric()
    }
}

/// Characters that immediately end a bare URL scan: whitespace, control characters, `<`, `>`, `"`,
/// CJK sentence punctuation and brackets, fullwidth/halfwidth punctuation, typographic quotes,
/// guillemets, ellipsis, em dash, and zero-width space.
fn is_url_terminator(c: char) -> bool {
    if c.is_ascii() {
        let b = c as u8;
        return b <= b' ' || matches!(b, b'<' | b'>' | b'"' | 0x7F);
    }
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            // CJK Symbols and Punctuation (excluding iteration/ideograph marks U+3005..=U+3007
                // and Katakana middle dot U+30FB, which can appear inside IRI paths).
                '\u{3001}'
                | '\u{3002}'
                | '\u{3008}'..='\u{3011}'
                | '\u{3014}'..='\u{301F}'
                // Fullwidth and halfwidth CJK punctuation and brackets.
                | '\u{FF01}'
                | '\u{FF02}'
                | '\u{FF07}'
                | '\u{FF08}'
                | '\u{FF09}'
                | '\u{FF0C}'
                | '\u{FF0E}'
                | '\u{FF1A}'
                | '\u{FF1B}'
                | '\u{FF1C}'
                | '\u{FF1E}'
                | '\u{FF1F}'
                | '\u{FF3B}'
                | '\u{FF3D}'
                | '\u{FF5B}'
                | '\u{FF5D}'
                | '\u{FF5E}'
                | '\u{FF5F}'
                | '\u{FF60}'
                | '\u{FF61}'..='\u{FF64}'
                // Typographic quotes, guillemets, ellipsis, em dash, and zero-width space.
                | '\u{00AB}'
                | '\u{00BB}'
                | '\u{200B}'
                | '\u{2014}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{201A}'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{201E}'
                | '\u{2026}'
                | '\u{2039}'
                | '\u{203A}'
        )
}

/// Returns `true` when `body` contains strictly more `close` bytes than `open` bytes.
#[inline]
fn has_unmatched_close(body: &str, open: u8, close: u8) -> bool {
    let mut opens = 0usize;
    let mut closes = 0usize;
    for b in body.bytes() {
        if b == open {
            opens += 1;
        } else if b == close {
            closes += 1;
        }
    }
    closes > opens
}

/// GFM 6.9 extended autolink path trailing-punctuation trimming.
fn trim_gfm_autolink(text: &str, start: usize, prefix_len: usize, end: &mut usize) {
    loop {
        let slice = &text[start..*end];
        if slice.len() <= prefix_len {
            break;
        }
        let Some(last) = slice.chars().next_back() else { break };
        if matches!(last, '?' | '!' | '.' | ',' | ':' | '*' | '_' | '~' | '\'' | '"') {
            *end -= last.len_utf8();
            continue;
        }
        if let Some(open) = match last {
            ')' => Some(b'('),
            ']' => Some(b'['),
            '}' => Some(b'{'),
            _ => None,
        } {
            if has_unmatched_close(&slice[prefix_len..], open, last as u8) {
                *end -= 1;
                continue;
            }
            break;
        }
        if last == ';' {
            let before_semi = &slice[..slice.len() - 1];
            if let Some(amp) = before_semi.rfind('&') {
                let entity = &before_semi[amp + 1..];
                if !entity.is_empty() && entity.bytes().all(|b| b.is_ascii_alphanumeric()) && amp >= prefix_len {
                    *end = start + amp;
                    continue;
                }
            }
            *end -= 1;
            continue;
        }
        break;
    }
}

/// Scans an inline code span `text[seg_start..seg_end]` for explicit `https://` and `http://`
/// URLs (never bare `www.` or non-HTTP(S) schemes), supporting both whole-span URLs and URLs
/// embedded inside commands or snippets while rejecting placeholders and omission ellipses.
fn scan_code_urls(text: &str, seg_start: usize, seg_end: usize, out: &mut Vec<(usize, usize, String)>) {
    let bytes = text.as_bytes();
    let scan_end = seg_end.saturating_sub(2);
    let mut cursor = seg_start;
    let mut scan_pos = seg_start + 4;
    while scan_pos < scan_end {
        let Some(pos) = find_next_anchor(bytes, scan_pos, scan_end, false) else {
            break;
        };
        let Some((i, prefix_len)) = match_http_at(bytes, pos, cursor, seg_end) else {
            scan_pos = pos + 1;
            continue;
        };
        if !valid_code_url_prev(&text[seg_start..i]) {
            cursor = i + prefix_len;
            scan_pos = cursor + 4;
            continue;
        }
        let rest = &text[i..seg_end];
        let single_quoted = i > seg_start && bytes[i - 1] == b'\'';
        let raw_len = rest
            .find(|c: char| is_url_terminator(c) || c == '\\' || (single_quoted && c == '\''))
            .unwrap_or(rest.len());
        let raw_end = i + raw_len;
        let raw_slice = &text[i..raw_end];
        let after_raw = &text[raw_end..seg_end];
        if has_code_url_placeholder_suffix(raw_slice, after_raw) {
            cursor = raw_end.max(i + prefix_len);
            scan_pos = cursor + 4;
            continue;
        }
        let mut end = raw_end;
        trim_code_url(text, i, prefix_len, &mut end);
        let matched = &text[i..end];
        if !matched.bytes().any(|b| matches!(b, b'{' | b'}' | b'$' | b'`'))
            && valid_code_autolink_domain(&matched[prefix_len..])
        {
            out.push((i, end, matched.to_owned()));
            cursor = end.max(i + prefix_len);
        } else {
            cursor = raw_end.max(i + prefix_len);
        }
        scan_pos = cursor + 4;
    }
}

fn valid_code_url_prev(before: &str) -> bool {
    before.as_bytes().last().is_none_or(|&prev| !prev.is_ascii_alphanumeric() && prev != b'_')
}

fn has_code_url_placeholder_suffix(raw_slice: &str, after_raw: &str) -> bool {
    // Reject attached `<placeholder>` directly continuing the URL token (while still allowing
    // HTML closing tags like `</span>` immediately after a URL inside markup).
    if after_raw.starts_with('<') && !after_raw.starts_with("</") {
        let rem_end = after_raw.find(char::is_whitespace).unwrap_or(after_raw.len());
        if after_raw[..rem_end].contains('>') {
            return true;
        }
    }
    // Reject omission ellipses (`...` or Unicode `…`) at the end of the pre-trim URL token,
    // even when followed by trailing punctuation or closing delimiters (e.g. `https://example.com/...,`).
    if after_raw.starts_with('\u{2026}') {
        return true;
    }
    let core = raw_slice.trim_end_matches([',', ';', ':', '!', '?', '\'', '"', ')', ']', '}']);
    core.ends_with("...")
}

/// Trims trailing sentence/code delimiters (`.`, `,`, `;`, `:`, `!`, `?`, `'`, `"`, and
/// unbalanced `)`, `]`, `}`) from a candidate URL inside an inline code span, preserving a
/// colon directly on the authority host so empty ports (`http://[::1]:`, `http://localhost:`)
/// fail domain validation.
fn trim_code_url(text: &str, start: usize, prefix_len: usize, end: &mut usize) {
    loop {
        let slice = &text[start..*end];
        if slice.len() <= prefix_len {
            break;
        }
        let Some(last) = slice.chars().next_back() else { break };
        if last == ':' {
            let body_before_colon = &slice[prefix_len..slice.len() - 1];
            if !body_before_colon.contains(['/', '?', '#']) {
                break;
            }
            *end -= 1;
            continue;
        }
        if matches!(last, '.' | ',' | ';' | '!' | '?' | '\'' | '"') {
            *end -= last.len_utf8();
            continue;
        }
        if let Some(open) = match last {
            ')' => Some(b'('),
            ']' => Some(b'['),
            '}' => Some(b'{'),
            _ => None,
        } {
            if has_unmatched_close(&slice[prefix_len..], open, last as u8) {
                *end -= 1;
                continue;
            }
        }
        break;
    }
}

/// Validates the authority/domain portion of an inline-code HTTP(S) URL, extending
/// [`valid_autolink_domain`] with valid bracketed IPv6 literals (`[::1]`, `[2001:db8::1]:8080`)
/// while leaving ordinary prose autolinking unchanged.
fn valid_code_autolink_domain(after_prefix: &str) -> bool {
    let host_end = after_prefix.find(['/', '?', '#']).unwrap_or(after_prefix.len());
    let host = &after_prefix[..host_end];
    if host.starts_with('[') {
        let Some(close) = host.find(']') else {
            return false;
        };
        let inner = &host[1..close];
        let rest_after = &host[close + 1..];
        if !rest_after.is_empty() {
            let Some(port) = rest_after.strip_prefix(':') else {
                return false;
            };
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    valid_autolink_domain(after_prefix, false)
}

/// Validates the authority/domain portion of a bare URL after `https://`, `http://`, or `www.`.
fn valid_autolink_domain(after_prefix: &str, is_www: bool) -> bool {
    let host_end = after_prefix.find(['/', '?', '#']).unwrap_or(after_prefix.len());
    let mut host = &after_prefix[..host_end];
    if let Some((h, port)) = host.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        host = h;
    }
    if host.is_empty()
        || !host.as_bytes()[0].is_ascii_alphanumeric()
        || host.ends_with('.')
        || host.ends_with('-')
        || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return false;
    }
    if is_www && !host.contains('.') {
        return false;
    }
    if host.contains("..") {
        return false;
    }
    // GFM 6.9: the last two domain segments must not contain underscores.
    if host.contains('.') && host.rsplit('.').take(2).any(|s| s.contains('_')) {
        return false;
    }
    true
}

#[cfg(test)]
fn autolink_scratch_stats() -> Option<[(usize, usize); 3]> {
    AUTOLINK_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some([
                (s.excluded.len(), s.excluded.capacity()),
                (s.merged_ex.len(), s.merged_ex.capacity()),
                (s.found.len(), s.found.capacity()),
            ])
        })
        .ok()
        .flatten()
}

#[cfg(test)]
fn autolink_scratch_rest_epoch() -> u64 {
    AUTOLINK_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
#[path = "autolink_tests.rs"]
mod tests;
