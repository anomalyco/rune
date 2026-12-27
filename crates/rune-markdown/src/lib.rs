//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` CommonMark and
//! GitHub Flavored Markdown (GFM) parser.
//!
//! Produces a `pulldown-cmark`-compatible stream of [`Event`]s paired with exact UTF-8
//! byte offsets in the original source slice. Unmodified text, code spans, URLs, and
//! escaped characters borrow directly via [`alloc::borrow::Cow::Borrowed`].
//!
//! # Security & Complexity
//!
//! - Block and inline nesting depths are capped at [`MAX_NESTING_DEPTH`] (`128`);
//!   deeper markers are emitted as literal text instead of recursing.
//! - Block scanning, inline delimiter resolution, backtick matching, bracket matching,
//!   and HTML/autolink scanning are iterative with monotonic failure caches so hostile
//!   inputs (deeply nested `>`, `[`, `*`, unclosed backticks, or repeated unclosed tags)
//!   complete in linear time without stack overflow.
//! - Zero external dependencies, zero proc-macros, zero `unsafe` code, and no `std`
//!   requirement.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod blocks;
mod entities;
mod event;
mod inlines;
mod options;
mod util;

pub use blocks::root_table_rows;
pub use event::Alignment;
pub use event::BlockQuoteKind;
pub use event::CodeBlockKind;
pub use event::Event;
pub use event::HeadingLevel;
pub use event::LinkDef;
pub use event::LinkType;
pub use event::ReferenceDefinitions;
pub use event::Tag;
pub use event::TagEnd;
pub use options::Options;
pub use util::normalize_label;

use alloc::vec::IntoIter;
use core::iter::FusedIterator;
use core::ops::Range;

/// Default maximum nesting depth for block containers (blockquotes, lists, list items,
/// and footnote definitions) and maximum nesting depth for inline containers (emphasis,
/// strong, strikethrough, links, and images). Deeper delimiters are preserved as literal
/// text. Callers needing deeper block nesting can override the block limit via
/// [`Parser::new_ext_with_max_block_depth`].
pub const MAX_NESTING_DEPTH: usize = 128;

/// Markdown parser yielding [`Event`]s borrowed from the input slice.
#[derive(Clone, Debug)]
pub struct Parser<'a> {
    events: IntoIter<(Event<'a>, Range<usize>)>,
    refdefs: ReferenceDefinitions<'a>,
}

impl<'a> Parser<'a> {
    /// Creates a parser for `text` with plain CommonMark options ([`Options::empty`]).
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        Self::new_ext(text, Options::empty())
    }

    /// Creates a parser for `text` with the requested extension [`Options`].
    #[must_use]
    pub fn new_ext(text: &'a str, options: Options) -> Self {
        Self::new_ext_with_max_block_depth(text, options, MAX_NESTING_DEPTH)
    }

    /// Creates a parser for `text` with the requested extension [`Options`] and an
    /// explicit block-container nesting limit (`max_block_depth`).
    ///
    /// Inline nesting remains capped at [`MAX_NESTING_DEPTH`]. Deeper block containers
    /// are preserved as literal text without recursion.
    #[must_use]
    pub fn new_ext_with_max_block_depth(
        text: &'a str,
        options: Options,
        max_block_depth: usize,
    ) -> Self {
        let (events, refdefs) = blocks::parse(text, options, max_block_depth);
        Self {
            events: events.into_iter(),
            refdefs,
        }
    }

    /// Creates an inline-only parser for `text` with the requested extension [`Options`] and no
    /// link reference definitions.
    ///
    /// Block-level syntax (headings, lists, thematic breaks, indented code, fenced code, HTML
    /// blocks, and link reference definitions) is not parsed; line endings (`\n`, `\r\n`, `\r`)
    /// are split per CommonMark §2.1 with exact UTF-8 byte offsets.
    #[must_use]
    pub fn new_inline(text: &'a str, options: Options) -> Self {
        let empty = ReferenceDefinitions::new();
        Self::new_inline_with_refs(text, options, &empty)
    }

    /// Creates an inline-only parser for `text` resolving reference links against `refdefs`
    /// without parsing block structure or cloning `refdefs`.
    ///
    /// No link reference definitions are extracted from `text`, so
    /// [`Self::reference_definitions`] is always empty. Because inline-only input has no
    /// footnote definitions, `[^label]` remains literal text even when
    /// [`Options::ENABLE_FOOTNOTES`] is set.
    #[must_use]
    pub fn new_inline_with_refs(
        text: &'a str,
        options: Options,
        refdefs: &ReferenceDefinitions<'a>,
    ) -> Self {
        let events = inlines::parse_inline(text, options, refdefs);
        Self {
            events: events.into_iter(),
            refdefs: ReferenceDefinitions::new(),
        }
    }

    /// Returns all CommonMark §4.7 link reference definitions parsed from the input.
    ///
    /// Available immediately after construction, before consuming any events.
    #[must_use]
    pub fn reference_definitions(&self) -> &ReferenceDefinitions<'a> {
        &self.refdefs
    }

    /// Converts this parser into an iterator yielding `(Event, Range<usize>)` pairs,
    /// where every range bounds valid UTF-8 characters in the original input.
    #[must_use]
    pub fn into_offset_iter(self) -> OffsetIter<'a> {
        OffsetIter { inner: self.events }
    }
}

impl<'a> Iterator for Parser<'a> {
    type Item = Event<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.events.next().map(|(ev, _)| ev)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.events.size_hint()
    }
}

impl ExactSizeIterator for Parser<'_> {}
impl FusedIterator for Parser<'_> {}

/// Iterator over `(Event<'a>, Range<usize>)` pairs returned by [`Parser::into_offset_iter`].
#[derive(Clone, Debug)]
pub struct OffsetIter<'a> {
    inner: IntoIter<(Event<'a>, Range<usize>)>,
}

impl<'a> Iterator for OffsetIter<'a> {
    type Item = (Event<'a>, Range<usize>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl ExactSizeIterator for OffsetIter<'_> {}
impl FusedIterator for OffsetIter<'_> {}
