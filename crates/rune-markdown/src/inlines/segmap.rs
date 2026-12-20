//! Mapping between a contiguous inline buffer and exact UTF-8 offsets in the source slice.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::blocks::SpanLine;
use crate::event::Event;
use crate::util::{replace_nul, unescape_and_decode};

#[derive(Clone, Copy, Debug)]
struct Segment {
    buf_start: usize,
    buf_end: usize,
    src_start: usize,
    src_end: usize,
    /// True when `buf[buf_start..buf_end]` is byte-for-byte identical to `src[src_start..src_end]`.
    identity: bool,
}

/// Reusable backing storage for non-contiguous [`SegMap`] builds (multi-line spans with
/// stripped container prefixes or normalized line endings, and table cells containing `\|`).
#[derive(Default)]
pub(crate) struct SegScratch {
    buf: String,
    segments: Vec<Segment>,
}

#[cfg(test)]
impl SegScratch {
    pub(super) fn buf_addr_cap(&self) -> (usize, usize) {
        (self.buf.as_ptr().addr(), self.buf.capacity())
    }

    pub(super) fn segments_addr_cap(&self) -> (usize, usize) {
        (self.segments.as_ptr().addr(), self.segments.capacity())
    }
}

/// Contiguous view of an inline span (one or more stripped lines, or a table cell) paired
/// with an exact mapping back to source byte offsets.
///
/// Single-line spans, plain multi-line paragraphs without container prefixes, and table
/// cells without escaped pipes borrow `src` directly with zero heap allocation; non-contiguous
/// spans reuse the caller's [`SegScratch`].
#[derive(Clone, Copy)]
pub(crate) struct SegMap<'a, 'b> {
    src: &'a str,
    buf: &'b str,
    fast_base: Option<usize>,
    segments: &'b [Segment],
}

impl<'a, 'b> SegMap<'a, 'b> {
    /// Builds a zero-copy [`SegMap`] directly borrowing `src[start..end]`.
    #[inline]
    pub(crate) fn from_borrowed(src: &'a str, start: usize, end: usize) -> Self
    where
        'a: 'b,
    {
        Self {
            src,
            buf: &src[start..end],
            fast_base: Some(start),
            segments: &[],
        }
    }

    /// Builds a [`SegMap`] covering `lines`, joining them with `'\n'`.
    pub(crate) fn from_lines(
        src: &'a str,
        lines: &[SpanLine],
        scratch: &'b mut SegScratch,
    ) -> Self
    where
        'a: 'b,
    {
        if lines.is_empty() {
            return Self {
                src,
                buf: "",
                fast_base: Some(0),
                segments: &[],
            };
        }
        if lines.len() == 1 {
            let line = lines[0];
            return Self::from_borrowed(src, line.start, line.end);
        }
        let bytes = src.as_bytes();
        let contiguous = lines
            .windows(2)
            .all(|w| w[0].end + 1 == w[1].start && bytes[w[0].end] == b'\n');
        if contiguous {
            let start = lines[0].start;
            let end = lines[lines.len() - 1].end;
            return Self::from_borrowed(src, start, end);
        }
        let total: usize = lines.iter().map(|l| l.end - l.start + 1).sum();
        scratch.buf.clear();
        scratch.buf.reserve(total);
        scratch.segments.clear();
        scratch.segments.reserve(lines.len() * 2);
        for (idx, &line) in lines.iter().enumerate() {
            if idx > 0 {
                let prev = lines[idx - 1];
                let bs = scratch.buf.len();
                scratch.buf.push('\n');
                let is_lf = prev.nl_end == prev.end + 1 && bytes.get(prev.end) == Some(&b'\n');
                scratch.segments.push(Segment {
                    buf_start: bs,
                    buf_end: bs + 1,
                    src_start: prev.end,
                    src_end: prev.nl_end,
                    identity: is_lf,
                });
            }
            if line.start < line.end {
                let bs = scratch.buf.len();
                scratch.buf.push_str(&src[line.start..line.end]);
                scratch.segments.push(Segment {
                    buf_start: bs,
                    buf_end: scratch.buf.len(),
                    src_start: line.start,
                    src_end: line.end,
                    identity: true,
                });
            }
        }
        Self {
            src,
            buf: scratch.buf.as_str(),
            fast_base: None,
            segments: scratch.segments.as_slice(),
        }
    }

    /// Builds a [`SegMap`] for a GFM table cell, unescaping `\|` to `|` before inline
    /// parsing (including inside code spans) per GFM §4.10.
    pub(crate) fn from_table_cell(
        src: &'a str,
        start: usize,
        end: usize,
        has_escaped_pipe: bool,
        scratch: &'b mut SegScratch,
    ) -> Self
    where
        'a: 'b,
    {
        if !has_escaped_pipe || start >= end {
            return Self::from_borrowed(src, start, end);
        }
        let bytes = src.as_bytes();
        scratch.buf.clear();
        scratch.buf.reserve(end - start);
        scratch.segments.clear();
        let mut chunk_start = start;
        let mut i = start;
        while i < end {
            if bytes[i] == b'\\' && i + 1 < end && bytes[i + 1] == b'|' {
                if chunk_start < i {
                    let bs = scratch.buf.len();
                    scratch.buf.push_str(&src[chunk_start..i]);
                    scratch.segments.push(Segment {
                        buf_start: bs,
                        buf_end: scratch.buf.len(),
                        src_start: chunk_start,
                        src_end: i,
                        identity: true,
                    });
                }
                // Keep the `|` itself mapped 1-to-1 to `src[i + 1]`, dropping only the
                // immediately preceding `\` (even for `\\|`) to match `pulldown-cmark` 0.13.
                chunk_start = i + 1;
                i += 2;
                continue;
            }
            i += 1;
        }
        if chunk_start < end {
            let bs = scratch.buf.len();
            scratch.buf.push_str(&src[chunk_start..end]);
            scratch.segments.push(Segment {
                buf_start: bs,
                buf_end: scratch.buf.len(),
                src_start: chunk_start,
                src_end: end,
                identity: true,
            });
        }
        Self {
            src,
            buf: scratch.buf.as_str(),
            fast_base: None,
            segments: scratch.segments.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        self.buf
    }

    /// Maps the inclusive start offset `buf_pos` to its source byte offset.
    pub(crate) fn src_start(&self, buf_pos: usize) -> usize {
        if let Some(base) = self.fast_base {
            return base + buf_pos;
        }
        if self.segments.is_empty() {
            return 0;
        }
        let idx = self.segments.partition_point(|s| s.buf_end <= buf_pos);
        if let Some(seg) = self.segments.get(idx) {
            if seg.identity {
                seg.src_start + (buf_pos - seg.buf_start)
            } else {
                seg.src_start
            }
        } else {
            self.segments[self.segments.len() - 1].src_end
        }
    }

    /// Maps the exclusive end offset `buf_pos` to its source byte offset.
    pub(crate) fn src_end(&self, buf_pos: usize) -> usize {
        if buf_pos == 0 {
            return self.src_start(0);
        }
        if let Some(base) = self.fast_base {
            return base + buf_pos;
        }
        if self.segments.is_empty() {
            return 0;
        }
        let idx = self.segments.partition_point(|s| s.buf_end < buf_pos);
        if let Some(seg) = self.segments.get(idx) {
            if buf_pos <= seg.buf_start {
                seg.src_start
            } else if seg.identity {
                seg.src_start + (buf_pos - seg.buf_start)
            } else {
                seg.src_end
            }
        } else {
            self.segments[self.segments.len() - 1].src_end
        }
    }

    /// Maps `buf_start..buf_end` to the covering source byte range.
    #[inline]
    pub(crate) fn span(&self, buf_start: usize, buf_end: usize) -> Range<usize> {
        if buf_start >= buf_end {
            let at = self.src_start(buf_start);
            return at..at;
        }
        self.src_start(buf_start)..self.src_end(buf_end)
    }

    /// Borrows `buf[buf_start..buf_end]` directly from `src` when it lies within a single
    /// 1-to-1 identity segment, or returns a static `"\n"` for a normalized line ending.
    pub(crate) fn try_borrow(&self, buf_start: usize, buf_end: usize) -> Option<&'a str> {
        if buf_start >= buf_end {
            return Some("");
        }
        if let Some(base) = self.fast_base {
            return Some(&self.src[base + buf_start..base + buf_end]);
        }
        let idx = self.segments.partition_point(|s| s.buf_end <= buf_start);
        let seg = self.segments.get(idx)?;
        if buf_start >= seg.buf_start && buf_end <= seg.buf_end {
            if seg.identity {
                let off = buf_start - seg.buf_start;
                Some(&self.src[seg.src_start + off..seg.src_start + off + (buf_end - buf_start)])
            } else if &self.buf[buf_start..buf_end] == "\n" {
                Some("\n")
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Returns `buf[buf_start..buf_end]` as a `Cow<'a, str>` with `U+0000` replaced,
    /// borrowing directly from `src` whenever possible.
    pub(crate) fn to_cow(&self, buf_start: usize, buf_end: usize) -> Cow<'a, str> {
        if let Some(slice) = self.try_borrow(buf_start, buf_end) {
            replace_nul(slice)
        } else {
            Cow::Owned(replace_nul(&self.buf[buf_start..buf_end]).into_owned())
        }
    }

    /// Returns `src[self.span(buf_start, buf_end)]` verbatim (with `U+0000` replaced) when
    /// the covered segments tile that source range contiguously without skipped container
    /// prefixes or stripped escapes (preserving CRLF inside plain multi-line inline HTML to
    /// match `pulldown-cmark` 0.13); otherwise falls back to [`Self::to_cow`].
    pub(crate) fn to_raw_cow(&self, buf_start: usize, buf_end: usize) -> Cow<'a, str> {
        if buf_start >= buf_end {
            return Cow::Borrowed("");
        }
        if let Some(base) = self.fast_base {
            return replace_nul(&self.src[base + buf_start..base + buf_end]);
        }
        let mut idx = self.segments.partition_point(|s| s.buf_end <= buf_start);
        let mut expected_src: Option<usize> = None;
        let mut raw_start = 0usize;
        let mut raw_end = 0usize;
        while idx < self.segments.len() {
            let seg = self.segments[idx];
            if seg.buf_start >= buf_end {
                break;
            }
            let lo = buf_start.max(seg.buf_start);
            let hi = buf_end.min(seg.buf_end);
            if lo < hi {
                let (s, e) = if seg.identity {
                    let s = seg.src_start + (lo - seg.buf_start);
                    (s, s + (hi - lo))
                } else if lo == seg.buf_start && hi == seg.buf_end {
                    (seg.src_start, seg.src_end)
                } else {
                    return self.to_cow(buf_start, buf_end);
                };
                match expected_src {
                    None => raw_start = s,
                    Some(prev) if prev != s => return self.to_cow(buf_start, buf_end),
                    Some(_) => {}
                }
                expected_src = Some(e);
                raw_end = e;
            }
            idx += 1;
        }
        if expected_src.is_some() {
            replace_nul(&self.src[raw_start..raw_end])
        } else {
            Cow::Borrowed("")
        }
    }

    /// Returns `buf[buf_start..buf_end]` unescaped and entity-decoded, borrowing directly
    /// from `src` whenever possible.
    pub(crate) fn unescape_to_cow(&self, buf_start: usize, buf_end: usize) -> Cow<'a, str> {
        if let Some(slice) = self.try_borrow(buf_start, buf_end) {
            unescape_and_decode(slice)
        } else {
            Cow::Owned(unescape_and_decode(&self.buf[buf_start..buf_end]).into_owned())
        }
    }

    /// Emits `buf[buf_start..buf_end]` as one or more zero-copy [`Event::Text`] events,
    /// splitting only at segment boundaries.
    pub(crate) fn emit_text(
        &self,
        buf_start: usize,
        buf_end: usize,
        out: &mut Vec<(Event<'a>, Range<usize>)>,
    ) {
        if buf_start >= buf_end {
            return;
        }
        if let Some(base) = self.fast_base {
            let s = base + buf_start;
            let e = base + buf_end;
            out.push((Event::Text(replace_nul(&self.src[s..e])), s..e));
            return;
        }
        let mut idx = self.segments.partition_point(|s| s.buf_end <= buf_start);
        while idx < self.segments.len() {
            let seg = self.segments[idx];
            if seg.buf_start >= buf_end {
                break;
            }
            let lo = buf_start.max(seg.buf_start);
            let hi = buf_end.min(seg.buf_end);
            if lo < hi {
                if seg.identity {
                    let s = seg.src_start + (lo - seg.buf_start);
                    let e = s + (hi - lo);
                    out.push((Event::Text(replace_nul(&self.src[s..e])), s..e));
                } else {
                    let slice = &self.buf[lo..hi];
                    let cow = if slice == "\n" {
                        Cow::Borrowed("\n")
                    } else {
                        Cow::Owned(replace_nul(slice).into_owned())
                    };
                    out.push((Event::Text(cow), seg.src_start..seg.src_end));
                }
            }
            idx += 1;
        }
    }
}
