//! Stateless span decoding and localized in-place byte-range splicing for [`super::session_cache`].
//!
//! - When `delta == 0` and the dirty slice matches `mid`, returns the existing `SharedSpans`
//!   untouched (`0` allocations, `0` writes).
//! - When `old` is uniquely owned (`Rc::strong_count == 1`) and the span count is unchanged
//!   (`mid.len() == suf_i - pre`, the common case while typing inside an identifier, string, or
//!   comment), mutates the `Rc<[ColorSpan]>` / `Rc<[Span]>` directly in place via `Rc::get_mut`
//!   (`0` allocations, `0` prefix copies, `0` suffix shifts when `delta == 0`).
//! - When the total span count changes or `old` is still shared with a live frame / snapshot,
//!   updates a persistent `SpliceBuf` in place and publishes a CoW `Rc` snapshot.

use std::ops::Range;
use std::rc::Rc;

use rune::text::CertifiedSpans;
use rune::{ColorSpan, SharedSpans, Span};
use rune_highlights::{LineEnding, LineStatus};

use crate::syntax::{Highlight, SyntaxSession, SyntaxTheme};

/// Persistent owned backing buffer for CoW splicing when span count changes or `old` is shared.
/// Cleared on `trim_unused` / `rest` / snapshot swaps so `SYNTAX_GAUGE` stays exact.
#[derive(Default)]
pub(super) enum SpliceBuf {
    #[default]
    Empty,
    Color(Vec<ColorSpan>),
    Weighted(Rc<CertifiedSpans>),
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
            Self::Weighted(rc) => rc.capacity().saturating_mul(size_of::<Span>()),
        }
    }
}

/// Outcome of splicing dirty lines into a retained `SharedSpans`.
pub(super) struct SpliceOutcome {
    pub(super) spans: SharedSpans,
    pub(super) end_byte: usize,
    /// `true` when `old` was mutated in place (`Rc::get_mut`, zero reallocation), so `old` must
    /// not be rotated into `prev` as an earlier snapshot.
    pub(super) mutated_in_place: bool,
    /// `true` when `SpliceBuf` is synced with `spans`.
    pub(super) keep_buf: bool,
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
        let mut mid: Vec<ColorSpan> = Vec::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, |hl, off| {
            theme.append_color_spans(hl, off, &mut mid);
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
        // Zero-allocation in-place mutation when uniquely owned and span count is unchanged.
        if can_shift_in_place
            && old.try_edit_color_in_place(|slice| {
                slice[pre..suf_i].copy_from_slice(&mid);
                if delta != 0 {
                    for sp in &mut slice[suf_i..] {
                        sp.start = (sp.start as isize + delta) as u32;
                        sp.end = (sp.end as isize + delta) as u32;
                    }
                }
            })
        {
            return SpliceOutcome {
                spans: std::mem::take(old),
                end_byte: eb,
                mutated_in_place: true,
                keep_buf: false,
            };
        }
        let old_s = old.as_color_spans().unwrap_or(&[]);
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
        // CoW snapshot when span count changed or `old` is shared with a live frame / snapshot.
        let spans = if v.is_empty() {
            SharedSpans::EMPTY
        } else {
            SharedSpans::from_color_shared(Rc::from(v.as_slice()))
        };
        SpliceOutcome { spans, end_byte: eb, mutated_in_place: false, keep_buf: true }
    } else {
        let mut mid = CertifiedSpans::new();
        let eb = decode_session_lines(session, start_line..end_line, start_byte, false, |hl, off| {
            theme.append_certified_spans(hl, off, &mut mid);
        });
        let (pre, suf_i, unchanged, can_shift_in_place) = {
            let old_s = old.as_slice();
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
        // Zero-allocation in-place mutation when uniquely owned and span count is unchanged.
        if can_shift_in_place
            && old.try_edit_spans_in_place(|slice| {
                slice[pre..suf_i].clone_from_slice(mid.as_slice());
                if delta != 0 {
                    for sp in &mut slice[suf_i..] {
                        sp.start = (sp.start as isize + delta) as u32;
                        sp.end = (sp.end as isize + delta) as u32;
                    }
                }
            })
        {
            return SpliceOutcome {
                spans: std::mem::take(old),
                end_byte: eb,
                mutated_in_place: true,
                keep_buf: false,
            };
        }
        let old_s = old.as_slice();
        let mid_vec = mid.into_vec();
        let mid_len = mid_vec.len();
        let cert_rc = match buf {
            SpliceBuf::Weighted(rc) if rc.len() == old_s.len() => rc,
            _ => {
                *buf = SpliceBuf::Weighted(Rc::new(CertifiedSpans::from_spans(old_s.to_vec())));
                let SpliceBuf::Weighted(rc) = buf else { unreachable!() };
                rc
            }
        };
        let cert = Rc::make_mut(cert_rc);
        let mut v = std::mem::take(cert).into_vec();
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
        *cert = CertifiedSpans::from_spans(v);
        // CoW snapshot when span count changed or `old` is shared with a live frame / snapshot.
        let spans = if cert.is_empty() {
            SharedSpans::EMPTY
        } else {
            SharedSpans::from_certified_shared(cert.clone())
        };
        SpliceOutcome { spans, end_byte: eb, mutated_in_place: false, keep_buf: true }
    }
}