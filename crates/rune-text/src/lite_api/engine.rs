//! Shaping and line-breaking ABI types matching `crate::engine`.

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use super::fontdb::{blob::FontBlob, collection::FamilyId};
use super::locales::Synthesis;
pub use super::views::{
    ClusterGlyphs, ClusterView, GlyphRunView, InlineBoxView, LineMetrics, LineRuns, LineView,
    LineVisualClusters, PositionedItem, PositionedRunGlyphs, RunGlyphs, RunView, VisualClusterItem,
    VisualRunClusters,
};

pub use rune_text_types::engine_types::*;

static UNICODE_LINE_BREAKS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Enables or disables pure Unicode (UAX #14) line breaking for the whole process.
pub fn set_unicode_line_breaks(enabled: bool) {
    UNICODE_LINE_BREAKS.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether pure Unicode (UAX #14) line breaking is enabled.
#[inline]
pub fn unicode_line_breaks() -> bool {
    UNICODE_LINE_BREAKS.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Whitespace {
    #[default]
    None = 0,
    Space = 1,
    NoBreakSpace = 2,
    IdeographicSpace = 3,
    OtherSpaceSeparator = 4,
    Tab = 5,
    Newline = 6,
    ControlWhitespace = 7,
}

impl Whitespace {
    #[inline]
    pub const fn is_whitespace(self) -> bool { !matches!(self, Self::None) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedCluster {
    pub byte_start: u32,
    pub advance: f32,
    pub glyph_data: u32,
    pub flags: u16,
    pub byte_len: u16,
}

impl ShapedCluster {
    pub const MAX_BYTE_LEN: usize = u16::MAX as usize;
    #[inline] pub const fn byte_range(self) -> Range<usize> {
        let s = self.byte_start as usize;
        s..s + self.byte_len as usize
    }
    #[inline] pub const fn whitespace(self) -> Whitespace { Whitespace::None }
    #[inline] pub const fn is_inline_glyph(self) -> bool { false }
    #[inline] pub const fn is_soft_wrap_before(self) -> bool { false }
    #[inline] pub const fn is_word_boundary(self) -> bool { false }
    #[inline] pub const fn is_ligature_cont(self) -> bool { false }
    #[inline] pub const fn is_grapheme_start(self) -> bool { true }
    #[inline] pub const fn glyph_len(self) -> usize { 0 }
    #[inline] pub const fn is_hard_line_break(self) -> bool { false }
    #[inline] pub const fn is_space_or_nbsp(self) -> bool { false }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShapedFace {
    pub blob: FontBlob,
    pub index: u32,
    pub synthesis: Synthesis,
    pub family: Option<FamilyId>,
}

impl Default for ShapedFace {
    fn default() -> Self {
        Self { blob: FontBlob::from_static(&[]), index: 0, synthesis: Synthesis::default(), family: None }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedRun {
    pub byte_start: u32,
    pub byte_end: u32,
    pub cluster_start: u32,
    pub cluster_end: u32,
    pub glyph_start: u32,
    pub glyph_end: u32,
    pub face_id: u32,
    pub span_id: u32,
    pub font_size: f32,
    pub advance: f32,
    pub mono_shift_px: f32,
    pub metrics_index: u32,
    pub coords_start: u16,
    pub coords_len: u16,
    pub bidi_level: BidiLevel,
    pub synth_bold: bool,
    pub flags: u16,
}

impl ShapedRun {
    #[inline] pub const fn byte_range(&self) -> Range<usize> { self.byte_start as usize..self.byte_end as usize }
    #[inline] pub const fn cluster_range(&self) -> Range<usize> { self.cluster_start as usize..self.cluster_end as usize }
    #[inline] pub const fn is_rtl(&self) -> bool { self.bidi_level.is_rtl() }
    #[inline] pub const fn has_multi_span(&self) -> bool { false }
    #[inline] pub const fn has_mark_pos(&self) -> bool { false }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedInlineBox {
    pub inline_box: InlineBox,
    pub bidi_level: BidiLevel,
    pub span_id: u32,
    pub ascent: f32,
    pub descent: f32,
    pub baseline_offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicalItem {
    TextRun(u32),
    InlineBox(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpanStyleMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub over: f32,
    pub under: f32,
    pub baseline_offset: f32,
    pub letter_spacing: f32,
    pub word_spacing: f32,
}

#[derive(Clone, Debug, Default)]
pub struct ShapedParagraph {
    pub text_len: u32,
    pub base_level: BidiLevel,
    pub quantize: bool,
    pub runs: Box<[ShapedRun]>,
    pub clusters: Box<[ShapedCluster]>,
    pub glyphs: Box<[Glyph]>,
    pub faces: Box<[ShapedFace]>,
    pub font_metrics: Box<[FontMetrics]>,
    pub normalized_coords: Box<[i16]>,
    pub span_metrics: Box<[SpanStyleMetrics]>,
    pub inline_boxes: Box<[ShapedInlineBox]>,
    pub logical_items: Box<[LogicalItem]>,
}

impl ShapedParagraph {
    pub fn empty() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<ShapedParagraph>> = OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(Self::default())))
    }
    pub fn with_text_len(text_len: usize) -> Arc<Self> {
        Arc::new(Self { text_len: text_len.min(u32::MAX as usize) as u32, ..Self::default() })
    }
    pub fn cluster_style_index(&self, _run_idx: usize, _cluster_idx: usize) -> u32 { 0 }
    pub fn caller_span_id(&self, _style_index: u32) -> u32 { 0 }
    pub fn cluster_byte_len(&self, cluster_idx: usize) -> usize {
        self.clusters.get(cluster_idx).map_or(0, |c| c.byte_len as usize)
    }
    pub fn cluster_byte_range(&self, cluster_idx: usize) -> Range<usize> {
        self.clusters.get(cluster_idx).map_or(0..0, |c| c.byte_range())
    }
    pub fn cluster_glyph_len(&self, _cluster_idx: usize) -> usize { 0 }
    pub fn run_coords(&self, _run_idx: usize) -> &[i16] { &[] }
    pub fn paragraph_level_at_byte(&self, _byte_offset: u32) -> BidiLevel { self.base_level }
    pub fn atom_raw_advance(&self, _start: usize, _end: usize) -> f32 { 0.0 }
    pub fn span_text_wrap(&self, _style_idx: u32) -> bool { true }
    pub fn span_overflow_wrap(&self, _style_idx: u32) -> bool { false }
    pub fn span_preserve_ws(&self, _style_idx: u32) -> bool { false }
    pub fn heap_bytes(&self) -> usize { 0 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineRecord {
    pub item_start: u32,
    pub item_len: u16,
    pub flags: u16,
    pub top: f32,
    pub baseline: f32,
    pub bottom: f32,
    pub advance: f32,
    pub byte_start: u32,
    pub byte_end: u32,
}

impl LineRecord {
    pub const fn new(
        item_start: u32,
        item_len: u16,
        reason: BreakReason,
        top: f32,
        baseline: f32,
        bottom: f32,
        advance: f32,
    ) -> Self {
        Self { item_start, item_len, flags: reason as u16, top, baseline, bottom, advance, byte_start: 0, byte_end: 0 }
    }
    #[inline] pub const fn with_byte_range(mut self, byte_start: u32, byte_end: u32) -> Self {
        self.byte_start = byte_start; self.byte_end = byte_end; self
    }
    #[inline] pub const fn break_reason(self) -> BreakReason { BreakReason::from_bits(self.flags as u8) }
    #[inline] pub const fn has_extra(self) -> bool { self.flags & (1 << 2) != 0 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineExtra {
    pub line_index: u32,
    pub offset: f32,
    pub indent: f32,
    pub hanging_advance: f32,
    pub inline_min_coord: f32,
    pub inline_max_coord: f32,
    pub content_top: f32,
    pub content_bottom: f32,
    pub line_height: f32,
    pub justify_per_gap: f32,
    pub justify_end_cluster: u32,
    pub num_justify_gaps: u32,
}

#[cfg(feature = "text-system-core")]
#[derive(Clone, Debug)]
pub(super) struct SysLine {
    pub(super) shaped: crate::system_text::ShapedLine,
    pub(super) font_size_px: f32,
}

#[derive(Clone, Debug)]
pub struct BrokenParagraph {
    pub shaped: Arc<ShapedParagraph>,
    pub lines: Vec<LineRecord>,
    pub line_extras: Vec<LineExtra>,
    pub width: f32,
    pub full_width: f32,
    pub height: f32,
    #[cfg_attr(not(feature = "text-full"), allow(dead_code))]
    pub(crate) height_f64: f64,
    pub alignment: Alignment,
    pub max_width: Option<f32>,
    #[cfg(feature = "text-system-core")]
    pub(super) sys_lines: Vec<SysLine>,
}

impl Default for BrokenParagraph {
    fn default() -> Self { Self::empty() }
}

impl BrokenParagraph {
    pub fn empty() -> Self {
        Self {
            shaped: ShapedParagraph::empty(),
            lines: Vec::new(),
            line_extras: Vec::new(),
            width: 0.0,
            full_width: 0.0,
            height: 0.0,
            height_f64: 0.0,
            alignment: Alignment::Start,
            max_width: None,
            #[cfg(feature = "text-system-core")]
            sys_lines: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.shaped = ShapedParagraph::empty();
        self.lines.clear();
        self.line_extras.clear();
        self.width = 0.0;
        self.full_width = 0.0;
        self.height = 0.0;
        self.height_f64 = 0.0;
        self.alignment = Alignment::Start;
        self.max_width = None;
        #[cfg(feature = "text-system-core")]
        self.sys_lines.clear();
    }

    #[inline] pub fn is_rtl(&self) -> bool { self.shaped.base_level.is_rtl() }
    #[inline] pub fn line_count(&self) -> usize { self.lines.len() }
    #[inline] pub fn len(&self) -> usize { self.lines.len() }
    #[inline] pub fn is_empty(&self) -> bool { self.lines.is_empty() }
    #[inline] pub fn width(&self) -> f32 { self.width }
    #[inline] pub fn full_width(&self) -> f32 { self.full_width }
    #[inline] pub fn height(&self) -> f32 { self.height }
    #[cfg_attr(not(feature = "text-full"), allow(dead_code))]
    #[inline] pub(crate) fn exact_height(&self) -> f64 { self.height_f64 }
    #[inline] pub fn text_len(&self) -> usize { self.shaped.text_len as usize }
    #[inline] pub fn layout_max_advance(&self) -> f32 { self.max_width.unwrap_or(f32::MAX) }
    #[inline] pub fn alignment(&self) -> Alignment { self.alignment }
    #[inline] pub fn shaped(&self) -> &Arc<ShapedParagraph> { &self.shaped }
    #[inline] pub fn has_styles_or_lines(&self) -> bool { !self.lines.is_empty() || self.shaped.text_len > 0 }
    #[inline]
    pub fn inline_boxes(&self) -> impl ExactSizeIterator<Item = &InlineBox> + '_ {
        self.shaped.inline_boxes.iter().map(|b| &b.inline_box)
    }
    #[inline] pub fn line_item_range(&self, line_idx: usize) -> Range<usize> {
        let Some(rec) = self.lines.get(line_idx) else { return 0..0 };
        rec.item_start as usize..rec.item_start as usize + usize::from(rec.item_len)
    }
    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.lines.capacity() * std::mem::size_of::<LineRecord>()
            + self.line_extras.capacity() * std::mem::size_of::<LineExtra>()
    }
    #[inline] pub fn has_inline_glyphs(&self) -> bool { false }
    #[inline] pub fn inline_glyph_id(&self, _glyph_idx: usize) -> u32 { 0 }
    #[inline] pub fn clear_inline_masks(&self) {}
    #[inline] pub fn has_inline_mask_stamp(&self) -> bool { false }
    #[inline] pub fn placed_inline_mask_count(&self) -> usize { 0 }
}

impl rune_text_types::EditParagraph for BrokenParagraph {
    #[inline]
    fn is_rtl(&self) -> bool {
        BrokenParagraph::is_rtl(self)
    }

    #[inline]
    fn has_rtl_runs(&self) -> bool {
        self.shaped.runs.iter().any(|r| r.bidi_level.is_rtl())
    }

    #[inline]
    fn caret(&self, at: usize, side: rune_core::Affinity, size: f32) -> BoundingBox {
        super::cursor::Cursor::from_byte_index(self, at, side).geometry(self, size)
    }

    #[inline]
    fn move_line(&self, byte: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        super::cursor::move_line(self, byte, down, goal)
    }

    #[inline]
    fn line_edge_with_affinity(
        &self,
        byte: usize,
        side: rune_core::Affinity,
        end: bool,
    ) -> (usize, rune_core::Affinity) {
        super::cursor::line_edge_with_affinity(self, byte, side, end)
    }

    #[inline]
    fn visual_step(
        &self,
        at: usize,
        side: rune_core::Affinity,
        right: bool,
        word: bool,
    ) -> Option<(usize, rune_core::Affinity)> {
        super::cursor::visual_step(self, at, side, right, word)
    }

    #[inline]
    fn space_ahead(&self, at: usize, side: rune_core::Affinity, right: bool) -> bool {
        super::cursor::space_ahead(self, at, side, right)
    }
}
