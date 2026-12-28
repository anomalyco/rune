//! Unbiased quantile sampling (with stable power-of-two streaming stride and round-robin outlier
//! interleaving) and fast Tier 4 scroll widths for wide tables.

use super::classify::ColKind;
use super::profile::MeasuredSample;
use crate::markdown::Inline;
use crate::markdown::table::measure::SAMPLE_ROW_THRESHOLD;

const UNIFORM_SAMPLE_ROWS: usize = 32;
const TOP_WIDE_PER_COL: usize = 8;
const MAX_EVAL_ROWS: usize = 64;

/// Picks `(eval_indices, is_uniform)` for `rows`.
///
/// For `rows.len() > 32`, `is_uniform` marks up to 32 evenly spaced rows used strictly for
/// `p50`/`p85` quantiles, while up to 8 widest byte-length rows per column are added solely for
/// `body_max` and outlier-aware row evaluation.
pub(in crate::markdown::table) fn sample_unbiased_indices(
    rows: &[Vec<Inline>],
    n: usize,
    streaming: bool,
) -> (Vec<usize>, Vec<bool>) {
    let len = rows.len();
    if len <= SAMPLE_ROW_THRESHOLD {
        return ((0..len).collect(), vec![true; len]);
    }
    let mut uniform = Vec::with_capacity(UNIFORM_SAMPLE_ROWS + 1);
    if streaming {
        // Power-of-two stride keeps 800 -> 801 appends stable (only the tail index moves).
        let stride = (len / UNIFORM_SAMPLE_ROWS).next_power_of_two().max(1);
        let mut idx = 0usize;
        while idx < len && uniform.len() < UNIFORM_SAMPLE_ROWS {
            uniform.push(idx);
            idx += stride;
        }
        if uniform.last().copied() != Some(len - 1) {
            uniform.push(len - 1);
        }
    } else {
        for k in 0..UNIFORM_SAMPLE_ROWS {
            let idx = (k * (len - 1)) / (UNIFORM_SAMPLE_ROWS - 1);
            if uniform.last().copied() != Some(idx) {
                uniform.push(idx);
            }
        }
    }
    let mut tops: Vec<Vec<(usize, usize)>> = (0..n).map(|_| Vec::new()).collect();
    for (i, cells) in rows.iter().enumerate() {
        for (col, inl) in cells.iter().take(n).enumerate() {
            let blen = inl.text.len();
            if blen == 0 {
                continue;
            }
            let top = &mut tops[col];
            if top.len() < TOP_WIDE_PER_COL {
                if top.is_empty() {
                    top.reserve(TOP_WIDE_PER_COL);
                }
                top.push((blen, i));
                if top.len() == TOP_WIDE_PER_COL {
                    top.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }
            } else if let Some(&last) = top.last()
                && blen > last.0
            {
                top.pop();
                let pos = top.partition_point(|&(l, r)| l > blen || (l == blen && r < i));
                top.insert(pos, (blen, i));
            }
        }
    }
    for top in &mut tops {
        if top.len() < TOP_WIDE_PER_COL {
            top.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        }
    }
    // Interleave outliers round-robin by rank so prose columns cannot crowd out narrow columns.
    let mut eval = uniform.clone();
    'rr: for rank in 0..TOP_WIDE_PER_COL {
        for top in &tops {
            if let Some(&(_, i)) = top.get(rank)
                && !eval.contains(&i)
            {
                eval.push(i);
                if eval.len() >= MAX_EVAL_ROWS {
                    break 'rr;
                }
            }
        }
    }
    eval.sort_unstable();
    let is_uniform = eval.iter().map(|i| uniform.binary_search(i).is_ok()).collect();
    (eval, is_uniform)
}

/// Linear-interpolated quantile over a sorted slice.
pub(in crate::markdown::table) fn quantile(sorted: &[f32], q: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f32;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f32)
    }
}

/// Computes comfortable Tier 4 scroll widths directly from `sample` without building discrete
/// breakpoint profiles (used to short-circuit very wide tables).
pub(super) fn fast_scroll_widths(sample: &MeasuredSample, pad_l: &[f32], pad_r: &[f32]) -> Vec<f32> {
    (0..sample.n)
        .map(|j| {
            let bmax = sample.body_max[j];
            let h = sample.head_nat[j];
            let inner = match sample.col_kinds[j] {
                ColKind::Prose | ColKind::Mixed | ColKind::Code => {
                    let want = if sample.body_p85[j] > 260.0 { 340.0 } else { 240.0 };
                    (bmax.max(h) + 3.0).min(want)
                }
                ColKind::NumList => (bmax.max(h.min(180.0)) + 3.0).min(210.0),
                _ => (bmax.max(h) + 3.0).min(180.0),
            }
            .max(22.0);
            (inner + pad_l[j] + pad_r[j]).ceil()
        })
        .collect()
}

