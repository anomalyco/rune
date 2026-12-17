//! First-party `#![forbid(unsafe_code)]` two-stage text shaping and line-breaking engine.
//!
//! - **Stage 1 (`Arc<ShapedParagraph>`):** text analysis (UAX #9 bidi, UAX #29 graphemes,
//!   UAX #14 + Chromium line breaks, OS dictionary word runs), sweep-line span flattening,
//!   itemization, grapheme font fallback over [`crate::fonts::collection::FontCollection`],
//!   and `rune-font` / verified-ASCII shaping into immutable, `Send + Sync` flat arrays.
//! - **Stage 2 (`Rc<BrokenParagraph>`):** width-dependent greedy or `rune-justify` total-fit
//!   line breaking with a 48-byte `Copy` stack cursor, UAX #9 L2 visual reordering, alignment,
//!   and fractional vertical line quantization — sharing `Arc<ShapedParagraph>` with zero
//!   copies across width changes.

#![forbid(unsafe_code)]

pub mod analyze;
pub mod ascii_table;
pub mod bidi;
pub mod break_table;
pub mod breaker;
pub(crate) mod incremental;
pub mod shaped;
pub mod shaper;
pub mod spans;
pub mod unicode;
pub mod views;

#[cfg(test)]
mod tests;

use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use crate::fonts::collection::{FamilyId, FontCollection};

pub use analyze::{Analysis, Analyzer, LineBreakConfig, LineBreakStrictness, WordBreakMode};
pub use breaker::{
    BreakParams, BrokenGlyph, BrokenParagraph, BrokenRunMeta, LineConstraint, MaskEpochStamp,
    PackedMask, TotalFitConfig,
};
pub use rune_core::Affinity;
pub use views::{
    ClusterView, GlyphRunView, InlineBoxView, LineMetrics, LineView, PositionedItem, RunView,
    VisualClusterItem,
};
pub use shaped::{
    Glyph, LogicalItem, ShapedCluster, ShapedFace, ShapedInlineBox, ShapedParagraph, ShapedRun,
};
pub use shaper::Shaper;
pub use spans::{SpanInput, SpanStyleMetrics, StyleRun};
pub use unicode::Whitespace;

/// Horizontal alignment of lines within a paragraph container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Alignment {
    #[default]
    Start = 0,
    End = 1,
    Left = 2,
    Center = 3,
    Right = 4,
    Justify = 5,
}

/// Fine-tuning options for [`Alignment`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlignmentOptions {
    pub align_when_overflowing: bool,
    pub last_line_alignment: Option<Alignment>,
}

/// Paragraph base writing direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BaseDirection {
    #[default]
    Auto = 0,
    Ltr = 1,
    Rtl = 2,
}

/// UAX #9 bidirectional embedding level (`0..=125`; even = LTR, odd = RTL).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct BidiLevel(u8);

impl BidiLevel {
    pub const MAX: Self = Self(125);

    #[inline]
    pub const fn new(level: u8) -> Self {
        Self(level)
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn is_ltr(self) -> bool {
        (self.0 & 1) == 0
    }

    #[inline]
    pub const fn is_rtl(self) -> bool {
        (self.0 & 1) != 0
    }
}

/// Axis-aligned rectangle in layout coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoundingBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BoundingBox {
    #[inline]
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn width(self) -> f32 {
        self.x1 - self.x0
    }

    #[inline]
    pub fn height(self) -> f32 {
        self.y1 - self.y0
    }
}

/// Reason a broken line terminated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BreakReason {
    #[default]
    None = 0,
    Regular = 1,
    Explicit = 2,
    Emergency = 3,
}

impl BreakReason {
    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            1 => Self::Regular,
            2 => Self::Explicit,
            3 => Self::Emergency,
            _ => Self::None,
        }
    }
}

/// OpenType font feature tag + value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Feature {
    pub tag: [u8; 4],
    pub value: u16,
}

impl Feature {
    #[inline]
    pub const fn new(tag: [u8; 4], value: u16) -> Self {
        Self { tag, value }
    }
}

/// OpenType variable font axis tag + user-space coordinate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variation {
    pub tag: [u8; 4],
    pub value: f32,
}

impl Variation {
    #[inline]
    pub const fn new(tag: [u8; 4], value: f32) -> Self {
        Self { tag, value }
    }
}

/// CSS `line-height` specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    FontSizeRelative(f32),
    Absolute(f32),
    MetricsRelative(f32),
}

impl Default for LineHeight {
    fn default() -> Self {
        Self::MetricsRelative(1.0)
    }
}

impl LineHeight {
    /// Resolves to layout pixels identically to `parley::LineHeight::resolve`.
    #[inline]
    pub fn resolve(self, font_size: f32, metrics: &FontMetrics, quantize: bool) -> f32 {
        match self {
            Self::Absolute(px) => px,
            Self::FontSizeRelative(factor) => factor * font_size,
            Self::MetricsRelative(factor) if quantize => {
                (metrics.ascent.round() + metrics.descent.round() + metrics.leading.round()) * factor
            }
            Self::MetricsRelative(factor) => {
                (metrics.ascent + metrics.descent + metrics.leading) * factor
            }
        }
    }
}

/// CSS `alignment-baseline` component of `vertical-align`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlignmentBaseline {
    #[default]
    Baseline,
    TextTop,
    TextBottom,
    Middle,
}

/// CSS `baseline-shift` component of `vertical-align`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BaselineShift {
    #[default]
    Zero,
    Length(f32),
    Sub,
    Super,
    Top,
    Bottom,
}

/// CSS `vertical-align` specification for a span or inline box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VerticalAlign {
    pub alignment: AlignmentBaseline,
    pub shift: BaselineShift,
}

impl VerticalAlign {
    pub const BASELINE: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Zero };
    pub const MIDDLE: Self = Self { alignment: AlignmentBaseline::Middle, shift: BaselineShift::Zero };
    pub const TEXT_TOP: Self = Self { alignment: AlignmentBaseline::TextTop, shift: BaselineShift::Zero };
    pub const TEXT_BOTTOM: Self = Self { alignment: AlignmentBaseline::TextBottom, shift: BaselineShift::Zero };
    pub const TOP: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Top };
    pub const BOTTOM: Self = Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Bottom };

    #[inline]
    pub const fn length(px: f32) -> Self {
        Self { alignment: AlignmentBaseline::Baseline, shift: BaselineShift::Length(px) }
    }

    #[inline]
    pub const fn is_line_relative(self) -> bool {
        matches!(self.shift, BaselineShift::Top | BaselineShift::Bottom)
    }
}

/// Scaled typographic metrics for one font face at one size and variation location.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub leading: f32,
    pub underline_offset: f32,
    pub underline_size: f32,
    pub strikethrough_offset: f32,
    pub strikethrough_size: f32,
    pub cap_height: Option<f32>,
    pub x_height: Option<f32>,
}

impl FontMetrics {
    /// Default fallback metrics when no font face is available.
    #[inline]
    pub const fn fallback(font_size: f32) -> Self {
        Self {
            ascent: font_size * 0.8,
            descent: font_size * 0.2,
            leading: 0.0,
            underline_offset: 0.0,
            underline_size: 0.0,
            strikethrough_offset: 0.0,
            strikethrough_size: 0.0,
            cap_height: None,
            x_height: None,
        }
    }

    /// Extracts scaled metrics from `rune_font::ScaledMetrics` matching HarfBuzz / Parley defaults.
    pub fn from_scaled_metrics(metrics: &rune_font::ScaledMetrics, font_size: f32) -> Self {
        let fallback_size = font_size / 18.0;
        let (underline_offset, underline_size) = metrics
            .underline
            .map_or((-fallback_size, fallback_size), |u| (u.offset, u.thickness));
        let (strikethrough_offset, strikethrough_size) = metrics
            .strikeout
            .map_or((metrics.ascent / 2.0, fallback_size), |s| (s.offset, s.thickness));
        Self {
            ascent: metrics.ascent,
            descent: -metrics.descent,
            leading: metrics.leading,
            underline_offset,
            underline_size,
            strikethrough_offset,
            strikethrough_size,
            cap_height: metrics.cap_height,
            x_height: metrics.x_height,
        }
    }
}

/// Positioning behavior of an [`InlineBox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InlineBoxKind {
    #[default]
    InFlow,
    OutOfFlow,
}

/// Atomic inline box embedded at a UTF-8 byte offset within a paragraph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBox {
    pub id: u64,
    pub index: usize,
    pub width: f32,
    pub height: f32,
    pub baseline: Option<f32>,
    pub kind: InlineBoxKind,
    pub vertical_align: VerticalAlign,
    pub keep_with_prev: bool,
    pub keep_with_next: bool,
    pub transparent_break: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InlineBox>() == 48);

impl InlineBox {
    #[inline]
    pub const fn new(id: u64, index: usize, width: f32, height: f32) -> Self {
        Self {
            id,
            index,
            width,
            height,
            baseline: None,
            kind: InlineBoxKind::InFlow,
            vertical_align: VerticalAlign {
                alignment: AlignmentBaseline::Baseline,
                shift: BaselineShift::Zero,
            },
            keep_with_prev: false,
            keep_with_next: false,
            transparent_break: false,
        }
    }

    /// True when this box is a zero-width, break-transparent in-flow box (with or without
    /// keep-with flags), so it never splits shaping segments and is placed against unbroken runs.
    #[inline]
    pub(crate) const fn is_transparent_overlay(self) -> bool {
        matches!(self.kind, InlineBoxKind::InFlow)
            && self.transparent_break
            && self.width == 0.0
    }
}

/// Stack-inline resolved family stack (up to 8 [`FamilyId`]s inline with zero heap allocation).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FamilyStack {
    Inline { items: [FamilyId; 8], len: u8 },
    Heap(Vec<FamilyId>),
}

impl Default for FamilyStack {
    fn default() -> Self {
        Self::Inline { items: [FamilyId::new(0); 8], len: 0 }
    }
}

impl FamilyStack {
    #[inline]
    pub const fn new() -> Self {
        Self::Inline { items: [FamilyId::new(0); 8], len: 0 }
    }

    pub fn from_slice(ids: &[FamilyId]) -> Self {
        if ids.len() <= 8 {
            let mut items = [FamilyId::new(0); 8];
            items[..ids.len()].copy_from_slice(ids);
            Self::Inline { items, len: ids.len() as u8 }
        } else {
            Self::Heap(ids.to_vec())
        }
    }

    pub fn push(&mut self, id: FamilyId) {
        match self {
            Self::Inline { items, len } if (*len as usize) < 8 => {
                items[*len as usize] = id;
                *len += 1;
            }
            Self::Inline { items, len } => {
                let mut vec = Vec::with_capacity(16);
                vec.extend_from_slice(&items[..*len as usize]);
                vec.push(id);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(id),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[FamilyId] {
        match self {
            Self::Inline { items, len } => &items[..*len as usize],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl Deref for FamilyStack {
    type Target = [FamilyId];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl FromIterator<FamilyId> for FamilyStack {
    fn from_iter<T: IntoIterator<Item = FamilyId>>(iter: T) -> Self {
        let mut stack = Self::new();
        for id in iter {
            stack.push(id);
        }
        stack
    }
}

/// Explicit analysis mode flags (no thread-local state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnalysisMode {
    /// Bypass UAX #9 bidi reordering and keep every character at level 0 (strict byte-order LTR).
    pub byte_order_ltr: bool,
    /// Skip word/line/dictionary segmentation for non-wrapping single-line displays while
    /// preserving grapheme boundaries and bidi levels.
    pub no_wrap: bool,
}

/// Reusable scratch buffers for Stage-1 shaping and Stage-2 line breaking.
#[derive(Default)]
pub struct EngineScratch {
    pub analyzer: Analyzer,
    pub analysis: Analysis,
    pub shaper: Shaper,
    pub span_scratch: spans::SpanScratch,
    pub breaker_scratch: breaker::BreakerScratch,
    shape_passes: usize,
}

impl EngineScratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of Stage-1 shaping passes executed on this scratch instance.
    #[doc(hidden)]
    #[inline]
    pub const fn shape_passes(&self) -> usize {
        self.shape_passes
    }

    /// Runs Stage-1 text analysis into [`Self::analysis`] so repeated shaping passes over the same
    /// `text` can reuse bidi, grapheme, word, and line-break boundaries without re-analyzing.
    pub fn analyze_paragraph(
        &mut self,
        text: &str,
        no_wrap_ranges: &[(usize, usize)],
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
    ) {
        self.analyzer.analyze(
            text,
            base_direction,
            mode,
            line_break,
            no_wrap_ranges,
            &mut self.analysis,
        );
    }

    /// Shapes `text` into an immutable [`Arc<ShapedParagraph>`] reusing [`Self::analysis`] from a
    /// prior [`Self::analyze_paragraph`] call for the same `text`.
    #[allow(clippy::too_many_arguments)]
    pub fn shape_analyzed_paragraph(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        quantize: bool,
        collection: &FontCollection,
    ) -> Arc<ShapedParagraph> {
        self.shape_passes = self.shape_passes.saturating_add(1);
        debug_assert_eq!(
            self.analysis.analyzed_text_len(),
            Some(text.len()),
            "shape_analyzed_paragraph requires analyze_paragraph for the same text",
        );
        let flattened = spans::flatten_spans(
            text,
            default_span,
            override_spans,
            &mut self.span_scratch,
        );
        debug_assert!(
            flattened.char_style_indices.is_empty()
                || self.analysis.char_info().len() == flattened.char_style_indices.len(),
            "analysis char count must match flattened text char count",
        );
        let mut builder = shaped::ShapedParagraphBuilder::new(
            text.len() as u32,
            self.analysis.paragraph_level(),
            quantize,
        );
        if !self.analysis.para_byte_levels.is_empty() {
            builder.para_base_levels = self.analysis.para_byte_levels.clone();
        }
        if !text.is_empty() {
            self.shaper.shape_into(
                text,
                &self.analysis,
                &flattened,
                inline_boxes,
                collection,
                &mut builder,
            );
        }
        spans::finalize_span_metrics(&flattened, collection, &mut builder, quantize);
        builder.finish_with_graphemes(text, self.analysis.char_info(), inline_boxes)
    }

    /// Runs Stage 1: analyze + flatten spans + shape into an immutable [`Arc<ShapedParagraph>`].
    #[allow(clippy::too_many_arguments)]
    pub fn shape_paragraph(
        &mut self,
        text: &str,
        default_span: &SpanInput<'_>,
        override_spans: &[SpanInput<'_>],
        inline_boxes: &[InlineBox],
        no_wrap_ranges: &[(usize, usize)],
        base_direction: BaseDirection,
        mode: AnalysisMode,
        line_break: LineBreakConfig,
        quantize: bool,
        collection: &FontCollection,
    ) -> Arc<ShapedParagraph> {
        self.analyze_paragraph(text, no_wrap_ranges, base_direction, mode, line_break);
        self.shape_analyzed_paragraph(
            text,
            default_span,
            override_spans,
            inline_boxes,
            quantize,
            collection,
        )
    }

    /// Runs Stage-1 incremental windowed analysis, shaping, guard-collar verification, and
    /// lossless 21-field `ShapedParagraph` splice. Returns `None` on any fail-closed fallback.
    pub(crate) fn try_shape_incremental(
        &mut self,
        collection: &FontCollection,
        params: &incremental::IncrementalShapeParams<'_>,
    ) -> Option<incremental::IncrementalShapeOutcome> {
        let out = incremental::try_shape_incremental(
            &mut self.analyzer,
            &mut self.analysis,
            &mut self.shaper,
            collection,
            params,
        )?;
        self.shape_passes = self.shape_passes.saturating_add(1);
        Some(out)
    }

    /// Runs Stage 2: break `shaped` into lines without cloning run/cluster/glyph arrays.
    pub fn break_paragraph(
        &mut self,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
    ) -> Rc<BrokenParagraph> {
        breaker::break_paragraph(shaped, params, &mut self.breaker_scratch)
    }

    /// Re-breaks `shaped` directly into an existing `BrokenParagraph`, reusing all `Vec`
    /// capacities with zero heap allocations once warm.
    pub fn rebreak_into(
        &mut self,
        target: &mut BrokenParagraph,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
    ) {
        target.rebreak_into(shaped, params, &mut self.breaker_scratch);
    }

    /// Re-breaks `shaped` into `target` with a caller-supplied per-line constraint callback
    /// (for indented blocks, `LineLayout`, pretty caps, and multi-pass pill fixup).
    pub fn rebreak_into_with(
        &mut self,
        target: &mut BrokenParagraph,
        shaped: Arc<ShapedParagraph>,
        params: &BreakParams<'_>,
        constraint_for: impl FnMut(usize, usize) -> LineConstraint,
    ) {
        target.rebreak_into_with(shaped, params, &mut self.breaker_scratch, constraint_for);
    }

    /// Enables or disables reusable ASCII edit headroom and segmented dirty-span retention
    /// (disabled for throwaway `Keep::Secret` scratch so secret paragraphs retain `0 B` extra).
    #[inline]
    pub(crate) fn set_ascii_edit_reuse_enabled(&mut self, enabled: bool) {
        self.analyzer.set_edit_headroom_enabled(enabled);
        self.shaper.set_ascii_segment_reuse_enabled(enabled);
    }

    /// Releases cached shaper plans/tables and trims scratch buffers during idle rest.
    pub fn clear_caches(&mut self) {
        self.shaper.clear_caches();
        self.analysis.clear();
        self.analysis.info.shrink_to(0);
        self.analysis.levels.shrink_to(0);
        self.analysis.para_levels.shrink_to(0);
        self.analysis.para_byte_levels.shrink_to(0);
        self.span_scratch.clear_and_shrink();
        self.breaker_scratch.clear_and_shrink();
    }
}