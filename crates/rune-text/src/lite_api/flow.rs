//! Borrowed text-flow view (`TextFlow`), layout slices (`Piece`), and zero-alloc `Pieces` iterator.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use rune_core::Affinity;
use rune_core::color::Color;
use rune_core::tok::TextStyle;

use super::cursor;
use super::dir::Flow;
use super::engine::{BoundingBox, BrokenParagraph};
use super::hash;
use super::layout::ColumnLayout;
use super::measurer::CustomTextLayout;
use super::paragraphs::{BlockLine, Hit, Paragraph, ParagraphLayout};
use super::span::{PillChip, Span, SpanProof};
use super::styles::{LineHeightMode, SpanBoxRun, TextDecoration};

#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct RangeBoundsCache;
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RangeEdgeBounds { #[doc(hidden)] pub bounds: BoundingBox }
impl RangeEdgeBounds {
    #[inline] #[doc(hidden)] pub fn union_disjoint(self, _other: Self) -> Self { self }
    #[inline] #[doc(hidden)] pub fn project_exact(&self, _ox: f32, _oy: f32, _s: f32) -> Option<[f32; 4]> { None }
}

impl RangeBoundsCache {
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize { 0 }
}

fn empty_broken() -> &'static BrokenParagraph {
    static EMPTY: OnceLock<BrokenParagraph> = OnceLock::new();
    EMPTY.get_or_init(BrokenParagraph::empty)
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Piece<'a> {
    pub layout: &'a BrokenParagraph,
    pub shared: Option<&'a Rc<BrokenParagraph>>,
    pub start: usize,
    pub end: usize,
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub flow: Flow,
    pub index: usize,
    pub shaped: bool,
    line_start: usize,
    line_end: usize,
    whole: bool,
}

impl<'a> Piece<'a> {
    pub(super) fn empty() -> Self {
        Self {
            layout: empty_broken(),
            shared: None,
            start: 0,
            end: 0,
            x: 0.0,
            y: 0.0,
            height: 0.0,
            flow: Flow::Ltr,
            index: 0,
            shaped: true,
            line_start: 0,
            line_end: 0,
            whole: true,
        }
    }

    pub(super) fn from_paragraph(p: &'a Paragraph, index: usize) -> Self {
        Self {
            layout: &p.layout,
            shared: Some(&p.layout),
            start: p.raw_start as usize,
            end: p.raw_end as usize,
            x: 0.0,
            y: p.raw_y,
            height: p.height,
            flow: p.flow(),
            index,
            shaped: p.is_shaped(),
            line_start: 0,
            line_end: p.layout.len(),
            whole: false,
        }
    }

    fn single(layout: &'a BrokenParagraph) -> Self {
        Self {
            layout,
            shared: None,
            start: 0,
            end: layout.text_len(),
            x: 0.0,
            y: 0.0,
            height: layout.height,
            flow: Flow::of_layout(layout),
            index: 0,
            shaped: true,
            line_start: 0,
            line_end: layout.len(),
            whole: true,
        }
    }

    pub fn line_range(&self) -> Range<usize> { self.line_start..self.line_end }
    pub fn is_whole(&self) -> bool { self.whole }
    pub fn is_blank(&self) -> bool { self.start == self.end && self.layout.is_empty() }
    pub fn is_shaped_identity_paragraph(&self) -> bool { self.whole && self.start == 0 }
    pub fn shaped(&self, at: usize) -> usize { at.saturating_sub(self.start) }
    pub fn content(&self, at: usize) -> usize { at.saturating_add(self.start) }
    pub fn spans<'s>(&self, spans: &'s [Span]) -> Cow<'s, [Span]> { Cow::Borrowed(spans) }
    pub fn spans_into<'s>(&self, spans: &'s [Span], _scratch: &'s mut Vec<Span>) -> &'s [Span] { spans }
    pub fn for_each_span_color(&self, spans: &[Span], mut f: impl FnMut(u32, u32, Option<Color>)) -> usize {
        for s in spans { f(s.start, s.end, s.color); }
        spans.len()
    }
    pub fn hash_span_colors<H: Hasher, C: Hash>(
        &self,
        spans: &[Span],
        h: &mut H,
        mut map_range: impl FnMut(u32, u32) -> (u32, u32),
        mut map_color: impl FnMut(Color) -> C,
    ) {
        for s in spans {
            if let Some(c) = s.color {
                map_range(s.start, s.end).hash(h);
                map_color(c).hash(h);
            }
        }
    }
    pub fn pills<'s>(&self, pills: &'s [PillChip]) -> Cow<'s, [PillChip]> { Cow::Borrowed(pills) }
    pub fn pills_into<'s>(&self, pills: &'s [PillChip], _scratch: &'s mut Vec<PillChip>) -> &'s [PillChip] { pills }
    pub fn strikes<'s>(&self, strikes: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> { Cow::Borrowed(strikes) }
    pub fn double_underlines<'s>(&self, underlines: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> { Cow::Borrowed(underlines) }
    pub fn double_strikes<'s>(&self, strikes: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> { Cow::Borrowed(strikes) }
    pub fn overlines<'s>(&self, overlines: &'s [(u32, u32, Option<Color>)]) -> Cow<'s, [(u32, u32, Option<Color>)]> { Cow::Borrowed(overlines) }
    pub fn text_decorations<'s>(&self, decorations: &'s [TextDecoration]) -> Cow<'s, [TextDecoration]> { Cow::Borrowed(decorations) }
    pub fn span_boxes<'s>(&self, span_boxes: &'s [SpanBoxRun]) -> Cow<'s, [SpanBoxRun]> { Cow::Borrowed(span_boxes) }
    pub fn span_boxes_into<'s>(&self, span_boxes: &'s [SpanBoxRun], _scratch: &'s mut Vec<SpanBoxRun>) -> &'s [SpanBoxRun] { span_boxes }
    pub fn clip(&self, a: usize, b: usize) -> Option<(usize, usize)> {
        let lo = a.max(self.start);
        let hi = b.min(self.end);
        (lo < hi).then_some((lo - self.start, hi - self.start))
    }
}

enum PiecesKind<'a> {
    Empty,
    Once(Option<Piece<'a>>),
    Columns { cols: &'a ColumnLayout, idx: usize },
    Paragraphs { pl: &'a ParagraphLayout, idx: usize, end: usize },
}

#[doc(hidden)]
pub struct Pieces<'a> {
    kind: PiecesKind<'a>,
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.kind {
            PiecesKind::Empty => None,
            PiecesKind::Once(slot) => slot.take(),
            PiecesKind::Columns { cols, idx } => {
                let slice = cols.columns.get(*idx)?;
                let i = *idx;
                *idx += 1;
                Some(Piece {
                    layout: &cols.layout,
                    shared: Some(&cols.layout),
                    start: slice.byte_range.start,
                    end: slice.byte_range.end,
                    x: slice.x,
                    y: -slice.y_offset,
                    height: slice.height,
                    flow: Flow::of_layout(&cols.layout),
                    index: i,
                    shaped: true,
                    line_start: slice.lines.start,
                    line_end: slice.lines.end,
                    whole: false,
                })
            }
            PiecesKind::Paragraphs { pl, idx, end } => {
                if *idx >= *end {
                    return None;
                }
                let i = *idx;
                *idx += 1;
                Some(pl.piece_of(i))
            }
        }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum TextFlow<'a> {
    Single(&'a BrokenParagraph),
    Columns(&'a ColumnLayout),
    Paragraphs(&'a ParagraphLayout),
    Custom(&'a CustomTextLayout),
}

impl<'a> TextFlow<'a> {
    pub fn is_multi_column(self) -> bool {
        matches!(self, Self::Columns(c) if c.column_count() > 1)
    }
    pub fn width(self) -> f32 {
        match self {
            Self::Single(bp) => bp.width,
            Self::Columns(c) => c.columns.last().map_or(c.layout.width, |s| s.x + s.col_width),
            Self::Paragraphs(pl) => pl.paragraphs.iter().map(|p| p.layout.width).fold(0.0, f32::max),
            Self::Custom(c) => c.width,
        }
    }
    pub fn full_width(self) -> f32 {
        match self {
            Self::Single(bp) => bp.full_width,
            Self::Columns(c) => self.width().max(c.layout.full_width),
            Self::Paragraphs(pl) => pl.paragraphs.iter().map(|p| p.layout.full_width).fold(0.0, f32::max),
            Self::Custom(c) => c.full_width,
        }
    }
    pub fn height(self) -> f32 {
        match self {
            Self::Single(bp) => bp.height,
            Self::Columns(c) => c.columns.iter().map(|s| s.height).fold(0.0, f32::max),
            Self::Paragraphs(pl) => pl.paragraphs.last().map_or(0.0, |p| p.raw_y + p.height),
            Self::Custom(c) => c.height,
        }
    }
    #[doc(hidden)]
    pub fn flow(self) -> Flow {
        match self {
            Self::Single(bp) => Flow::of_layout(bp),
            Self::Columns(c) => Flow::of_layout(&c.layout),
            Self::Paragraphs(pl) => pl.paragraphs.first().map_or(Flow::Ltr, Paragraph::flow),
            Self::Custom(_) => Flow::Ltr,
        }
    }
    pub fn stream_height_lag(self, _width: f32, _scale: f32) -> f32 { 0.0 }
    #[doc(hidden)]
    pub fn spec_height(self, style: TextStyle, scale: f32, exact: bool) -> f32 {
        self.spec_height_with_mode(style, scale, exact, LineHeightMode::Relative)
    }
    #[doc(hidden)]
    pub fn spec_height_with_mode(self, style: TextStyle, scale: f32, exact: bool, mode: LineHeightMode) -> f32 {
        match self {
            Self::Single(bp) => hash::spec_height_with_mode(bp, style, scale, exact, mode),
            Self::Custom(c) => c.spec_height_with_mode(style, scale, exact, mode),
            _ => {
                let h = self.height().max(style.line_px() * scale);
                if exact { h } else { h.ceil() }
            }
        }
    }
    #[doc(hidden)]
    pub fn pieces_in(self, top: f32, bottom: f32) -> Pieces<'a> {
        match self {
            Self::Paragraphs(pl) => {
                let start = pl.partition_point_bottom_lt(top);
                let end = pl.partition_point_y_le(bottom);
                Pieces { kind: PiecesKind::Paragraphs { pl, idx: start, end } }
            }
            _ => self.pieces(),
        }
    }
    #[doc(hidden)]
    pub fn pieces(self) -> Pieces<'a> {
        match self {
            Self::Single(bp) => Pieces { kind: PiecesKind::Once(Some(Piece::single(bp))) },
            Self::Columns(cols) => Pieces { kind: PiecesKind::Columns { cols, idx: 0 } },
            Self::Paragraphs(pl) => Pieces { kind: PiecesKind::Paragraphs { pl, idx: 0, end: pl.paragraphs.len() } },
            Self::Custom(_) => Pieces { kind: PiecesKind::Empty },
        }
    }
    #[doc(hidden)]
    pub fn piece_at(self, at: usize) -> Piece<'a> {
        match self {
            Self::Single(bp) => Piece::single(bp),
            Self::Paragraphs(pl) => {
                let idx = pl.paragraphs.partition_point(|p| (p.raw_end as usize) < at);
                pl.piece_of(idx.min(pl.paragraphs.len().saturating_sub(1)))
            }
            Self::Columns(cols) => self.pieces().find(|p| p.end >= at).unwrap_or_else(|| Piece::single(&cols.layout)),
            Self::Custom(_) => Piece::empty(),
        }
    }
    pub fn blank_start(self, _p: &Piece<'_>, _size: f32) -> f32 { 0.0 }
    #[doc(hidden)] #[inline] pub fn blank_line_layout_x(self, _p: &Piece<'_>) -> f32 { 0.0 }
    pub fn caret(self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        let p = self.piece_at(at);
        cursor::Cursor::from_byte_index(p.layout, p.shaped(at), side).geometry(p.layout, size)
    }
    pub fn line_bounds(self, _at: usize, _side: Affinity) -> (f32, f32) { (0.0, self.height()) }
    #[doc(hidden)]
    pub fn hit(self, _x: f32, _y: f32) -> Hit { Hit { index: 0, side: Affinity::Downstream, before: None } }
    pub fn line_edge(self, at: usize, end: bool) -> usize {
        let p = self.piece_at(at);
        p.content(cursor::line_edge(p.layout, p.shaped(at), end))
    }
    pub fn line_edge_with_affinity(self, at: usize, side: Affinity, end: bool) -> (usize, Affinity) {
        let p = self.piece_at(at);
        let (idx, aff) = cursor::line_edge_with_affinity(p.layout, p.shaped(at), side, end);
        (p.content(idx), aff)
    }
    pub fn visual_line(self, at: usize, _side: Affinity) -> (usize, usize) {
        let p = self.piece_at(at);
        (p.start, p.end)
    }
    pub fn at_visual_edge(self, _at: usize, _side: Affinity, _top: bool) -> bool { true }
    pub fn move_line_strict(self, _at: usize, _side: Affinity, _down: bool, _goal: Option<f32>) -> Option<(usize, Affinity, f32)> { None }
    pub fn edge_line_hit(self, _x: f32, _first: bool) -> (usize, Affinity) { (0, Affinity::Downstream) }
    pub fn move_line(self, _at: usize, _down: bool, _goal: Option<f32>) -> Option<(usize, f32)> { None }
    pub fn piece_line_offset(self, piece: &Piece<'_>) -> usize {
        match self {
            Self::Paragraphs(pl) => pl.paragraph_line_offset(piece.index),
            _ => piece.line_start,
        }
    }
    pub fn range_boxes(self, _a: usize, _b: usize, _pill_boxes: bool) -> Vec<(BoundingBox, f32)> { Vec::new() }
    pub fn range_bounds(self, _a: usize, _b: usize, _pill_boxes: bool) -> Option<BoundingBox> { None }
    #[doc(hidden)]
    pub fn range_bounds_with_cache(self, _a: usize, _b: usize, _pill_boxes: bool, _cache: Option<&mut Option<Box<RangeBoundsCache>>>) -> Option<BoundingBox> { None }
    #[doc(hidden)]
    pub fn range_edge_bounds_with_cache(self, _a: usize, _b: usize, _pill_boxes: bool, _cache: Option<&mut Option<Box<RangeBoundsCache>>>) -> Option<RangeEdgeBounds> { None }
    pub fn range_boxes_with_lines(self, _a: usize, _b: usize, _pill_boxes: bool) -> Vec<(BoundingBox, f32, usize)> { Vec::new() }
    pub fn inline_range_boxes(self, _a: usize, _b: usize) -> Vec<BoundingBox> { Vec::new() }
    /// The horizontal span its lines cover across, from the leftmost line start to the rightmost
    /// end, or `None` with no lines.
    pub fn extent(self) -> Option<(f32, f32)> {
        if let Self::Custom(c) = self {
            return c.extent();
        }
        let (lo, hi) = self
            .pieces()
            .flat_map(|p| {
                let x = p.x;
                p.line_range().filter_map(move |li| p.layout.get(li)).map(move |l| {
                    // `lite_api` stores each line's horizontal start in `offset` directly (and
                    // mirrors it into `inline_min_coord`), matching `emit` and `deco::line_end`.
                    (x + l.offset(), l.advance())
                })
            })
            .fold((f32::MAX, f32::NEG_INFINITY), |(lo, hi), (start, advance)| {
                (lo.min(start), hi.max(start + advance))
            });
        (lo <= hi).then_some((lo, hi))
    }
    pub fn line_span(self, _start: usize, _end: usize, _line_px: f32) -> Option<(f32, f32)> { Some((0.0, self.height())) }
    #[doc(hidden)]
    pub fn block_lines(self, _line_px: f32) -> Vec<BlockLine> { Vec::new() }
    pub fn span_proof(self) -> Option<SpanProof> {
        match self {
            Self::Paragraphs(pl) => Some(pl.span_proof()),
            _ => None,
        }
    }
    pub fn first_baseline(self) -> Option<f32> {
        match self {
            Self::Single(bp) => bp.lines.first().map(|l| l.baseline),
            Self::Columns(c) => c.layout.lines.first().map(|l| l.baseline),
            Self::Paragraphs(pl) => pl.paragraphs.first().and_then(|p| p.layout.lines.first()).map(|l| l.baseline),
            Self::Custom(c) => c.first_baseline(),
        }
    }
}

impl rune_text_types::EditFlow for TextFlow<'_> {
    #[inline]
    fn is_custom(&self) -> bool {
        matches!(self, Self::Custom(_))
    }

    fn piece_at(&self, at: usize) -> Option<rune_text_types::EditPiece<'_>> {
        if matches!(self, Self::Custom(_)) {
            return None;
        }
        let p = (*self).piece_at(at);
        Some(rune_text_types::EditPiece::new(p.layout, p.start, p.end, p.flow, &[], p.is_whole()))
    }

    #[inline]
    fn caret(&self, at: usize, side: Affinity, size: f32) -> BoundingBox {
        (*self).caret(at, side, size)
    }

    #[inline]
    fn line_edge(&self, at: usize, end: bool) -> usize {
        (*self).line_edge(at, end)
    }

    #[inline]
    fn line_edge_with_affinity(&self, at: usize, side: Affinity, end: bool) -> (usize, Affinity) {
        (*self).line_edge_with_affinity(at, side, end)
    }

    #[inline]
    fn move_line(&self, at: usize, down: bool, goal: Option<f32>) -> Option<(usize, f32)> {
        (*self).move_line(at, down, goal)
    }
}
