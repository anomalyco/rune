//! Stateless span decoding and incremental byte-range splicing for [`super::session_cache`].

use std::ops::Range;

use rune::text::CertifiedSpans;
use rune::{ColorSpan, SharedSpans, Span};
use rune_highlights::{LineEnding, LineStatus};

use crate::syntax::{Highlight, SyntaxSession, SyntaxTheme};

pub(super) fn decode_session_lines(
    session: &mut SyntaxSession,
    lines: Range<usize>,
    mut emit: impl FnMut(&[Highlight], usize),
) -> (usize, usize) {
    let lc = session.line_count();
    let start = lines.start.min(lc);
    let end = lines.end.min(lc).max(start);
    let mut byte_off = if start < lc { session.line_byte_offset(start).unwrap_or(0) } else { session.byte_len() };
    let start_byte = byte_off;
    let mut line_hl: Vec<Highlight> = Vec::new();
    for line in start..end {
        if session.line_highlights_into(line, &mut line_hl) == Some(LineStatus::Ready) && !line_hl.is_empty() {
            emit(&line_hl, byte_off);
        }
        let len = session.line_text(line).map_or(0, str::len);
        let term = session.line_ending(line).map_or(0, LineEnding::len_bytes);
        byte_off = byte_off.saturating_add(len + term);
    }
    (start_byte, byte_off)
}

pub(super) fn collect_range_spans(session: &mut SyntaxSession, lines: Range<usize>, theme: &SyntaxTheme) -> SharedSpans {
    if lines.start >= lines.end {
        return SharedSpans::EMPTY;
    }
    if !theme.has_weights() {
        let mut out: Vec<ColorSpan> = Vec::new();
        decode_session_lines(session, lines, |hl, off| theme.append_color_spans(hl, off, &mut out));
        SharedSpans::from_color_shared(out.into())
    } else {
        let mut out = CertifiedSpans::new();
        decode_session_lines(session, lines, |hl, off| theme.append_certified_spans(hl, off, &mut out));
        SharedSpans::from_certified_shared(out)
    }
}

pub(super) fn splice_session_lines(
    session: &mut SyntaxSession,
    old: &SharedSpans,
    dirty_lines: Range<usize>,
    delta: isize,
    old_doc_len: usize,
    theme: &SyntaxTheme,
) -> SharedSpans {
    let new_lc = session.line_count();
    let end_line = dirty_lines.end.min(new_lc);
    let old_end_for = |new_end_byte: usize| -> u32 {
        let raw = if end_line >= new_lc {
            old_doc_len
        } else {
            (new_end_byte as isize - delta).clamp(0, old_doc_len as isize) as usize
        };
        u32::try_from(raw).unwrap_or(u32::MAX)
    };
    if !theme.has_weights() {
        let mut mid: Vec<ColorSpan> = Vec::new();
        let (sb, eb) =
            decode_session_lines(session, dirty_lines, |hl, off| theme.append_color_spans(hl, off, &mut mid));
        let old_s = old.as_color_spans().unwrap_or(&[]);
        let (os, oe) = (u32::try_from(sb).unwrap_or(u32::MAX), old_end_for(eb));
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        let suf = &old_s[suf_i..];
        if pre + mid.len() + suf.len() == 0 {
            return SharedSpans::EMPTY;
        }
        let mut out = Vec::with_capacity(pre + mid.len() + suf.len());
        out.extend_from_slice(&old_s[..pre]);
        out.extend_from_slice(&mid);
        for &sp in suf {
            if let (Ok(s), Ok(e)) = (u32::try_from(sp.start as isize + delta), u32::try_from(sp.end as isize + delta))
                && s < e
            {
                out.push(ColorSpan::new(s, e, sp.color));
            }
        }
        SharedSpans::from_color_shared(out.into())
    } else {
        let mut mid = CertifiedSpans::new();
        let (sb, eb) =
            decode_session_lines(session, dirty_lines, |hl, off| theme.append_certified_spans(hl, off, &mut mid));
        let old_s = old.as_slice();
        let (os, oe) = (u32::try_from(sb).unwrap_or(u32::MAX), old_end_for(eb));
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        let suf = &old_s[suf_i..];
        if pre + mid.len() + suf.len() == 0 {
            return SharedSpans::EMPTY;
        }
        let mut out = CertifiedSpans::with_capacity(pre + mid.len() + suf.len());
        for sp in &old_s[..pre] {
            out.push(sp.clone());
        }
        for sp in mid.as_slice() {
            out.push(sp.clone());
        }
        for sp in suf {
            if let (Ok(s), Ok(e)) = (u32::try_from(sp.start as isize + delta), u32::try_from(sp.end as isize + delta))
                && s < e
            {
                out.push(Span { start: s, end: e, ..sp.clone() });
            }
        }
        SharedSpans::from_certified_shared(out)
    }
}