//! Zero-allocation `Copy` views ([`LineView`], [`PositionedItem`], [`GlyphRunView`], [`RunView`],
//! [`ClusterView`]) plus `O(log G)` [`BrokenParagraph::cluster_at_byte`] and `O(log L)` line
//! lookup over [`BrokenParagraph`].

#![forbid(unsafe_code)]

use std::ops::Range;

use super::breaker::{BrokenParagraph, LineExtra, LineRecord, VisualItem};
use super::shaped::{Glyph, ShapedCluster, ShapedFace, ShapedInlineBox, ShapedParagraph, ShapedRun};
use super::unicode::Whitespace;
use super::{BidiLevel, BreakReason, FontMetrics};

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
#[derive(Clone, Copy)]
pub struct InlineBoxView<'a> {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub id: u64,
    pub index: usize,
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

/// Zero-alloc `Copy` view of an underlying Stage-1 [`ShapedRun`].
#[derive(Clone, Copy)]
pub struct RunView<'a> {
    shaped: &'a ShapedParagraph,
    run_index: usize,
}

/// Zero-alloc `Copy` view of one Stage-1 [`ShapedCluster`].
#[derive(Clone, Copy)]
pub struct ClusterView<'a> {
    shaped: &'a ShapedParagraph,
    run_index: usize,
    cluster_index: usize,
}

impl BrokenParagraph {
    #[inline]
    pub fn line(&self, index: usize) -> Option<LineView<'_>> {
        (index < self.lines.len()).then_some(LineView { broken: self, line_index: index })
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

    /// True `O(log L)` line lookup for UTF-8 `byte_offset` via `line_byte_ranges` (zero item scans).
    pub fn line_at_byte(&self, byte_offset: usize) -> Option<LineView<'_>> {
        if self.lines.is_empty() { return None; }
        let target = byte_offset as u32;
        let idx = self.line_byte_ranges.partition_point(|&(_, end)| end <= target);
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
        Some(ClusterView { shaped: &self.shaped, run_index: ri, cluster_index: ci })
    }
}

impl<'a> LineView<'a> {
    #[inline] pub fn index(self) -> usize { self.line_index }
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

    #[inline]
    pub fn text_range(self) -> Range<usize> {
        let (s, e) = self.broken.line_byte_ranges[self.line_index];
        s as usize..e as usize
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
                let j_shift = justify_shift_before_pos(broken, line_index, rel_pos);
                PositionedItem::InlineBox(InlineBoxView {
                    x: x_origin + item.x + j_shift,
                    y: baseline - sb.baseline_offset - sb.ascent,
                    width: sb.inline_box.width,
                    height: sb.inline_box.height,
                    id: sb.inline_box.id,
                    index: sb.inline_box.index,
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

    pub fn runs(self) -> impl Iterator<Item = GlyphRunView<'a>> + 'a {
        self.items().filter_map(|it| match it {
            PositionedItem::GlyphRun(g) => Some(g),
            PositionedItem::InlineBox(_) => None,
        })
    }
}

impl<'a> GlyphRunView<'a> {
    #[inline]
    pub fn run(self) -> RunView<'a> {
        RunView { shaped: &self.broken.shaped, run_index: self.run_index as usize }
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
        let base = self.broken.lines[self.line_index].baseline;
        let span_off = self.broken.shaped.span_metrics
            .get(self.style_index() as usize)
            .map_or(0.0, |m| m.baseline_offset);
        base - span_off
    }

    #[inline] pub fn mono_shift_px(self) -> f32 { self.run().raw().mono_shift_px }
    #[inline] pub fn synth_bold(self) -> bool { self.run().raw().synth_bold }
    #[inline] pub fn face(self) -> &'a ShapedFace { self.run().face() }

    pub fn advance(self) -> f32 {
        let extra = self.line_extra();
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        if j_amt == 0.0 {
            return self.item.advance;
        }
        let mut total = self.item.advance;
        let mut ci = self.slice_start as usize;
        while ci < self.slice_end as usize {
            let mut atom_end = ci + 1;
            while atom_end < self.slice_end as usize && self.broken.shaped.clusters[atom_end].is_ligature_cont() {
                atom_end += 1;
            }
            if self.broken.shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= j_end {
                total += j_amt;
            }
            ci = atom_end;
        }
        total
    }

    pub fn clusters(self) -> impl ExactSizeIterator<Item = ClusterView<'a>> + DoubleEndedIterator + 'a {
        let shaped = &self.broken.shaped;
        let run_index = self.run_index as usize;
        (self.slice_start as usize..self.slice_end as usize).map(move |cluster_index| {
            ClusterView { shaped, run_index, cluster_index }
        })
    }

    /// Yields positioned glyphs in visual paint order.
    pub fn positioned_glyphs(self) -> Vec<Glyph> {
        let is_rtl = self.run().is_rtl();
        let extra = self.line_extra();
        let (j_amt, j_end) = extra.map_or((0.0, u32::MAX), |e| (e.justify_per_gap, e.justify_end_cluster));
        let mut x = self.offset();
        let base_y = self.baseline();
        let mut out = Vec::new();
        let start = self.slice_start as usize;
        let end = self.slice_end as usize;

        let mut push_cluster = |ci: usize, x: &mut f32| {
            let c = self.broken.shaped.clusters[ci];
            if c.is_ligature_cont() { return; }
            let mut atom_end = ci + 1;
            while atom_end < end && self.broken.shaped.clusters[atom_end].is_ligature_cont() {
                atom_end += 1;
            }
            let j_extra = if j_amt != 0.0 && c.is_space_or_nbsp() && (atom_end as u32) <= j_end {
                j_amt
            } else {
                0.0
            };
            if c.is_inline_glyph() {
                let adv = self.broken.shaped.atom_raw_advance(ci, atom_end) + j_extra;
                out.push(Glyph { id: c.glyph_data, x: *x, y: base_y, advance: adv });
                *x += adv;
            } else {
                let gs = c.glyph_data as usize;
                let gl = self.broken.shaped.cluster_glyph_len(ci);
                for (k, &g) in self.broken.shaped.glyphs[gs..gs + gl].iter().enumerate() {
                    let is_last = k + 1 == gl;
                    let adv = g.advance + if is_last { j_extra } else { 0.0 };
                    out.push(Glyph { id: g.id, x: *x + g.x, y: base_y + g.y, advance: adv });
                    *x += adv;
                }
            }
        };

        if is_rtl {
            for ci in (start..end).rev() { push_cluster(ci, &mut x); }
        } else {
            for ci in start..end { push_cluster(ci, &mut x); }
        }
        out
    }
}

fn justify_shift_before_pos(broken: &BrokenParagraph, line_index: usize, rel_pos: usize) -> f32 {
    let Some(extra) = broken.line(line_index).and_then(LineView::extra) else { return 0.0 };
    if extra.justify_per_gap == 0.0 || rel_pos == 0 { return 0.0; }
    let range = broken.line_item_range(line_index);
    let mut shift = 0.0_f32;
    for &it in &broken.items[range.start..range.start + rel_pos] {
        if !it.is_inline_box() {
            let sl = broken.glyph_slices[it.index as usize];
            let mut ci = sl.cluster_start as usize;
            while ci < sl.cluster_end as usize {
                let mut atom_end = ci + 1;
                while atom_end < sl.cluster_end as usize && broken.shaped.clusters[atom_end].is_ligature_cont() {
                    atom_end += 1;
                }
                if broken.shaped.clusters[ci].is_space_or_nbsp() && (atom_end as u32) <= extra.justify_end_cluster {
                    shift += extra.justify_per_gap;
                }
                ci = atom_end;
            }
        }
    }
    shift
}

impl<'a> RunView<'a> {
    #[inline] pub fn raw(self) -> &'a ShapedRun { &self.shaped.runs[self.run_index] }
    #[inline] pub fn byte_range(self) -> Range<usize> { self.raw().byte_range() }
    #[inline] pub fn font_size(self) -> f32 { self.raw().font_size }
    #[inline] pub fn bidi_level(self) -> BidiLevel { self.raw().bidi_level }
    #[inline] pub fn is_rtl(self) -> bool { self.raw().is_rtl() }
    #[inline] pub fn advance(self) -> f32 { self.raw().advance }
    #[inline] pub fn face(self) -> &'a ShapedFace { &self.shaped.faces[self.raw().face_id as usize] }
    #[inline] pub fn metrics(self) -> FontMetrics { self.shaped.font_metrics[self.raw().metrics_index as usize] }
    #[inline] pub fn normalized_coords(self) -> &'a [i16] { self.shaped.run_coords(self.run_index) }
}

impl<'a> ClusterView<'a> {
    #[inline] pub fn raw(self) -> ShapedCluster { self.shaped.clusters[self.cluster_index] }
    #[inline] pub fn byte_range(self) -> Range<usize> { self.shaped.cluster_byte_range(self.cluster_index) }
    #[inline] pub fn advance(self) -> f32 { self.raw().advance }
    #[inline] pub fn is_rtl(self) -> bool { self.shaped.runs[self.run_index].is_rtl() }
    #[inline] pub fn whitespace(self) -> Whitespace { self.raw().whitespace() }
    #[inline] pub fn is_whitespace(self) -> bool { self.raw().whitespace().is_whitespace() }
    #[inline] pub fn is_hard_line_break(self) -> bool { self.raw().is_hard_line_break() }
    #[inline] pub fn is_space_or_nbsp(self) -> bool { self.raw().is_space_or_nbsp() }
    #[inline] pub fn is_soft_wrap_before(self) -> bool { self.raw().is_soft_wrap_before() }
    #[inline] pub fn is_word_boundary(self) -> bool { self.raw().is_word_boundary() }
    #[inline] pub fn is_ligature_cont(self) -> bool { self.raw().is_ligature_cont() }
    #[inline] pub fn glyph_len(self) -> usize { self.shaped.cluster_glyph_len(self.cluster_index) }
}