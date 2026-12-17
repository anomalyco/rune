//! Markdown event, tag, alignment, heading level, and link-reference types.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::collections::btree_map::{self, Entry};
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::inlines::is_valid_raw_label;
use crate::util::normalize_label;

/// Column alignment in a GFM pipe table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Alignment {
    /// No explicit alignment marker.
    #[default]
    None,
    /// Left-aligned (`:---`).
    Left,
    /// Center-aligned (`:---:`).
    Center,
    /// Right-aligned (`---:`).
    Right,
}

/// Optional GFM alert kind on a blockquote (`> [!NOTE]`, etc.).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockQuoteKind {
    /// `[!NOTE]`
    Note,
    /// `[!TIP]`
    Tip,
    /// `[!IMPORTANT]`
    Important,
    /// `[!WARNING]`
    Warning,
    /// `[!CAUTION]`
    Caution,
}

/// Heading level from `H1` through `H6`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum HeadingLevel {
    /// Level 1 (`#` or `===`).
    H1 = 1,
    /// Level 2 (`##` or `---`).
    H2 = 2,
    /// Level 3 (`###`).
    H3 = 3,
    /// Level 4 (`####`).
    H4 = 4,
    /// Level 5 (`#####`).
    H5 = 5,
    /// Level 6 (`######`).
    H6 = 6,
}

impl HeadingLevel {
    pub(crate) const fn from_count(count: usize) -> Option<Self> {
        match count {
            1 => Some(Self::H1),
            2 => Some(Self::H2),
            3 => Some(Self::H3),
            4 => Some(Self::H4),
            5 => Some(Self::H5),
            6 => Some(Self::H6),
            _ => None,
        }
    }
}

impl TryFrom<usize> for HeadingLevel {
    type Error = usize;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        Self::from_count(value).ok_or(value)
    }
}

/// Whether a code block was written as indented or fenced.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CodeBlockKind<'a> {
    /// Four-space / one-tab indented code block.
    Indented,
    /// Backtick or tilde fenced code block carrying its trimmed, unescaped info string.
    Fenced(Cow<'a, str>),
}

/// Syntactic form of a parsed link or image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkType {
    /// Inline link or image: `[text](url "title")`.
    Inline,
    /// Full reference link or image: `[text][label]`.
    Reference,
    /// Unresolved full reference link or image.
    ReferenceUnknown,
    /// Collapsed reference link or image: `[label][]`.
    Collapsed,
    /// Unresolved collapsed reference link or image.
    CollapsedUnknown,
    /// Shortcut reference link or image: `[label]`.
    Shortcut,
    /// Unresolved shortcut reference link or image.
    ShortcutUnknown,
    /// URI autolink (`<https://...>`) or GFM bare-URL autolink.
    Autolink,
    /// Email autolink (`<user@example.com>`).
    Email,
}

/// Opening tag of a structured Markdown element.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Tag<'a> {
    /// A paragraph block (omitted directly inside tight list items).
    Paragraph,
    /// An ATX or Setext heading.
    Heading {
        /// Heading level (`H1`..=`H6`).
        level: HeadingLevel,
        /// Optional `#id` attribute (when [`crate::Options::ENABLE_HEADING_ATTRIBUTES`] is set).
        id: Option<Cow<'a, str>>,
        /// Optional `.class` attributes.
        classes: Vec<Cow<'a, str>>,
        /// Optional `key=value` attributes.
        attrs: Vec<(Cow<'a, str>, Option<Cow<'a, str>>)>,
    },
    /// A blockquote container, optionally tagged with a GFM alert kind.
    BlockQuote(Option<BlockQuoteKind>),
    /// An indented or fenced code block.
    CodeBlock(CodeBlockKind<'a>),
    /// A raw HTML block.
    HtmlBlock,
    /// A list (`Some(start)` for ordered lists, `None` for unordered bullet lists).
    List(Option<u64>),
    /// A single item inside a list.
    Item,
    /// A footnote definition body (`[^label]: ...`).
    FootnoteDefinition(Cow<'a, str>),
    /// A GFM pipe table carrying its column alignments.
    Table(Vec<Alignment>),
    /// The header row of a GFM table.
    TableHead,
    /// A body row of a GFM table.
    TableRow,
    /// A single cell inside a table header or body row.
    TableCell,
    /// Emphasized inline span (`*text*` or `_text_`).
    Emphasis,
    /// Strongly emphasized inline span (`**text**` or `__text__`).
    Strong,
    /// GFM strikethrough inline span (`~text~` or `~~text~~`).
    Strikethrough,
    /// A hyperlink containing its inline label events.
    Link {
        /// How the link was written.
        link_type: LinkType,
        /// Unescaped destination URL.
        dest_url: Cow<'a, str>,
        /// Unescaped optional title (empty when omitted).
        title: Cow<'a, str>,
        /// Raw reference label (empty for inline and autolinks).
        id: Cow<'a, str>,
    },
    /// An image containing its inline alt-text events.
    Image {
        /// How the image was written.
        link_type: LinkType,
        /// Unescaped destination URL.
        dest_url: Cow<'a, str>,
        /// Unescaped optional title (empty when omitted).
        title: Cow<'a, str>,
        /// Raw reference label (empty for inline images).
        id: Cow<'a, str>,
    },
}

impl Tag<'_> {
    /// Returns the closing [`TagEnd`] matching this opening tag.
    #[must_use]
    pub fn to_end(&self) -> TagEnd {
        match self {
            Self::Paragraph => TagEnd::Paragraph,
            Self::Heading { level, .. } => TagEnd::Heading(*level),
            Self::BlockQuote(kind) => TagEnd::BlockQuote(*kind),
            Self::CodeBlock(_) => TagEnd::CodeBlock,
            Self::HtmlBlock => TagEnd::HtmlBlock,
            Self::List(start) => TagEnd::List(start.is_some()),
            Self::Item => TagEnd::Item,
            Self::FootnoteDefinition(_) => TagEnd::FootnoteDefinition,
            Self::Table(_) => TagEnd::Table,
            Self::TableHead => TagEnd::TableHead,
            Self::TableRow => TagEnd::TableRow,
            Self::TableCell => TagEnd::TableCell,
            Self::Emphasis => TagEnd::Emphasis,
            Self::Strong => TagEnd::Strong,
            Self::Strikethrough => TagEnd::Strikethrough,
            Self::Link { .. } => TagEnd::Link,
            Self::Image { .. } => TagEnd::Image,
        }
    }
}

/// Closing tag matching a prior [`Tag`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TagEnd {
    /// End of a paragraph.
    Paragraph,
    /// End of a heading with its level.
    Heading(HeadingLevel),
    /// End of a blockquote with its optional alert kind.
    BlockQuote(Option<BlockQuoteKind>),
    /// End of a code block.
    CodeBlock,
    /// End of an HTML block.
    HtmlBlock,
    /// End of a list (`true` for ordered, `false` for unordered).
    List(bool),
    /// End of a list item.
    Item,
    /// End of a footnote definition.
    FootnoteDefinition,
    /// End of a GFM table.
    Table,
    /// End of a table header row.
    TableHead,
    /// End of a table body row.
    TableRow,
    /// End of a table cell.
    TableCell,
    /// End of emphasis.
    Emphasis,
    /// End of strong emphasis.
    Strong,
    /// End of strikethrough.
    Strikethrough,
    /// End of a link.
    Link,
    /// End of an image.
    Image,
}

/// A single Markdown event emitted by [`crate::Parser`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Event<'a> {
    /// Opens a structured block or inline element.
    Start(Tag<'a>),
    /// Closes the most recently opened matching element.
    End(TagEnd),
    /// Plain text (or a code-block content line).
    Text(Cow<'a, str>),
    /// An inline backtick code span (delimiters stripped, normalized per CommonMark §6.1).
    Code(Cow<'a, str>),
    /// Inline math (`$...$`, when [`crate::Options::ENABLE_MATH`] is set).
    InlineMath(Cow<'a, str>),
    /// Display math (`$$...$$`, when [`crate::Options::ENABLE_MATH`] is set).
    DisplayMath(Cow<'a, str>),
    /// Raw HTML belonging to an HTML block.
    Html(Cow<'a, str>),
    /// Raw inline HTML span (tag, comment, declaration, CDATA, or processing instruction).
    InlineHtml(Cow<'a, str>),
    /// Reference to a footnote (`[^label]`, when [`crate::Options::ENABLE_FOOTNOTES`] is set).
    FootnoteReference(Cow<'a, str>),
    /// A soft line break inside inline content.
    SoftBreak,
    /// A hard line break (two trailing spaces or trailing backslash before a newline).
    HardBreak,
    /// A thematic break (`---`, `***`, or `___`).
    Rule,
    /// A GFM task list checkbox (`true` for `[x]`/`[X]`, `false` for `[ ]`).
    TaskListMarker(bool),
}

/// A CommonMark §4.7 link reference definition.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkDef<'a> {
    /// Unescaped destination URL.
    pub dest: Cow<'a, str>,
    /// Optional unescaped title.
    pub title: Option<Cow<'a, str>>,
    /// Byte range covering the definition in the source input.
    pub span: Range<usize>,
}

/// All link reference definitions collected during block parsing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReferenceDefinitions<'a> {
    map: BTreeMap<String, LinkDef<'a>>,
}

impl<'a> ReferenceDefinitions<'a> {
    /// Creates an empty [`ReferenceDefinitions`] map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and normalizes `label` per CommonMark §4.7 (1..=999 characters, no unescaped
    /// `[` or `]`, at least one non-whitespace character) and inserts `def` if absent (first
    /// definition wins). Returns `false` if `label` is invalid or already defined.
    pub fn insert(&mut self, label: &str, def: LinkDef<'a>) -> bool {
        if !is_valid_raw_label(label) {
            return false;
        }
        let Some(key) = normalize_label(label) else {
            return false;
        };
        self.insert_normalized(key, def)
    }

    /// Inserts a definition under `normalized_label` if absent (first definition wins).
    pub(crate) fn insert_normalized(&mut self, normalized_label: String, def: LinkDef<'a>) -> bool {
        match self.map.entry(normalized_label) {
            Entry::Vacant(slot) => {
                slot.insert(def);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    pub(crate) fn get_normalized(&self, normalized_label: &str) -> Option<&LinkDef<'a>> {
        self.map.get(normalized_label)
    }

    /// Looks up a definition by raw link label (normalized per CommonMark §4.7).
    #[must_use]
    pub fn get(&self, label: &str) -> Option<&LinkDef<'a>> {
        let key = normalize_label(label)?;
        self.map.get(&key)
    }

    /// Returns `true` if no link reference definitions were found.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Returns the number of distinct link reference definitions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Iterates over `(normalized_label, definition)` entries in sorted label order.
    pub fn iter(&self) -> btree_map::Iter<'_, String, LinkDef<'a>> {
        self.map.iter()
    }
}
