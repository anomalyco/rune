//! Source-span index populated during parsing for surgical [`crate::DocumentMut`] edits.

use alloc::string::String;
use alloc::vec::Vec;

use crate::error::Span;

/// Span metadata for a single `key = value` statement outside any array of tables.
#[derive(Clone, Debug)]
pub(crate) struct EntrySpan {
    /// Full decoded key path from the document root.
    pub(crate) path: Vec<String>,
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
    pub(crate) path: Vec<String>,
    /// Byte offset of `{`.
    pub(crate) open_brace: usize,
    /// Byte offset of `}`.
    pub(crate) close_brace: usize,
    /// Direct `key = value` statement spans in source order.
    pub(crate) entries: Vec<Span>,
}

/// Span metadata for the root section, a `[table]`, or an `[[array_of_tables]]` section.
#[derive(Clone, Debug)]
pub(crate) struct SectionSpan {
    /// Full decoded header path (`[]` for the root section).
    pub(crate) path: Vec<String>,
    /// Full line span of the `[header]` or `[[header]]` line (`None` for the root section).
    pub(crate) header_line: Option<Span>,
    /// Byte offset immediately after the last entry's line ending (or header line if empty).
    pub(crate) last_entry_end: usize,
    /// `true` for `[[array_of_tables]]` headers and sub-tables nested inside them.
    pub(crate) in_aot: bool,
}

/// Collection of recorded source spans for a parsed TOML document.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpanIndex {
    pub(crate) entries: Vec<EntrySpan>,
    pub(crate) inline_tables: Vec<InlineTableSpan>,
    pub(crate) sections: Vec<SectionSpan>,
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
