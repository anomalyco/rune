//! Cold overflow lookups, heap-byte accounting, recycling, reset/trim, and inline-box
//! finalization helpers outlined from [`super`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use super::super::analyze::CharInfo;
use super::super::spans::SpanStyleMetrics;
use super::super::{AlignmentBaseline, BaselineShift, BidiLevel, InlineBox};
use super::{
    L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, L1Class, LogicalItem, ShapedInlineBox, ShapedParagraph,
    ShapedParagraphBuilder, ShapedRare, vec_heap_bytes,
};

#[cold]
#[inline(never)]
pub(super) fn init_empty() -> Arc<ShapedParagraph> {
    Arc::new(ShapedParagraph {
        text_len: 0,
        base_level: BidiLevel::new(0),
        quantize: true,
        has_notdef: false,
        runs: Vec::new(),
        clusters: Vec::new(),
        glyphs: Vec::new(),
        faces: Vec::new(),
        font_metrics: Vec::new(),
        normalized_coords: Vec::new(),
        span_metrics: Vec::new(),
        span_flags: Vec::new(),
        style_span_ids: Vec::new(),
        run_style_indices: Vec::new(),
        para_base_levels: Vec::new(),
        isolate_events: Vec::new(),
        inline_boxes: Vec::new(),
        l1_resettable_clusters: Vec::new(),
        rare: None,
    })
}

#[cold]
#[inline(never)]
pub(super) fn clear_rare(rare: &mut ShapedRare) {
    rare.cluster_style_indices.clear();
    rare.ligature_advances.clear();
    rare.large_cluster_byte_lens.clear();
    rare.large_cluster_glyph_lens.clear();
    rare.large_run_coords.clear();
    rare.logical_items.clear();
}

#[cold]
#[inline(never)]
pub(super) fn rare_heap_bytes(rare: &ShapedRare) -> usize {
    std::mem::size_of::<ShapedRare>()
        + vec_heap_bytes(&rare.cluster_style_indices)
        + vec_heap_bytes(&rare.ligature_advances)
        + vec_heap_bytes(&rare.large_cluster_byte_lens)
        + vec_heap_bytes(&rare.large_cluster_glyph_lens)
        + vec_heap_bytes(&rare.large_run_coords)
        + vec_heap_bytes(&rare.logical_items)
}

#[cold]
#[inline(never)]
pub(super) fn clear_paragraph(para: &mut ShapedParagraph) {
    para.text_len = 0;
    para.base_level = BidiLevel::new(0);
    para.quantize = true;
    para.has_notdef = false;
    para.runs.clear();
    para.clusters.clear();
    para.glyphs.clear();
    para.faces.clear();
    para.font_metrics.clear();
    para.normalized_coords.clear();
    para.span_metrics.clear();
    para.span_flags.clear();
    para.style_span_ids.clear();
    para.run_style_indices.clear();
    para.para_base_levels.clear();
    para.isolate_events.clear();
    para.inline_boxes.clear();
    para.l1_resettable_clusters.clear();
    if let Some(rare) = para.rare.as_deref_mut() {
        rare.clear();
    }
}

#[cold]
#[inline(never)]
pub(super) fn paragraph_heap_bytes(para: &ShapedParagraph) -> usize {
    std::mem::size_of::<ShapedParagraph>()
        + vec_heap_bytes(&para.runs)
        + vec_heap_bytes(&para.clusters)
        + vec_heap_bytes(&para.glyphs)
        + vec_heap_bytes(&para.faces)
        + vec_heap_bytes(&para.font_metrics)
        + vec_heap_bytes(&para.normalized_coords)
        + vec_heap_bytes(&para.span_metrics)
        + vec_heap_bytes(&para.span_flags)
        + vec_heap_bytes(&para.style_span_ids)
        + vec_heap_bytes(&para.run_style_indices)
        + vec_heap_bytes(&para.para_base_levels)
        + vec_heap_bytes(&para.isolate_events)
        + vec_heap_bytes(&para.inline_boxes)
        + vec_heap_bytes(&para.l1_resettable_clusters)
        + para.rare.as_deref().map_or(0, rare_heap_bytes)
}

#[cold]
#[inline(never)]
pub(super) fn lookup_large_len(table: &[(u32, u32)], idx: usize, fallback: usize) -> usize {
    table
        .binary_search_by_key(&(idx as u32), |&(ci, _)| ci)
        .map_or(fallback, |p| table[p].1 as usize)
}

#[cold]
#[inline(never)]
pub(super) fn lookup_large_run_coords(para: &ShapedParagraph, run_idx: usize) -> &[i16] {
    let large = para.large_run_coords();
    if let Ok(p) = large.binary_search_by_key(&(run_idx as u32), |&(ri, _, _)| ri) {
        let (_, s, l) = large[p];
        &para.normalized_coords[s as usize..(s + l) as usize]
    } else {
        &[]
    }
}

#[cold]
#[inline(never)]
pub(super) fn lookup_l1_class(l1: &[u32], cluster_idx: usize) -> L1Class {
    let target = (cluster_idx as u32) & L1_ENTRY_INDEX_MASK;
    match l1.binary_search_by_key(&target, |&entry| entry & L1_ENTRY_INDEX_MASK) {
        Ok(pos) => {
            if (l1[pos] & L1_ENTRY_X9_BIT) != 0 {
                L1Class::X9Transparent
            } else {
                L1Class::Resettable
            }
        }
        Err(_) => L1Class::Other,
    }
}

#[cold]
#[inline(never)]
pub(super) fn multi_cluster_atom_advance(para: &ShapedParagraph, start: usize) -> f32 {
    let ligs = para.ligature_advances();
    if let Ok(pos) = ligs.binary_search_by_key(&(start as u32), |&(c, _)| c) {
        return ligs[pos].1;
    }
    let c = para.clusters[start];
    if c.is_inline_glyph() {
        c.advance
    } else {
        let gs = c.glyph_data as usize;
        let gl = para.cluster_glyph_len(start);
        para.glyphs[gs..gs + gl].iter().map(|g| g.advance).sum()
    }
}

#[cold]
#[inline(never)]
pub(super) fn from_recycled_arc(
    text_len: u32,
    base_level: BidiLevel,
    quantize: bool,
    mut arc: Arc<ShapedParagraph>,
) -> (ShapedParagraphBuilder, Option<Arc<ShapedParagraph>>, Vec<ShapedInlineBox>, Vec<LogicalItem>) {
    let Some(inner) = Arc::get_mut(&mut arc) else {
        return (ShapedParagraphBuilder::new(text_len, base_level, quantize), None, Vec::new(), Vec::new());
    };
    inner.clear();
    // Leave any empty `Box<ShapedRare>` shell on `inner.rare` so `finish_ordered_into` can
    // reuse the box allocation when the next paragraph is also rare, or drop it when plain.
    let (
        cluster_style_indices,
        ligature_advances,
        large_cluster_byte_lens,
        large_cluster_glyph_lens,
        large_run_coords,
        logical_items,
    ) = match inner.rare.as_deref_mut() {
        Some(rare) => (
            std::mem::take(&mut rare.cluster_style_indices),
            std::mem::take(&mut rare.ligature_advances),
            std::mem::take(&mut rare.large_cluster_byte_lens),
            std::mem::take(&mut rare.large_cluster_glyph_lens),
            std::mem::take(&mut rare.large_run_coords),
            std::mem::take(&mut rare.logical_items),
        ),
        None => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()),
    };
    let builder = ShapedParagraphBuilder {
        text_len,
        base_level,
        quantize,
        has_notdef: false,
        runs: std::mem::take(&mut inner.runs),
        run_style_indices: std::mem::take(&mut inner.run_style_indices),
        clusters: std::mem::take(&mut inner.clusters),
        glyphs: std::mem::take(&mut inner.glyphs),
        faces: std::mem::take(&mut inner.faces),
        font_metrics: std::mem::take(&mut inner.font_metrics),
        normalized_coords: std::mem::take(&mut inner.normalized_coords),
        span_metrics: std::mem::take(&mut inner.span_metrics),
        span_flags: std::mem::take(&mut inner.span_flags),
        style_span_ids: std::mem::take(&mut inner.style_span_ids),
        cluster_style_indices,
        has_multi_span_cluster: false,
        expected_clusters: 0,
        ligature_advances,
        large_cluster_byte_lens,
        large_cluster_glyph_lens,
        large_run_coords,
        para_base_levels: std::mem::take(&mut inner.para_base_levels),
        l1_resettable_clusters: std::mem::take(&mut inner.l1_resettable_clusters),
        isolate_events: std::mem::take(&mut inner.isolate_events),
    };
    let inline_boxes = std::mem::take(&mut inner.inline_boxes);
    (builder, Some(arc), inline_boxes, logical_items)
}

impl ShapedParagraphBuilder {
    /// Materializes `cluster_style_indices` on the first per-cluster style mismatch, backfilling
    /// completed runs from `run_style_indices` and the active run's `0..cur_clusters` prefix with
    /// `cur_run_style`. Preserves existing capacity on recycled builders and sizes fresh builders
    /// exactly to `expected_clusters`.
    #[cold]
    #[inline(never)]
    pub(in crate::engine) fn enable_cluster_styles(&mut self, cur_clusters: usize, cur_run_style: u32) {
        debug_assert!(!self.has_multi_span_cluster);
        debug_assert!(self.cluster_style_indices.is_empty());
        debug_assert_eq!(self.runs.len(), self.run_style_indices.len());
        debug_assert!(self.runs.last().map_or(0, |r| r.cluster_end as usize) <= cur_clusters);
        let expected = self.expected_clusters as usize;
        if expected > 0 {
            let target = expected.max(cur_clusters);
            if self.cluster_style_indices.capacity() < target {
                self.cluster_style_indices
                    .reserve_exact(target - self.cluster_style_indices.len());
            }
        } else if self.cluster_style_indices.capacity() < cur_clusters {
            self.cluster_style_indices
                .reserve(cur_clusters - self.cluster_style_indices.len());
        }
        for (run, &style_idx) in self.runs.iter().zip(&self.run_style_indices) {
            self.cluster_style_indices.resize(run.cluster_end as usize, style_idx);
        }
        self.cluster_style_indices.resize(cur_clusters, cur_run_style);
        self.has_multi_span_cluster = true;
    }
}

#[cold]
#[inline(never)]
pub(super) fn finish_with_inline_boxes(
    builder: ShapedParagraphBuilder,
    inline_boxes: &[InlineBox],
) -> Arc<ShapedParagraph> {
    let text_len = builder.text_len as usize;
    let snap_box_index = |raw: usize| -> usize {
        let clamped = raw.min(text_len);
        if clamped == 0 || clamped == text_len || builder.clusters.is_empty() {
            return clamped;
        }
        let pos = builder.clusters.partition_point(|c| (c.byte_start as usize) <= clamped);
        if pos == 0 {
            return 0;
        }
        let mut idx = pos - 1;
        let c = builder.clusters[idx];
        let c_start = c.byte_start as usize;
        let c_len = if c.byte_len < u16::MAX {
            usize::from(c.byte_len)
        } else {
            lookup_large_len(&builder.large_cluster_byte_lens, idx, usize::from(c.byte_len))
        };
        let c_end = c_start.saturating_add(c_len);
        if clamped >= c_end {
            return c_end;
        }
        while idx > 0 && !builder.clusters[idx].is_grapheme_start() {
            idx -= 1;
        }
        builder.clusters[idx].byte_start as usize
    };
    if inline_boxes.iter().all(|b| snap_box_index(b.index) == b.index)
        && inline_boxes.windows(2).all(|w| w[0].index <= w[1].index)
    {
        builder.finish_ordered_into(inline_boxes, None, Vec::new(), Vec::new())
    } else {
        let mut v: Vec<InlineBox> = inline_boxes
            .iter()
            .copied()
            .map(|mut b| {
                b.index = snap_box_index(b.index);
                b
            })
            .collect();
        rune_core::sort::sort_by_u64_key_stable(&mut v, |b| b.index as u64);
        builder.finish_ordered_into(&v, None, Vec::new(), Vec::new())
    }
}

#[cold]
#[inline(never)]
pub(super) fn prepare_grapheme_inline_boxes(
    text: &str,
    infos: &[CharInfo],
    inline_boxes: &[InlineBox],
) -> Option<Vec<InlineBox>> {
    let sorted = inline_boxes.windows(2).all(|w| w[0].index <= w[1].index);
    if sorted
        && snap_sorted_offsets(
            text, 0, infos, inline_boxes, |b| b.index, |b, snapped| b.index == snapped,
        )
    {
        return None;
    }
    assert!(u32::try_from(inline_boxes.len()).is_ok(), "inline_boxes length exceeds u32::MAX");
    let mut order: Vec<(u64, u32)> =
        inline_boxes.iter().enumerate().map(|(i, b)| (b.index as u64, i as u32)).collect();
    if !sorted {
        rune_core::sort::sort_u64_u32_pairs(&mut order);
    }
    snap_sorted_offsets(text, 0, infos, order.iter_mut(), |p| p.0 as usize, |p, snapped| {
        p.0 = snapped as u64;
        true
    });
    // Re-sort by `(snapped, orig_index)` so inverted raw offsets collapsing into one grapheme
    // cluster keep caller order (matching `finish`).
    if !sorted {
        rune_core::sort::sort_u64_u32_pairs(&mut order);
    }
    let boxes: Vec<InlineBox> = order
        .into_iter()
        .map(|(snapped, i)| {
            let mut b = inline_boxes[i as usize];
            b.index = snapped as usize;
            b
        })
        .collect();
    Some(boxes)
}

#[cold]
#[inline(never)]
pub(super) fn interleave_inline_boxes(
    builder: &ShapedParagraphBuilder,
    ordered_boxes: &[InlineBox],
    is_fresh: bool,
    shaped_boxes: &mut Vec<ShapedInlineBox>,
    logical_items: &mut Vec<LogicalItem>,
) {
    let box_len = ordered_boxes.len();
    let item_len = builder.runs.len() + box_len;
    if is_fresh {
        shaped_boxes.reserve_exact(box_len);
        logical_items.reserve_exact(item_len);
    } else {
        shaped_boxes.reserve(box_len);
        logical_items.reserve(item_len);
    }
    let has_runs = !builder.runs.is_empty();
    let mut box_iter = ordered_boxes.iter().copied().enumerate().peekable();
    for (run_idx, run) in builder.runs.iter().enumerate() {
        let prev_lvl = if run_idx > 0 { builder.runs[run_idx - 1].bidi_level } else { builder.base_level };
        while let Some(&(bi, ib)) = box_iter.peek() {
            if ib.index <= run.byte_start as usize {
                shaped_boxes.push(place_inline_box(ib, prev_lvl, 0, &builder.span_metrics, builder.quantize));
                if !has_runs || !ib.is_transparent_overlay() {
                    logical_items.push(LogicalItem::InlineBox(bi as u32));
                }
                box_iter.next();
            } else {
                break;
            }
        }
        logical_items.push(LogicalItem::TextRun(run_idx as u32));
    }
    let last_lvl = builder.runs.last().map_or(builder.base_level, |r| r.bidi_level);
    for (bi, ib) in box_iter {
        shaped_boxes.push(place_inline_box(ib, last_lvl, 0, &builder.span_metrics, builder.quantize));
        if !has_runs || !ib.is_transparent_overlay() {
            logical_items.push(LogicalItem::InlineBox(bi as u32));
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn trim_before_finish(builder: &mut ShapedParagraphBuilder, is_fresh: bool) {
    if !builder.has_multi_span_cluster {
        builder.cluster_style_indices.clear();
        if builder.cluster_style_indices.capacity() > 0 {
            builder.cluster_style_indices.shrink_to(0);
        }
    }
    if is_fresh {
        if builder.runs.capacity() > builder.runs.len() {
            builder.runs.shrink_to_fit();
        }
        if builder.run_style_indices.capacity() > builder.run_style_indices.len() {
            builder.run_style_indices.shrink_to_fit();
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn box_rare(
    rare_data: ShapedRare,
    recycled_arc: &mut Option<Arc<ShapedParagraph>>,
) -> Box<ShapedRare> {
    if let Some(mut recycled_box) =
        recycled_arc.as_mut().and_then(Arc::get_mut).and_then(|slot| slot.rare.take())
    {
        *recycled_box = rare_data;
        recycled_box
    } else {
        Box::new(rare_data)
    }
}

/// Snaps ascending byte offsets in `sorted` to the byte start of their owning UAX #29 grapheme
/// cluster within `slice` (starting at `base_byte`, paired with one [`CharInfo`] per scalar).
///
/// Offsets `<= base_byte` clamp to `base_byte`; offsets `>= base_byte + slice.len()` clamp to
/// `base_byte + slice.len()`. Stops early and returns `false` if `visit` returns `false`.
#[cold]
#[inline(never)]
pub(in crate::engine) fn snap_sorted_offsets<T>(
    slice: &str,
    base_byte: usize,
    infos: &[CharInfo],
    sorted: impl IntoIterator<Item = T>,
    mut offset_of: impl FnMut(&T) -> usize,
    mut visit: impl FnMut(T, usize) -> bool,
) -> bool {
    let end_byte = base_byte + slice.len();
    let mut iter = sorted.into_iter().peekable();
    let mut cur_g_byte = base_byte;
    for (ci, (rel_bi, _)) in slice.char_indices().enumerate() {
        if iter.peek().is_none() {
            return true;
        }
        let bi = base_byte + rel_bi;
        while let Some(item) = iter.next_if(|item| offset_of(item) < bi) {
            if !visit(item, cur_g_byte) {
                return false;
            }
        }
        if ci == 0 || infos[ci].is_grapheme_start() {
            cur_g_byte = bi;
        }
        while let Some(item) = iter.next_if(|item| offset_of(item) == bi) {
            if !visit(item, cur_g_byte) {
                return false;
            }
        }
    }
    for item in iter {
        let snapped = if offset_of(&item) >= end_byte { end_byte } else { cur_g_byte };
        if !visit(item, snapped) {
            return false;
        }
    }
    true
}

fn place_inline_box(
    ib: InlineBox,
    bidi_level: BidiLevel,
    span_id: u32,
    span_metrics: &[SpanStyleMetrics],
    quantize: bool,
) -> ShapedInlineBox {
    let ascent = ib.baseline.unwrap_or(ib.height);
    let descent = ib.height - ascent;
    let parent = span_metrics.get(span_id as usize).copied().unwrap_or_default();
    let align_shift = match ib.vertical_align.alignment {
        AlignmentBaseline::Baseline => 0.0,
        AlignmentBaseline::TextTop => parent.ascent - ascent,
        AlignmentBaseline::TextBottom => descent - parent.descent,
        AlignmentBaseline::Middle => (parent.ascent * 0.56) / 2.0 - (ascent - descent) / 2.0,
    };
    let base_shift = match ib.vertical_align.shift {
        BaselineShift::Zero | BaselineShift::Top | BaselineShift::Bottom => 0.0,
        BaselineShift::Length(len) => len,
        BaselineShift::Sub => -(parent.ascent / 4.0),
        BaselineShift::Super => parent.ascent / 2.5,
    };
    let raw = parent.baseline_offset + align_shift + base_shift;
    let baseline_offset = if quantize { raw.round() } else { raw };
    ShapedInlineBox { inline_box: ib, bidi_level, span_id, ascent, descent, baseline_offset }
}
