//! Stage-2 prefix/suffix-converging incremental line breaker and [`BrokenParagraph`] splice.
//!
//! Keeps untouched prefix lines `0..keep_prefix` and converged suffix lines `old_tail_line..`
//! verbatim (shifting byte/cluster/run/item/extra indices and recomputing exact unrounded `f64`
//! `line_y` when vertical height changes), aligns only middle lines, updates paragraph width in
//! `O(changed lines)` via [`Top2Width`], and preserves warm prefix/suffix `Cell<PackedMask>` slots.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::paragraphs::Top2Width;

use super::super::shaped::{LogicalItem, ShapedParagraph};
use super::super::BreakReason;
use super::{
    BreakParams, BreakerScratch, BrokenParagraph, GlyphSliceRecord, LineExtra, LineRecord,
    LineSink, VisualItem, align, step,
};

#[cfg(test)]
thread_local! {
    static LAST_REBUILT_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn last_rebuilt_lines() -> usize {
    LAST_REBUILT_LINES.with(std::cell::Cell::get)
}

#[cfg(test)]
#[inline]
fn record_rebuilt_lines(n: usize) {
    LAST_REBUILT_LINES.with(|c| c.set(n));
}

#[cfg(not(test))]
#[inline]
fn record_rebuilt_lines(_n: usize) {}

/// Stage-1 shaped diff summary consumed by Stage-2 incremental line breaking.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IncrementalBreakDiff {
    pub(crate) diff_start_byte: usize,
    pub(crate) diff_end_old_byte: usize,
    pub(crate) diff_end_new_byte: usize,
    pub(crate) byte_delta: isize,
    pub(crate) cluster_delta: isize,
    pub(crate) run_delta: isize,
}

/// Output summary of a successful Stage-2 incremental re-break splice.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IncrementalBreakOutcome {
    pub(crate) top2: [Top2Width; 2],
    #[allow(dead_code)]
    pub(crate) rebuilt_lines: usize,
}

#[inline]
fn old_line_height(old: &BrokenParagraph, li: usize) -> f32 {
    let rec = old.lines[li];
    if let Some(ep) = rec.extra_pos(li as u32, &old.line_extras) {
        old.line_extras[ep].line_height
    } else {
        rec.bottom - rec.top
    }
}

#[inline]
fn line_widths(lines: &[LineRecord], extras: &[LineExtra], li: usize) -> (f32, f32) {
    let line = lines[li];
    let extra = line.extra_pos(li as u32, extras).map(|p| extras[p]);
    let (x0, ind, hang) =
        extra.map_or((0.0, 0.0, 0.0), |e| (e.inline_min_coord, e.indent, e.hanging_advance));
    (x0 + ind + line.advance - hang, x0 + ind + line.advance)
}

/// Computes `[width_top2, full_width_top2]` across every line of `bp`.
pub(crate) fn scan_broken_top2(bp: &BrokenParagraph) -> [Top2Width; 2] {
    let (mut w, mut fw) = (Top2Width::default(), Top2Width::default());
    for li in 0..bp.lines.len() {
        let (lw, lfw) = line_widths(&bp.lines, &bp.line_extras, li);
        w.push(lw);
        fw.push(lfw);
    }
    [w, fw]
}

#[inline]
fn shift_u32(v: u32, delta: isize) -> Option<u32> {
    u32::try_from((v as isize).checked_add(delta)?).ok()
}

/// Attempts Stage-2 prefix/suffix-converging incremental line breaking from `old` into `target`.
///
/// Clears `target.layout_id` before mutation. Returns `None` on any eligibility mismatch so the
/// caller can fall back directly to `target.rebreak_into(...)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak_incremental_from(
    old: &BrokenParagraph,
    target: &mut BrokenParagraph,
    new_shaped: &Arc<ShapedParagraph>,
    diff: IncrementalBreakDiff,
    params: &BreakParams<'_>,
    old_top2: Option<[Top2Width; 2]>,
    scratch: &mut BreakerScratch,
) -> Option<IncrementalBreakOutcome> {
    if params.total_fit.is_some()
        || !params.line_boxes.is_empty()
        || !params.line_gaps.is_empty()
        || params.y_frac != 0.0
        || params.wrap_trailing_spaces
    {
        return None;
    }
    let max_w = params.max_width?;
    if !max_w.is_finite() || max_w < 0.0 {
        return None;
    }
    if old.max_width.is_none_or(|ow| ow.to_bits() != max_w.to_bits())
        || old.alignment != params.alignment
    {
        return None;
    }
    let is_tail_edit = diff.diff_end_old_byte == old.shaped.text_len as usize
        && diff.diff_end_new_byte == new_shaped.text_len as usize;
    let has_isolates =
        !old.shaped.isolate_events.is_empty() || !new_shaped.isolate_events.is_empty();
    if old.lines.is_empty()
        || old.items.len() != old.glyph_slices.len()
        || !old.large_line_item_lens.is_empty()
        || !old.shaped.inline_boxes.is_empty()
        || !new_shaped.inline_boxes.is_empty()
        || (has_isolates && !is_tail_edit)
        || !old.shaped.para_base_levels.is_empty()
        || !new_shaped.para_base_levels.is_empty()
        || old.shaped.logical_item_count() != old.shaped.runs.len()
        || new_shaped.logical_item_count() != new_shaped.runs.len()
        || new_shaped.runs.is_empty()
    {
        return None;
    }
    let expected_top0 = if old.shaped.quantize {
        params.y_frac.round() as f32
    } else {
        params.y_frac as f32
    };
    if old.lines[0].top.to_bits() != expected_top0.to_bits() {
        return None;
    }
    let norm_f32 = |v: f32| if v == 0.0 { 0.0 } else { v };
    let old_first_indent = old.lines[0]
        .extra_pos(0, &old.line_extras)
        .map_or(0.0, |ep| old.line_extras[ep].indent);
    if norm_f32(old_first_indent).to_bits() != norm_f32(params.first_indent).to_bits() {
        return None;
    }
    if old.lines.len() >= 2 {
        let old_hang_indent = old.lines[1]
            .extra_pos(1, &old.line_extras)
            .map_or(0.0, |ep| old.line_extras[ep].indent);
        if norm_f32(old_hang_indent).to_bits() != norm_f32(params.hanging_indent).to_bits() {
            return None;
        }
    }

    let k = old
        .lines
        .partition_point(|l| (l.byte_end as usize) <= diff.diff_start_byte);
    let keep_prefix = k.saturating_sub(1).min(old.lines.len().saturating_sub(1));

    let (start_item, start_cluster) = if keep_prefix == 0 {
        (0_u32, 0_u32)
    } else {
        if old.lines[keep_prefix - 1].break_reason() == BreakReason::Explicit {
            return None;
        }
        let start_byte = old.lines[keep_prefix].byte_start;
        if old.lines[keep_prefix - 1].byte_end != start_byte
            || (start_byte as usize) > diff.diff_start_byte
        {
            return None;
        }
        let ri = new_shaped.runs.partition_point(|r| r.byte_end <= start_byte);
        let run = new_shaped.runs.get(ri)?;
        let c_slice = &new_shaped.clusters[run.cluster_start as usize..run.cluster_end as usize];
        let rel = c_slice.partition_point(|c| c.byte_start < start_byte);
        let ci = run.cluster_start as usize + rel;
        let c = new_shaped.clusters.get(ci)?;
        if c.byte_start != start_byte || c.is_ligature_cont() {
            return None;
        }
        if ri >= new_shaped.logical_item_count()
            || !matches!(new_shaped.logical_item(ri), LogicalItem::TextRun(r) if r == ri as u32)
        {
            return None;
        }
        (ri as u32, ci as u32)
    };

    let prefix_items = if keep_prefix == 0 {
        0
    } else {
        old.line_item_range(keep_prefix - 1).end
    };
    let prefix_extras = old
        .line_extras
        .partition_point(|e| (e.line_index as usize) < keep_prefix);

    let (mut prefix_y, mut prefix_h) = (params.y_frac, 0.0_f64);
    for li in 0..keep_prefix {
        let lh = f64::from(old_line_height(old, li));
        prefix_y += lh;
        prefix_h += lh;
    }

    target.layout_id.set(0);
    target.cache_shape_key.set(0);
    target.cache_key.set(0);
    target.invalidate_inline_glyphs();
    target.shaped = Arc::clone(new_shaped);
    target.lines.clear();
    target.items.clear();
    target.glyph_slices.clear();
    target.line_extras.clear();
    target.large_line_item_lens.clear();

    target.lines.extend_from_slice(&old.lines[..keep_prefix]);
    target.items.extend_from_slice(&old.items[..prefix_items]);
    target.glyph_slices.extend_from_slice(&old.glyph_slices[..prefix_items]);
    target.line_extras.extend_from_slice(&old.line_extras[..prefix_extras]);

    let range_res = {
        let mut sink = LineSink {
            shaped: &target.shaped,
            lines: &mut target.lines,
            items: &mut target.items,
            glyph_slices: &mut target.glyph_slices,
            line_extras: &mut target.line_extras,
            large_line_item_lens: &mut target.large_line_item_lens,
            line_y: prefix_y,
            height_f64: prefix_h,
            gap_cursor: 0,
            line_gaps: &[],
            isolate_cursor: align::IsolateCursor::default(),
            overlay_cursor: 0,
            wrap_trailing_spaces: false,
        };
        step::break_range_until_converged(
            old,
            &target.shaped,
            params,
            scratch,
            &mut sink,
            start_item,
            start_cluster,
            keep_prefix,
            diff.diff_end_old_byte,
            diff.diff_end_new_byte,
            diff.byte_delta,
            diff.cluster_delta,
            diff.run_delta,
        )
    };
    let range_res = range_res?;
    if !target.large_line_item_lens.is_empty() {
        return None;
    }

    let mid_end_line = target.lines.len();
    let rebuilt_lines = mid_end_line - keep_prefix;
    let old_tail_line = range_res.converged_old_tail.unwrap_or(old.lines.len());

    align::align_line_range(
        &target.shaped,
        &mut target.lines,
        &mut target.line_extras,
        keep_prefix..mid_end_line,
        prefix_extras,
        max_w,
        params.alignment,
        params.alignment_options,
    );

    let (mut old_tail_y, mut old_tail_h) = (prefix_y, prefix_h);
    for li in keep_prefix..old_tail_line {
        let lh = f64::from(old_line_height(old, li));
        old_tail_y += lh;
        old_tail_h += lh;
    }
    let d_y_zero = range_res.end_y.to_bits() == old_tail_y.to_bits();

    let total_height = if old_tail_line < old.lines.len() {
        let d_lines = mid_end_line as isize - old_tail_line as isize;
        let old_tail_items = old.line_item_range(old_tail_line).start;
        let d_item = target.items.len() as isize - old_tail_items as isize;
        let d_slice = target.glyph_slices.len() as isize - old_tail_items as isize;

        let suffix_len = old.lines.len() - old_tail_line;
        target.lines.reserve(suffix_len);
        target.items.reserve(old.items.len() - old_tail_items);
        target.glyph_slices.reserve(old.glyph_slices.len() - old_tail_items);

        for &sl in &old.glyph_slices[old_tail_items..] {
            target.glyph_slices.push(GlyphSliceRecord {
                run_index: shift_u32(sl.run_index, diff.run_delta)?,
                cluster_start: shift_u32(sl.cluster_start, diff.cluster_delta)?,
                cluster_end: shift_u32(sl.cluster_end, diff.cluster_delta)?,
            });
        }
        for &it in &old.items[old_tail_items..] {
            target.items.push(VisualItem {
                x: it.x,
                advance: it.advance,
                index: shift_u32(it.index, d_slice)?,
                kind_and_meta: it.kind_and_meta,
            });
        }

        let old_tail_extra_start = old
            .line_extras
            .partition_point(|e| (e.line_index as usize) < old_tail_line);
        target.line_extras.reserve(old.line_extras.len() - old_tail_extra_start);

        if d_y_zero {
            let extra_shift = target.line_extras.len() as isize - old_tail_extra_start as isize;
            for &ex in &old.line_extras[old_tail_extra_start..] {
                let mut nex = ex;
                nex.line_index = shift_u32(nex.line_index, d_lines)?;
                if nex.justify_end_cluster != u32::MAX {
                    nex.justify_end_cluster = shift_u32(nex.justify_end_cluster, diff.cluster_delta)?;
                }
                target.line_extras.push(nex);
            }
            for (rel, &rec) in old.lines[old_tail_line..].iter().enumerate() {
                let old_li = old_tail_line + rel;
                let mut nrec = rec;
                nrec.item_start = shift_u32(nrec.item_start, d_item)?;
                nrec.byte_start = shift_u32(nrec.byte_start, diff.byte_delta)?;
                nrec.byte_end = shift_u32(nrec.byte_end, diff.byte_delta)?;
                if let Some(old_ep) = rec.extra_pos(old_li as u32, &old.line_extras) {
                    let new_ep = usize::try_from(old_ep as isize + extra_shift).ok()?;
                    nrec.set_extra_index(new_ep);
                }
                target.lines.push(nrec);
            }
            if range_res.end_height_f64.to_bits() == old_tail_h.to_bits() {
                old.height_f64
            } else {
                let mut h = range_res.end_height_f64;
                for old_li in old_tail_line..old.lines.len() {
                    h += f64::from(old_line_height(old, old_li));
                }
                h
            }
        } else {
            let quantize = target.shaped.quantize;
            let mut y = range_res.end_y;
            let mut total_h = range_res.end_height_f64;
            let mut ex_cur = old_tail_extra_start;
            for old_li in old_tail_line..old.lines.len() {
                let old_rec = old.lines[old_li];
                let old_ex = if ex_cur < old.line_extras.len()
                    && old.line_extras[ex_cur].line_index == old_li as u32
                {
                    let e = old.line_extras[ex_cur];
                    ex_cur += 1;
                    Some(e)
                } else {
                    None
                };
                let over = old_rec.baseline - old_rec.top;
                let lh = old_ex.map_or(old_rec.bottom - old_rec.top, |e| e.line_height);
                let under = lh - over;
                let new_top = if quantize { y.round() as f32 } else { y as f32 };
                let new_baseline = new_top + over;
                let new_bottom = if quantize {
                    (new_baseline + under).round()
                } else {
                    new_baseline + under
                };
                y += f64::from(lh);
                total_h += f64::from(lh);

                let new_li = usize::try_from(old_li as isize + d_lines).ok()?;
                let mut nrec = old_rec;
                nrec.item_start = shift_u32(nrec.item_start, d_item)?;
                nrec.byte_start = shift_u32(nrec.byte_start, diff.byte_delta)?;
                nrec.byte_end = shift_u32(nrec.byte_end, diff.byte_delta)?;
                nrec.top = new_top;
                nrec.baseline = new_baseline;
                nrec.bottom = new_bottom;

                if let Some(mut nex) = old_ex {
                    let content_over = old_rec.baseline - nex.content_top;
                    let content_under = nex.content_bottom - old_rec.baseline;
                    nex.line_index = new_li as u32;
                    nex.content_top = new_baseline - content_over;
                    nex.content_bottom = new_baseline + content_under;
                    if nex.justify_end_cluster != u32::MAX {
                        nex.justify_end_cluster =
                            shift_u32(nex.justify_end_cluster, diff.cluster_delta)?;
                    }
                    let new_ep = target.line_extras.len();
                    target.line_extras.push(nex);
                    nrec.set_extra_index(new_ep);
                }
                target.lines.push(nrec);
            }
            total_h
        }
    } else if target.lines.is_empty() {
        0.0
    } else {
        range_res.end_height_f64
    };

    let top2 = if let Some([prev_w, prev_fw]) = old_top2 {
        let (mut old_hits_w, mut old_sec_w) = (0_u32, false);
        let (mut old_hits_fw, mut old_sec_fw) = (0_u32, false);
        for old_li in keep_prefix..old_tail_line {
            let (lw, lfw) = line_widths(&old.lines, &old.line_extras, old_li);
            if lw == prev_w.max {
                old_hits_w = old_hits_w.saturating_add(1);
            } else if prev_w.second > 0.0 && lw == prev_w.second {
                old_sec_w = true;
            }
            if lfw == prev_fw.max {
                old_hits_fw = old_hits_fw.saturating_add(1);
            } else if prev_fw.second > 0.0 && lfw == prev_fw.second {
                old_sec_fw = true;
            }
        }
        let (mut mid_w, mut mid_fw) = (Top2Width::default(), Top2Width::default());
        for li in keep_prefix..mid_end_line {
            let (lw, lfw) = line_widths(&target.lines, &target.line_extras, li);
            mid_w.push(lw);
            mid_fw.push(lfw);
        }
        match (
            prev_w.try_update(old_hits_w, old_sec_w, mid_w),
            prev_fw.try_update(old_hits_fw, old_sec_fw, mid_fw),
        ) {
            (Some(nw), Some(nfw)) => [nw, nfw],
            _ => scan_broken_top2(target),
        }
    } else {
        scan_broken_top2(target)
    };

    target.width = top2[0].max;
    target.full_width = top2[1].max;
    target.height_f64 = total_height;
    target.height = total_height as f32;
    target.alignment = params.alignment;
    target.max_width = params.max_width;

    target.splice_inline_glyphs(
        old,
        keep_prefix,
        mid_end_line,
        old_tail_line,
        diff.byte_delta,
        diff.run_delta,
        d_y_zero,
        &mut scratch.inline_bytes,
    );

    record_rebuilt_lines(rebuilt_lines);
    Some(IncrementalBreakOutcome { top2, rebuilt_lines })
}

#[cfg(test)]
#[path = "splice_tests.rs"]
mod tests;
