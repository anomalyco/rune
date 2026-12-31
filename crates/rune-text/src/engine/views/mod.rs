//! Zero-allocation `Copy` views ([`LineView`], [`PositionedItem`], [`GlyphRunView`], [`RunView`],
//! [`ClusterView`]), zero-alloc iterators ([`LineView::visual_clusters`], [`GlyphRunView::glyphs`],
//! [`GlyphRunView::positioned_glyphs`], [`ClusterView::glyphs`]), plus `O(log G)`
//! [`BrokenParagraph::cluster_at_byte`] and `O(log L)` line lookup over [`BrokenParagraph`].

#![forbid(unsafe_code)]

mod iter;
pub use iter::{ClusterGlyphs, LineRuns, LineVisualClusters, PositionedRunGlyphs, RunGlyphs, VisualRunClusters};
use iter::{justify_shift_at_byte, justify_shift_before_pos};

use std::ops::Range;

use super::breaker::{BrokenParagraph, LineExtra, LineRecord, VisualItem};
use super::shaped::{Glyph, ShapedCluster, ShapedFace, ShapedInlineBox, ShapedParagraph, ShapedRun};
use super::spans::{SPAN_FLAG_VA_BOTTOM, SPAN_FLAG_VA_TOP};
use super::unicode::Whitespace;
use super::{BidiLevel, BreakReason, FontMetrics, InlineBoxKind};

/// Zero-alloc `Copy` line metrics matching `parley::LineMetrics` geometry.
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

/// Zero-alloc `Copy` view of one broken line.
#[derive(Clone, Copy)]
pub struct LineView<'a> {
    broken: &'a BrokenParagraph,
    line_index: usize,
}

/// Positioned visual item yielded by [`LineView::items`].
#[derive(Clone, Copy)]
pub enum PositionedItem<'a> {
    GlyphRun(GlyphRunView<'a>),
    InlineBox(InlineBoxView<'a>),
}

/// Zero-alloc `Copy` view of a positioned inline box on a line.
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

/// Zero-alloc `Copy` view of a positioned glyph run slice on a line.
#[derive(Clone, Copy)]
pub struct GlyphRunView<'a> {
    broken: &'a BrokenParagraph,
    line_index: usize,
    item_pos: usize,
    item: VisualItem,
    run_index: u32,
    slice_start: u32,
    slice_end: u32,
}

/// Zero-alloc `Copy` view of a line-local run (contiguous visual slices of one [`ShapedRun`] on a line).
#[derive(Clone, Copy)]
pub struct RunView<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) run_index: usize,
    pub(super) cluster_start: u32,
    pub(super) cluster_end: u32,
    pub(super) offset: f32,
    pub(super) bidi_level: BidiLevel,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
}

/// Zero-alloc `Copy` view of one Stage-1 [`ShapedCluster`] (carrying optional line justification
/// and resolved line-local L1 bidi level).
#[derive(Clone, Copy)]
pub struct ClusterView<'a> {
    pub(super) shaped: &'a ShapedParagraph,
    pub(super) run_index: usize,
    pub(super) cluster_index: usize,
    pub(super) bidi_level: BidiLevel,
    pub(super) j_amt: f32,
    pub(super) j_end: u32,
}

/// One positioned cluster yielded in visual left-to-right order by [`LineView::visual_clusters`].
#[derive(Clone, Copy)]
pub struct VisualClusterItem<'a> {
    pub cluster: ClusterView<'a>,
    pub x0: f32,
    pub x1: f32,
}

#[inline]
pub(super) fn cluster_justify_extra(shaped: &ShapedParagraph, ci: usize, j_amt: f32, j_end: u32) -> f32 {
    if j_amt == 0.0 { return 0.0; }
    let c = shaped.clusters[ci];
    if !c.is_space_or_nbsp() || c.is_ligature_cont() { return 0.0; }
    let mut atom_end = ci + 1;
    while atom_end < shaped.clusters.len() && shaped.clusters[atom_end].is_ligature_cont() {
        atom_end += 1;
    }
    if (atom_end as u32) <= j_end { j_amt } else { 0.0 }
}

fn range_advance(shaped: &ShapedParagraph, start: usize, end: usize, j_amt: f32, j_end: u32) -> f32 {
    let mut total = 0.0_f32;
    let mut ci = start;
    let total_clusters = shaped.clusters.len();
    while ci < end {
        if shaped.clusters[ci].is_ligature_cont() {
            total += shaped.clusters[ci].advance;
            ci += 1;
            continue;
        }
        let mut atom_end = ci + 1;
        while atom_end < total_clusters && shaped.clusters[atom_end].is_ligature_cont() {
            atom_end += 1;
        }
        if atom_end <= end {
            total += shaped.atom_raw_advance(ci, atom_end);
            if j_amt != 0.0 && shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= j_end {
                total += j_amt;
            }
            ci = atom_end;
        } else {
            for c in &shaped.clusters[ci..end] {
                total += c.advance;
            }
            if j_amt != 0.0 && shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= j_end {
                total += j_amt;
            }
            ci = end;
        }
    }
    total
}

impl BrokenParagraph {
    #[inline]
    pub fn line(&self, index: usize) -> Option<LineView<'_>> {
        (index < self.lines.len()).then_some(LineView { broken: self, line_index: index })
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<LineView<'_>> {
        self.line(index)
    }

    #[inline]
    pub fn lines(&self) -> impl ExactSizeIterator<Item = LineView<'_>> + DoubleEndedIterator + '_ {
        (0..self.lines.len()).map(move |line_index| LineView { broken: self, line_index })
    }

    /// `O(log L)` line lookup for vertical coordinate `y`, clamping to first/last line.
    pub fn line_at_y(&self, y: f32) -> Option<LineView<'_>> {
        if self.lines.is_empty() { return None; }
        let idx = self.lines.partition_point(|l| l.bottom <= y);
        Some(LineView { broken: self, line_index: idx.min(self.lines.len() - 1) })
    }

    /// True `O(log L)` line lookup for UTF-8 `byte_offset` via `lines` (zero item scans).
    pub fn line_at_byte(&self, byte_offset: usize) -> Option<LineView<'_>> {
        if self.lines.is_empty() { return None; }
        let target = byte_offset as u32;
        let idx = self.lines.partition_point(|l| l.byte_end <= target);
        Some(LineView { broken: self, line_index: idx.min(self.lines.len() - 1) })
    }

    /// `O(log G)` binary search over Stage-1 clusters returning the cluster containing `byte_offset`.
    pub fn cluster_at_byte(&self, byte_offset: usize) -> Option<ClusterView<'_>> {
        let clusters = &self.shaped.clusters;
        if clusters.is_empty() { return None; }
        let (mut lo, mut hi) = (0_usize, clusters.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.shaped.cluster_byte_range(mid).end <= byte_offset {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let ci = lo.min(clusters.len() - 1);
        let run_idx = self.shaped.runs.partition_point(|r| r.cluster_end <= ci as u32);
        let ri = run_idx.min(self.shaped.runs.len().saturating_sub(1));
        let bidi_level = self.shaped.runs.get(ri).map_or(self.shaped.base_level, |r| r.bidi_level);
        Some(ClusterView { shaped: &self.shaped, run_index: ri, cluster_index: ci, bidi_level, j_amt: 0.0, j_end: u32::MAX })
    }
}

impl<'a> LineView<'a> {
    #[inline] pub fn index(self) -> usize { self.line_index }
    #[inline] pub fn len(self) -> usize { self.broken.line_item_range(self.line_index).len() }
    #[inline] pub fn is_empty(self) -> bool { self.len() == 0 }
    #[inline] pub fn record(self) -> LineRecord { self.broken.lines[self.line_index] }
    #[inline] pub fn extra(self) -> Option<LineExtra> {
        self.record().extra_pos(self.line_index as u32, &self.broken.line_extras).map(|p| self.broken.line_extras[p])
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
    #[inline] pub(crate) fn is_rtl(self) -> bool {
        self.broken.shaped.paragraph_level_at_byte(self.record().byte_start).is_rtl()
    }

    pub fn metrics(self) -> LineMetrics {
        let rec = self.record();
        let ex = self.extra();
        let offset = ex.map_or(0.0, |e| e.offset);
        let indent = ex.map_or(0.0, |e| e.indent);
        let hanging_advance = ex.map_or(0.0, |e| e.hanging_advance);
        let inline_min_coord = ex.map_or(0.0, |e| e.inline_min_coord);
        let inline_max_coord = ex.map_or(self.broken.max_width.unwrap_or(self.broken.width), |e| e.inline_max_coord);
        let line_height = ex.map_or(rec.bottom - rec.top, |e| e.line_height);
        let content_top = ex.map_or(rec.top, |e| e.content_top);
        let content_bottom = ex.map_or(rec.bottom, |e| e.content_bottom);
        let ascent = rec.baseline - content_top;
        let descent = content_bottom - rec.baseline;
        let leading = line_height - (ascent + descent);
        let min_coord = inline_min_coord + offset;
        LineMetrics {
            ascent,
            descent,
            leading,
            line_height,
            baseline: rec.baseline,
            offset,
            advance: rec.advance,
            trailing_whitespace: hanging_advance,
            min_coord,
            max_coord: min_coord + rec.advance,
            block_min_coord: rec.top,
            block_max_coord: rec.bottom,
            content_block_min_coord: content_top,
            content_block_max_coord: content_bottom,
            inline_min_coord,
            inline_max_coord,
            indent,
            hanging_advance,
        }
    }

    #[inline]
    pub fn text_range(self) -> Range<usize> {
        let rec = self.broken.lines[self.line_index];
        rec.byte_start as usize..rec.byte_end as usize
    }

    pub fn items(self) -> impl Iterator<Item = PositionedItem<'a>> + 'a {
        let range = self.broken.line_item_range(self.line_index);
        let x_origin = self.inline_min_coord() + self.offset();
        let baseline = self.baseline();
        let broken = self.broken;
        let line_index = self.line_index;

        range.enumerate().map(move |(rel_pos, abs_idx)| {
            let item = broken.items[abs_idx];
            if item.is_inline_box() {
                let sb = &broken.shaped.inline_boxes[item.index as usize];
                let j_shift = if sb.inline_box.is_transparent_overlay() {
                    justify_shift_at_byte(broken, line_index, sb.inline_box.index)
                } else {
                    justify_shift_before_pos(broken, line_index, rel_pos)
                };
                PositionedItem::InlineBox(InlineBoxView {
                    x: x_origin + item.x + j_shift,
                    y: baseline - sb.baseline_offset - sb.ascent,
                    width: sb.inline_box.width,
                    height: sb.inline_box.height,
                    id: sb.inline_box.id,
                    index: sb.inline_box.index,
                    kind: sb.inline_box.kind,
                    bidi_level: item.bidi_level(),
                    box_data: sb,
                })
            } else {
                let slice = broken.glyph_slices[item.index as usize];
                PositionedItem::GlyphRun(GlyphRunView {
                    broken,
                    line_index,
                    item_pos: rel_pos,
                    item,
                    run_index: slice.run_index,
                    slice_start: slice.cluster_start,
                    slice_end: slice.cluster_end,
                })
            }
        })
    }

    /// Zero-allocation iterator yielding deduplicated line-local [`RunView`]s (one per contiguous
    /// [`ShapedRun`] on this line, matching `parley::Line::runs`).
    pub fn runs(self) -> LineRuns<'a> {
        let range = self.broken.line_item_range(self.line_index);
        let extra = self.extra();
        let x_origin = extra.map_or(0.0, |e| e.inline_min_coord + e.offset);
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        LineRuns {
            broken: self.broken,
            line_index: self.line_index,
            line_start: range.start,
            abs_cur: range.start,
            abs_end: range.end,
            x_origin,
            j_amt,
            j_end,
        }
    }

    /// Zero-allocation iterator yielding per-style-slice [`GlyphRunView`]s on this line.
    pub fn glyph_runs(self) -> impl Iterator<Item = GlyphRunView<'a>> + 'a {
        self.items().filter_map(|it| match it {
            PositionedItem::GlyphRun(g) => Some(g),
            PositionedItem::InlineBox(_) => None,
        })
    }

    /// Zero-allocation iterator yielding every cluster on this line in visual left-to-right order
    /// with its exact positioned `[x0, x1]` span (including justification gaps).
    pub fn visual_clusters(self) -> LineVisualClusters<'a> {
        let range = self.broken.line_item_range(self.line_index);
        let extra = self.extra();
        let x_origin = extra.map_or(0.0, |e| e.inline_min_coord + e.offset);
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        LineVisualClusters {
            broken: self.broken,
            abs_cur: range.start,
            abs_end: range.end,
            x: x_origin,
            j_amt,
            j_end,
            run_index: 0,
            bidi_level: BidiLevel::new(0),
            cl_cur: 0,
            cl_end: 0,
        }
    }
}


impl<'a> GlyphRunView<'a> {
    /// Returns the line-local [`RunView`] owning this glyph slice (merging adjacent style slices
    /// of the same [`ShapedRun`] on this line, matching `parley::GlyphRun::run`).
    pub fn run(self) -> RunView<'a> {
        let range = self.broken.line_item_range(self.line_index);
        let extra = self.line_extra();
        let x_origin = extra.map_or(0.0, |e| e.inline_min_coord + e.offset);
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        let my_level = self.item.bidi_level();
        let (mut first_rel, mut cs, mut ce) = (self.item_pos, self.slice_start, self.slice_end);
        while first_rel > 0 {
            let prev = self.broken.items[range.start + first_rel - 1];
            if prev.is_inline_box() || prev.bidi_level() != my_level { break; }
            let sl = self.broken.glyph_slices[prev.index as usize];
            if sl.run_index != self.run_index { break; }
            first_rel -= 1;
            cs = cs.min(sl.cluster_start);
            ce = ce.max(sl.cluster_end);
        }
        let mut next_abs = range.start + self.item_pos + 1;
        while next_abs < range.end {
            let next = self.broken.items[next_abs];
            if next.is_inline_box() || next.bidi_level() != my_level { break; }
            let sl = self.broken.glyph_slices[next.index as usize];
            if sl.run_index != self.run_index { break; }
            cs = cs.min(sl.cluster_start);
            ce = ce.max(sl.cluster_end);
            next_abs += 1;
        }
        let first_item = self.broken.items[range.start + first_rel];
        let j_shift = justify_shift_before_pos(self.broken, self.line_index, first_rel);
        RunView {
            shaped: &self.broken.shaped,
            run_index: self.run_index as usize,
            cluster_start: cs,
            cluster_end: ce,
            offset: x_origin + first_item.x + j_shift,
            bidi_level: my_level,
            j_amt,
            j_end,
        }
    }

    #[inline] pub fn index(self) -> usize { self.item_pos }
    #[inline] pub fn raw_run_index(self) -> u32 { self.run_index }
    #[inline] pub fn bidi_level(self) -> BidiLevel { self.item.bidi_level() }
    #[inline] pub fn is_rtl(self) -> bool { self.item.bidi_level().is_rtl() }
    #[inline] pub fn font_size(self) -> f32 { self.broken.shaped.runs[self.run_index as usize].font_size }
    #[inline] pub fn font(self) -> &'a ShapedFace { self.face() }
    #[inline] pub fn normalized_coords(self) -> &'a [i16] { self.broken.shaped.run_coords(self.run_index as usize) }
    #[inline] pub fn metrics(self) -> FontMetrics {
        self.broken.shaped.font_metrics[self.broken.shaped.runs[self.run_index as usize].metrics_index as usize]
    }

    /// Exact UTF-8 byte range covered by this visual slice on the line.
    #[inline]
    pub fn text_range(self) -> Range<usize> {
        if self.slice_start >= self.slice_end {
            return self.broken.shaped.runs[self.run_index as usize].byte_range();
        }
        let s = self.broken.shaped.clusters[self.slice_start as usize].byte_start as usize;
        let e = self.broken.shaped.cluster_byte_range(self.slice_end as usize - 1).end;
        s..e
    }

    #[inline]
    pub fn line_extra(self) -> Option<LineExtra> {
        self.broken.line(self.line_index).and_then(LineView::extra)
    }

    /// Dense style table index of this slice.
    #[inline]
    pub fn style_index(self) -> u32 {
        if self.slice_start < self.slice_end {
            self.broken.shaped.cluster_style_index(self.run_index as usize, self.slice_start as usize)
        } else {
            self.broken.shaped.run_style_indices.get(self.run_index as usize).copied().unwrap_or(0)
        }
    }

    /// Caller-supplied `SpanInput::span_id` for this slice.
    #[inline]
    pub fn span_id(self) -> u32 {
        self.broken.shaped.caller_span_id(self.style_index())
    }

    #[inline]
    pub fn offset(self) -> f32 {
        let extra = self.line_extra();
        let x_origin = extra.map_or(0.0, |e| e.inline_min_coord + e.offset);
        let j_shift = justify_shift_before_pos(self.broken, self.line_index, self.item_pos);
        x_origin + self.item.x + j_shift
    }

    #[inline]
    pub fn baseline(self) -> f32 {
        let rec = self.broken.lines[self.line_index];
        let si = self.style_index() as usize;
        let sf = self.broken.shaped.span_flags.get(si).copied().unwrap_or(0);
        let m = self.broken.shaped.span_metrics.get(si).copied().unwrap_or_default();
        if (sf & SPAN_FLAG_VA_TOP) != 0 {
            rec.top + m.over
        } else if (sf & SPAN_FLAG_VA_BOTTOM) != 0 {
            rec.bottom - m.under
        } else {
            rec.baseline - m.baseline_offset
        }
    }

    #[inline]
    pub(crate) fn is_line_edge_aligned(self) -> bool {
        let si = self.style_index() as usize;
        let sf = self.broken.shaped.span_flags.get(si).copied().unwrap_or(0);
        (sf & (SPAN_FLAG_VA_TOP | SPAN_FLAG_VA_BOTTOM)) != 0
    }

    #[inline] pub fn mono_shift_px(self) -> f32 { self.broken.shaped.runs[self.run_index as usize].mono_shift_px }
    #[inline] pub fn synth_bold(self) -> bool { self.broken.shaped.runs[self.run_index as usize].synth_bold }
    #[inline] pub fn face(self) -> &'a ShapedFace {
        &self.broken.shaped.faces[self.broken.shaped.runs[self.run_index as usize].face_id as usize]
    }

    pub fn advance(self) -> f32 {
        let extra = self.line_extra();
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        if j_amt == 0.0 {
            return self.item.advance;
        }
        range_advance(&self.broken.shaped, self.slice_start as usize, self.slice_end as usize, j_amt, j_end)
    }

    pub fn clusters(self) -> impl ExactSizeIterator<Item = ClusterView<'a>> + DoubleEndedIterator + 'a {
        let shaped = &self.broken.shaped;
        let run_index = self.run_index as usize;
        let bidi_level = self.item.bidi_level();
        let (j_amt, j_end) = self.line_extra().map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        (self.slice_start as usize..self.slice_end as usize).map(move |cluster_index| {
            ClusterView { shaped, run_index, cluster_index, bidi_level, j_amt, j_end }
        })
    }

    /// Clusters of this slice in visual left-to-right order (reversed for RTL runs).
    pub fn visual_clusters(self) -> VisualRunClusters<'a> {
        let (j_amt, j_end) = self.line_extra().map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        VisualRunClusters {
            shaped: &self.broken.shaped,
            run_index: self.run_index as usize,
            bidi_level: self.item.bidi_level(),
            start: self.slice_start as usize,
            end: self.slice_end as usize,
            j_amt,
            j_end,
        }
    }

    /// Zero-allocation iterator yielding glyphs in visual paint order with relative `(x, y)`
    /// offsets and exact justified `advance` (matching `parley::GlyphRun::glyphs`).
    pub fn glyphs(self) -> RunGlyphs<'a> {
        let extra = self.line_extra();
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        let run_end = self.broken.shaped.runs[self.run_index as usize].cluster_end as usize;
        RunGlyphs {
            shaped: &self.broken.shaped,
            is_rtl: self.item.bidi_level().is_rtl(),
            run_end,
            cur_start: self.slice_start as usize,
            cur_end: self.slice_end as usize,
            j_amt,
            j_end,
            sub_start: 0,
            sub_end: 0,
            sub_j_extra: 0.0,
        }
    }

    /// Zero-allocation iterator yielding positioned glyphs in visual paint order with absolute
    /// `(x, y)` coordinates (matching `parley::GlyphRun::positioned_glyphs`).
    pub fn positioned_glyphs(self) -> PositionedRunGlyphs<'a> {
        let extra = self.line_extra();
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        let is_rtl = self.item.bidi_level().is_rtl();
        let start = self.slice_start as usize;
        let end = self.slice_end as usize;
        let run_end = self.broken.shaped.runs[self.run_index as usize].cluster_end as usize;
        PositionedRunGlyphs {
            shaped: &self.broken.shaped,
            is_rtl,
            start,
            end,
            run_end,
            cursor: if is_rtl { end } else { start },
            x: self.offset(),
            baseline: self.baseline(),
            j_amt,
            j_end,
            sub_start: 0,
            sub_end: 0,
            sub_gx: 0.0,
            sub_j_extra: 0.0,
            sub_update_x: false,
        }
    }
}

impl<'a> RunView<'a> {
    #[inline] pub fn index(self) -> usize { self.run_index }
    #[inline] pub fn raw(self) -> &'a ShapedRun { &self.shaped.runs[self.run_index] }
    #[inline] pub fn offset(self) -> f32 { self.offset }
    #[inline]
    pub fn byte_range(self) -> Range<usize> {
        if self.cluster_start >= self.cluster_end {
            return self.raw().byte_range();
        }
        let s = self.shaped.clusters[self.cluster_start as usize].byte_start as usize;
        let e = self.shaped.cluster_byte_range(self.cluster_end as usize - 1).end;
        s..e
    }
    #[inline] pub fn text_range(self) -> Range<usize> { self.byte_range() }
    #[inline] pub fn font_size(self) -> f32 { self.raw().font_size }
    #[inline] pub fn bidi_level(self) -> BidiLevel { self.bidi_level }
    #[inline] pub fn is_rtl(self) -> bool { self.bidi_level.is_rtl() }
    #[inline]
    pub fn advance(self) -> f32 {
        range_advance(self.shaped, self.cluster_start as usize, self.cluster_end as usize, self.j_amt, self.j_end)
    }
    #[inline] pub fn face(self) -> &'a ShapedFace { &self.shaped.faces[self.raw().face_id as usize] }
    #[inline] pub(crate) fn try_face(self) -> Option<&'a ShapedFace> { self.shaped.faces.get(self.raw().face_id as usize) }
    #[inline] pub fn font(self) -> &'a ShapedFace { self.face() }
    #[inline] pub fn metrics(self) -> FontMetrics { self.shaped.font_metrics[self.raw().metrics_index as usize] }
    #[inline] pub fn font_metrics(self) -> FontMetrics { self.metrics() }
    #[inline] pub fn synthesis(self) -> crate::fonts::locale::Synthesis { self.face().synthesis }
    #[inline] pub fn normalized_coords(self) -> &'a [i16] { self.shaped.run_coords(self.run_index) }

    #[inline]
    pub fn clusters(self) -> impl ExactSizeIterator<Item = ClusterView<'a>> + DoubleEndedIterator + 'a {
        let (shaped, run_index, bidi_level, j_amt, j_end) = (self.shaped, self.run_index, self.bidi_level, self.j_amt, self.j_end);
        (self.cluster_start as usize..self.cluster_end as usize).map(move |cluster_index| {
            ClusterView { shaped, run_index, cluster_index, bidi_level, j_amt, j_end }
        })
    }

    #[inline]
    pub fn visual_clusters(self) -> VisualRunClusters<'a> {
        VisualRunClusters {
            shaped: self.shaped,
            run_index: self.run_index,
            bidi_level: self.bidi_level,
            start: self.cluster_start as usize,
            end: self.cluster_end as usize,
            j_amt: self.j_amt,
            j_end: self.j_end,
        }
    }
}

impl<'a> ClusterView<'a> {
    #[inline] pub fn raw(self) -> ShapedCluster { self.shaped.clusters[self.cluster_index] }
    #[inline]
    pub fn run(self) -> RunView<'a> {
        let r = &self.shaped.runs[self.run_index];
        RunView {
            shaped: self.shaped,
            run_index: self.run_index,
            cluster_start: r.cluster_start,
            cluster_end: r.cluster_end,
            offset: 0.0,
            bidi_level: self.bidi_level,
            j_amt: self.j_amt,
            j_end: self.j_end,
        }
    }
    #[inline] pub fn byte_range(self) -> Range<usize> { self.shaped.cluster_byte_range(self.cluster_index) }
    #[inline] pub fn text_range(self) -> Range<usize> { self.byte_range() }
    #[inline]
    pub fn advance(self) -> f32 {
        self.raw().advance + cluster_justify_extra(self.shaped, self.cluster_index, self.j_amt, self.j_end)
    }
    #[inline] pub fn is_rtl(self) -> bool { self.bidi_level.is_rtl() }
    #[inline] pub fn is_ltr(self) -> bool { !self.is_rtl() }
    #[inline] pub fn whitespace(self) -> Whitespace { self.raw().whitespace() }
    #[inline] pub fn is_whitespace(self) -> bool { self.raw().whitespace().is_whitespace() }
    #[inline] pub fn is_hard_line_break(self) -> bool { self.raw().is_hard_line_break() }
    #[inline] pub fn is_space_or_nbsp(self) -> bool { self.raw().is_space_or_nbsp() }
    #[inline] pub fn is_soft_wrap_before(self) -> bool { self.raw().is_soft_wrap_before() }
    #[inline] pub fn is_word_boundary(self) -> bool { self.raw().is_word_boundary() }
    #[inline] pub fn is_ligature_cont(self) -> bool { self.raw().is_ligature_cont() }
    #[inline] pub fn is_ligature_continuation(self) -> bool { self.is_ligature_cont() }
    #[inline]
    pub fn is_ligature_start(self) -> bool {
        !self.is_ligature_cont()
            && self.shaped.clusters.get(self.cluster_index + 1).is_some_and(|n| n.is_ligature_cont())
    }
    #[inline] pub fn glyph_len(self) -> usize { self.shaped.cluster_glyph_len(self.cluster_index) }
    #[inline] pub fn style_index(self) -> u32 { self.shaped.cluster_style_index(self.run_index, self.cluster_index) }
    #[inline] pub fn span_id(self) -> u32 { self.shaped.caller_span_id(self.style_index()) }

    pub fn glyphs(self) -> ClusterGlyphs<'a> {
        let c = self.raw();
        if c.is_ligature_cont() {
            return ClusterGlyphs { shaped: self.shaped, inline: None, start: 0, end: 0, j_extra: 0.0 };
        }
        let j_extra = cluster_justify_extra(self.shaped, self.cluster_index, self.j_amt, self.j_end);
        if c.is_inline_glyph() {
            let mut atom_end = self.cluster_index + 1;
            while atom_end < self.shaped.clusters.len() && self.shaped.clusters[atom_end].is_ligature_cont() {
                atom_end += 1;
            }
            let adv = self.shaped.atom_raw_advance(self.cluster_index, atom_end) + j_extra;
            return ClusterGlyphs {
                shaped: self.shaped,
                inline: Some(Glyph { id: c.glyph_data, x: 0.0, y: 0.0, advance: adv }),
                start: 0,
                end: 0,
                j_extra: 0.0,
            };
        }
        let gs = c.glyph_data as usize;
        let gl = self.shaped.cluster_glyph_len(self.cluster_index);
        ClusterGlyphs { shaped: self.shaped, inline: None, start: gs, end: gs + gl, j_extra }
    }
}
