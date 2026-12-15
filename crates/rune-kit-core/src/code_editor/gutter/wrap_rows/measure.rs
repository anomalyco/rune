//! Parley measurement helpers, incremental metric splicing, modal height rebasing, and full fallback.

use std::collections::HashMap;
use std::ops::Range;

use rune::text::RichLayoutOptions;
use rune::{Direction, TextStyle};

use super::compact::{DocFingerprints, VisualRowCounts, extract_line_ranges_into};
use super::{CachedLineMetrics, WrapRowsDoc, WrapRowsScratch};

/// Above this many changed logical lines, measure the contiguous changed slice in one batched call.
const BATCH_MEASURE_THRESHOLD: usize = 8;

#[cfg(test)]
thread_local! {
    static MEASURED_LOGICAL_LINES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[inline]
fn record_measured_lines(n: usize) {
    MEASURED_LOGICAL_LINES.with(|c| c.set(c.get().saturating_add(n)));
}

#[cfg(not(test))]
#[inline]
fn record_measured_lines(_n: usize) {}

/// Returns and resets the number of logical lines measured by Parley on this thread since the last
/// call (for incremental-gutter unit tests).
#[cfg(test)]
pub(in crate::code_editor::gutter) fn take_measured_logical_lines() -> usize {
    MEASURED_LOGICAL_LINES.with(|c| c.replace(0))
}

/// Measured per-logical-line visual row count and exact unrounded vertical heights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LineRowMetrics {
    visual_rows: u32,
    line_height: f32,
    first_subrow_height: f32,
}

impl LineRowMetrics {
    #[inline]
    fn uniform(rows: u32, line_px: f32) -> Self {
        let r = rows.max(1);
        Self { visual_rows: r, line_height: (f64::from(r) * f64::from(line_px)) as f32, first_subrow_height: line_px }
    }
}

#[inline]
pub(super) fn layout_options(wrap_width: Option<f32>, wrap_anywhere: bool) -> RichLayoutOptions {
    let mut opts = RichLayoutOptions::new().direction(Direction::Ltr);
    if wrap_width.is_some() && wrap_anywhere {
        opts = opts.wrap_anywhere();
    }
    opts
}

#[inline]
fn push_override_if_needed(
    idx: usize,
    vis: u32,
    lh: f32,
    fh: f32,
    default_h: f32,
    out: &mut Vec<(u32, f32, f32)>,
) {
    let expected_lh = (f64::from(vis) * f64::from(default_h)) as f32;
    if ((lh - expected_lh).abs() > 1e-4 || (fh - default_h).abs() > 1e-4)
        && let Ok(idx_u32) = u32::try_from(idx)
    {
        out.push((idx_u32, lh, fh));
    }
}

fn pick_modal_bits(counts: HashMap<u32, usize>, fallback: f32) -> f32 {
    let fb = fallback.to_bits();
    counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| ca.cmp(&cb).then_with(|| (ba == fb).cmp(&(bb == fb))).then_with(|| bb.cmp(&ba)))
        .map_or(fallback, |(bits, _)| f32::from_bits(bits))
}

fn modal_row_height(heights: impl Iterator<Item = f32>, fallback: f32) -> f32 {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for h in heights {
        if h.is_finite() && h > 0.0 {
            *counts.entry(h.to_bits()).or_insert(0) += 1;
        }
    }
    pick_modal_bits(counts, fallback)
}

/// Rebases dense sparse overrides (`> line_count / 2`) onto the dominant row height across all lines.
fn rebase_overrides_if_dense(
    rows: &VisualRowCounts,
    default_row_height: &mut f32,
    overrides: &mut Vec<(u32, f32, f32)>,
    line_px: f32,
) {
    let line_count = rows.line_count();
    if overrides.len() <= line_count / 2 {
        return;
    }
    let old_default = *default_row_height;
    let mut counts: HashMap<u32, usize> = HashMap::new();
    let non_overridden = line_count.saturating_sub(overrides.len());
    if non_overridden > 0 && old_default.is_finite() && old_default > 0.0 {
        counts.insert(old_default.to_bits(), non_overridden);
    }
    for &(_, _, fh) in overrides.iter() {
        if fh.is_finite() && fh > 0.0 {
            *counts.entry(fh.to_bits()).or_insert(0) += 1;
        }
    }
    let new_default = pick_modal_bits(counts, line_px);
    if new_default.to_bits() == old_default.to_bits() {
        return;
    }
    let mut rebased = Vec::new();
    let mut ov_idx = 0usize;
    for idx in 0..line_count {
        let vis = rows.get(idx).max(1);
        let (lh, fh) = if let Some(&(oi, olh, ofh)) = overrides.get(ov_idx)
            && oi as usize == idx
        {
            ov_idx += 1;
            (olh, ofh)
        } else {
            ((f64::from(vis) * f64::from(old_default)) as f32, old_default)
        };
        push_override_if_needed(idx, vis, lh, fh, new_default, &mut rebased);
    }
    if rebased.len() < overrides.len() {
        *default_row_height = new_default;
        *overrides = rebased;
    }
}

#[inline]
fn exact_subrow_height(line: &rune::text::MeasuredLineMetrics, line_px: f32) -> f32 {
    if line.line_height.is_finite() && line.line_height > 0.0 {
        line.line_height
    } else if line.block_min.is_finite() && line.block_max.is_finite() && line.block_max > line.block_min {
        line.block_max - line.block_min
    } else {
        line_px
    }
}

fn metrics_from_subrows(subrows: &[f32], line_px: f32) -> LineRowMetrics {
    if subrows.is_empty() {
        return LineRowMetrics::uniform(1, line_px);
    }
    let mut sum = 0.0f64;
    let mut first_h = line_px;
    for (idx, &raw_h) in subrows.iter().enumerate() {
        let h = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_px };
        if idx == 0 {
            first_h = h;
        }
        sum += f64::from(h);
    }
    let line_height = sum as f32;
    LineRowMetrics {
        visual_rows: subrows.len().min(u32::MAX as usize) as u32,
        line_height: if line_height.is_finite() && line_height > 0.0 { line_height } else { line_px },
        first_subrow_height: first_h,
    }
}

/// Measures `ranges` (each a byte slice inside `display_text`) and appends results to `out`.
fn measure_ranges_append(
    display_text: &str,
    ranges: &[Range<usize>],
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    out: &mut Vec<LineRowMetrics>,
) {
    let count = ranges.len();
    if count == 0 {
        return;
    }
    let line_px = style.line_px();
    if count > BATCH_MEASURE_THRESHOLD && ranges.windows(2).all(|w| w[0].end < w[1].start) {
        let slice_start = ranges[0].start;
        let sub = &display_text[slice_start..ranges[count - 1].end];
        if sub.is_empty() {
            out.resize(out.len() + count, LineRowMetrics::uniform(1, line_px));
            return;
        }
        record_measured_lines(count);
        let lines = rune::text::measure_line_metrics_with(sub, style, wrap_width, options);
        let mut per_line: Vec<Vec<f32>> = vec![Vec::new(); count];
        let sub_bytes = sub.as_bytes();
        let trailing_nl = sub_bytes.last() == Some(&b'\n');
        let last_rel = ranges[count - 1].start - slice_start;
        let mut rel_idx = 0usize;
        for line in lines {
            let start = line.range.start.min(sub_bytes.len());
            if line.range.is_empty() && start == sub_bytes.len() && trailing_nl && last_rel < sub_bytes.len() {
                continue;
            }
            while rel_idx + 1 < count && ranges[rel_idx + 1].start - slice_start <= start {
                rel_idx += 1;
            }
            per_line[rel_idx].push(exact_subrow_height(&line, line_px));
        }
        out.extend(per_line.iter().map(|s| metrics_from_subrows(s, line_px)));
        return;
    }

    out.reserve(count);
    let mut subrows = Vec::new();
    for r in ranges {
        let slice = &display_text[r.start..r.end];
        if slice.is_empty() {
            out.push(LineRowMetrics::uniform(1, line_px));
        } else {
            record_measured_lines(1);
            let measured = rune::text::measure_line_metrics_with(slice, style, wrap_width, options);
            subrows.clear();
            subrows.extend(measured.iter().map(|l| exact_subrow_height(l, line_px)));
            out.push(metrics_from_subrows(&subrows, line_px));
        }
    }
}

#[inline]
fn metrics_match_old(old: &CachedLineMetrics, idx: usize, lm: LineRowMetrics, default_h: f32) -> bool {
    let vis = lm.visual_rows.max(1);
    if vis != old.visual_rows_u32(idx) {
        return false;
    }
    let expected_lh = (f64::from(vis) * f64::from(default_h)) as f32;
    let need_ov = (lm.line_height - expected_lh).abs() > 1e-4 || (lm.first_subrow_height - default_h).abs() > 1e-4;
    match (old.override_at(idx), need_ov) {
        (None, false) => true,
        (Some((olh, ofh)), true) => {
            olh.to_bits() == lm.line_height.to_bits() && ofh.to_bits() == lm.first_subrow_height.to_bits()
        }
        _ => false,
    }
}

/// Re-measures only dirty blocks for a same-line-count Tier 2 edit (including multi-caret edits).
pub(super) fn build_same_len_blocks(
    cand: &WrapRowsDoc,
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    block_lines: u32,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    scratch: &mut WrapRowsScratch,
) -> CachedLineMetrics {
    let DocFingerprints::Grouped { hashes: oh, byte_lens: ol, .. } = &cand.fingerprints else {
        return cand.cached.clone();
    };
    let bs = block_lines as usize;
    scratch.dirty_spans.clear();
    let num_blocks = oh.len().min(scratch.hashes.len());
    let mut b = 0usize;
    while b < num_blocks {
        if oh[b] != scratch.hashes[b] || ol[b] != scratch.lens[b] {
            let start_b = b;
            b += 1;
            while b < num_blocks && (oh[b] != scratch.hashes[b] || ol[b] != scratch.lens[b]) {
                b += 1;
            }
            scratch.dirty_spans.push((start_b * bs, (b * bs).min(line_count)));
        } else {
            b += 1;
        }
    }
    if scratch.dirty_spans.is_empty() {
        return cand.cached.clone();
    }

    let old = &cand.cached;
    let line_px = style.line_px();
    let mut default_row_height = old.default_row_height();
    scratch.changed.clear();
    let mut span_offsets: Vec<(usize, usize, usize)> = Vec::with_capacity(scratch.dirty_spans.len());
    for i in 0..scratch.dirty_spans.len() {
        let (lo, hi) = scratch.dirty_spans[i];
        let out_start = scratch.changed.len();
        extract_line_ranges_into(
            display_text.as_bytes(),
            line_count,
            line_starts,
            &scratch.block_byte_starts,
            block_lines,
            lo,
            hi,
            &mut scratch.ranges,
        );
        measure_ranges_append(display_text, &scratch.ranges, style, wrap_width, options, &mut scratch.changed);
        span_offsets.push((lo, out_start, scratch.changed.len()));
    }

    let unchanged = span_offsets.iter().all(|&(lo, s, e)| {
        scratch.changed[s..e]
            .iter()
            .enumerate()
            .all(|(off, &lm)| metrics_match_old(old, lo + off, lm, default_row_height))
    });
    if unchanged {
        return old.clone();
    }

    let vis_buf: Vec<u32> = scratch.changed.iter().map(|m| m.visual_rows.max(1)).collect();
    let patches: Vec<(usize, &[u32])> = span_offsets.iter().map(|&(lo, s, e)| (lo, &vis_buf[s..e])).collect();
    let new_rows = old.rows_ref().patch_spans(&patches);

    let old_ov = old.height_overrides();
    let mut new_overrides = Vec::new();
    let mut ov_pos = 0usize;
    for &(lo, s, e) in &span_offsets {
        let hi = lo + (e - s);
        while ov_pos < old_ov.len() && (old_ov[ov_pos].0 as usize) < lo {
            new_overrides.push(old_ov[ov_pos]);
            ov_pos += 1;
        }
        while ov_pos < old_ov.len() && (old_ov[ov_pos].0 as usize) < hi {
            ov_pos += 1;
        }
        for (off, &lm) in scratch.changed[s..e].iter().enumerate() {
            push_override_if_needed(
                lo + off,
                lm.visual_rows.max(1),
                lm.line_height,
                lm.first_subrow_height,
                default_row_height,
                &mut new_overrides,
            );
        }
    }
    new_overrides.extend_from_slice(&old_ov[ov_pos..]);
    rebase_overrides_if_dense(&new_rows, &mut default_row_height, &mut new_overrides, line_px);
    CachedLineMetrics::from_parts(new_rows, default_row_height, new_overrides.into())
}

/// Re-measures only `[prefix .. line_count - suffix)` and splices rows and height overrides.
pub(super) fn build_spliced(
    old: &CachedLineMetrics,
    prefix: usize,
    suffix: usize,
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    new_block_lines: Option<u32>,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    scratch: &mut WrapRowsScratch,
) -> CachedLineMetrics {
    let line_px = style.line_px();
    let lo = prefix;
    let hi = line_count.saturating_sub(suffix);
    scratch.changed.clear();
    if lo < hi {
        if let Some(bs) = new_block_lines {
            extract_line_ranges_into(
                display_text.as_bytes(),
                line_count,
                line_starts,
                &scratch.block_byte_starts,
                bs,
                lo,
                hi,
                &mut scratch.ranges,
            );
            measure_ranges_append(display_text, &scratch.ranges, style, wrap_width, options, &mut scratch.changed);
        } else {
            measure_ranges_append(
                display_text,
                &scratch.ranges[lo..hi],
                style,
                wrap_width,
                options,
                &mut scratch.changed,
            );
        }
    }

    let mut default_row_height = old.default_row_height();
    let unchanged = old.line_count() == line_count
        && scratch
            .changed
            .iter()
            .enumerate()
            .all(|(off, &lm)| metrics_match_old(old, lo + off, lm, default_row_height));
    if unchanged {
        return old.clone();
    }

    let mid_vis: Vec<u32> = scratch.changed.iter().map(|m| m.visual_rows.max(1)).collect();
    let new_rows = old.rows_ref().splice_range(prefix, suffix, line_count, &mid_vis);

    let old_ov = old.height_overrides();
    let mut new_overrides = Vec::new();
    if prefix > 0 {
        for &(oi, lh, fh) in old_ov {
            if (oi as usize) < prefix { new_overrides.push((oi, lh, fh)); } else { break; }
        }
    }
    for (off, &lm) in scratch.changed.iter().enumerate() {
        push_override_if_needed(
            lo + off,
            lm.visual_rows.max(1),
            lm.line_height,
            lm.first_subrow_height,
            default_row_height,
            &mut new_overrides,
        );
    }
    if suffix > 0 {
        let old_tail_start = old.line_count() - suffix;
        let start_pos = old_ov.partition_point(|&(oi, _, _)| (oi as usize) < old_tail_start);
        for &(oi, lh, fh) in &old_ov[start_pos..] {
            if let Ok(idx_u32) = u32::try_from(hi + (oi as usize - old_tail_start)) {
                new_overrides.push((idx_u32, lh, fh));
            }
        }
    }
    rebase_overrides_if_dense(&new_rows, &mut default_row_height, &mut new_overrides, line_px);
    CachedLineMetrics::from_parts(new_rows, default_row_height, new_overrides.into())
}

/// Full-document fallback used when `line_starts` land mid-UTF-8-codepoint or for `.secure()` editors.
pub(super) fn full_measure_rows(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    record_measured_lines(line_count);
    let line_px = style.line_px();
    let lines = rune::text::measure_line_metrics_with(display_text, style, wrap_width, options);
    let mut per_line: Vec<Vec<f32>> = vec![Vec::new(); line_count];
    if !lines.is_empty() {
        let bytes = display_text.as_bytes();
        if let Some(starts) = line_starts {
            let base = starts[0];
            let last_rel = starts[starts.len() - 1].saturating_sub(base);
            let trailing_nl = bytes.last() == Some(&b'\n');
            let mut logical = 0usize;
            for line in lines {
                let start = line.range.start.min(bytes.len());
                if line.range.is_empty() && start == bytes.len() && trailing_nl && last_rel < bytes.len() {
                    continue;
                }
                while logical + 1 < starts.len() && starts[logical + 1].saturating_sub(base) <= start {
                    logical += 1;
                }
                per_line[logical].push(exact_subrow_height(&line, line_px));
            }
        } else {
            let mut cursor = 0usize;
            let mut logical = 0usize;
            for line in lines {
                let start = line.range.start.min(bytes.len());
                while cursor < start {
                    if bytes[cursor] == b'\n' {
                        logical += 1;
                    }
                    cursor += 1;
                }
                if let Some(slot) = per_line.get_mut(logical) {
                    slot.push(exact_subrow_height(&line, line_px));
                }
            }
        }
    }
    let measured: Vec<LineRowMetrics> = per_line.iter().map(|s| metrics_from_subrows(s, line_px)).collect();
    let default_row_height = modal_row_height(measured.iter().map(|m| m.first_subrow_height), line_px);
    let rows = VisualRowCounts::from_rows_fn(line_count, |idx| measured[idx].visual_rows.max(1));
    let mut overrides = Vec::new();
    for (idx, &m) in measured.iter().enumerate() {
        push_override_if_needed(
            idx,
            m.visual_rows.max(1),
            m.line_height,
            m.first_subrow_height,
            default_row_height,
            &mut overrides,
        );
    }
    CachedLineMetrics::from_parts(rows, default_row_height, overrides.into())
}