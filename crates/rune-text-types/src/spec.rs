//! Borrowed layout input specifications, multi-column config, indentation, run descriptors,
//! middle-truncation configs, and the process-wide pretty-wrap switch.

use std::borrow::Cow;
use std::num::NonZeroU8;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_core::tok::TextStyle;

use crate::block::{Block, CodeBlockLayout};
use crate::direction::{Direction, Flow, TextDir};
use crate::hash;
use crate::locale::{FontSynthesis, FontWidth, Language};
use crate::span::{
    InlineBoxRun, LineHeightMode, LineWidgetRun, PillChip, Span, SpanBoxRun, SpanProof, SpanStyle,
    TextBoxEdge, TextBoxTrim, WordBreak,
};

/// Default monospace tab stop interval in space columns (`4`), matching CSS `tab-size: 4`.
pub const DEFAULT_MONO_TAB_COLUMNS: NonZeroU8 = NonZeroU8::new(4).unwrap();

/// Borrowed read-only layout inputs for laying out a text element or paragraph stack.
#[doc(hidden)]
pub struct TextInput<'a, P> {
    pub content: &'a str,
    pub spans: &'a [Span],
    pub blocks: &'a [Block],
    pub code_block: CodeBlockLayout,
    pub pills: &'a [PillChip<P>],
    pub span_boxes: &'a [SpanBoxRun],
    pub inline_boxes: &'a [InlineBoxRun],
    pub line_widgets: &'a [LineWidgetRun],
    pub no_wrap_ranges: &'a [(u32, u32)],
    pub span_styles: &'a [SpanStyle],
    pub element_features: &'a [([u8; 4], u16)],
    pub mono_tab_columns: NonZeroU8,
    pub line_height_mode: LineHeightMode,
    pub word_break: WordBreak,
    pub text_box_trim: TextBoxTrim,
    pub text_box_edge: TextBoxEdge,
    pub word_spacing: f32,
    pub font_width: FontWidth,
    pub font_synthesis: FontSynthesis,
    pub text_indent: f32,
    pub hanging_indent: HangingIndent,
    pub line_layouts: &'a [LineLayout],
    pub style: TextStyle,
    pub shape_key: Option<u64>,
    pub wrap_anywhere: bool,
    pub wrap_trailing_spaces: bool,
    pub pretty: bool,
    pub balance: bool,
    /// Break and space justified lines total-fit (see `justify`), when the text is aligned
    /// [`Alignment::Justify`] and can be.
    pub total_fit: bool,
    pub redacted: bool,
    /// Explicit Rune-internal proof that `content` was synthesized by Rune's bullet-mask
    /// generator (never raw secret plaintext). Only set by Rune's own masking paths.
    pub masked_display: bool,
    pub by_line: bool,
    pub by_paragraph: bool,
    pub dir: TextDir,
    pub language: Option<Language>,
}

#[doc(hidden)]
pub fn text_dir_of(base: crate::BaseDirection) -> TextDir {
    match base {
        crate::BaseDirection::Ltr => TextDir::Fixed(Flow::Ltr),
        crate::BaseDirection::Rtl => TextDir::Fixed(Flow::Rtl),
        crate::BaseDirection::Auto => TextDir::Auto,
    }
}

impl<P> Clone for TextInput<'_, P> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for TextInput<'_, P> {}

impl<'a, P> TextInput<'a, P> {
    #[doc(hidden)]
    pub fn plain(content: &'a str, spans: &'a [Span], style: TextStyle) -> Self {
        Self {
            content,
            spans,
            blocks: &[],
            code_block: CodeBlockLayout::DEFAULT,
            pills: &[],
            span_boxes: &[],
            inline_boxes: &[],
            line_widgets: &[],
            no_wrap_ranges: &[],
            span_styles: &[],
            element_features: &[],
            mono_tab_columns: DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: LineHeightMode::Relative,
            word_break: WordBreak::Normal,
            text_box_trim: TextBoxTrim::None,
            text_box_edge: TextBoxEdge::TEXT,
            word_spacing: 0.0,
            font_width: FontWidth::NORMAL,
            font_synthesis: FontSynthesis::ALL,
            text_indent: 0.0,
            hanging_indent: HangingIndent::None,
            line_layouts: &[],
            style,
            shape_key: None,
            wrap_anywhere: false,
            wrap_trailing_spaces: false,
            pretty: false,
            balance: false,
            total_fit: false,
            redacted: false,
            masked_display: false,
            by_line: false,
            by_paragraph: false,
            dir: TextDir::Auto,
            language: None,
        }
    }
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn cut(
        spec: &TextInput<'a, P>,
        content: &'a str,
        spans: &'a [Span],
        pills: &'a [PillChip<P>],
        span_boxes: &'a [SpanBoxRun],
        inline_boxes: &'a [InlineBoxRun],
        no_wrap_ranges: &'a [(u32, u32)],
        span_styles: &'a [SpanStyle],
    ) -> Self {
        Self {
            content,
            spans,
            pills,
            span_boxes,
            inline_boxes,
            no_wrap_ranges,
            span_styles,
            shape_key: None,
            pretty: false,
            balance: false,
            dir: if spec.is_byte_order() {
                TextDir::ByteOrder
            } else {
                text_dir_of(spec.base())
            },
            ..*spec
        }
    }
}

impl<P> TextInput<'_, P> {
    /// The flow a by-paragraph text's paragraphs with no strong character start from: the
    /// element's, left to right when nothing sets one.
    #[doc(hidden)]
    pub fn plaintext_flow(&self) -> Flow {
        match self.dir {
            TextDir::Plaintext(flow) => flow.unwrap_or_default(),
            _ => Flow::Ltr,
        }
    }

    /// Whether UAX #9 bidi reordering is bypassed so every run lays out in strict logical
    /// left-to-right byte order.
    #[inline]
    #[doc(hidden)]
    pub fn is_byte_order(&self) -> bool {
        self.dir == TextDir::ByteOrder
    }

    /// The paragraph direction it lays out in as one layout.
    #[doc(hidden)]
    pub fn base(&self) -> crate::BaseDirection {
        match self.dir {
            TextDir::Fixed(flow) => flow.base(),
            TextDir::ByteOrder => crate::BaseDirection::Ltr,
            TextDir::Auto => crate::BaseDirection::Auto,
            TextDir::Plaintext(flow) => match Direction::of(self.content) {
                Some(Direction::Rtl) => crate::BaseDirection::Rtl,
                Some(_) => crate::BaseDirection::Ltr,
                None => flow.unwrap_or_default().base(),
            },
        }
    }

    /// The direction every paragraph of a by-paragraph layout takes, or None when each takes
    /// its own (`El::dir_by_paragraph`).
    #[doc(hidden)]
    pub fn paragraphs_flow(&self) -> Option<Flow> {
        match self.dir {
            TextDir::Fixed(flow) => Some(flow),
            TextDir::ByteOrder => Some(Flow::Ltr),
            TextDir::Auto => Some(if Direction::of(self.content) == Some(Direction::Rtl) {
                Flow::Rtl
            } else {
                Flow::Ltr
            }),
            TextDir::Plaintext(_) => None,
        }
    }


    /// Whether `word_spacing`, `font_width`, and `font_synthesis` are all at their defaults.
    #[inline]
    #[doc(hidden)]
    pub fn has_default_font_extras(&self) -> bool {
        self.word_spacing == 0.0
            && self.font_width == FontWidth::NORMAL
            && self.font_synthesis.is_all()
    }

    /// [`shape_key`] of this text in its direction.
    #[doc(hidden)]
    pub fn fresh_shape_key(&self, scale: f32) -> u64 {
        self.fresh_shape_key_with_proof(SpanProof::UNCERTIFIED, scale)
    }

    /// Like [`Self::fresh_shape_key`], honoring a proven [`SpanProof`] for `self.spans`.
    #[doc(hidden)]
    pub fn fresh_shape_key_with_proof(&self, proof: SpanProof, scale: f32) -> u64 {
        let key = crate::hash::shape_key_with_proof(
            self.content,
            self.spans,
            proof,
            self.style,
            scale,
            self.wrap_anywhere,
            self.pills,
        );
        let key = crate::mix_span_boxes(key, self.span_boxes);
        let key = crate::mix_inline_boxes(key, self.inline_boxes);
        let key = crate::mix_line_widgets(key, self.line_widgets);
        let key = crate::mix_no_wrap_ranges(key, self.no_wrap_ranges);
        let key = crate::mix_span_styles(key, self.span_styles);
        let key = crate::mix_element_features(key, self.element_features);
        let key = crate::mix_mono_tab_columns(key, self.mono_tab_columns);
        let key = crate::mix_line_height_mode(key, self.line_height_mode);
        let key = crate::mix_word_break(key, self.word_break);
        let key = crate::mix_wrap_trailing_spaces(key, self.wrap_trailing_spaces);
        let key = crate::mix_text_box_trim(key, self.text_box_trim, self.text_box_edge);
        let key = crate::mix_font_extras(key, self.word_spacing, self.font_width, self.font_synthesis);
        let key = crate::mix_language(key, self.language);
        crate::byte_ordered(crate::directed(key, self.base()), self.is_byte_order())
    }
}

/// How wrapped lines distribute across columns in multi-column text flow
/// ([`TextColumns`], `El::text_columns_with`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColumnPolicy {
    /// Minimize the tallest column's height across the configured columns (CSS
    /// `column-fill: balance`), placing extra lines in earlier columns on ties.
    #[default]
    Balanced,
    /// Fill each column top-to-bottom up to the available height before flowing into the next
    /// column (CSS `column-fill: auto`). Lines past the last column's height remain in the final
    /// column; without a finite height constraint, all lines stay in the first column.
    Sequential,
}

/// Multi-column text flow configuration: column count, horizontal gutter in logical points,
/// breaking [`ColumnPolicy`], and minimum [`orphans`](Self::orphans) / [`widows`](Self::widows)
/// line constraints. A `count <= 1` disables multi-column flow (single-column).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextColumns {
    count: u16,
    gap: f32,
    policy: ColumnPolicy,
    orphans: u16,
    widows: u16,
}

impl Default for TextColumns {
    #[inline]
    fn default() -> Self {
        Self::SINGLE
    }
}

impl Eq for TextColumns {}

impl TextColumns {
    /// Single-column default (`count = 1`, `gap = 0.0`, [`ColumnPolicy::Balanced`],
    /// `orphans = 1`, `widows = 1`).
    pub const SINGLE: Self = Self {
        count: 1,
        gap: 0.0,
        policy: ColumnPolicy::Balanced,
        orphans: 1,
        widows: 1,
    };

    /// Creates a balanced multi-column configuration with `count` columns separated by `gap`
    /// logical points. `count <= 1` produces single-column flow; non-finite or negative `gap`
    /// clamps to `0.0`. Both `orphans` and `widows` default to `1` (unconstrained).
    #[inline]
    pub fn new(count: usize, gap: f32) -> Self {
        let count = count.clamp(1, u16::MAX as usize) as u16;
        let gap = if count > 1 && gap.is_finite() && gap > 0.0 {
            gap
        } else {
            0.0
        };
        Self {
            count,
            gap,
            policy: ColumnPolicy::Balanced,
            orphans: 1,
            widows: 1,
        }
    }

    /// Sets the column breaking [`ColumnPolicy`].
    #[inline]
    pub fn policy(mut self, policy: ColumnPolicy) -> Self {
        if self.count > 1 {
            self.policy = policy;
        }
        self
    }

    /// Sets the minimum number of lines of a paragraph that must remain at the bottom of a column
    /// before a column break (CSS `orphans`). Values of `0` clamp to `1`; ignored when
    /// `count <= 1` so single-column flow stays normalized to [`Self::SINGLE`].
    #[inline]
    pub fn orphans(mut self, min_lines: u16) -> Self {
        if self.count > 1 {
            self.orphans = min_lines.max(1);
        }
        self
    }

    /// Sets the minimum number of lines of a paragraph that must appear at the top of the next
    /// column after a column break (CSS `widows`). Values of `0` clamp to `1`; ignored when
    /// `count <= 1` so single-column flow stays normalized to [`Self::SINGLE`].
    #[inline]
    pub fn widows(mut self, min_lines: u16) -> Self {
        if self.count > 1 {
            self.widows = min_lines.max(1);
        }
        self
    }

    /// Configured column count (`>= 1`).
    #[inline]
    pub const fn count(self) -> usize {
        self.count as usize
    }

    /// Horizontal gutter between adjacent columns in logical points (`>= 0.0`, always finite).
    #[inline]
    pub const fn gap(self) -> f32 {
        self.gap
    }

    /// Column breaking policy.
    #[inline]
    pub const fn column_policy(self) -> ColumnPolicy {
        self.policy
    }

    /// Minimum lines of a paragraph kept at the bottom of a column before a break (`>= 1`).
    #[inline]
    pub const fn orphan_lines(self) -> u16 {
        self.orphans
    }

    /// Minimum lines of a paragraph kept at the top of a column after a break (`>= 1`).
    #[inline]
    pub const fn widow_lines(self) -> u16 {
        self.widows
    }

    /// Whether multi-column flow is enabled (`count > 1`).
    #[inline]
    pub const fn is_active(self) -> bool {
        self.count > 1
    }

    /// Canonical `(count, gap_bits, policy_tag, orphans, widows)` tuple for deterministic hashing
    /// and comparison.
    #[doc(hidden)]
    #[inline]
    pub fn hash_bits(self) -> (u16, u32, u8, u16, u16) {
        if !self.is_active() {
            return (1, 0, 0, 1, 1);
        }
        let gap_bits = if self.gap == 0.0 { 0 } else { self.gap.to_bits() };
        let tag = match self.policy {
            ColumnPolicy::Balanced => 0,
            ColumnPolicy::Sequential => 1,
        };
        (self.count, gap_bits, tag, self.orphans, self.widows)
    }
}

/// Continuation-line hanging indent for wrapped paragraphs (`El::hanging_indent`,
/// `El::hanging_indent_chars`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HangingIndent {
    /// No hanging indent: continuation lines start flush at the inline-start edge.
    #[default]
    None,
    /// Indent every wrapped continuation line inward by a fixed width in points (`> 0.0`).
    Points(f32),
    /// Indent every wrapped continuation line of a paragraph by the shaped advance of that
    /// paragraph's first `n` Unicode scalar values (`> 0`).
    Chars(u32),
    /// Indent every wrapped continuation line of a paragraph by the shaped advance of that
    /// paragraph's leading spaces and tabs (tabs expanded to their tab stops) plus the next
    /// `extra_cols` characters (one column each in a fixed-pitch face), clamped to half the
    /// paragraph's first-line width. Suits wrapped source code.
    LeadingWhitespace { extra_cols: u8 },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<HangingIndent>() == 8);

impl HangingIndent {
    /// Converts a point width into a [`HangingIndent`]. Non-finite values return `None` (ignored);
    /// zero or negative values return `Some(HangingIndent::None)` (clearing any hanging indent).
    #[inline]
    pub fn points(points: f32) -> Option<Self> {
        if !points.is_finite() {
            None
        } else if points <= 0.0 {
            Some(Self::None)
        } else {
            Some(Self::Points(points))
        }
    }

    /// Converts a character count into a [`HangingIndent`]. Zero clears any hanging indent.
    #[inline]
    pub fn chars(chars: usize) -> Self {
        if chars == 0 {
            Self::None
        } else {
            Self::Chars(chars.min(u32::MAX as usize) as u32)
        }
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    /// Whether resolving this indent reads the paragraph's text.
    #[inline]
    pub const fn reads_text(self) -> bool {
        matches!(self, Self::Chars(_) | Self::LeadingWhitespace { .. })
    }

    /// Canonical `(tag, bits)` representation for layout cache hashing.
    #[inline]
    pub fn hash_bits(self) -> (u8, u32) {
        match self {
            Self::None => (0, 0),
            Self::Points(pt) if pt.is_finite() && pt > 0.0 => (1, pt.to_bits()),
            Self::Points(_) => (0, 0),
            Self::Chars(n) if n > 0 => (2, n),
            Self::Chars(_) => (0, 0),
            Self::LeadingWhitespace { extra_cols } => (3, u32::from(extra_cols)),
        }
    }
}

/// Per-source-line horizontal layout override for multi-line text and editable text fields
/// (`El::line_layouts`).
///
/// Entries are indexed by zero-based `\n`-delimited source line; lines beyond the supplied slice
/// use [`LineLayout::default()`] (zero offsets, soft-wrapping enabled).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LineLayout {
    /// Horizontal offset in logical points for the first visual line (may be negative for gutter
    /// outdents). Mirrors from the inline-start edge in right-to-left text.
    pub first_line_x: f32,
    /// Horizontal offset in logical points for wrapped continuation lines (visual lines >= 1).
    /// Mirrors from the inline-start edge in right-to-left text.
    pub wrap_x: f32,
    /// When `true`, this source line does not soft-wrap and may overflow horizontally.
    pub nowrap: bool,
}

impl LineLayout {
    /// Returns a copy with non-finite offsets replaced by `0.0` and `-0.0` canonicalised to `0.0`.
    #[inline]
    pub fn normalized(self) -> Self {
        let norm = |v: f32| if !v.is_finite() || v == 0.0 { 0.0 } else { v };
        Self { first_line_x: norm(self.first_line_x), wrap_x: norm(self.wrap_x), nowrap: self.nowrap }
    }

    /// Whether this entry matches [`LineLayout::default()`] (treating non-finite and `-0.0` as `0.0`).
    #[inline]
    pub fn is_default(self) -> bool {
        let n = self.normalized();
        n.first_line_x == 0.0 && n.wrap_x == 0.0 && !n.nowrap
    }

    /// Whether either horizontal offset is finite and strictly negative (gutter outdent).
    #[inline]
    pub fn has_negative_offset(self) -> bool {
        (self.first_line_x.is_finite() && self.first_line_x < 0.0)
            || (self.wrap_x.is_finite() && self.wrap_x < 0.0)
    }

    /// Canonical bit representation for layout cache hashing and equality.
    #[inline]
    pub fn hash_bits(self) -> (u32, u32, bool) {
        let n = self.normalized();
        (n.first_line_x.to_bits(), n.wrap_x.to_bits(), n.nowrap)
    }
}

/// Drops trailing default [`LineLayout`] entries so empty and all-default slices key identically.
#[doc(hidden)]
#[inline]
pub fn trim_line_layouts(layouts: &[LineLayout]) -> &[LineLayout] {
    let mut end = layouts.len();
    while end > 0 && layouts[end - 1].is_default() {
        end -= 1;
    }
    &layouts[..end]
}

/// A string that several text cells each show one grapheme of (see `El::advance_in`), hashed
/// once so cells and frames can look up its shaped layout without rehashing it.
#[derive(Clone, Debug)]
pub struct Run {
    text: Rc<str>,
    #[doc(hidden)]
    pub hash: u64,
}

impl Run {
    pub fn new(text: impl Into<Rc<str>>) -> Run {
        let text = text.into();
        Run { hash: hash::run_hash(&text), text }
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
    /// The run's cache key for one style and scale.
    #[doc(hidden)]
    pub fn key(&self, style: TextStyle, scale: f32) -> u64 {
        hash::run_key(self.hash, style, scale)
    }
}

/// Configuration for tail-preserving middle truncation ([`fit_middle`] and
/// `El::truncate_middle_with`).
///
/// The default matches `El::truncate_middle`: an even prefix/suffix split (`tail_graphemes: None`)
/// with the horizontal ellipsis `"…"` (U+2026). Setting `tail_graphemes` to `Some(n)` keeps the
/// last `n` Unicode extended grapheme clusters intact whenever `ellipsis + tail` fits inside the
/// available width, shrinking only the prefix; when the width is narrower than `ellipsis + tail`
/// (including when `n` is at least the string's grapheme count), truncation falls back to standard
/// end truncation with the same ellipsis.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MiddleTruncate {
    /// Trailing grapheme clusters to keep intact when truncating, or `None` for an even split
    /// between head and tail. `Some(0)` keeps no tail (end truncation with `ellipsis`).
    pub tail_graphemes: Option<usize>,
    /// Ellipsis string inserted between the preserved prefix and suffix. Defaults to `"…"`
    /// (U+2026).
    pub ellipsis: Cow<'static, str>,
}

impl MiddleTruncate {
    /// Default ellipsis string (`"…"`, U+2026).
    pub const DEFAULT_ELLIPSIS: &str = "…";

    /// Default configuration: even head/tail split with `"…"` (U+2026).
    pub const DEFAULT: Self = Self {
        tail_graphemes: None,
        ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS),
    };

    /// Creates the default configuration (even head/tail split, `"…"` ellipsis).
    #[inline]
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Creates a configuration that preserves the last `graphemes` extended grapheme clusters with
    /// the default `"…"` ellipsis.
    #[inline]
    pub const fn tail(graphemes: usize) -> Self {
        Self {
            tail_graphemes: Some(graphemes),
            ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS),
        }
    }

    /// Sets the number of trailing extended grapheme clusters to preserve when truncating.
    /// Passing `0` switches to end truncation with the configured ellipsis.
    #[inline]
    pub const fn tail_graphemes(mut self, graphemes: usize) -> Self {
        self.tail_graphemes = Some(graphemes);
        self
    }

    /// Resets the split to an even balance between prefix and suffix (`tail_graphemes = None`).
    #[inline]
    pub const fn even(mut self) -> Self {
        self.tail_graphemes = None;
        self
    }

    /// Sets a custom ellipsis string (for example `"..."`, `" ⋯ "`, or `""`).
    #[inline]
    pub fn ellipsis(mut self, ellipsis: impl Into<Cow<'static, str>>) -> Self {
        self.ellipsis = ellipsis.into();
        self
    }

    /// Returns the configured ellipsis string.
    #[inline]
    pub fn ellipsis_str(&self) -> &str {
        self.ellipsis.as_ref()
    }

    /// Whether this matches [`Self::DEFAULT`] (even split with `"…"`).
    #[inline]
    pub fn is_default(&self) -> bool {
        self.tail_graphemes.is_none() && self.ellipsis.as_ref() == Self::DEFAULT_ELLIPSIS
    }
}

impl Default for MiddleTruncate {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Extended middle-truncation options pairing [`MiddleTruncate`] with opt-in minimum-length,
/// head-preservation, and separator/path awareness.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MiddleTruncateOptions {
    /// Base trailing grapheme count and ellipsis string.
    pub base: MiddleTruncate,
    /// Minimum total extended grapheme clusters required before truncation applies (`0` disables).
    pub min_graphemes: usize,
    /// Minimum non-whitespace leading extended grapheme clusters required to keep a middle cut
    /// (`0` disables). When fewer fit (for example `head == 0`, which would otherwise emit
    /// `"…tail"`), truncation falls back to standard end truncation with the same ellipsis.
    pub min_head_graphemes: usize,
    min_head_width_bits: u32,
    separators: Cow<'static, str>,
}

impl MiddleTruncateOptions {
    /// Default path separators (`"/"` and `"\\"`), used by [`Self::path`].
    pub const PATH_SEPARATORS: &str = "/\\";
    /// Default configuration: even head/tail split with `"…"`, no guards or separators.
    pub const DEFAULT: Self = Self {
        base: MiddleTruncate::DEFAULT,
        min_graphemes: 0,
        min_head_graphemes: 0,
        min_head_width_bits: 0,
        separators: Cow::Borrowed(""),
    };

    /// Creates the default configuration (even head/tail split, `"…"` ellipsis).
    #[inline] pub const fn new() -> Self { Self::DEFAULT }
    /// Creates options preserving the last `graphemes` extended grapheme clusters.
    #[inline]
    pub const fn tail(graphemes: usize) -> Self {
        Self { base: MiddleTruncate::tail(graphemes), min_graphemes: 0, min_head_graphemes: 0, min_head_width_bits: 0, separators: Cow::Borrowed("") }
    }
    /// Wraps an existing [`MiddleTruncate`] configuration with no extra guards or separators.
    #[inline] pub fn from_truncate(base: MiddleTruncate) -> Self { Self { base, ..Self::DEFAULT } }
    /// Sets the number of trailing extended grapheme clusters to preserve (`0` = end truncation).
    #[inline] pub const fn tail_graphemes(mut self, graphemes: usize) -> Self { self.base.tail_graphemes = Some(graphemes); self }
    /// Resets the split to an even balance between prefix and suffix (`tail_graphemes = None`).
    #[inline] pub const fn even(mut self) -> Self { self.base.tail_graphemes = None; self }
    /// Sets a custom ellipsis string (for example `"..."`, `" ⋯ "`, or `""`).
    #[inline] pub fn ellipsis(mut self, ellipsis: impl Into<Cow<'static, str>>) -> Self { self.base.ellipsis = ellipsis.into(); self }
    /// Minimum total extended grapheme clusters before truncation applies (`0` disables).
    #[inline] pub const fn min_graphemes(mut self, graphemes: usize) -> Self { self.min_graphemes = graphemes; self }
    /// Minimum non-whitespace leading graphemes required for a middle cut (`0` disables).
    #[inline] pub const fn min_head_graphemes(mut self, graphemes: usize) -> Self { self.min_head_graphemes = graphemes; self }
    /// Minimum leading prefix width in logical points required for a middle cut (non-positive or
    /// non-finite disables); falls back to end truncation when narrower.
    #[inline]
    pub const fn min_head_width(mut self, points: f32) -> Self {
        self.min_head_width_bits = if points > 0.0 && points < f32::INFINITY { points.to_bits() } else { 0 };
        self
    }
    /// Returns the minimum leading prefix width in logical points (`0.0` when unset).
    #[inline] pub const fn min_head_width_points(&self) -> f32 { f32::from_bits(self.min_head_width_bits) }
    /// Segment separator characters (e.g. `"/\\"`). With `tail_graphemes == None`, preserves the
    /// final segment intact; in both modes snaps the leading cut down to an earlier separator when
    /// it fits without violating head guards.
    #[inline] pub fn separators(mut self, separators: impl Into<Cow<'static, str>>) -> Self { self.separators = separators.into(); self }
    /// Enables path-segment awareness using [`Self::PATH_SEPARATORS`] (`"/"` and `"\\"`).
    #[inline] pub fn path(mut self) -> Self { self.separators = Cow::Borrowed(Self::PATH_SEPARATORS); self }
    /// Returns the configured ellipsis string.
    #[inline] pub fn ellipsis_str(&self) -> &str { self.base.ellipsis_str() }
    /// Returns the configured segment separator characters (empty when unset).
    #[inline] pub fn separators_str(&self) -> &str { self.separators.as_ref() }
    /// Retained heap capacity in bytes of owned `base.ellipsis` and `separators` strings.
    #[doc(hidden)] #[inline] pub fn retained_bytes(&self) -> usize {
        let cap = |c: &Cow<'_, str>| match c { Cow::Owned(s) => s.capacity(), Cow::Borrowed(_) => 0 };
        cap(&self.base.ellipsis).saturating_add(cap(&self.separators))
    }
    /// Whether any guard or separator option beyond [`Self::base`] is set.
    #[inline]
    pub fn has_extended_options(&self) -> bool {
        self.min_graphemes != 0 || self.min_head_graphemes != 0 || self.min_head_width_bits != 0 || !self.separators.is_empty()
    }
    /// Whether this matches [`Self::DEFAULT`].
    #[inline] pub fn is_default(&self) -> bool { self.base.is_default() && !self.has_extended_options() }
    /// Whether a leading prefix guard (`min_head_graphemes > 0` or `min_head_width > 0.0`) is set.
    #[doc(hidden)] #[inline]
    pub const fn has_head_guard(&self) -> bool { self.min_head_graphemes > 0 || self.min_head_width_bits != 0 }
    /// Whether `cluster` is a single Unicode scalar matching one of the configured separators.
    #[doc(hidden)] #[inline]
    pub fn is_separator_cluster(&self, cluster: &str) -> bool {
        let seps = self.separators.as_ref();
        if seps.is_empty() { return false; }
        let mut chars = cluster.chars();
        matches!((chars.next(), chars.next()), (Some(c), None) if seps.contains(c))
    }
    /// Grapheme index (`0 < idx < n - 1`) of the last separator before the final non-separator.
    /// Returns `None` if `bounds` contains an out-of-bounds, inverted, or mid-UTF-8-char offset.
    #[doc(hidden)]
    pub fn last_segment_separator(&self, text: &str, bounds: &[usize]) -> Option<usize> {
        let n = bounds.len().checked_sub(1)?;
        if self.separators.is_empty() || n < 3 { return None; }
        let mut last = None;
        for g in (0..n).rev() {
            if !self.is_separator_cluster(text.get(bounds[g]..bounds[g + 1])?) {
                last = Some(g);
                break;
            }
        }
        let last = last?;
        if last <= 1 { return None; }
        for g in (1..last).rev() {
            if self.is_separator_cluster(text.get(bounds[g]..bounds[g + 1])?) { return Some(g); }
        }
        None
    }
    /// Snaps `head_g` down to the latest separator boundary `s < head_g` (`s >= max(1, min_head)`).
    /// Returns `None` if `bounds` contains an out-of-bounds, inverted, or mid-UTF-8-char offset.
    #[doc(hidden)]
    pub fn snap_head_separator(&self, text: &str, bounds: &[usize], head_g: usize) -> Option<usize> {
        if self.separators.is_empty() || head_g <= 1 || head_g >= bounds.len() { return None; }
        if self.is_separator_cluster(text.get(bounds[head_g - 1]..bounds[head_g])?) { return None; }
        let min_s = self.min_head_graphemes.max(1);
        if min_s >= head_g { return None; }
        for g in (min_s - 1..head_g - 1).rev() {
            if self.is_separator_cluster(text.get(bounds[g]..bounds[g + 1])?) { return Some(g + 1); }
        }
        None
    }
}

impl Default for MiddleTruncateOptions {
    #[inline] fn default() -> Self { Self::DEFAULT }
}

impl From<MiddleTruncate> for MiddleTruncateOptions {
    #[inline] fn from(base: MiddleTruncate) -> Self { Self::from_truncate(base) }
}

/// Result of fitting a string into a horizontal width with [`fit_middle`].
///
/// `head` and `tail` are UTF-8 byte offsets into the input string on extended grapheme cluster
/// boundaries with `head <= tail <= text.len()`. When `truncated` is `false`, `head` and `tail`
/// equal `text.len()` and the entire input already fits without inserting an ellipsis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiddleFit {
    /// End byte offset of the preserved leading slice (`&text[..head]`).
    pub head: usize,
    /// Start byte offset of the preserved trailing slice (`&text[tail..]`).
    pub tail: usize,
    /// Whether the string was shortened and needs the ellipsis inserted between `..head` and
    /// `tail..`.
    pub truncated: bool,
    /// Unrounded single-line advance in points of the fitted string (matching [`super::advance`]).
    pub width: f32,
}

impl MiddleFit {
    /// Preserved leading slice of `text`.
    ///
    /// Panics if `self` was not computed for `text`.
    #[inline]
    pub fn prefix<'a>(&self, text: &'a str) -> &'a str {
        &text[..self.head]
    }

    /// Preserved trailing slice of `text` (empty when `!self.truncated` or after end-truncation
    /// fallback).
    ///
    /// Panics if `self` was not computed for `text`.
    #[inline]
    pub fn suffix<'a>(&self, text: &'a str) -> &'a str {
        &text[self.tail..]
    }

    /// Returns `text` borrowed when `!self.truncated`, or `prefix + ellipsis + suffix` when
    /// truncated.
    ///
    /// Panics if `self` was not computed for `text`.
    pub fn format<'a>(&self, text: &'a str, ellipsis: &str) -> Cow<'a, str> {
        if !self.truncated {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(self.head + ellipsis.len() + (text.len() - self.tail));
        out.push_str(&text[..self.head]);
        out.push_str(ellipsis);
        out.push_str(&text[self.tail..]);
        Cow::Owned(out)
    }
}

static PRETTY: AtomicBool = AtomicBool::new(false);

/// Wraps the app's text as `text-wrap-style: pretty` does in Chromium: a paragraph that would end
/// on a lone short word takes a word or more down with it, pills and inline boxes included. Text
/// in a monospace family, justified, in an editor, cut to a number of lines or opted out with
/// `El::wrap_greedy` keeps greedy lines; `El::text_wrap` overrides this default per element or
/// subtree (including opting in to `Pretty` or `Balance` while the global default stays off). As in Chromium, a
/// paragraph whose last line holds an isolated run (inline code), one with a word broken inside to
/// fit (`wrap_anywhere`), and one in an indented block (a list item, a quote) also stay greedy. Call it before any text is laid
/// out: layouts are cached.
pub fn set_pretty_wrap(on: bool) {
    PRETTY.store(on, Ordering::Relaxed);
}

#[doc(hidden)]
pub fn pretty_wrap() -> bool {
    PRETTY.load(Ordering::Relaxed)
}
