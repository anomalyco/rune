//! Stateless span decoding and localized in-place byte-range splicing for [`super::session_cache`].
//!
//! - When `delta == 0` and the dirty slice matches `mid`, returns the existing `SharedSpans`
//!   untouched (`0` allocations, `0` writes).
//! - For unweighted `ColorSharedVec(Rc<Vec<ColorSpan>>)`: when uniquely owned (`Rc::strong_count == 1`),
//!   splices in place via `try_splice_color_in_place` even when adding or removing spans (verifying
//!   only `mid` and boundary neighbors in `O(|mid|)`); legacy `ColorShared` keeps its equal-count
//!   in-place path; shared handles update a persistent `SpliceBuf` and publish a CoW `ColorSharedVec`.
//! - For weighted `SharedCertifiedVec(Rc<CertifiedSpans>)`: when uniquely owned, splices the inner
//!   `Vec<Span>` directly in place via `try_splice_certified_in_place` even when adding or removing
//!   spans (`0` `CertifiedSpans` clones, `0` `Rc` reallocations); when shared, performs a single CoW
//!   clone and in-place splice.

use std::cmp::Ordering;
use std::ops::Range;
use std::rc::Rc;

use rune::text::CertifiedSpans;
use rune::{ColorSpan, SharedSpans};
use rune_highlights::{LineEnding, LineStatus};

use crate::syntax::{Highlight, SyntaxSession, SyntaxTheme};

const MAX_MID_COLOR_CAP: usize = 512;
const MAX_LINE_HL_CAP: usize = 256;

/// Persistent scratch buffers for incremental syntax-highlight splicing.
///
/// `doc_color` holds the full-document `ColorSpan` CoW fallback when span count changes or `old` is
/// shared; `mid_color` (capped at 512 entries) and `line_hl` (capped at 256 entries) stay warm across
/// in-place commits when `doc_color` is dropped. All three are freed on `trim_unused` / `rest` /
/// empty documents / snapshot swaps so `SYNTAX_GAUGE` stays exact.
#[derive(Default)]
pub(super) struct SpliceBuf {
    doc_color: Vec<ColorSpan>,
    mid_color: Vec<ColorSpan>,
    line_hl: Vec<Highlight>,
}

impl SpliceBuf {
    /// Drops the full-document CoW fallback while keeping bounded `mid_color` and `line_hl` scratch
    /// warm across in-place keystrokes.
    #[inline]
    pub(super) fn drop_doc_color(&mut self) {
        self.doc_color = Vec::new();
    }

    #[inline]
    pub(super) fn clear_and_shrink(&mut self) {
        self.doc_color = Vec::new();
        self.mid_color = Vec::new();
        self.line_hl = Vec::new();
    }

    #[inline]
    fn reset_scratch(&mut self) {
        self.mid_color.clear();
        if self.mid_color.capacity() > MAX_MID_COLOR_CAP {
            self.mid_color.shrink_to(MAX_MID_COLOR_CAP);
        }
        self.line_hl.clear();
        if self.line_hl.capacity() > MAX_LINE_HL_CAP {
            self.line_hl.shrink_to(MAX_LINE_HL_CAP);
        }
    }

    #[inline]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.doc_color
            .capacity()
            .saturating_mul(size_of::<ColorSpan>())
            .saturating_add(self.mid_color.capacity().saturating_mul(size_of::<ColorSpan>()))
            .saturating_add(self.line_hl.capacity().saturating_mul(size_of::<Highlight>()))
    }
}

/// Outcome of splicing dirty lines into a retained `SharedSpans`.
pub(super) struct SpliceOutcome {
    pub(super) spans: SharedSpans,
    pub(super) end_byte: usize,
    /// `true` when `old` was mutated in place (`Rc::get_mut`, zero `Rc` reallocation), so `old`
    /// must not be rotated into `prev` as an earlier snapshot.
    pub(super) mutated_in_place: bool,
    /// `true` when `SpliceBuf::doc_color` is synced with `spans`.
    pub(super) keep_buf: bool,
}

/// Starting UTF-8 byte offset of 0-based `target_line` in `src` (LF / CRLF / CR aware, matching
/// `rune-highlights`'s line-splitting semantics).
pub(super) fn line_byte_offset_in_str(src: &str, target_line: usize) -> usize {
    line_offset_from(src, 0, 0, target_line)
}

/// Starting UTF-8 byte offset of 0-based `target_line` in `src`, advancing forward from a known
/// `(start_line, start_byte)` line boundary (LF / CRLF / CR aware, matching
/// [`line_byte_offset_in_str`]). Falls back to scanning from byte `0` when
/// `target_line < start_line`.
pub(super) fn line_offset_from(src: &str, start_line: usize, start_byte: usize, target_line: usize) -> usize {
    if target_line == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    let (mut line, mut i) = match target_line.cmp(&start_line) {
        Ordering::Less => (0, 0),
        Ordering::Equal => return start_byte.min(bytes.len()),
        Ordering::Greater => (start_line, start_byte.min(bytes.len())),
    };
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                i += 1;
                line += 1;
                if line == target_line {
                    return i;
                }
            }
            b'\r' => {
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                line += 1;
                if line == target_line {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Starting UTF-8 byte offset of the line `lines_back` lines before the line containing `anchor`
/// (clamped to `0`), matching [`line_byte_offset_in_str`]'s LF / CRLF / CR semantics.
///
/// An `anchor` splitting `\r\n` belongs to the line terminated by that CRLF pair, matching
/// `rune-highlights`'s `line_of_byte` semantics; `anchor > src.len()` is clamped to `src.len()`.
pub(super) fn line_start_before(src: &str, anchor: usize, lines_back: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = anchor.min(bytes.len());
    let mut rem = lines_back;
    while i > 0 {
        let prev = bytes[i - 1];
        if prev == b'\n' || (prev == b'\r' && bytes.get(i) != Some(&b'\n')) {
            if rem == 0 {
                return i;
            }
            rem -= 1;
            i -= if prev == b'\n' && i >= 2 && bytes[i - 2] == b'\r' { 2 } else { 1 };
        } else {
            i -= 1;
        }
    }
    0
}

pub(super) fn decode_session_lines(
    session: &mut SyntaxSession,
    lines: Range<usize>,
    start_byte: usize,
    include_pending: bool,
    line_hl: &mut Vec<Highlight>,
    mut emit: impl FnMut(&[Highlight], usize),
) -> usize {
    line_hl.clear();
    let lc = session.line_count();
    let start = lines.start.min(lc);
    let end = lines.end.min(lc).max(start);
    let mut byte_off = start_byte;
    for line in start..end {
        let keep = match session.line_highlights_into(line, line_hl) {
            Some(LineStatus::Ready) => true,
            Some(LineStatus::Pending) => include_pending,
            _ => false,
        };
        if keep && !line_hl.is_empty() {
            emit(line_hl, byte_off);
        }
        let len = session.line_text(line).map_or(0, str::len);
        let term = session.line_ending(line).map_or(0, LineEnding::len_bytes);
        byte_off = byte_off.saturating_add(len + term);
    }
    byte_off
}

pub(super) fn collect_range_spans(
    session: &mut SyntaxSession,
    lines: Range<usize>,
    start_byte: usize,
    include_pending: bool,
    theme: &SyntaxTheme,
) -> (SharedSpans, usize) {
    if lines.start >= lines.end {
        return (SharedSpans::EMPTY, start_byte);
    }
    let mut line_hl: Vec<Highlight> = Vec::new();
    if !theme.has_weights() {
        let mut out: Vec<ColorSpan> = Vec::new();
        let end_b = decode_session_lines(session, lines, start_byte, include_pending, &mut line_hl, |hl, off| {
            theme.append_color_spans(hl, off, &mut out);
        });
        (SharedSpans::from_color_vec(out), end_b)
    } else {
        let mut out = CertifiedSpans::new();
        let end_b = decode_session_lines(session, lines, start_byte, include_pending, &mut line_hl, |hl, off| {
            theme.append_certified_spans(hl, off, &mut out);
        });
        (SharedSpans::from_certified_rc(Rc::new(out)), end_b)
    }
}

#[inline]
fn suffix_shift_safe(first_start: Option<u32>, last_end: Option<u32>, delta: isize) -> bool {
    if delta < 0 {
        first_start.is_none_or(|s| s as isize + delta >= 0)
    } else if delta > 0 {
        last_end.is_none_or(|e| u32::try_from(e as isize + delta).is_ok())
    } else {
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn splice_session_lines(
    session: &mut SyntaxSession,
    old: &mut SharedSpans,
    buf: &mut SpliceBuf,
    dirty_lines: Range<usize>,
    start_byte: usize,
    delta: isize,
    old_doc_len: usize,
    theme: &SyntaxTheme,
) -> SpliceOutcome {
    let outcome =
        splice_session_lines_inner(session, old, buf, dirty_lines, start_byte, delta, old_doc_len, theme);
    buf.reset_scratch();
    outcome
}

fn splice_session_lines_inner(
    session: &mut SyntaxSession,
    old: &mut SharedSpans,
    buf: &mut SpliceBuf,
    dirty_lines: Range<usize>,
    start_byte: usize,
    delta: isize,
    old_doc_len: usize,
    theme: &SyntaxTheme,
) -> SpliceOutcome {
    let new_lc = session.line_count();
    let start_line = dirty_lines.start.min(new_lc);
    let end_line = dirty_lines.end.min(new_lc).max(start_line);
    if start_line == end_line && delta == 0 {
        return SpliceOutcome { spans: old.clone(), end_byte: start_byte, mutated_in_place: false, keep_buf: true };
    }
    let old_end_for = |new_end_byte: usize| -> u32 {
        let raw = if end_line >= new_lc {
            old_doc_len
        } else {
            (new_end_byte as isize - delta).clamp(0, old_doc_len as isize) as usize
        };
        u32::try_from(raw).unwrap_or(u32::MAX)
    };
    let os = u32::try_from(start_byte).unwrap_or(u32::MAX);

    if !theme.has_weights() {
        let SpliceBuf { doc_color: v, mid_color: mid, line_hl } = buf;
        mid.clear();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, line_hl, |hl, off| {
            theme.append_color_spans(hl, off, mid);
        });
        let (pre, suf_i, unchanged, can_shift_in_place) = {
            let old_s = old.as_color_spans().unwrap_or(&[]);
            let oe = old_end_for(eb);
            let pre = old_s.partition_point(|s| s.end <= os);
            let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
            let unchanged = delta == 0 && &old_s[pre..suf_i] == mid.as_slice();
            let suf = &old_s[suf_i..];
            let safe = suffix_shift_safe(suf.first().map(|s| s.start), suf.last().map(|s| s.end), delta);
            (pre, suf_i, unchanged, mid.len() == suf_i - pre && safe)
        };
        if unchanged {
            return SpliceOutcome { spans: old.clone(), end_byte: eb, mutated_in_place: false, keep_buf: true };
        }
        // Zero-clone in-place splice on uniquely owned `ColorSharedVec` (equal, growing, or
        // shrinking span counts, certified in `O(|mid|)`), or equal-count edit on `ColorShared`.
        let in_place = match old.try_splice_color_in_place(pre..suf_i, mid, delta) {
            Ok(true) => true,
            Ok(false) => {
                can_shift_in_place
                    && old.try_edit_color_in_place(|slice| {
                        slice[pre..suf_i].copy_from_slice(mid);
                        if delta != 0 {
                            for sp in &mut slice[suf_i..] {
                                sp.start = (sp.start as isize + delta) as u32;
                                sp.end = (sp.end as isize + delta) as u32;
                            }
                        }
                    })
            }
            Err(()) => false,
        };
        if in_place {
            return SpliceOutcome {
                spans: std::mem::take(old),
                end_byte: eb,
                mutated_in_place: true,
                keep_buf: false,
            };
        }
        let old_s = old.as_color_spans().unwrap_or(&[]);
        if v.len() != old_s.len() {
            v.clear();
            v.extend_from_slice(old_s);
        }
        if mid.len() == suf_i - pre {
            v[pre..suf_i].copy_from_slice(mid);
        } else {
            v.splice(pre..suf_i, mid.iter().copied());
        }
        if delta != 0 {
            let tail_start = pre + mid.len();
            let mut write = tail_start;
            for read in tail_start..v.len() {
                let sp = v[read];
                if let (Ok(s), Ok(e)) =
                    (u32::try_from(sp.start as isize + delta), u32::try_from(sp.end as isize + delta))
                    && s < e
                {
                    v[write] = ColorSpan::new(s, e, sp.color);
                    write += 1;
                }
            }
            v.truncate(write);
        }
        // CoW snapshot when span count changed or `old` is shared with a live frame / snapshot.
        let spans = if v.is_empty() {
            SharedSpans::EMPTY
        } else {
            SharedSpans::from_color_vec(v.clone())
        };
        SpliceOutcome { spans, end_byte: eb, mutated_in_place: false, keep_buf: true }
    } else {
        let mut mid = CertifiedSpans::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, &mut buf.line_hl, |hl, off| {
            theme.append_certified_spans(hl, off, &mut mid);
        });
        let (pre, suf_i, unchanged) = {
            let old_s = old.as_slice();
            let oe = old_end_for(eb);
            let pre = old_s.partition_point(|s| s.end <= os);
            let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
            let unchanged = delta == 0 && &old_s[pre..suf_i] == mid.as_slice();
            (pre, suf_i, unchanged)
        };
        if unchanged {
            return SpliceOutcome { spans: old.clone(), end_byte: eb, mutated_in_place: false, keep_buf: false };
        }
        let mut mid_vec = mid.into_vec();
        // Zero-clone in-place splice inside `Rc<CertifiedSpans>` when uniquely owned — works for
        // equal, growing, AND shrinking span counts without reallocating the `Rc`!
        if old.try_splice_certified_in_place(pre..suf_i, &mut mid_vec, delta) {
            return SpliceOutcome {
                spans: std::mem::take(old),
                end_byte: eb,
                mutated_in_place: true,
                keep_buf: false,
            };
        }
        // CoW path when `old` is shared with a live frame / snapshot: clone once, splice in place.
        let mut cert = match old.as_certified_rc() {
            Some(rc) => (**rc).clone(),
            None => CertifiedSpans::from_spans(old.as_slice().to_vec()),
        };
        cert.splice_in_place(pre..suf_i, mid_vec, delta);
        let spans = SharedSpans::from_certified_rc(Rc::new(cert));
        SpliceOutcome { spans, end_byte: eb, mutated_in_place: false, keep_buf: false }
    }
}

#[cfg(test)]
#[path = "splice_tests.rs"]
mod splice_tests;

#[cfg(test)]
mod offset_tests {
    use super::{line_byte_offset_in_str, line_offset_from, line_start_before};

    fn line_starts(src: &str) -> Vec<usize> {
        let bytes = src.as_bytes();
        let mut starts = vec![0];
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                i += 1;
                starts.push(i);
            } else if bytes[i] == b'\r' {
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                starts.push(i);
            } else {
                i += 1;
            }
        }
        starts
    }

    fn assert_all_offsets(src: &str, check_all_bytes: bool) {
        let starts = line_starts(src);
        let line_count = starts.len();
        assert_eq!(line_byte_offset_in_str(src, line_count), src.len(), "eof {src:?}");
        for line in 0..=line_count + 1 {
            let want = starts.get(line).copied().unwrap_or(src.len());
            assert_eq!(line_byte_offset_in_str(src, line), want, "abs {src:?} line={line}");
        }
        for anchor in (0..=src.len()).chain([src.len() + 3]) {
            if !check_all_bytes && anchor <= src.len() && !src.is_char_boundary(anchor) {
                continue;
            }
            let clamped = anchor.min(src.len());
            let cur = starts.partition_point(|&s| s <= clamped).saturating_sub(1);
            for back in 0..=line_count + 1 {
                let want = starts[cur.saturating_sub(back)];
                assert_eq!(line_start_before(src, anchor, back), want, "back {src:?} @{anchor} -{back}");
            }
        }
        for start_line in 0..=line_count + 1 {
            let start_byte = starts.get(start_line).copied().unwrap_or(src.len());
            for target_line in 0..=line_count + 1 {
                let want = starts.get(target_line).copied().unwrap_or(src.len());
                assert_eq!(
                    line_offset_from(src, start_line, start_byte, target_line),
                    want,
                    "fwd {src:?} {start_line}->{target_line}",
                );
            }
        }
    }

    #[test]
    fn offset_helpers_match_linear_scan_exhaustively() {
        const ALPHABET: [char; 3] = ['a', '\n', '\r'];
        let mut src = String::with_capacity(6);
        for len in 0..=6usize {
            let total = 3usize.pow(len as u32);
            for code in 0..total {
                src.clear();
                let mut v = code;
                for _ in 0..len {
                    src.push(ALPHABET[v % 3]);
                    v /= 3;
                }
                assert_all_offsets(&src, true);
            }
        }
    }

    #[test]
    fn offset_helpers_handle_utf8_and_trailing_eol_edges() {
        let cases = [
            "",
            "é",
            "a\n",
            "a\r\n",
            "a\r",
            "\r\r\n",
            "\n\r",
            "é\r\n🎉\rβ\n\n中",
            "let α = 1;\r\nlet β = 2;\r\n",
            "let α = 1;\rlet β = 2;\r",
        ];
        for src in cases {
            assert_all_offsets(src, false);
        }
        assert_eq!(line_start_before("é\r\n🎉", "é".len() + 1, 0), 0);
        assert_eq!(line_start_before("é\r\n🎉", "é".len() + 2, 0), "é\r\n".len());
        assert_eq!(line_start_before("é\r\n", "é\r\n".len(), 0), "é\r\n".len());
        assert_eq!(line_start_before("é\r\n", "é\r\n".len(), 1), 0);
        assert_eq!(line_start_before("é\r", "é\r".len(), 0), "é\r".len());
        assert_eq!(line_start_before("é\n", "é\n".len(), 0), "é\n".len());
        assert_eq!(line_start_before("é\n", 99, 0), "é\n".len());
    }
}
