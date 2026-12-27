//! Parley measurement helpers, incremental metric splicing, modal height rebasing, and full fallback.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::ops::Range;

use rune::text::RichLayoutOptions;
use rune::{Direction, TextStyle};

use super::compact::{DocFingerprints, OVERFLOW_SENTINEL, VisualRowCounts, extract_line_ranges_into};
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
pub(super) fn layout_options(
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    word_break: rune::WordBreak,
) -> RichLayoutOptions {
    let mut opts = RichLayoutOptions::new().direction(Direction::Ltr);
    if wrap_width.is_some() {
        if wrap_anywhere {
            opts = opts.wrap_anywhere();
        }
        opts = opts.word_break(word_break);
    }
    opts
}

#[inline]
pub(super) fn height_bits(h: f32) -> u32 {
    if h == 0.0 { 0.0_f32.to_bits() } else { h.to_bits() }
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
    if (height_bits(lh) != height_bits(expected_lh) || height_bits(fh) != height_bits(default_h))
        && let Ok(idx_u32) = u32::try_from(idx)
    {
        out.push((idx_u32, lh, fh));
    }
}

fn pick_modal_bits(counts: HashMap<u32, usize, BuildHasherDefault<rune_motion::Fx>>, fallback: f32) -> f32 {
    let fb = height_bits(fallback);
    counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| ca.cmp(&cb).then_with(|| (ba == fb).cmp(&(bb == fb))).then_with(|| bb.cmp(&ba)))
        .map_or(fallback, |(bits, _)| f32::from_bits(bits))
}

#[inline]
fn is_strict_majority_default(line_count: usize, override_count: usize, default_h: f32) -> bool {
    override_count.saturating_mul(2) < line_count && default_h.is_finite() && default_h > 0.0
}

/// Rebases sparse overrides onto the modal `first_subrow_height` across all lines,
/// breaking ties identically to [`StreamingMetricsBuilder::finish`].
fn rebase_overrides(
    rows: &VisualRowCounts,
    default_row_height: &mut f32,
    overrides: &mut Vec<(u32, f32, f32)>,
    line_px: f32,
) {
    let line_count = rows.line_count();
    let old_default = *default_row_height;
    if overrides.is_empty() || is_strict_majority_default(line_count, overrides.len(), old_default) {
        return;
    }
    let mut counts: HashMap<u32, usize, BuildHasherDefault<rune_motion::Fx>> = HashMap::default();
    let non_overridden = line_count.saturating_sub(overrides.len());
    if non_overridden > 0 && old_default.is_finite() && old_default > 0.0 {
        counts.insert(height_bits(old_default), non_overridden);
    }
    for &(_, _, fh) in overrides.iter() {
        if fh.is_finite() && fh > 0.0 {
            *counts.entry(height_bits(fh)).or_insert(0) += 1;
        }
    }
    let new_default = pick_modal_bits(counts, line_px);
    if height_bits(new_default) == height_bits(old_default) {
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
    *default_row_height = new_default;
    *overrides = rebased;
}

#[derive(Clone, Copy)]
struct SubrowAcc {
    count: u32,
    first_h: f32,
    sum: f64,
}

impl SubrowAcc {
    #[inline]
    const fn new() -> Self {
        Self { count: 0, first_h: 0.0, sum: 0.0 }
    }

    #[inline]
    fn push(&mut self, raw_h: f32, line_px: f32) {
        let h = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_px };
        if self.count == 0 {
            self.first_h = h;
        }
        self.count = self.count.saturating_add(1);
        self.sum += f64::from(h);
    }

    #[inline]
    fn finish(self, line_px: f32) -> LineRowMetrics {
        if self.count == 0 {
            return LineRowMetrics::uniform(1, line_px);
        }
        let line_height = self.sum as f32;
        LineRowMetrics {
            visual_rows: self.count,
            line_height: if line_height.is_finite() && line_height > 0.0 { line_height } else { line_px },
            first_subrow_height: self.first_h,
        }
    }
}

/// Incremental builder for [`CachedLineMetrics`] that streams logical lines into compact
/// [`VisualRowCounts`] (`UniformOne -> Sparse -> Packed`), modal `first_subrow_height`, and exact
/// `height_overrides` with zero heap allocation on uniform documents.
struct StreamingMetricsBuilder {
    line_count: usize,
    next_idx: usize,
    total_rows: usize,
    non_one: Vec<(u32, u32)>,
    packed: Vec<u8>,
    overflow: Vec<(u32, u32)>,
    base_h: Option<f32>,
    base_count: usize,
    extra_counts: Option<HashMap<u32, usize, BuildHasherDefault<rune_motion::Fx>>>,
    /// Sorted exact-bit deviations from `((vis * base_h) as f32, base_h)`.
    deviations: Vec<(u32, f32, f32)>,
}

impl StreamingMetricsBuilder {
    fn new(line_count: usize) -> Self {
        Self {
            line_count,
            next_idx: 0,
            total_rows: line_count,
            non_one: Vec::new(),
            packed: Vec::new(),
            overflow: Vec::new(),
            base_h: None,
            base_count: 0,
            extra_counts: None,
            deviations: Vec::new(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.next_idx
    }

    #[inline]
    fn set_packed_row(&mut self, idx: usize, r: u32) {
        if r < u32::from(OVERFLOW_SENTINEL) {
            self.packed[idx] = r as u8;
        } else {
            self.packed[idx] = OVERFLOW_SENTINEL;
            if let Ok(i32_u) = u32::try_from(idx) {
                self.overflow.push((i32_u, r));
            }
        }
    }

    fn push_line(&mut self, m: LineRowMetrics) {
        let idx = self.next_idx;
        if idx >= self.line_count {
            return;
        }
        self.next_idx = idx + 1;

        let r = m.visual_rows.max(1);
        if r > 1 {
            self.total_rows = self.total_rows.saturating_add((r - 1) as usize);
            if self.packed.is_empty() {
                if self.non_one.len().saturating_add(1).saturating_mul(8) < self.line_count
                    && let Ok(i32_u) = u32::try_from(idx)
                {
                    self.non_one.push((i32_u, r));
                } else {
                    self.packed.resize(self.line_count, 1u8);
                    for (pi, pr) in self.non_one.drain(..) {
                        if pr < u32::from(OVERFLOW_SENTINEL) {
                            self.packed[pi as usize] = pr as u8;
                        } else {
                            self.packed[pi as usize] = OVERFLOW_SENTINEL;
                            self.overflow.push((pi, pr));
                        }
                    }
                    self.set_packed_row(idx, r);
                }
            } else {
                self.set_packed_row(idx, r);
            }
        }

        let fh = m.first_subrow_height;
        let base = match self.base_h {
            Some(b) => b,
            None => {
                self.base_h = Some(fh);
                fh
            }
        };
        if fh.is_finite() && fh > 0.0 {
            if height_bits(fh) == height_bits(base) {
                self.base_count += 1;
            } else {
                *self.extra_counts.get_or_insert_default().entry(height_bits(fh)).or_insert(0) += 1;
            }
        }

        let expected_lh = (f64::from(r) * f64::from(base)) as f32;
        if (height_bits(m.line_height) != height_bits(expected_lh) || height_bits(fh) != height_bits(base))
            && let Ok(idx_u32) = u32::try_from(idx)
        {
            self.deviations.push((idx_u32, m.line_height, fh));
        }
    }

    fn finish(self, line_px: f32) -> CachedLineMetrics {
        let rows = if !self.packed.is_empty() {
            VisualRowCounts::Packed {
                packed: self.packed.into(),
                overflow: self.overflow.into(),
                total_rows: self.total_rows,
            }
        } else if self.non_one.is_empty() {
            VisualRowCounts::UniformOne { line_count: self.line_count }
        } else {
            VisualRowCounts::Sparse {
                line_count: self.line_count,
                non_one: self.non_one.into(),
                total_rows: self.total_rows,
            }
        };

        let Some(base) = self.base_h else {
            return CachedLineMetrics::from_parts(rows, line_px, std::rc::Rc::from([]));
        };

        let default_row_height = match self.extra_counts {
            None => {
                if self.base_count > 0 {
                    base
                } else {
                    line_px
                }
            }
            Some(mut counts) => {
                if self.base_count > 0 {
                    *counts.entry(height_bits(base)).or_insert(0) += self.base_count;
                }
                pick_modal_bits(counts, line_px)
            }
        };

        let mut overrides = Vec::new();
        if height_bits(default_row_height) == height_bits(base) {
            for (idx_u32, lh, fh) in self.deviations {
                let idx = idx_u32 as usize;
                let vis = rows.get(idx).max(1);
                push_override_if_needed(idx, vis, lh, fh, default_row_height, &mut overrides);
            }
        } else {
            let mut dev_pos = 0usize;
            for idx in 0..self.line_count {
                let vis = rows.get(idx).max(1);
                let (lh, fh) = if let Some(&(di, dlh, dfh)) = self.deviations.get(dev_pos)
                    && di as usize == idx
                {
                    dev_pos += 1;
                    (dlh, dfh)
                } else {
                    ((f64::from(vis) * f64::from(base)) as f32, base)
                };
                push_override_if_needed(idx, vis, lh, fh, default_row_height, &mut overrides);
            }
        }

        CachedLineMetrics::from_parts(rows, default_row_height, overrides.into())
    }
}

/// Measures `ranges` (each a byte slice inside `display_text`) and appends results to `out`.
pub(super) fn measure_ranges_append(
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
        let sub_bytes = sub.as_bytes();
        let trailing_nl = sub_bytes.last() == Some(&b'\n');
        let last_rel = ranges[count - 1].start - slice_start;
        let base_out = out.len();
        out.reserve(count);
        let mut rel_idx = 0usize;
        let mut acc = SubrowAcc::new();
        rune::text::measure_line_heights_with(sub, style, wrap_width, options, false, |range, line_h| {
            let start = range.start.min(sub_bytes.len());
            if range.is_empty() && start == sub_bytes.len() && trailing_nl && last_rel < sub_bytes.len() {
                return;
            }
            let mut target = rel_idx;
            while target + 1 < count && ranges[target + 1].start - slice_start <= start {
                target += 1;
            }
            while rel_idx < target {
                out.push(acc.finish(line_px));
                acc = SubrowAcc::new();
                rel_idx += 1;
            }
            acc.push(line_h, line_px);
        });
        while out.len() - base_out < count {
            out.push(acc.finish(line_px));
            acc = SubrowAcc::new();
        }
        return;
    }

    out.reserve(count);
    for r in ranges {
        let slice = &display_text[r.start..r.end];
        if slice.is_empty() {
            out.push(LineRowMetrics::uniform(1, line_px));
        } else {
            record_measured_lines(1);
            let mut acc = SubrowAcc::new();
            rune::text::measure_line_heights_with(slice, style, wrap_width, options, false, |_, line_h| {
                acc.push(line_h, line_px);
            });
            out.push(acc.finish(line_px));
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
    let need_ov = height_bits(lm.line_height) != height_bits(expected_lh)
        || height_bits(lm.first_subrow_height) != height_bits(default_h);
    match (old.override_at(idx), need_ov) {
        (None, false) => true,
        (Some((olh, ofh)), true) => {
            height_bits(olh) == height_bits(lm.line_height)
                && height_bits(ofh) == height_bits(lm.first_subrow_height)
        }
        _ => false,
    }
}

fn rebase_unchanged(old: &CachedLineMetrics, line_px: f32) -> CachedLineMetrics {
    let mut default_row_height = old.default_row_height();
    let old_ov = old.height_overrides();
    if old_ov.is_empty() || is_strict_majority_default(old.line_count(), old_ov.len(), default_row_height) {
        return old.clone();
    }
    let mut rebased = old_ov.to_vec();
    let before = height_bits(default_row_height);
    rebase_overrides(old.rows_ref(), &mut default_row_height, &mut rebased, line_px);
    if height_bits(default_row_height) == before {
        return old.clone();
    }
    CachedLineMetrics::from_parts(old.rows_ref().clone(), default_row_height, rebased.into())
}

/// Patches sorted, non-overlapping same-length spans `(lo, start_in_changed, end_in_changed)` onto
/// `old`, reusing `old` when all patched metrics are unchanged and its default height stays exact.
pub(super) fn patch_measured_spans(
    old: &CachedLineMetrics,
    changed: &[LineRowMetrics],
    span_offsets: &[(usize, usize, usize)],
    line_px: f32,
) -> CachedLineMetrics {
    let mut default_row_height = old.default_row_height();
    let unchanged = span_offsets.iter().all(|&(lo, s, e)| {
        changed[s..e]
            .iter()
            .enumerate()
            .all(|(off, &lm)| metrics_match_old(old, lo + off, lm, default_row_height))
    });
    if unchanged {
        return rebase_unchanged(old, line_px);
    }
    let old_ov = old.height_overrides();

    let vis_buf: Vec<u32> = changed.iter().map(|m| m.visual_rows.max(1)).collect();
    let patches: Vec<(usize, &[u32])> = span_offsets.iter().map(|&(lo, s, e)| (lo, &vis_buf[s..e])).collect();
    let new_rows = old.rows_ref().patch_spans(&patches);

    let mut new_overrides = Vec::new();
    let mut ov_pos = 0usize;
    for &(lo, s, e) in span_offsets {
        let hi = lo + (e - s);
        while ov_pos < old_ov.len() && (old_ov[ov_pos].0 as usize) < lo {
            new_overrides.push(old_ov[ov_pos]);
            ov_pos += 1;
        }
        while ov_pos < old_ov.len() && (old_ov[ov_pos].0 as usize) < hi {
            ov_pos += 1;
        }
        for (off, &lm) in changed[s..e].iter().enumerate() {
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
    rebase_overrides(&new_rows, &mut default_row_height, &mut new_overrides, line_px);
    CachedLineMetrics::from_parts(new_rows, default_row_height, new_overrides.into())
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

    patch_measured_spans(old, &scratch.changed, &span_offsets, line_px)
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
        return rebase_unchanged(old, line_px);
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
    rebase_overrides(&new_rows, &mut default_row_height, &mut new_overrides, line_px);
    CachedLineMetrics::from_parts(new_rows, default_row_height, new_overrides.into())
}

/// Full-document streaming measurement used on cold opens, when `line_starts` land
/// mid-UTF-8-codepoint, or for `.secure()` editors.
pub(super) fn full_measure_rows(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    line_starts: Option<&[usize]>,
    secure: bool,
) -> CachedLineMetrics {
    record_measured_lines(line_count);
    let line_px = style.line_px();
    let bytes = display_text.as_bytes();
    let mut builder = StreamingMetricsBuilder::new(line_count);
    let mut acc = SubrowAcc::new();
    if let Some(starts) = line_starts {
        let base = starts[0];
        let last_rel = starts[starts.len() - 1].saturating_sub(base);
        let trailing_nl = bytes.last() == Some(&b'\n');
        let mut logical = 0usize;
        rune::text::measure_line_heights_with(display_text, style, wrap_width, options, secure, |range, line_h| {
            let start = range.start.min(bytes.len());
            if range.is_empty() && start == bytes.len() && trailing_nl && last_rel < bytes.len() {
                return;
            }
            let mut target = logical;
            while target + 1 < starts.len() && starts[target + 1].saturating_sub(base) <= start {
                target += 1;
            }
            let clamped = target.min(line_count);
            while logical < clamped {
                builder.push_line(acc.finish(line_px));
                acc = SubrowAcc::new();
                logical += 1;
            }
            if target < line_count {
                acc.push(line_h, line_px);
            }
        });
    } else {
        let mut cursor = 0usize;
        let mut logical = 0usize;
        rune::text::measure_line_heights_with(display_text, style, wrap_width, options, secure, |range, line_h| {
            let start = range.start.min(bytes.len());
            let mut target = logical;
            while cursor < start {
                if bytes[cursor] == b'\n' {
                    target += 1;
                }
                cursor += 1;
            }
            let clamped = target.min(line_count);
            while logical < clamped {
                builder.push_line(acc.finish(line_px));
                acc = SubrowAcc::new();
                logical += 1;
            }
            if target < line_count {
                acc.push(line_h, line_px);
            }
        });
    }
    while builder.len() < line_count {
        builder.push_line(acc.finish(line_px));
        acc = SubrowAcc::new();
    }
    builder.finish(line_px)
}
