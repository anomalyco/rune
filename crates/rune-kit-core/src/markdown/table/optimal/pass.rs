//! Pane-independent bleed pricing, strictly nested candidate grid, and monotonic Pareto pass for
//! [`super::super::TableShrink::Optimal`].

use std::rc::Rc;

use rune::Align;

use super::classify::ColKind;
use super::profile::{MeasuredSample, OptimalProfile, ProfileCfg};
use super::render::compute_pads;
use super::solve::{SolveWeights, equalize_siblings, solve_at_width};
use super::{END_BLEED_CAP, RESCUE_BLEED_MAX, STD_BLEED_MAX};
use crate::markdown::{Inline, Renderer};

const DEADZONE_END: f32 = 40.0;
const GRID_STEP: f32 = 44.0;

/// How bleed past the prose measure `pw` is priced during width selection.
///
/// Decoupled from the moving `end_wall` so candidate costs are independent of pane width `text_w`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BleedPricing {
    /// Non-centred top-level table bleeding only toward the trailing edge.
    EndOnly,
    /// Centred [`super::TableBleed::EndFirst`]: hinge at `200 pt` capped at [`END_BLEED_CAP`],
    /// followed by a gentle rescue slope.
    EndFirst,
    /// Centred [`super::TableBleed::Symmetric`]: splits bleed evenly across both gutters.
    Symmetric,
}

pub(super) struct PassResult {
    pub(super) prof: Rc<OptimalProfile>,
    pub(super) pad_l: Box<[f32]>,
    pub(super) pad_r: Box<[f32]>,
    pub(super) compact: bool,
    pub(super) best_w: f32,
    pub(super) best_cols: Vec<f32>,
    pub(super) best_over: f32,
    pub(super) best_lines: u32,
    pub(super) best_max_row: u8,
    pub(super) sum_lo: f32,
    /// Width the same table selects at `horizon_w` (with sibling equalization applied), so
    /// `EndFirst` regime classification does not flip repeatedly as `text_w` grows.
    pub(super) ideal_w: f32,
}

#[derive(Clone)]
struct Pick {
    cost: f32,
    w: f32,
    cols: Vec<f32>,
    over: f32,
    lines: u32,
    max_row: u8,
}

#[inline]
fn bleed_penalty(bleed_px: f32, pricing: BleedPricing) -> f32 {
    if bleed_px <= 0.0 {
        return 0.0;
    }
    match pricing {
        BleedPricing::EndOnly => 6.0 + (bleed_px / 100.0) * 0.45,
        BleedPricing::EndFirst => {
            let base = 6.0 + 0.45 * (bleed_px / 100.0);
            let ramp = 8.0 * ((bleed_px - 200.0).clamp(0.0, END_BLEED_CAP - 200.0) / 100.0);
            let rescue = 0.8 * ((bleed_px - END_BLEED_CAP).max(0.0) / 100.0);
            base + ramp + rescue
        }
        BleedPricing::Symmetric => {
            let half = bleed_px * 0.5;
            let end_pen = 6.0 + (half / 100.0) * 0.45;
            let start_pen = 9.5 + (half / 100.0) * 1.15;
            end_pen + start_pen
        }
    }
}

/// Builds the strictly nested fixed candidate grid `G(scan_max)` so `G(M1)` is a prefix of `G(M2)`
/// for all `M1 <= M2` whenever the table fits at minimum column widths.
fn build_candidates(
    pw: f32,
    floor_w: f32,
    local_max_w: f32,
    scan_max: f32,
    sum_lo_card: f32,
    sum_hi_card: f32,
    allow_bleed: bool,
) -> Vec<f32> {
    let min_fit = sum_lo_card.ceil();
    if min_fit > local_max_w + 1e-3 {
        let mut cands = Vec::with_capacity(2);
        if floor_w < local_max_w - 1.0
            && local_max_w < pw + DEADZONE_END
            && sum_lo_card <= local_max_w + 0.5
        {
            cands.push(floor_w);
        }
        cands.push(local_max_w);
        return cands;
    }
    if !allow_bleed || scan_max <= floor_w + 1.0 || sum_hi_card <= floor_w {
        return vec![floor_w];
    }
    let mut raw = Vec::with_capacity(24);
    raw.push(pw);
    if floor_w > pw + 0.5 {
        raw.push(floor_w);
    }
    if min_fit > pw && min_fit <= scan_max + 1e-3 {
        raw.push(min_fit);
    }
    let mut w = pw + DEADZONE_END;
    while w <= scan_max + 1e-3 {
        raw.push(w);
        w += GRID_STEP;
    }
    for cap in [pw.max(STD_BLEED_MAX), pw.max(RESCUE_BLEED_MAX)] {
        if cap <= scan_max + 1e-3 {
            raw.push(cap);
        }
    }
    raw.sort_unstable_by(f32::total_cmp);

    let mut cands = Vec::with_capacity(raw.len());
    for w in raw {
        if w < floor_w - 0.5 {
            continue;
        }
        if w > scan_max + 1e-3 {
            break;
        }
        let keep_min_fit = (w - min_fit).abs() < 1e-3
            && cands.last().is_some_and(|&prev: &f32| prev < sum_lo_card);
        if keep_min_fit || cands.last().is_none_or(|&prev| w - prev > 1.0) {
            cands.push(w);
        }
    }
    if cands.is_empty() {
        cands.push(floor_w);
    }
    cands
}

fn finalize_ideal_w(
    pick: &Pick,
    sum_lo_card: f32,
    pw: f32,
    scan_max: f32,
    inset: f32,
    col_kinds: &[ColKind],
    fallback_w: f32,
) -> f32 {
    if pick.over > 1.0 {
        return sum_lo_card.max(fallback_w);
    }
    if pick.w <= pw + 0.5 {
        return pick.w;
    }
    let mut cols = pick.cols.clone();
    equalize_siblings(&mut cols, col_kinds, (scan_max - 2.0 * inset).max(0.0));
    pick.w.max(cols.iter().sum::<f32>() + 2.0 * inset).min(scan_max)
}

impl Renderer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_optimal_pass(
        &self,
        head_cells: &[Inline],
        rows: &[Vec<Inline>],
        align: &[Align],
        sample: &MeasuredSample,
        pad_x: f32,
        cfg: ProfileCfg,
        weights: &SolveWeights,
        pw: f32,
        min_card_w: f32,
        pricing: BleedPricing,
        local_max_w: f32,
        horizon_w: f32,
        inset: f32,
        allow_bleed: bool,
    ) -> PassResult {
        let n = sample.n;
        let (pad_l, pad_r) = compute_pads(n, pad_x, self.s.table_flush_left, align, self.s.table_align, cfg.compact);
        let prof = self.build_optimal_profile(head_cells, rows, sample, &pad_l, &pad_r, cfg);
        let sum_lo: f32 = prof.cols.iter().map(|c| c.lo).sum();
        let sum_hi: f32 = prof.cols.iter().map(|c| c.hi).sum();
        let sum_lo_card = sum_lo + 2.0 * inset;
        let sum_hi_card = sum_hi + 2.0 * inset;
        let floor_w = pw.max(min_card_w.min(local_max_w));
        let scan_max = if allow_bleed { local_max_w.max(horizon_w) } else { local_max_w };
        let cands = build_candidates(pw, floor_w, local_max_w, scan_max, sum_lo_card, sum_hi_card, allow_bleed);

        let prose_cols = prof
            .cols
            .iter()
            .filter(|c| matches!(c.kind, ColKind::Prose | ColKind::Mixed))
            .count();
        let num_cols = prof
            .cols
            .iter()
            .filter(|c| matches!(c.kind, ColKind::Num | ColKind::NumList | ColKind::Status | ColKind::Id))
            .count();
        let spine_mult = match n {
            0..=2 => if prose_cols >= 2 { 2.6 } else { 4.2 },
            3 => if prose_cols >= 3 { 0.95 } else { 1.35 },
            4 => 0.9,
            _ => if num_cols >= 3 { 0.55 } else { 0.7 },
        };
        let row_factor = (prof.row_count as f32 / 5.0).sqrt().max(1.0);

        let mut cur = Pick {
            cost: f32::INFINITY,
            w: floor_w,
            cols: prof.cols.iter().map(|c| c.lo).collect(),
            over: (sum_lo - (floor_w - 2.0 * inset).max(0.0)).max(0.0),
            lines: u32::MAX,
            max_row: 1,
        };
        let mut local_best: Option<Pick> = None;
        let mut past_local = false;

        for (ci, &cand_w) in cands.iter().enumerate() {
            if !past_local && cand_w > local_max_w + 1e-3 {
                past_local = true;
                if cur.over > 1.0 {
                    break;
                }
                local_best = Some(cur.clone());
            }
            let avail = (cand_w - 2.0 * inset).max(0.0);
            let res = solve_at_width(&prof, avail, weights);
            let overflow = (res.sum_w - avail).max(0.0);
            let eff_w = if overflow > 0.0 {
                cand_w
            } else {
                let raw = if res.sum_w + 2.0 * inset <= pw {
                    res.sum_w + 2.0 * inset
                } else {
                    cand_w.min(res.sum_w + 2.0 * inset)
                };
                raw.max(min_card_w.min(cand_w))
            };
            let bleed_px = (eff_w - pw).max(0.0);
            if ci > 0 && overflow == 0.0 && bleed_px > 0.0 && bleed_px < DEADZONE_END && sum_lo_card <= pw {
                continue;
            }

            let mut b_lines = 0u32;
            let mut max_r = 1u8;
            for r in 0..prof.row_count {
                let mut mx = 1u8;
                for (j, col) in prof.cols.iter().enumerate() {
                    let l = col.bps[res.idx[j]].rl[r];
                    if l > mx {
                        mx = l;
                    }
                }
                b_lines += u32::from(mx);
                if mx > max_r {
                    max_r = mx;
                }
            }

            let bleed_pen = bleed_penalty(bleed_px, pricing) * spine_mult * row_factor;
            let scroll_pen = if overflow > 0.0 { 22.0 + overflow / 16.0 } else { 0.0 };
            let total = res.col_cost + weights.w_bleed * bleed_pen + weights.w_scroll * scroll_pen;
            // At equal total row-line count, avoid shrinking an existing column (for example,
            // wrapping a single-line inline-code cell whose taller line height increases row
            // height even though `b_lines` is unchanged).
            let no_col_shrank = || {
                prof.cols
                    .iter()
                    .enumerate()
                    .all(|(j, c)| c.bps[res.idx[j]].outer >= cur.cols[j] - 0.5)
            };
            let accept = cur.cost.is_infinite()
                || (total < cur.cost
                    && (cur.over > 1.0
                        || (overflow <= 1.0
                            && eff_w >= cur.w - 0.5
                            && (b_lines < cur.lines || (b_lines == cur.lines && no_col_shrank())))));
            if accept {
                cur = Pick {
                    cost: total,
                    w: eff_w,
                    cols: prof.cols.iter().enumerate().map(|(j, c)| c.bps[res.idx[j]].outer).collect(),
                    over: overflow,
                    lines: b_lines,
                    max_row: max_r,
                };
            }
        }

        let (best, ideal_w) = match local_best {
            Some(lb) => {
                let iw = finalize_ideal_w(&cur, sum_lo_card, pw, scan_max, inset, &sample.col_kinds, lb.w);
                (lb, iw)
            }
            None => {
                let iw = finalize_ideal_w(&cur, sum_lo_card, pw, scan_max, inset, &sample.col_kinds, cur.w);
                (cur, iw)
            }
        };

        PassResult {
            prof,
            pad_l,
            pad_r,
            compact: cfg.compact,
            best_w: best.w,
            best_cols: best.cols,
            best_over: best.over,
            best_lines: if best.lines == u32::MAX { 0 } else { best.lines },
            best_max_row: best.max_row,
            sum_lo,
            ideal_w,
        }
    }
}
