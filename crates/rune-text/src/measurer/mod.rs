//! Pluggable [`TextMeasurer`] trait and [`CustomTextLayout`] geometry for deterministic,
//! non-Parley, or cell-grid text layout.
//!
//! All coordinates on [`TextMeasureRequest`], [`MeasuredLine`], [`VisualCluster`], and
//! [`CaretStop`] are in **logical points**, matching `TextStyle`, `El::text_geometry`, and
//! `PositionedText`. `TextMeasureRequest::scale` carries the display scale factor so
//! grid-aligned providers can snap cluster edges to whole device pixels while keeping logical
//! coordinates across Rune's public API. Internally, [`CustomTextLayout`] converts positions to
//! device pixels using that scale to match [`TextFlow`].

use std::num::NonZeroU8;
use std::ops::Range;
use std::rc::Rc;

use crate::{Alignment, BaseDirection};
use crate::Affinity;
use rune_core::tok::TextStyle;

mod hit;
mod layout;

pub use layout::CustomTextLayout;
pub(crate) use hit::push_highlight_boxes;

use crate::{Block, HangingIndent, LineHeightMode, TextInput, TextLayout, TextSystem};

/// Horizontal width constraint passed to [`TextMeasurer::layout`] in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextWidth {
    /// CSS min-content probe (widest unbreakable run).
    MinContent,
    /// Unconstrained single/natural line width (CSS max-content).
    MaxContent,
    /// Finite available inline width in logical points.
    AtMost(f32),
}

/// Plain-text wrapping mode passed to [`TextMeasurer::layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainWrap {
    /// Do not wrap lines (only explicit line breaks split lines).
    NoWrap,
    /// Wrap at normal word/line-break opportunities.
    Word,
    /// Allow breaking anywhere inside runs wider than the available width.
    Anywhere,
}

/// Horizontal line alignment passed to [`TextMeasurer::layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlainAlign {
    /// Align to the inline start edge.
    Start,
    /// Center lines within the available width.
    Center,
    /// Align to the inline end edge.
    End,
}

impl PlainAlign {
    #[inline]
    pub(crate) fn from_alignment(align: Alignment) -> Option<Self> {
        match align {
            Alignment::Start | Alignment::Left => Some(Self::Start),
            Alignment::Center => Some(Self::Center),
            Alignment::End | Alignment::Right => Some(Self::End),
            Alignment::Justify => None,
        }
    }
}

/// Caret affinity at a line boundary or bidi/cluster boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaretSide {
    /// Associated with the preceding visual content (e.g. end of a soft-wrapped line).
    Upstream,
    /// Associated with the following visual content (e.g. start of the next visual line).
    Downstream,
}

impl CaretSide {
    #[inline]
    pub(crate) const fn to_affinity(self) -> Affinity {
        match self {
            Self::Upstream => Affinity::Upstream,
            Self::Downstream => Affinity::Downstream,
        }
    }

    #[inline]
    pub(crate) const fn from_affinity(affinity: Affinity) -> Self {
        match affinity {
            Affinity::Upstream => Self::Upstream,
            Affinity::Downstream => Self::Downstream,
        }
    }
}

/// How a [`MeasuredLine`] terminates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnd {
    /// Wrapped automatically due to width constraint.
    SoftWrap,
    /// Ended by an explicit newline (`\n` or `\r\n`).
    HardBreak,
    /// Final visual line of the text.
    EndOfText,
}

/// Input parameters passed to [`TextMeasurer::layout`].
///
/// For hidden secure/redacted fields, `display` contains only the masked display string (such as
/// `"••••"` or `"••••••••••••"`), never the underlying secret value. Revealed secure fields,
/// revealed secure labels, and text inside secure subtrees bypass [`TextMeasurer`] completely
/// and are shaped strictly by Rune's built-in shaper.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct TextMeasureRequest<'a> {
    /// The display UTF-8 string to lay out (masked for secure fields).
    pub display: &'a str,
    /// Resolved base text style (font size, weight, family slot, italic, line height).
    pub style: TextStyle,
    /// Width constraint in logical points.
    pub width: TextWidth,
    /// Wrapping mode.
    pub wrap: PlainWrap,
    /// Horizontal line alignment.
    pub align: PlainAlign,
    /// Line-height resolution mode.
    pub line_height_mode: LineHeightMode,
    /// Whether vertical line heights stay exact (`true`) or round up to device pixels (`false`).
    pub exact_lines: bool,
    /// Monospace tab stop interval in columns.
    pub tab_columns: NonZeroU8,
    /// Display scale factor (device pixels per logical point).
    pub scale: f32,
}

/// A single indivisible visual cluster on a [`MeasuredLine`], mapping UTF-8 bytes in
/// `TextMeasureRequest::display` to its horizontal range in logical points.
#[derive(Clone, Debug, PartialEq)]
pub struct VisualCluster {
    /// UTF-8 byte range in `display` (must lie on valid scalar boundaries).
    pub bytes: Range<usize>,
    /// Horizontal span `[start, end)` in logical points from the text origin.
    pub x: Range<f32>,
}

/// A valid caret stop on a [`MeasuredLine`], in logical points.
#[derive(Clone, Debug, PartialEq)]
pub struct CaretStop {
    /// UTF-8 byte offset in `display`.
    pub byte: usize,
    /// Affinity distinguishing soft-wrap boundary stops that share `byte`.
    pub side: CaretSide,
    /// Horizontal caret offset in logical points from the text origin.
    pub x: f32,
}

/// Geometry of a single visual line returned by [`TextMeasurer::layout`], in logical points.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredLine {
    /// UTF-8 byte range covered by this visual line inside `display`.
    pub bytes: Range<usize>,
    /// Termination kind for this visual line.
    pub end: LineEnd,
    /// Top offset from the text layout origin in logical points.
    pub top: f32,
    /// Line box height in logical points.
    pub height: f32,
    /// Alphabetic baseline offset from the text layout origin in logical points.
    pub baseline: f32,
    /// Line advance excluding hanging trailing whitespace, in logical points.
    pub advance: f32,
    /// Full line advance including trailing whitespace, in logical points.
    pub full_advance: f32,
    /// Visual clusters in this line, used for selection boxes and hit-test cluster ownership.
    pub clusters: Vec<VisualCluster>,
    /// Caret stops on this line, used for caret geometry, hit-testing, and keyboard navigation.
    pub carets: Vec<CaretStop>,
}

/// Complete visual line, cluster, and caret geometry produced by a [`TextMeasurer`], in logical
/// points.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredText {
    /// Visual lines ordered from top to bottom.
    pub lines: Vec<MeasuredLine>,
}

impl MeasuredText {
    /// Whether this layout contains no visual lines.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Maximum line `advance` (excluding hanging trailing whitespace) in logical points.
    pub fn width(&self) -> f32 {
        self.lines
            .iter()
            .fold(0.0f32, |acc, l| acc.max(non_neg_finite(l.advance)))
    }

    /// Maximum line `full_advance` (including trailing whitespace) in logical points.
    pub fn full_width(&self) -> f32 {
        self.lines
            .iter()
            .fold(0.0f32, |acc, l| acc.max(non_neg_finite(l.full_advance).max(non_neg_finite(l.advance))))
    }

    /// Total layout height (`max(top + height)`) in logical points.
    pub fn height(&self) -> f32 {
        self.lines.iter().fold(0.0f32, |acc, l| {
            let bot = finite_or_zero(l.top) + non_neg_finite(l.height);
            acc.max(non_neg_finite(bot))
        })
    }

    /// Computed layout height in device pixels at `scale`, honoring provider line heights directly
    /// when non-empty and falling back to `style.line_px() * scale` when empty.
    pub(crate) fn spec_height_px(
        &self,
        style: TextStyle,
        scale: f32,
        exact: bool,
        _mode: LineHeightMode,
    ) -> f32 {
        let s = sanitize_scale(scale);
        let raw_h = self.height() * s;
        let h = if !self.lines.is_empty() && raw_h > 0.0 {
            raw_h
        } else {
            raw_h.max(style.line_px() * s)
        };
        if exact { (h * 64.0).round() / 64.0 } else { h.ceil() }
    }
}

/// Opt-in host text measurement provider attached to a [`TextSystem`].
///
/// Returning `Some(MeasuredText)` assigns ownership of layout, wrapping, baseline, caret
/// placement, hit-testing, and selection geometry for that plain-text leaf to the provider without
/// invoking Parley shaping (native glyph-atlas draws are skipped by default for custom leaves).
/// Returning `None` falls back cleanly to the `TextSystem`'s built-in Parley shaper and font
/// stack. Providers should return `Some` or `None` consistently across width probes for the same
/// leaf.
pub trait TextMeasurer: 'static {
    /// Measures and breaks `request.display` in logical points, or returns `None` to fall back to
    /// native shaping.
    fn layout(&self, request: &TextMeasureRequest<'_>) -> Option<MeasuredText>;
}


#[inline]
pub(super) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

#[inline]
pub(super) fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
pub(super) fn non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Whether `spec` at `align` is a plain-text leaf eligible for [`TextMeasurer`].
///
/// Redacted inputs are rejected by default and may cross [`TextMeasurer`] only when Rune's own
/// bullet-mask generator explicitly sets `spec.masked_display = true` (never inferred from
/// characters in `spec.content`, so a literal password such as `"••••"` can never slip through).
/// Leaves whose paragraph base direction resolves to RTL fall back to Parley because
/// [`TextMeasureRequest`] and [`MeasuredText`] do not carry paragraph direction and
/// [`crate::TextFlow::Custom`] always reports LTR flow.
#[inline]
fn is_plain_measurable(spec: &TextInput<'_>, align: Alignment) -> bool {
    (!spec.redacted || spec.masked_display)
        && align != Alignment::Justify
        && spec.base() != BaseDirection::Rtl
        && spec.spans.is_empty()
        && spec.pills.is_empty()
        && spec.span_boxes.is_empty()
        && spec.inline_boxes.is_empty()
        && spec.line_widgets.is_empty()
        && spec.no_wrap_ranges.is_empty()
        && spec.span_styles.is_empty()
        && spec.language.is_none()
        && spec.word_break == crate::WordBreak::Normal
        && !spec.wrap_trailing_spaces
        && !spec.balance
        && spec.text_box_trim == crate::TextBoxTrim::None && spec.has_default_font_extras()
        && spec.line_layouts.is_empty()
        && spec.text_indent == 0.0
        && spec.hanging_indent == HangingIndent::None
        && spec.blocks.iter().all(|&b| b == Block::Paragraph)
}

impl TextSystem {
    /// Attaches a pluggable [`TextMeasurer`] to this `TextSystem` (builder form).
    ///
    /// Invalidates cached layouts so subsequent layout and view-time `measure*` calls consult the
    /// attached measurer. Reuse via `Runtime::with_text` and `measure::lend` keeps one ownership
    /// path across view builds, layout, relayout, selection, and text editing.
    pub fn with_measurer(mut self, measurer: Rc<dyn TextMeasurer>) -> Self {
        self.set_measurer(Some(measurer));
        self
    }

    /// Replaces or clears (`None`) this `TextSystem`'s pluggable [`TextMeasurer`], dropping cached
    /// layouts and advancing [`Self::text_epoch`].
    pub fn set_measurer(&mut self, measurer: Option<Rc<dyn TextMeasurer>>) {
        self.measurer = measurer;
        self.drop_shaped();
    }

    /// The currently attached pluggable [`TextMeasurer`], if any.
    #[inline]
    pub fn measurer(&self) -> Option<&Rc<dyn TextMeasurer>> {
        self.measurer.as_ref()
    }

    /// Whether a pluggable [`TextMeasurer`] is attached (`false` on the default path).
    #[inline]
    pub fn has_measurer(&self) -> bool {
        self.measurer.is_some()
    }

    /// Invalidates cached text layouts and advances [`Self::text_epoch`] when an external
    /// [`TextMeasurer`]'s metrics change (for example cell size or zoom).
    pub fn invalidate_measurements(&mut self) {
        self.drop_shaped();
    }

    /// Attempts to lay out a plain-text leaf using the attached [`TextMeasurer`]. Returns `None`
    /// immediately (one `Option` branch) when no measurer is installed, when `spec` carries rich
    /// spans/blocks/inlines/justify or an RTL base direction, or when the measurer declines the
    /// leaf.
    #[doc(hidden)]
    pub fn try_layout_custom(
        &self,
        spec: &TextInput<'_>,
        width: TextWidth,
        wrap: PlainWrap,
        align: Alignment,
        exact_lines: bool,
        scale: f32,
    ) -> Option<TextLayout> {
        let measurer = self.measurer.as_ref()?;
        if !is_plain_measurable(spec, align) {
            return None;
        }
        let plain_align = PlainAlign::from_alignment(align)?;
        let req = TextMeasureRequest {
            display: spec.content,
            style: spec.style,
            width,
            wrap,
            align: plain_align,
            line_height_mode: spec.line_height_mode,
            exact_lines,
            tab_columns: spec.mono_tab_columns,
            scale: sanitize_scale(scale),
        };
        let measured = measurer.layout(&req)?;
        Some(TextLayout::Custom(Rc::new(CustomTextLayout::new(measured, scale))))
    }

    /// Attempts to measure plain text for `measure*` view-time helpers via the attached
    /// [`TextMeasurer`]. Returns `None` immediately when no measurer is installed or it declines.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_measure_custom(
        &self,
        text: &str,
        style: TextStyle,
        width: TextWidth,
        wrap: PlainWrap,
        align: Alignment,
        line_height_mode: LineHeightMode,
        exact_lines: bool,
        tab_columns: NonZeroU8,
        scale: f32,
    ) -> Option<MeasuredText> {
        let measurer = self.measurer.as_ref()?;
        let plain_align = PlainAlign::from_alignment(align)?;
        let req = TextMeasureRequest {
            display: text,
            style,
            width,
            wrap,
            align: plain_align,
            line_height_mode,
            exact_lines,
            tab_columns,
            scale: sanitize_scale(scale),
        };
        measurer.layout(&req)
    }
}

#[cfg(test)]
mod rtl_tests;
#[cfg(test)]
mod tests;