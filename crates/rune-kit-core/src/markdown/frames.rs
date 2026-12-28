//! Public frame wrappers ([`QuoteFrame`], [`CodeFrame`], [`DiffFrame`], and `DiagramFrame`) and
//! internal callback wire types for [`super::Markdown`].

use std::rc::Rc;

use rune::{El, TextStyle};

use super::render;

pub(super) type TaskWire = Rc<dyn Fn(El, Rc<str>, usize, bool) -> El>;
pub(super) type FrameWire = Rc<dyn Fn(El, &DiagramFrame<'_>) -> El>;
pub(super) type CodeFrameFn = Rc<dyn Fn(El, &CodeFrame<'_>) -> El>;
pub(super) type DiffFrameFn = Rc<dyn Fn(El, &DiffFrame<'_>) -> El>;
pub(super) type CodeWrapFn = Rc<dyn Fn(usize, &str) -> bool>;
pub(super) type QuoteWire = Rc<dyn Fn(El, &QuoteFrame<'_>) -> El>;

#[derive(Clone)]
pub(super) struct AlertTitleWire {
    pub(super) run: Rc<dyn Fn(El, AlertKind) -> El>,
    pub(super) type_id: std::any::TypeId,
}
pub(super) type DetailsOpenFn = Rc<dyn Fn(usize, bool) -> bool>;
pub(super) type DetailsToggleWire = Rc<dyn Fn(El, usize, bool) -> El>;

#[derive(Clone)]
pub(super) struct DetailsWire {
    pub(super) open: DetailsOpenFn,
    pub(super) toggle: DetailsToggleWire,
}
pub(super) type TableFrameFn = Rc<dyn Fn(El, &TableFrame<'_>) -> El>;
pub(super) type TableHeaderCellFn = Rc<dyn Fn(El, &TableHeaderCell<'_>) -> El>;
pub(super) type TableCollapsedFn = Rc<dyn Fn(&str, usize) -> bool>;
pub(super) type TableColumnHiddenFn = Rc<dyn Fn(&str, usize, usize) -> bool>;

#[derive(Clone)]
pub(crate) struct TableWire {
    pub(super) frame: Option<TableFrameFn>,
    pub(super) header_cell: Option<TableHeaderCellFn>,
    pub(super) frame_key: Option<u64>,
    pub(super) collapsed: Option<TableCollapsedFn>,
    pub(super) column_hidden: Option<TableColumnHiddenFn>,
    pub(super) state_key: Option<u64>,
}

impl TableWire {
    #[inline]
    pub(super) fn any_unkeyed(&self) -> bool {
        ((self.frame.is_some() || self.header_cell.is_some()) && self.frame_key.is_none())
            || ((self.collapsed.is_some() || self.column_hidden.is_some()) && self.state_key.is_none())
    }

    #[inline]
    pub(super) fn keys(&self) -> (Option<u64>, Option<u64>) {
        (
            (self.frame.is_some() || self.header_cell.is_some()).then_some(self.frame_key).flatten(),
            (self.collapsed.is_some() || self.column_hidden.is_some()).then_some(self.state_key).flatten(),
        )
    }
}

pub(crate) struct CodeWire {
    pub(super) frame: Option<CodeFrameFn>,
    pub(super) frame_key: Option<u64>,
    pub(super) wrap: Option<CodeWrapFn>,
    pub(super) wrap_key: Option<u64>,
    pub(super) wrap_default: bool,
}

/// A GitHub-style block-quote alert kind (`> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`,
/// `> [!WARNING]`, `> [!CAUTION]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// `> [!NOTE]`
    Note,
    /// `> [!TIP]`
    Tip,
    /// `> [!IMPORTANT]`
    Important,
    /// `> [!WARNING]`
    Warning,
    /// `> [!CAUTION]`
    Caution,
}

impl AlertKind {
    /// Display title drawn above the alert body and exposed as its accessible name.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }

    /// Index into [`MarkdownStyle::alert_colors`](super::MarkdownStyle::alert_colors).
    pub const fn index(self) -> usize {
        match self {
            Self::Note => 0,
            Self::Tip => 1,
            Self::Important => 2,
            Self::Warning => 3,
            Self::Caution => 4,
        }
    }

    pub(super) const fn from_md(kind: rune_markdown::BlockQuoteKind) -> Self {
        match kind {
            rune_markdown::BlockQuoteKind::Note => Self::Note,
            rune_markdown::BlockQuoteKind::Tip => Self::Tip,
            rune_markdown::BlockQuoteKind::Important => Self::Important,
            rune_markdown::BlockQuoteKind::Warning => Self::Warning,
            rune_markdown::BlockQuoteKind::Caution => Self::Caution,
        }
    }
}

/// A block quote [`Markdown::quote_frame`](super::Markdown::quote_frame) is wrapping.
#[non_exhaustive]
pub struct QuoteFrame<'a> {
    /// What it says, as copying a selection of all of it gives it: a blank line between
    /// paragraphs, list items after their markers, no quote marks.
    pub text: &'a str,
    /// The GitHub alert kind when parsed with [`Markdown::alerts`](super::Markdown::alerts)
    /// enabled, or `None` for a plain block quote.
    pub alert: Option<AlertKind>,
}

/// A code block [`Markdown::code_frame`](super::Markdown::code_frame) is wrapping.
#[non_exhaustive]
pub struct CodeFrame<'a> {
    /// Its place among the document's fenced blocks (code and diagrams), counted from 0, as
    /// a diagram's frame counts them. A stream only adds blocks after it.
    pub index: usize,
    /// The code it shows.
    pub source: &'a str,
    /// The fence's language as written (its info string's first word), if it has one.
    pub language: Option<&'a str>,
    /// The fence is still arriving.
    pub open: bool,
    /// Whether this block currently wraps long lines instead of scrolling sideways.
    pub wrapped: bool,
    pub(super) digest: Option<(u64, u64)>,
    pub(super) stream: Option<render::VerifiedCodeStream>,
    pub(super) font: TextStyle,
    pub(super) text_width: Option<f32>,
    pub(super) inset: f32,
    pub(super) pad_x: f32,
}

impl CodeFrame<'_> {
    /// Whether at least one unwrapped line exceeds this block's inner width
    /// (`MarkdownStyle::text_width`, capped by `MarkdownStyle::prose_width` where that caps the
    /// block, less surrounding list/quote indents and padding). The card's hairline border takes
    /// no layout width, so this is the same at every device scale. Computed lazily on demand and
    /// cached per `(content, font, width, font_epoch)`. Always `false` when no width is known or
    /// `source` is empty.
    pub fn overflows(&self) -> bool {
        self.overflows_in_width(self.text_width)
    }

    /// Like [`Self::overflows`]. The border no longer depends on `scale`, which is ignored.
    pub fn overflows_at(&self, _scale: f32) -> bool {
        self.overflows()
    }

    /// Points of a column's width this block keeps from its code: surrounding list/quote indents
    /// plus the card's padding on both sides. A line overflows a card in a column `w` points wide
    /// when it is wider than `w - inset_x()`, as [`Self::overflows`] measures for the style's
    /// text width.
    pub fn inset_x(&self) -> f32 {
        self.inset + 2.0 * self.pad_x
    }

    fn overflows_in_width(&self, width: Option<f32>) -> bool {
        render::code_overflows(self.source, self.digest, self.stream, self.font, width, self.inset, self.pad_x)
    }
}

/// A diff block [`Markdown::diff_frame`](super::Markdown::diff_frame) is wrapping.
///
/// ```
/// # use rune::{El, col};
/// # use rune_kit_core::Markdown;
/// # fn copy_button(_: &str) -> El { col() }
/// # let src = "";
/// # let _ =
/// Markdown::new(src).diff_frame(|card, d| {
///     col().key(format!("diff-{}", d.index)).child(copy_button(d.source)).child(card)
/// })
/// # ;
/// ```
#[non_exhaustive]
pub struct DiffFrame<'a> {
    /// Its place among the document's `diff` / `patch` fences, counted from 0. A stream only
    /// adds blocks after it, so this stays put while the reply arrives.
    pub index: usize,
    /// The raw patch text inside the fence.
    pub source: &'a str,
    /// The fence is still arriving (its closing fence has not arrived yet).
    pub open: bool,
}

/// A diagram [`Markdown::diagram_frame`](super::Markdown::diagram_frame) is wrapping.
#[non_exhaustive]
pub struct DiagramFrame<'a> {
    /// Its place among the document's fenced blocks (code and diagrams), counted from 0. A
    /// stream only adds blocks after it, so this stays put while the reply arrives.
    pub index: usize,
    /// The lines it draws: the whole fence, or while the fence is still arriving, its
    /// complete lines.
    pub source: &'a str,
    /// The fence is still arriving.
    pub open: bool,
}

/// A GFM table [`Markdown::table_frame`](super::Markdown::table_frame) is wrapping.
#[non_exhaustive]
pub struct TableFrame<'a> {
    /// Stable key of the enclosing top-level block (`"b{index}"` or [`Markdown::block_keys`]).
    pub key: &'a str,
    /// 0-based ordinal among tables sharing `key` (always `0` for top-level tables).
    pub sub_index: usize,
    /// Whether the table is a top-level block rather than nested in a quote or list.
    pub top_level: bool,
    /// Whether the table is still arriving while streaming.
    pub open: bool,
    /// Total number of body rows (excluding the header).
    pub row_count: usize,
    /// Total number of columns before any column is hidden.
    pub column_count: usize,
    /// Plain text of each original column header (length `column_count`).
    pub headers: &'a [String],
    /// Sorted 0-based indices of currently hidden columns (at least one column stays visible).
    pub hidden_columns: &'a [usize],
    /// Whether the table is currently collapsed.
    pub collapsed: bool,
    /// Whether the rendered visible columns overflow horizontally (`false` when collapsed).
    pub overflows: bool,
    /// Whether any active [`Markdown::highlights`] range intersects this table (including
    /// collapsed rows and hidden columns).
    pub has_highlight: bool,
}

/// A header cell [`Markdown::table_header_cell`](super::Markdown::table_header_cell) is wrapping.
#[non_exhaustive]
pub struct TableHeaderCell<'a> {
    /// Stable key of the enclosing top-level block (matching [`TableFrame::key`]).
    pub key: &'a str,
    /// 0-based ordinal among tables sharing `key` (matching [`TableFrame::sub_index`]).
    pub sub_index: usize,
    /// Original 0-based column index before any earlier columns were hidden.
    pub column: usize,
    /// Total number of columns in the table before hiding.
    pub column_count: usize,
    /// Plain text of this column's header cell.
    pub title: &'a str,
    /// Whether the enclosing table is still open at the end of the source (streaming).
    pub open: bool,
    /// `true` when at least two columns remain visible so hiding this column is allowed.
    pub can_hide: bool,
}
