//! Stateless span decoding and localized byte-range splicing for [`super::session_cache`].

use std::ops::Range;

use rune::text::CertifiedSpans;
use rune::{ColorSpan, SharedSpans, Span};
use rune_highlights::{LineEnding, LineStatus};

use crate::syntax::{Highlight, SyntaxSession, SyntaxTheme};

/// Start byte offset of the line containing `byte_pos` in `src` in `O(line_len)` time.
#[inline]
pub(super) fn line_start_in_str(src: &str, byte_pos: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = byte_pos.min(bytes.len());
    while i > 0 {
        let b = bytes[i - 1];
        if b == b'\n' || b == b'\r' {
            return i;
        }
        i -= 1;
    }
    0
}

/// Starting UTF-8 byte offset of 0-based `target_line` in `src` (LF / CRLF / CR aware, native scan).
pub(super) fn line_byte_offset_in_str(src: &str, target_line: usize) -> usize {
    if target_line == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    let mut line = 0usize;
    let mut i = 0usize;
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

pub(super) fn decode_session_lines(
    session: &mut SyntaxSession,
    lines: Range<usize>,
    start_byte: usize,
    mut emit: impl FnMut(&[Highlight], usize),
) -> usize {
    let lc = session.line_count();
    let start = lines.start.min(lc);
    let end = lines.end.min(lc).max(start);
    let mut byte_off = start_byte;
    let mut line_hl: Vec<Highlight> = Vec::new();
    for line in start..end {
        if session.line_highlights_into(line, &mut line_hl) == Some(LineStatus::Ready) && !line_hl.is_empty() {
            emit(&line_hl, byte_off);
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
    theme: &SyntaxTheme,
) -> (SharedSpans, usize) {
    if lines.start >= lines.end {
        return (SharedSpans::EMPTY, start_byte);
    }
    if !theme.has_weights() {
        let mut out: Vec<ColorSpan> = Vec::new();
        let end_b = decode_session_lines(session, lines, start_byte, |hl, off| {
            theme.append_color_spans(hl, off, &mut out);
        });
        (SharedSpans::from_color_shared(out.into()), end_b)
    } else {
        let mut out = CertifiedSpans::new();
        let end_b = decode_session_lines(session, lines, start_byte, |hl, off| {
            theme.append_certified_spans(hl, off, &mut out);
        });
        (SharedSpans::from_certified_shared(out), end_b)
    }
}

pub(super) fn splice_session_lines(
    session: &mut SyntaxSession,
    old: &SharedSpans,
    dirty_lines: Range<usize>,
    start_byte: usize,
    delta: isize,
    old_doc_len: usize,
    theme: &SyntaxTheme,
) -> (SharedSpans, usize) {
    let new_lc = session.line_count();
    let start_line = dirty_lines.start.min(new_lc);
    let end_line = dirty_lines.end.min(new_lc).max(start_line);
    if start_line == end_line && delta == 0 {
        return (old.clone(), start_byte);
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
        let mut mid: Vec<ColorSpan> = Vec::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, |hl, off| {
            theme.append_color_spans(hl, off, &mut mid);
        });
        let old_s = old.as_color_spans().unwrap_or(&[]);
        let oe = old_end_for(eb);
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        if delta == 0 && old_s[pre..suf_i] == mid.as_slice() {
            return (old.clone(), eb);
        }
        let suf = &old_s[suf_i..];
        let total = pre + mid.len() + suf.len();
        if total == 0 {
            return (SharedSpans::EMPTY, eb);
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&old_s[..pre]);
        out.extend_from_slice(&mid);
        if delta == 0 {
            out.extend_from_slice(suf);
        } else {
            for &sp in suf {
                if let (Ok(s), Ok(e)) = (u32::try_from(sp.start as isize + delta), u32::try_from(sp.end as isize + delta))
                    && s < e
                {
                    out.push(ColorSpan::new(s, e, sp.color));
                }
            }
        }
        (SharedSpans::from_color_shared(out.into()), eb)
    } else {
        let mut mid = CertifiedSpans::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, |hl, off| {
            theme.append_certified_spans(hl, off, &mut mid);
        });
        let old_s = old.as_slice();
        let oe = old_end_for(eb);
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        if delta == 0 && old_s[pre..suf_i] == mid.as_slice() {
            return (old.clone(), eb);
        }
        let suf = &old_s[suf_i..];
        let total = pre + mid.len() + suf.len();
        if total == 0 {
            return (SharedSpans::EMPTY, eb);
        }
        let mut out = CertifiedSpans::with_capacity(total);
        for sp in &old_s[..pre] {
            out.push(sp.clone());
        }
        for sp in mid.as_slice() {
            out.push(sp.clone());
        }
        if delta == 0 {
            for sp in suf {
                out.push(sp.clone());
            }
        } else {
            for sp in suf {
                if let (Ok(s), Ok(e)) = (u32::try_from(sp.start as isize + delta), u32::try_from(sp.end as isize + delta))
                    && s < e
                {
                    out.push(Span { start: s, end: e, ..sp.clone() });
                }
            }
        }
        (SharedSpans::from_certified_shared(out), eb)
    }
}