//! Read-only line, run, glyph-run, and cluster view types over [`BrokenParagraph`].

use std::marker::PhantomData;
use std::ops::Range;
use std::sync::OnceLock;

use super::engine::{
    BidiLevel, BreakReason, BrokenParagraph, FontMetrics, Glyph, InlineBoxKind, LineExtra,
    LineRecord, ShapedCluster, ShapedFace, ShapedInlineBox, ShapedRun, Whitespace,
};
use super::locales::Synthesis;

fn empty_face() -> &'static ShapedFace {
    static FACE: OnceLock<ShapedFace> = OnceLock::new();
    FACE.get_or_init(ShapedFace::default)
}

fn empty_run() -> &'static ShapedRun {
    static RUN: OnceLock<ShapedRun> = OnceLock::new();
    RUN.get_or_init(ShapedRun::default)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub leading: f32,
    pub line_height: f32,
    pub baseline: f32,
    pub offset: f32,
    pub advance: f32,
    pub trailing_whitespace: f32,
    pub min_coord: f32,
    pub max_coord: f32,
    pub block_min_coord: f32,
    pub block_max_coord: f32,
    pub content_block_min_coord: f32,
    pub content_block_max_coord: f32,
    pub inline_min_coord: f32,
    pub inline_max_coord: f32,
    pub indent: f32,
    pub hanging_advance: f32,
}

#[derive(Clone, Copy)]
pub struct LineView<'a> {
    broken: &'a BrokenParagraph,
    line_index: usize,
}

#[derive(Clone, Copy)]
pub enum PositionedItem<'a> {
    GlyphRun(GlyphRunView<'a>),
    InlineBox(InlineBoxView<'a>),
}

#[derive(Clone, Copy, Debug)]
pub struct InlineBoxView<'a> {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub id: u64,
    pub index: usize,
    pub kind: InlineBoxKind,
    pub bidi_level: BidiLevel,
    pub box_data: &'a ShapedInlineBox,
}

#[derive(Clone, Copy)]
pub struct GlyphRunView<'a> {
    _broken: PhantomData<&'a BrokenParagraph>,
}

#[derive(Clone, Copy)]
pub struct RunView<'a> {
    _broken: PhantomData<&'a BrokenParagraph>,
}

#[derive(Clone, Copy)]
pub struct ClusterView<'a> {
    _broken: PhantomData<&'a BrokenParagraph>,
}

#[derive(Clone, Copy)]
pub struct VisualClusterItem<'a> {
    pub cluster: ClusterView<'a>,
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Copy)]
pub struct LineRuns<'a>(PhantomData<&'a BrokenParagraph>);
impl<'a> Iterator for LineRuns<'a> {
    type Item = RunView<'a>;
    fn next(&mut self) -> Option<Self::Item> { None }
}

#[derive(Clone, Copy)]
pub struct LineVisualClusters<'a>(PhantomData<&'a BrokenParagraph>);
impl<'a> Iterator for LineVisualClusters<'a> {
    type Item = VisualClusterItem<'a>;
    fn next(&mut self) -> Option<Self::Item> { None }
}

#[derive(Clone, Copy)]
pub struct VisualRunClusters<'a>(PhantomData<&'a BrokenParagraph>);
impl<'a> Iterator for VisualRunClusters<'a> {
    type Item = ClusterView<'a>;
    fn next(&mut self) -> Option<Self::Item> { None }
    fn size_hint(&self) -> (usize, Option<usize>) { (0, Some(0)) }
}
impl ExactSizeIterator for VisualRunClusters<'_> {}

#[derive(Clone, Copy)]
pub struct RunGlyphs<'a>(PhantomData<&'a BrokenParagraph>);
impl Iterator for RunGlyphs<'_> {
    type Item = Glyph;
    fn next(&mut self) -> Option<Self::Item> { None }
}

#[derive(Clone, Copy)]
pub struct PositionedRunGlyphs<'a>(PhantomData<&'a BrokenParagraph>);
impl PositionedRunGlyphs<'_> {
    pub fn next_with_pen(&mut self) -> Option<(f32, Glyph)> { None }
}
impl Iterator for PositionedRunGlyphs<'_> {
    type Item = Glyph;
    fn next(&mut self) -> Option<Self::Item> { None }
}

#[derive(Clone, Copy)]
pub struct ClusterGlyphs<'a>(PhantomData<&'a BrokenParagraph>);
impl Iterator for ClusterGlyphs<'_> {
    type Item = Glyph;
    fn next(&mut self) -> Option<Self::Item> { None }
    fn size_hint(&self) -> (usize, Option<usize>) { (0, Some(0)) }
}
impl ExactSizeIterator for ClusterGlyphs<'_> {}

impl BrokenParagraph {
    #[inline]
    pub fn line(&self, index: usize) -> Option<LineView<'_>> {
        (index < self.lines.len()).then_some(LineView { broken: self, line_index: index })
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<LineView<'_>> {
        self.line(index)
    }

    pub fn lines(&self) -> impl ExactSizeIterator<Item = LineView<'_>> + DoubleEndedIterator + '_ {
        (0..self.lines.len()).map(move |line_index| LineView { broken: self, line_index })
    }

    pub fn line_at_y(&self, y: f32) -> Option<LineView<'_>> {
        if self.lines.is_empty() {
            return None;
        }
        let idx = self.lines.partition_point(|l| l.bottom <= y).min(self.lines.len() - 1);
        self.line(idx)
    }

    pub fn line_at_byte(&self, byte_offset: usize) -> Option<LineView<'_>> {
        if self.lines.is_empty() {
            return None;
        }
        let b = byte_offset.min(u32::MAX as usize) as u32;
        let idx = self.lines.partition_point(|l| l.byte_end <= b).min(self.lines.len() - 1);
        self.line(idx)
    }

    pub fn cluster_at_byte(&self, _byte_offset: usize) -> Option<ClusterView<'_>> {
        None
    }
}

impl<'a> LineView<'a> {
    #[inline] pub fn index(self) -> usize { self.line_index }
    #[inline] pub fn len(self) -> usize { self.broken.line_item_range(self.line_index).len() }
    #[inline] pub fn is_empty(self) -> bool { self.len() == 0 }
    #[inline] pub fn record(self) -> LineRecord { self.broken.lines[self.line_index] }
    #[inline] pub fn extra(self) -> Option<LineExtra> {
        // Matches `engine::breaker::LineRecord` hint layout (`LF_EXTRA_SHIFT = 3`, sentinel
        // `0x1FFF`), while falling back to direct-slot and `partition_point` lookup because
        // `lite_api::engine::LineRecord` does not expose `extra_pos` and `lite_api::shaping`
        // appends ascending `line_extras` without setting `has_extra()`.
        const EXTRA_SHIFT: u32 = 3;
        const EXTRA_SENTINEL: usize = 0x1FFF;
        let extras = &self.broken.line_extras;
        if extras.is_empty() {
            return None;
        }
        let target = u32::try_from(self.line_index).ok()?;
        let rec = self.record();
        if rec.has_extra() {
            let hint = usize::from(rec.flags >> EXTRA_SHIFT);
            if hint < EXTRA_SENTINEL
                && let Some(&ex) = extras.get(hint)
                && ex.line_index == target
                && (hint == 0 || extras[hint - 1].line_index < target)
            {
                return Some(ex);
            }
        }
        if let Some(&ex) = extras.get(self.line_index)
            && ex.line_index == target
            && (self.line_index == 0 || extras[self.line_index - 1].line_index < target)
        {
            return Some(ex);
        }
        let pos = extras.partition_point(|e| e.line_index < target);
        extras.get(pos).filter(|e| e.line_index == target).copied()
    }
    #[inline] pub fn top(self) -> f32 { self.record().top }
    #[inline] pub fn baseline(self) -> f32 { self.record().baseline }
    #[inline] pub fn bottom(self) -> f32 { self.record().bottom }
    #[inline] pub fn advance(self) -> f32 { self.record().advance }
    #[inline] pub fn offset(self) -> f32 { self.extra().map_or(0.0, |e| e.offset) }
    #[inline] pub fn inline_min_coord(self) -> f32 { self.extra().map_or(0.0, |e| e.inline_min_coord) }
    #[inline] pub fn indent(self) -> f32 { self.extra().map_or(0.0, |e| e.indent) }
    #[inline] pub fn hanging_advance(self) -> f32 { self.extra().map_or(0.0, |e| e.hanging_advance) }
    #[inline] pub fn line_height(self) -> f32 { self.extra().map_or(self.bottom() - self.top(), |e| e.line_height) }
    #[inline] pub fn break_reason(self) -> BreakReason { self.record().break_reason() }

    pub fn metrics(self) -> LineMetrics {
        let r = self.record();
        let ex = self.extra();
        let offset = ex.map_or(0.0, |e| e.offset);
        let ascent = (r.baseline - r.top).max(0.0);
        let descent = (r.bottom - r.baseline).max(0.0);
        LineMetrics {
            ascent,
            descent,
            leading: 0.0,
            line_height: ex.map_or(r.bottom - r.top, |e| e.line_height),
            baseline: r.baseline,
            offset,
            advance: r.advance,
            trailing_whitespace: 0.0,
            min_coord: offset,
            max_coord: offset + r.advance,
            block_min_coord: r.top,
            block_max_coord: r.bottom,
            content_block_min_coord: ex.map_or(r.top, |e| e.content_top),
            content_block_max_coord: ex.map_or(r.bottom, |e| e.content_bottom),
            inline_min_coord: ex.map_or(offset, |e| e.inline_min_coord),
            inline_max_coord: ex.map_or(offset + r.advance, |e| e.inline_max_coord),
            indent: ex.map_or(0.0, |e| e.indent),
            hanging_advance: ex.map_or(0.0, |e| e.hanging_advance),
        }
    }

    pub fn text_range(self) -> Range<usize> {
        self.broken.lines.get(self.line_index).map_or(0..0, |l| l.byte_start as usize..l.byte_end as usize)
    }

    pub fn items(self) -> impl Iterator<Item = PositionedItem<'a>> + 'a { std::iter::empty() }
    pub fn runs(self) -> LineRuns<'a> { LineRuns(PhantomData) }
    pub fn glyph_runs(self) -> impl Iterator<Item = GlyphRunView<'a>> + 'a { std::iter::empty() }
    pub fn visual_clusters(self) -> LineVisualClusters<'a> { LineVisualClusters(PhantomData) }
}

impl<'a> GlyphRunView<'a> {
    pub fn run(self) -> RunView<'a> { RunView { _broken: PhantomData } }
    pub fn index(self) -> usize { 0 }
    pub fn raw_run_index(self) -> u32 { 0 }
    pub fn bidi_level(self) -> BidiLevel { BidiLevel::new(0) }
    pub fn is_rtl(self) -> bool { false }
    pub fn font_size(self) -> f32 { 0.0 }
    pub fn font(self) -> &'a ShapedFace { empty_face() }
    pub fn normalized_coords(self) -> &'a [i16] { &[] }
    pub fn metrics(self) -> FontMetrics { FontMetrics::default() }
    pub fn text_range(self) -> Range<usize> { 0..0 }
    pub fn line_extra(self) -> Option<LineExtra> { None }
    pub fn style_index(self) -> u32 { 0 }
    pub fn span_id(self) -> u32 { 0 }
    pub fn offset(self) -> f32 { 0.0 }
    pub fn baseline(self) -> f32 { 0.0 }
    pub fn mono_shift_px(self) -> f32 { 0.0 }
    pub fn synth_bold(self) -> bool { false }
    pub fn face(self) -> &'a ShapedFace { empty_face() }
    pub fn advance(self) -> f32 { 0.0 }
    pub fn clusters(self) -> impl ExactSizeIterator<Item = ClusterView<'a>> + DoubleEndedIterator + 'a { std::iter::empty() }
    pub fn visual_clusters(self) -> VisualRunClusters<'a> { VisualRunClusters(PhantomData) }
    pub fn glyphs(self) -> RunGlyphs<'a> { RunGlyphs(PhantomData) }
    pub fn positioned_glyphs(self) -> PositionedRunGlyphs<'a> { PositionedRunGlyphs(PhantomData) }
}

impl<'a> RunView<'a> {
    pub fn index(self) -> usize { 0 }
    pub fn raw(self) -> &'a ShapedRun { empty_run() }
    pub fn offset(self) -> f32 { 0.0 }
    pub fn byte_range(self) -> Range<usize> { 0..0 }
    pub fn text_range(self) -> Range<usize> { 0..0 }
    pub fn font_size(self) -> f32 { 0.0 }
    pub fn bidi_level(self) -> BidiLevel { BidiLevel::new(0) }
    pub fn is_rtl(self) -> bool { false }
    pub fn advance(self) -> f32 { 0.0 }
    pub fn face(self) -> &'a ShapedFace { empty_face() }
    pub fn font(self) -> &'a ShapedFace { empty_face() }
    pub fn metrics(self) -> FontMetrics { FontMetrics::default() }
    pub fn font_metrics(self) -> FontMetrics { FontMetrics::default() }
    pub fn synthesis(self) -> Synthesis { Synthesis::default() }
    pub fn normalized_coords(self) -> &'a [i16] { &[] }
    pub fn clusters(self) -> impl ExactSizeIterator<Item = ClusterView<'a>> + DoubleEndedIterator + 'a { std::iter::empty() }
    pub fn visual_clusters(self) -> VisualRunClusters<'a> { VisualRunClusters(PhantomData) }
}

impl<'a> ClusterView<'a> {
    pub fn raw(self) -> ShapedCluster { ShapedCluster::default() }
    pub fn run(self) -> RunView<'a> { RunView { _broken: PhantomData } }
    pub fn byte_range(self) -> Range<usize> { 0..0 }
    pub fn text_range(self) -> Range<usize> { 0..0 }
    pub fn advance(self) -> f32 { 0.0 }
    pub fn is_rtl(self) -> bool { false }
    pub fn is_ltr(self) -> bool { true }
    pub fn whitespace(self) -> Whitespace { Whitespace::None }
    pub fn is_whitespace(self) -> bool { false }
    pub fn is_hard_line_break(self) -> bool { false }
    pub fn is_space_or_nbsp(self) -> bool { false }
    pub fn is_soft_wrap_before(self) -> bool { false }
    pub fn is_word_boundary(self) -> bool { false }
    pub fn is_ligature_cont(self) -> bool { false }
    pub fn is_ligature_continuation(self) -> bool { false }
    pub fn is_ligature_start(self) -> bool { false }
    pub fn glyph_len(self) -> usize { 0 }
    pub fn style_index(self) -> u32 { 0 }
    pub fn span_id(self) -> u32 { 0 }
    pub fn glyphs(self) -> ClusterGlyphs<'a> { ClusterGlyphs(PhantomData) }
}
