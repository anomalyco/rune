//! The rich-text model's value types: inline marks, paragraph blocks and their palette.

use std::ops::Range;

use rune_core::color::{Color, oklch, oklcha};

pub use rune_text_types::{Block, MAX_HEADING_LEVEL, MAX_LIST_LEVEL};

/// An inline formatting mark stored alongside [`TextEdit::text`](super::TextEdit::text). More
/// marks may come, so a `match` needs a `_` arm.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Link(String),
    /// An atomic inline object (an `@file` or `@agent` mention, an attachment, or an inline
    /// image) carrying the app's id; its text is the label. The caret steps over it, deleting
    /// takes it whole, a selection that touches it covers it, and typing never extends it. A
    /// field draws it as a chip (`El::pill_style`, `El::pill_colors`, `El::pill_icon`) or as a
    /// replaced inline image (`El::pill_inline_image`). Insert one with
    /// [`TextEdit::insert_pill`](super::TextEdit::insert_pill), or map HTML `<img>` elements to
    /// and from pills with [`TextEdit::from_html_with_images`](super::TextEdit::from_html_with_images),
    /// [`TextEdit::to_html_with_images`](super::TextEdit::to_html_with_images), and
    /// [`HtmlOptions`](super::HtmlOptions).
    Pill(String),
    /// Inline text colour stored as lowercase `#rrggbb` (sRGB hex).
    ///
    /// Apply or remove it on the selection or pending typing style with
    /// [`TextEdit::set_color`](super::TextEdit::set_color), and query it with
    /// [`TextEdit::active_color`](super::TextEdit::active_color).
    Color(String),
}

impl Mark {
    /// Whether `self` and `other` are the same kind of mark (`Link(_)` matches any `Link(_)`,
    /// `Color(_)` matches any `Color(_)`).
    pub fn same_kind(&self, other: &Mark) -> bool {
        matches!(
            (self, other),
            (Mark::Bold, Mark::Bold)
                | (Mark::Italic, Mark::Italic)
                | (Mark::Underline, Mark::Underline)
                | (Mark::Strike, Mark::Strike)
                | (Mark::Code, Mark::Code)
                | (Mark::Link(_), Mark::Link(_))
                | (Mark::Pill(_), Mark::Pill(_))
                | (Mark::Color(_), Mark::Color(_))
        )
    }

    /// The URL when `self` is [`Mark::Link`].
    pub fn link_url(&self) -> Option<&str> {
        match self {
            Mark::Link(url) => Some(url),
            _ => None,
        }
    }

    /// The app's id when `self` is [`Mark::Pill`].
    pub fn pill_id(&self) -> Option<&str> {
        match self {
            Mark::Pill(id) => Some(id),
            _ => None,
        }
    }

    /// The normalized lowercase `#rrggbb` hex colour when `self` is [`Mark::Color`].
    ///
    /// ```
    /// use rune_edit::Mark;
    /// assert_eq!(Mark::Color("#d93025".into()).color_hex(), Some("#d93025"));
    /// assert_eq!(Mark::Bold.color_hex(), None);
    /// ```
    pub fn color_hex(&self) -> Option<&str> {
        match self {
            Mark::Color(hex) => Some(hex),
            _ => None,
        }
    }

    pub(crate) fn is_pill(&self) -> bool {
        matches!(self, Mark::Pill(_))
    }

    pub(crate) fn kind_order(&self) -> u8 {
        match self {
            Mark::Bold => 0,
            Mark::Italic => 1,
            Mark::Underline => 2,
            Mark::Strike => 3,
            Mark::Code => 4,
            Mark::Link(_) => 5,
            Mark::Pill(_) => 6,
            Mark::Color(_) => 7,
        }
    }
}

/// A non-empty byte range `[start, end)` in [`TextEdit::text`](super::TextEdit::text) carrying an
/// inline [`Mark`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MarkRange {
    pub start: usize,
    pub end: usize,
    pub mark: Mark,
}

impl MarkRange {
    pub fn new(range: Range<usize>, mark: Mark) -> Self {
        Self { start: range.start, end: range.end, mark }
    }

    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// A paragraph slice of [`TextEdit`](super::TextEdit), returned by
/// [`TextEdit::paragraphs`](super::TextEdit::paragraphs).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParagraphInfo {
    pub index: usize,
    pub range: Range<usize>,
    pub block: Block,
    /// True when this line was split from the previous line by `Shift+Return` (`<br>`).
    pub soft_break: bool,
}

/// Visual palette for rich marks and block attributes inside `text_input`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RichStyle {
    pub code_fg: Option<Color>,
    pub code_bg: Color,
    pub code_block_bg: Color,
    pub link: Color,
    pub quote_bar: Color,
    pub marker: Option<Color>,
}

impl Default for RichStyle {
    fn default() -> Self {
        Self {
            code_fg: None,
            code_bg: oklcha(0.55, 0.02, 260.0, 0.16),
            code_block_bg: oklcha(0.5, 0.02, 260.0, 0.12),
            link: oklch(0.68, 0.16, 250.0),
            quote_bar: oklcha(0.6, 0.04, 255.0, 0.45),
            marker: None,
        }
    }
}

/// Visual and layout configuration for [`Block::Code`] runs in a rich `text_input`.
///
/// Built with chaining methods (never a struct literal) so fields can grow without breaking
/// callers. Defaults preserve legacy code-block geometry (no line-number gutter, default
/// horizontal indent, 2 pt painted vertical overhang, and zero outer margin).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodeBlockStyle {
    layout: rune_text_types::CodeBlockLayout,
    line_number_color: Option<Color>,
    gutter_divider: Option<Color>,
}

const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

impl CodeBlockStyle {
    pub const DEFAULT: Self = Self {
        layout: rune_text_types::CodeBlockLayout::DEFAULT,
        line_number_color: None,
        gutter_divider: None,
    };

    /// Default code-block configuration (no line numbers, default padding, zero outer margin).
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Show 1-based right-aligned monospace line numbers in a left gutter inside every
    /// contiguous [`Block::Code`] run, shifting code text, carets, selection and hit-testing
    /// past the gutter.
    pub const fn line_numbers(mut self, on: bool) -> Self {
        self.layout.line_numbers = on;
        self
    }

    /// Inner horizontal (`pad_x`) and vertical (`pad_y`) padding in points inside each
    /// [`Block::Code`] background rectangle. Negative or non-finite values clamp to `0.0`.
    pub const fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
        self.layout.pad_x = Some(nonneg_pt(pad_x));
        self.layout.pad_y = Some(nonneg_pt(pad_y));
        self
    }

    /// Outer vertical spacing (margin) in points above and below each contiguous
    /// [`Block::Code`] block, separating it from neighbouring paragraphs. Negative or
    /// non-finite values clamp to `0.0`.
    pub const fn spacing(mut self, margin_y: f32) -> Self {
        self.layout.margin_y = nonneg_pt(margin_y);
        self
    }

    /// Colour for code-block gutter line numbers when [`Self::line_numbers`] is enabled.
    /// Defaults to [`RichStyle::marker`] or muted text colour.
    pub const fn line_number_color(mut self, color: Color) -> Self {
        self.line_number_color = Some(color);
        self
    }

    /// Colour for the 1 pt vertical gutter divider separating line numbers from code text.
    /// Pass [`Color::TRANSPARENT`] to hide the divider. Defaults to a muted tint of
    /// [`RichStyle::quote_bar`].
    pub const fn gutter_divider(mut self, color: Color) -> Self {
        self.gutter_divider = Some(color);
        self
    }

    /// Whether code-block line numbers are enabled.
    pub const fn has_line_numbers(self) -> bool {
        self.layout.line_numbers
    }

    /// Configured inner horizontal padding in points (`None` uses the default indent).
    pub const fn pad_x(self) -> Option<f32> {
        self.layout.pad_x
    }

    /// Configured inner vertical padding in points (`None` uses the legacy 2 pt paint overhang).
    pub const fn pad_y(self) -> Option<f32> {
        self.layout.pad_y
    }

    /// Configured outer vertical spacing (margin) in points.
    pub const fn spacing_y(self) -> f32 {
        self.layout.margin_y
    }

    /// Configured line-number ink colour, if set explicitly.
    pub const fn line_number_color_value(self) -> Option<Color> {
        self.line_number_color
    }

    /// Configured gutter divider colour, if set explicitly.
    pub const fn gutter_divider_value(self) -> Option<Color> {
        self.gutter_divider
    }

    #[doc(hidden)]
    pub const fn layout(self) -> rune_text_types::CodeBlockLayout {
        self.layout
    }
}
