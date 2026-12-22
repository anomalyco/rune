//! Source-span index populated during parsing for surgical [`crate::DocumentMut`] edits.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::error::Span;

/// Compact CSR slice descriptor referencing a contiguous run of `(byte_offset, byte_len)`
/// entries inside [`SpanIndex::seg_spans`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PathSpan {
    /// Starting segment index in `SpanIndex::seg_spans`.
    pub(crate) start: u32,
    /// Number of decoded key segments in the path.
    pub(crate) len: u32,
}

impl PathSpan {
    /// Empty root path descriptor (`0` segments).
    pub(crate) const EMPTY: Self = Self { start: 0, len: 0 };

    /// Returns the number of segments in this path.
    #[inline]
    pub(crate) const fn len(self) -> usize {
        self.len as usize
    }

    /// Returns `true` when this path contains zero segments.
    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Returns the half-open index range into `SpanIndex::seg_spans`.
    #[inline]
    pub(crate) const fn range(self) -> Range<usize> {
        let start = self.start as usize;
        start..start + self.len as usize
    }
}

/// Span metadata for a single `key = value` statement outside any array of tables.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EntrySpan {
    /// Full decoded key path from the document root.
    pub(crate) path: PathSpan,
    /// Value expression span only (for in-place replacement).
    pub(crate) val_span: Span,
    /// Full line span including leading horizontal whitespace, trailing comment, and newline.
    /// `None` for entries inside an inline table.
    pub(crate) line_span: Option<Span>,
    /// Enclosing section index (`0` for the root headerless section); `None` inside inline tables.
    pub(crate) section_idx: Option<usize>,
    /// Enclosing inline table index and positional index inside its `entries`, if any.
    pub(crate) parent_inline: Option<(usize, usize)>,
}

/// Span metadata for an inline table `{ ... }` reachable by key path (not inside an array).
#[derive(Clone, Debug)]
pub(crate) struct InlineTableSpan {
    /// Full decoded key path from the document root.
    pub(crate) path: PathSpan,
    /// Byte offset of `{`.
    pub(crate) open_brace: usize,
    /// Byte offset of `}`.
    pub(crate) close_brace: usize,
    /// Direct `key = value` statement spans in source order.
    pub(crate) entries: Vec<Span>,
}

/// Span metadata for the root section, a `[table]`, or an `[[array_of_tables]]` section.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SectionSpan {
    /// Full decoded header path ([`PathSpan::EMPTY`] for the root section).
    pub(crate) path: PathSpan,
    /// Full line span of the `[header]` or `[[header]]` line (`None` for the root section).
    pub(crate) header_line: Option<Span>,
    /// Byte offset immediately after the last entry's line ending (or header line if empty).
    pub(crate) last_entry_end: usize,
    /// `true` for `[[array_of_tables]]` headers and sub-tables nested inside them.
    pub(crate) in_aot: bool,
}

const _: () = assert!(core::mem::size_of::<PathSpan>() == 8);
const _: () = assert!(!core::mem::needs_drop::<EntrySpan>());
const _: () = assert!(!core::mem::needs_drop::<SectionSpan>());

/// Collection of recorded source spans for a parsed TOML document.
///
/// Decoded key segments are appended once into `key_arena`, and `seg_spans` holds
/// `(byte_offset, byte_len)` pairs indexed by [`PathSpan`]. Extending a path from
/// an existing prefix copies only its `(u32, u32)` descriptors via
/// `extend_from_within` without duplicating ancestor key bytes.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpanIndex {
    pub(crate) entries: Vec<EntrySpan>,
    pub(crate) inline_tables: Vec<InlineTableSpan>,
    pub(crate) sections: Vec<SectionSpan>,
    pub(crate) key_arena: String,
    pub(crate) seg_spans: Vec<(u32, u32)>,
}

impl SpanIndex {
    /// Appends a path consisting of `prefix` followed by decoded `suffix` segments.
    ///
    /// Ancestor `(byte_offset, byte_len)` descriptors are copied via
    /// [`Vec::extend_from_within`] so ancestor key bytes are never duplicated in
    /// `key_arena`. Returns `None` without mutating `self` if the segment count or
    /// arena byte length would exceed `u32::MAX`.
    pub(crate) fn push_path(
        &mut self,
        prefix: PathSpan,
        suffix: &[Cow<'_, str>],
    ) -> Option<PathSpan> {
        if suffix.is_empty() {
            return Some(prefix);
        }
        let start = u32::try_from(self.seg_spans.len()).ok()?;
        let len = u32::try_from(prefix.len().checked_add(suffix.len())?).ok()?;
        let end_seg = start.checked_add(len)?;
        let base_bytes = u32::try_from(self.key_arena.len()).ok()?;
        let mut added_bytes = 0u32;
        for seg in suffix {
            added_bytes = added_bytes.checked_add(u32::try_from(seg.len()).ok()?)?;
        }
        let end_byte = base_bytes.checked_add(added_bytes)?;

        self.seg_spans.reserve((end_seg - start) as usize);
        self.seg_spans.extend_from_within(prefix.range());
        self.key_arena.reserve((end_byte - base_bytes) as usize);
        let mut cursor = base_bytes;
        for seg in suffix {
            let key: &str = seg.as_ref();
            let seg_len = u32::try_from(key.len()).ok()?;
            self.key_arena.push_str(key);
            self.seg_spans.push((cursor, seg_len));
            cursor += seg_len;
        }
        debug_assert_eq!(cursor, end_byte);
        Some(PathSpan { start, len })
    }

    /// Returns the number of decoded segments in `span`.
    #[inline]
    pub(crate) const fn path_len(&self, span: PathSpan) -> usize {
        span.len()
    }

    /// Returns the `i`-th decoded key segment of `span`.
    #[inline]
    #[track_caller]
    pub(crate) fn path_seg(&self, span: PathSpan, i: usize) -> &str {
        let (off, len) = self.seg_spans[span.range()][i];
        let start = off as usize;
        &self.key_arena[start..start + len as usize]
    }

    /// Iterates the decoded key segments of `span` in order.
    #[inline]
    pub(crate) fn path_iter(&self, span: PathSpan) -> impl ExactSizeIterator<Item = &str> {
        (0..span.len()).map(move |i| self.path_seg(span, i))
    }

    /// Returns `true` when `span` equals `parts` segment-for-segment.
    #[inline]
    pub(crate) fn path_eq(&self, span: PathSpan, parts: &[&str]) -> bool {
        span.len() == parts.len() && self.path_iter(span).zip(parts.iter()).all(|(a, b)| a == *b)
    }

    /// Returns `true` when `span` begins with every segment of `prefix`.
    #[inline]
    pub(crate) fn path_starts_with(&self, span: PathSpan, prefix: &[&str]) -> bool {
        span.len() >= prefix.len()
            && self
                .path_iter(span)
                .zip(prefix.iter())
                .all(|(a, b)| a == *b)
    }

    /// Returns `true` when `prefix` is a segment-wise prefix of `full`.
    #[inline]
    pub(crate) fn path_is_prefix(&self, prefix: PathSpan, full: &[&str]) -> bool {
        prefix.len() <= full.len()
            && self
                .path_iter(prefix)
                .zip(full.iter())
                .all(|(a, b)| a == *b)
    }
}

/// Expands `span` to include leading ASCII spaces/tabs and everything through the
/// terminating `\n` (or end of input if the final line lacks a trailing newline).
pub(crate) fn line_span_of(input: &str, span: Span) -> Span {
    let bytes = input.as_bytes();
    let mut start = span.start;
    while start > 0 && matches!(bytes[start - 1], b' ' | b'\t') {
        start -= 1;
    }
    let mut end = span.end;
    while end < bytes.len() && bytes[end] != b'\n' {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'\n' {
        end += 1;
    }
    Span::new(start, end)
}
