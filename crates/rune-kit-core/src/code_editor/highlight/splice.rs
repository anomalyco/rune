//! Stateless span decoding and localized in-place byte-range splicing for [`super::session_cache`].

use std::ops::Range;
use std::rc::Rc;

use rune::text::CertifiedSpans;
use rune::{ColorSpan, SharedSpans, Span};
use rune_highlights::{LineEnding, LineStatus};

use crate::syntax::{Highlight, SyntaxSession, SyntaxTheme};

/// Persistent owned backing buffer for localized in-place splicing across consecutive edits.
/// Kept synced with `EditorSyntaxMeta::current` during incremental edits/continuations and
/// cleared on `trim_unused` / `rest` / snapshots swaps so `SYNTAX_GAUGE` stays exact.
#[derive(Default)]
pub(super) enum SpliceBuf {
    #[default]
    Empty,
    Color(Vec<ColorSpan>),
    Weighted(Vec<Span>),
}

impl SpliceBuf {
    #[inline]
    pub(super) fn clear_and_shrink(&mut self) {
        *self = Self::Empty;
    }

    #[inline]
    pub(super) fn capacity_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Color(v) => v.capacity().saturating_mul(size_of::<ColorSpan>()),
            Self::Weighted(v) => v.capacity().saturating_mul(size_of::<Span>()),
        }
    }
}

/// Starting UTF-8 byte offset of 0-based `target_line` in `src` (LF / CRLF / CR aware, matching
/// `rune-highlights`'s line-splitting semantics).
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
    include_pending: bool,
    mut emit: impl FnMut(&[Highlight], usize),
) -> usize {
    let lc = session.line_count();
    let start = lines.start.min(lc);
    let end = lines.end.min(lc).max(start);
    let mut byte_off = start_byte;
    let mut line_hl: Vec<Highlight> = Vec::new();
    for line in start..end {
        let keep = match session.line_highlights_into(line, &mut line_hl) {
            Some(LineStatus::Ready) => true,
            Some(LineStatus::Pending) => include_pending,
            _ => false,
        };
        if keep && !line_hl.is_empty() {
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
    include_pending: bool,
    theme: &SyntaxTheme,
) -> (SharedSpans, usize) {
    if lines.start >= lines.end {
        return (SharedSpans::EMPTY, start_byte);
    }
    if !theme.has_weights() {
        let mut out: Vec<ColorSpan> = Vec::new();
        let end_b = decode_session_lines(session, lines, start_byte, include_pending, |hl, off| {
            theme.append_color_spans(hl, off, &mut out);
        });
        (SharedSpans::from_color_shared(out.into()), end_b)
    } else {
        let mut out = CertifiedSpans::new();
        let end_b = decode_session_lines(session, lines, start_byte, include_pending, |hl, off| {
            theme.append_certified_spans(hl, off, &mut out);
        });
        (SharedSpans::from_certified_shared(out), end_b)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn splice_session_lines(
    session: &mut SyntaxSession,
    old: &SharedSpans,
    buf: &mut SpliceBuf,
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
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, |hl, off| {
            theme.append_color_spans(hl, off, &mut mid);
        });
        let old_s = old.as_color_spans().unwrap_or(&[]);
        let oe = old_end_for(eb);
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        if delta == 0 && &old_s[pre..suf_i] == mid.as_slice() {
            return (old.clone(), eb);
        }
        let v = match buf {
            SpliceBuf::Color(v) if v.len() == old_s.len() => v,
            _ => {
                *buf = SpliceBuf::Color(old_s.to_vec());
                let SpliceBuf::Color(v) = buf else { unreachable!() };
                v
            }
        };
        if mid.len() == suf_i - pre {
            v[pre..suf_i].copy_from_slice(&mid);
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
        let spans = if v.is_empty() {
            SharedSpans::EMPTY
        } else {
            // Immutable CoW snapshot for the shared view/node handle while `buf` retains capacity.
            SharedSpans::from_color_shared(Rc::from(v.as_slice()))
        };
        (spans, eb)
    } else {
        let mut mid = CertifiedSpans::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, |hl, off| {
            theme.append_certified_spans(hl, off, &mut mid);
        });
        let old_s = old.as_slice();
        let oe = old_end_for(eb);
        let pre = old_s.partition_point(|s| s.end <= os);
        let suf_i = old_s.partition_point(|s| s.start < oe).max(pre);
        if delta == 0 && &old_s[pre..suf_i] == mid.as_slice() {
            return (old.clone(), eb);
        }
        let mid_vec = mid.into_vec();
        let mid_len = mid_vec.len();
        let v = match buf {
            SpliceBuf::Weighted(v) if v.len() == old_s.len() => v,
            _ => {
                *buf = SpliceBuf::Weighted(old_s.to_vec());
                let SpliceBuf::Weighted(v) = buf else { unreachable!() };
                v
            }
        };
        v.splice(pre..suf_i, mid_vec);
        if delta != 0 {
            let tail_start = pre + mid_len;
            let mut write = tail_start;
            for read in tail_start..v.len() {
                let st = v[read].start as isize + delta;
                let en = v[read].end as isize + delta;
                if let (Ok(s), Ok(e)) = (u32::try_from(st), u32::try_from(en))
                    && s < e
                {
                    if write != read {
                        v[write] = v[read].clone();
                    }
                    v[write].start = s;
                    v[write].end = e;
                    write += 1;
                }
            }
            v.truncate(write);
        }
        let spans = if v.is_empty() {
            SharedSpans::EMPTY
        } else {
            SharedSpans::from_certified_shared(CertifiedSpans::from_spans(v.clone()))
        };
        (spans, eb)
    }
}