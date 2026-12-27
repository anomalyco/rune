//! Zero-chrome, parser-agnostic headless Markdown rendering contract with pluggable slots for code
//! blocks, diagrams, math, and inline images, source-range search highlights keyed for
//! [`rune::Tx::scroll_center_highlight_in`], read-only or interactive GFM task toggles, and
//! type-erased primary + secondary link handlers.
//!
//! This module introduces **zero** external crate dependencies: `rune-headless` remains
//! `rune`-only. Callers populate [`MarkdownDocument`] from `pulldown-cmark`, a streaming parser,
//! or any custom AST and supply visual slot closures through [`MarkdownSlots`].

mod slots;

pub use slots::{
    CodeBlockCtx, CodeBlockSlot, DiagramBlockCtx, DiagramSlot, HeadingSlot, InlineImageCtx,
    InlineImageSlot, MarkdownSlots, MathBlockCtx, MathSlot, ParagraphSlot, TaskBoxSlot,
    TaskToggleHandler, aria_markdown_document, aria_markdown_heading, aria_markdown_task,
};

use std::ops::Range;

use rune::Tx;

/// Table column text alignment from GFM Markdown tables.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarkdownAlignment {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// Three-state GFM task-list checkbox (`[ ]`, `[~]`, `[x]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarkdownTaskState {
    /// Unchecked (`- [ ]`).
    #[default]
    Open,
    /// In-progress / indeterminate (`- [~]`).
    Active,
    /// Completed (`- [x]` / `- [X]`).
    Done,
}

impl MarkdownTaskState {
    /// Converts a boolean `checked` value into `Done` or `Open`.
    pub const fn from_checked(checked: bool) -> Self {
        if checked { Self::Done } else { Self::Open }
    }

    /// Returns `true` when [`Self::Done`].
    pub const fn is_done(self) -> bool {
        matches!(self, Self::Done)
    }

    /// Canonical 3-byte ASCII Markdown marker (`"[ ]"`, `"[~]"`, or `"[x]"`).
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Open => "[ ]",
            Self::Active => "[~]",
            Self::Done => "[x]",
        }
    }

    /// Parses a 3-byte task marker (`[ ]`, `[~]`, `[x]`, `[X]`).
    pub fn parse_marker(s: &str) -> Option<Self> {
        match s {
            "[ ]" => Some(Self::Open),
            "[~]" => Some(Self::Active),
            "[x]" | "[X]" => Some(Self::Done),
            _ => None,
        }
    }

    /// Binary toggle used by standard checkbox activation (`Open | Active -> Done`, `Done -> Open`).
    pub const fn toggle(self) -> Self {
        match self {
            Self::Open | Self::Active => Self::Done,
            Self::Done => Self::Open,
        }
    }

    /// Three-state cycle (`Open -> Active -> Done -> Open`).
    pub const fn cycle(self) -> Self {
        match self {
            Self::Open => Self::Active,
            Self::Active => Self::Done,
            Self::Done => Self::Open,
        }
    }
}

/// Rewrites the 3-byte task marker (`[ ]`, `[~]`, `[x]`, or `[X]`) starting at UTF-8 byte offset
/// `byte_offset` in `source` to `next.marker()`.
///
/// Returns `None` if `byte_offset..byte_offset + 3` is out of bounds, falls inside a multi-byte
/// UTF-8 character, or does not hold a valid task marker.
pub fn apply_task_toggle(
    source: &str,
    byte_offset: usize,
    next: MarkdownTaskState,
) -> Option<String> {
    let end = byte_offset.checked_add(3)?;
    let slice = source.get(byte_offset..end)?;
    MarkdownTaskState::parse_marker(slice)?;
    let mut out = String::with_capacity(source.len());
    out.push_str(&source[..byte_offset]);
    out.push_str(next.marker());
    out.push_str(&source[end..]);
    Some(out)
}

/// Inline node inside a [`MarkdownBlock`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarkdownInline {
    /// Plain text run with its UTF-8 byte range in the original Markdown source.
    Text { text: String, source: Range<usize> },
    /// Inline code span.
    Code { text: String, source: Range<usize> },
    /// Emphasized inline span (`*...*`).
    Emphasis(Vec<MarkdownInline>),
    /// Strong inline span (`**...**`).
    Strong(Vec<MarkdownInline>),
    /// Strikethrough inline span (`~~...~~`).
    Strikethrough(Vec<MarkdownInline>),
    /// Hyperlink with destination URL, optional title, and child inlines.
    Link {
        url: String,
        title: Option<String>,
        children: Vec<MarkdownInline>,
        source: Range<usize>,
    },
    /// Inline image routed to [`MarkdownSlots::image_slot`] when supplied.
    Image {
        url: String,
        alt: String,
        title: Option<String>,
        source: Range<usize>,
    },
    /// Inline math expression (`$...$`).
    InlineMath { tex: String, source: Range<usize> },
    /// Soft line break (typically rendered as a space).
    SoftBreak,
    /// Hard line break (`\n`).
    HardBreak,
}

impl MarkdownInline {
    /// Extracts concatenated plain text from a slice of inline nodes (for accessible labels or
    /// fallback text rendering).
    ///
    /// Traverses nested inline containers iteratively on the heap so arbitrarily deep inline
    /// trees run in `O(1)` call stack.
    pub fn plain_text(inlines: &[MarkdownInline]) -> String {
        let mut out = String::new();
        let mut stack: Vec<&[MarkdownInline]> = Vec::new();
        let mut cur = inlines;
        loop {
            let Some((head, tail)) = cur.split_first() else {
                let Some(next) = stack.pop() else {
                    break;
                };
                cur = next;
                continue;
            };
            match head {
                MarkdownInline::Text { text, .. } | MarkdownInline::Code { text, .. } => {
                    out.push_str(text);
                    cur = tail;
                }
                MarkdownInline::Emphasis(c)
                | MarkdownInline::Strong(c)
                | MarkdownInline::Strikethrough(c)
                | MarkdownInline::Link { children: c, .. } => {
                    if !c.is_empty() {
                        if !tail.is_empty() {
                            stack.push(tail);
                        }
                        cur = c;
                    } else {
                        cur = tail;
                    }
                }
                MarkdownInline::Image { alt, .. } => {
                    out.push_str(alt);
                    cur = tail;
                }
                MarkdownInline::InlineMath { tex, .. } => {
                    out.push_str(tex);
                    cur = tail;
                }
                MarkdownInline::SoftBreak => {
                    out.push(' ');
                    cur = tail;
                }
                MarkdownInline::HardBreak => {
                    out.push('\n');
                    cur = tail;
                }
            }
        }
        out
    }
}

fn inline_has_children(inline: &MarkdownInline) -> bool {
    match inline {
        MarkdownInline::Emphasis(c)
        | MarkdownInline::Strong(c)
        | MarkdownInline::Strikethrough(c)
        | MarkdownInline::Link { children: c, .. } => !c.is_empty(),
        MarkdownInline::Text { .. }
        | MarkdownInline::Code { .. }
        | MarkdownInline::Image { .. }
        | MarkdownInline::InlineMath { .. }
        | MarkdownInline::SoftBreak
        | MarkdownInline::HardBreak => false,
    }
}

fn push_inline_children(inline: &mut MarkdownInline, stack: &mut Vec<MarkdownInline>) {
    match inline {
        MarkdownInline::Emphasis(c)
        | MarkdownInline::Strong(c)
        | MarkdownInline::Strikethrough(c)
        | MarkdownInline::Link { children: c, .. } => {
            for child in std::mem::take(c) {
                if inline_has_children(&child) {
                    stack.push(child);
                }
            }
        }
        MarkdownInline::Text { .. }
        | MarkdownInline::Code { .. }
        | MarkdownInline::Image { .. }
        | MarkdownInline::InlineMath { .. }
        | MarkdownInline::SoftBreak
        | MarkdownInline::HardBreak => {}
    }
}

impl Drop for MarkdownInline {
    fn drop(&mut self) {
        if !inline_has_children(self) {
            return;
        }
        let mut stack = Vec::new();
        push_inline_children(self, &mut stack);
        while let Some(mut node) = stack.pop() {
            push_inline_children(&mut node, &mut stack);
        }
    }
}

/// One item in a [`MarkdownBlock::List`], carrying optional GFM task metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarkdownListItem {
    /// `(state, marker_byte_offset)` when this item is a GFM task (`- [ ]` / `- [~]` / `- [x]`).
    pub task: Option<(MarkdownTaskState, usize)>,
    /// Nested block content of this list item.
    pub blocks: Vec<MarkdownBlock>,
    /// Source UTF-8 byte range covering the list item.
    pub source: Range<usize>,
}

/// Block-level node inside a [`MarkdownDocument`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarkdownBlock {
    /// ATX or Setext heading (`level` clamped to `1..=6` for `aria-level`).
    Heading {
        level: u8,
        inlines: Vec<MarkdownInline>,
        id: Option<String>,
        source: Range<usize>,
    },
    /// Paragraph of inline nodes.
    Paragraph { inlines: Vec<MarkdownInline>, source: Range<usize> },
    /// Fenced or indented code block routed to [`MarkdownSlots::code_slot`].
    CodeBlock { language: Option<String>, code: String, source: Range<usize> },
    /// Diagram fence (e.g. `mermaid`, `graphviz`) routed to [`MarkdownSlots::diagram_slot`].
    DiagramBlock { kind: String, code: String, source: Range<usize> },
    /// Display math fence (`$$...$$`, `latex`, `math`) routed to [`MarkdownSlots::math_slot`].
    MathBlock { tex: String, source: Range<usize> },
    /// Quoted nested blocks.
    BlockQuote { blocks: Vec<MarkdownBlock>, source: Range<usize> },
    /// Bullet (`ordered_start == None`) or ordered (`Some(start)`) list.
    List {
        ordered_start: Option<u64>,
        items: Vec<MarkdownListItem>,
        source: Range<usize>,
    },
    /// GFM table with header row and body rows.
    Table {
        alignments: Vec<MarkdownAlignment>,
        head: Vec<Vec<MarkdownInline>>,
        rows: Vec<Vec<Vec<MarkdownInline>>>,
        source: Range<usize>,
    },
    /// Horizontal rule / thematic break (`---`).
    ThematicBreak { source: Range<usize> },
}

impl MarkdownBlock {
    /// Source UTF-8 byte range associated with this block.
    pub fn source(&self) -> Range<usize> {
        match self {
            Self::Heading { source, .. }
            | Self::Paragraph { source, .. }
            | Self::CodeBlock { source, .. }
            | Self::DiagramBlock { source, .. }
            | Self::MathBlock { source, .. }
            | Self::BlockQuote { source, .. }
            | Self::List { source, .. }
            | Self::Table { source, .. }
            | Self::ThematicBreak { source } => source.clone(),
        }
    }
}

/// Parser-agnostic headless Markdown document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarkdownDocument {
    /// Top-level blocks in document order.
    pub blocks: Vec<MarkdownBlock>,
}

impl MarkdownDocument {
    /// Creates a document from top-level `blocks`.
    pub fn new(blocks: Vec<MarkdownBlock>) -> Self {
        Self { blocks }
    }
}

impl Drop for MarkdownDocument {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.blocks);
        while let Some(block) = stack.pop() {
            match block {
                MarkdownBlock::BlockQuote { blocks, .. } => stack.extend(blocks),
                MarkdownBlock::List { items, .. } => {
                    for item in items {
                        stack.extend(item.blocks);
                    }
                }
                MarkdownBlock::Heading { .. }
                | MarkdownBlock::Paragraph { .. }
                | MarkdownBlock::CodeBlock { .. }
                | MarkdownBlock::DiagramBlock { .. }
                | MarkdownBlock::MathBlock { .. }
                | MarkdownBlock::Table { .. }
                | MarkdownBlock::ThematicBreak { .. } => {}
            }
        }
    }
}

// ---- Search highlights keyed for `Tx::scroll_center_highlight_in` ----

/// A rendered highlight intersecting a single block, keyed for
/// [`rune::Tx::scroll_center_highlight_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownHighlight {
    /// Stable highlight key (`"{prefix}-match-{index}"`).
    pub key: String,
    /// 0-based match index across the whole document.
    pub match_index: usize,
    /// Intersecting UTF-8 source byte ranges within the block.
    pub ranges: Vec<Range<usize>>,
    /// Whether this match is the active/focused find match.
    pub active: bool,
}

/// Deterministic highlight key used with [`rune::Tx::scroll_center_highlight_in`].
pub fn markdown_highlight_key(prefix: &str, match_index: usize) -> String {
    format!("{prefix}-match-{match_index}")
}

/// Caller-owned search highlight & active-match cursor state for a Markdown document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkdownHighlightState {
    matches: Vec<Vec<Range<usize>>>,
    active: Option<usize>,
}

impl MarkdownHighlightState {
    /// Creates an empty highlight state with no active match.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces all match source-range groups and selects match `0` when non-empty.
    pub fn set_matches(&mut self, matches: Vec<Vec<Range<usize>>>) {
        self.active = (!matches.is_empty()).then_some(0);
        self.matches = matches;
    }

    /// Clears all matches and resets the active cursor to `None`.
    pub fn clear(&mut self) {
        self.matches.clear();
        self.active = None;
    }

    /// Total match count.
    pub fn len(&self) -> usize {
        self.matches.len()
    }

    /// Returns `true` when no matches are present.
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }

    /// All match source-range groups in document order.
    pub fn matches(&self) -> &[Vec<Range<usize>>] {
        &self.matches
    }

    /// 0-based active match index, if any.
    pub fn active_index(&self) -> Option<usize> {
        self.active
    }

    /// Sets the active match index, clamping out-of-bounds values to `None`.
    pub fn set_active(&mut self, index: Option<usize>) {
        self.active = index.filter(|&i| i < self.matches.len());
    }

    /// Advances to the next match (wrapping around to `0`).
    pub fn next_match(&mut self) -> Option<usize> {
        let len = self.matches.len();
        if len == 0 {
            self.active = None;
            return None;
        }
        let next = match self.active {
            Some(i) => (i + 1) % len,
            None => 0,
        };
        self.active = Some(next);
        Some(next)
    }

    /// Moves to the previous match (wrapping around to `len - 1`).
    pub fn prev_match(&mut self) -> Option<usize> {
        let len = self.matches.len();
        if len == 0 {
            self.active = None;
            return None;
        }
        let prev = match self.active {
            Some(0) | None => len - 1,
            Some(i) => i - 1,
        };
        self.active = Some(prev);
        Some(prev)
    }

    /// Active match's highlight key for [`Tx::scroll_center_highlight_in`].
    pub fn active_key(&self, prefix: &str) -> Option<String> {
        self.active.map(|i| markdown_highlight_key(prefix, i))
    }

    /// Returns all highlights whose source ranges intersect `block_source`, clamped to
    /// `block_source`.
    pub fn block_highlights(
        &self,
        prefix: &str,
        block_source: Range<usize>,
    ) -> Vec<MarkdownHighlight> {
        if block_source.start >= block_source.end || self.matches.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (match_index, group) in self.matches.iter().enumerate() {
            let mut clipped = Vec::new();
            for r in group {
                let s = r.start.max(block_source.start);
                let e = r.end.min(block_source.end);
                if s < e {
                    clipped.push(s..e);
                }
            }
            if !clipped.is_empty() {
                out.push(MarkdownHighlight {
                    key: markdown_highlight_key(prefix, match_index),
                    match_index,
                    ranges: clipped,
                    active: self.active == Some(match_index),
                });
            }
        }
        out
    }

    /// Scrolls the active match into view inside scroll `scope` and virtual row `row` using
    /// [`Tx::scroll_center_highlight_in`]. Returns `false` if there is no active match.
    pub fn scroll_active_into_view(
        &self,
        tx: &mut Tx,
        scope: &str,
        row: &str,
        prefix: &str,
    ) -> bool {
        let Some(key) = self.active_key(prefix) else {
            return false;
        };
        tx.scroll_center_highlight_in(scope, row, key);
        true
    }
}

/// Finds non-overlapping UTF-8 byte ranges matching `query` within `haystack`.
///
/// When `case_sensitive` is `false`, folds ASCII/Unicode characters via [`char::to_lowercase`]
/// while tracking original UTF-8 byte offsets so multi-byte / length-changing folds keep valid
/// slice boundaries. Returns an empty vector when `query` is empty.
pub fn find_source_ranges(haystack: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        // `match_indices` yields the same non-overlapping, left-to-right matches.
        return haystack.match_indices(query).map(|(s, m)| s..s + m.len()).collect();
    }

    if haystack.is_ascii() && query.is_ascii() {
        let h = haystack.as_bytes();
        let q = query.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i + q.len() <= h.len() {
            if h[i..i + q.len()].eq_ignore_ascii_case(q) {
                out.push(i..i + q.len());
                i += q.len();
            } else {
                i += 1;
            }
        }
        return out;
    }

    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut folded: Vec<char> = Vec::with_capacity(haystack.len());
    let mut char_starts: Vec<usize> = Vec::with_capacity(haystack.len());
    let mut char_ends: Vec<usize> = Vec::with_capacity(haystack.len());
    for (byte_idx, ch) in haystack.char_indices() {
        let end_idx = byte_idx + ch.len_utf8();
        for low in ch.to_lowercase() {
            folded.push(low);
            char_starts.push(byte_idx);
            char_ends.push(end_idx);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= folded.len() {
        if folded[i..i + needle.len()] == needle[..] {
            out.push(char_starts[i]..char_ends[i + needle.len() - 1]);
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests;
