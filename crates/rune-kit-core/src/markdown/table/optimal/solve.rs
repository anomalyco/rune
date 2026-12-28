//! Discrete breakpoint solver (Hurst–Marriott–Moulder) with perceptual cost evaluation,
//! 1-opt and bounded 2-for-1 swap polish, weighted slack distribution, and sibling equalization.

use super::classify::{CellKind, ColKind};
use super::latch::{Regime, StreamHints};
use super::profile::{MeasuredSample, OptimalProfile};

/// Objective weights matching the validated optimal table model.
#[derive(Clone, Copy, Debug)]
pub(super) struct SolveWeights {
    pub(super) w_height: f32,
    pub(super) w_cramp: f32,
    pub(super) w_head_wrap: f32,
    pub(super) w_dead_air: f32,
    pub(super) w_bleed: f32,
    pub(super) w_scroll: f32,
}

impl SolveWeights {
    pub(super) const fn standard() -> Self {
        Self {
            w_height: 1.0,
            w_cramp: 1.5,
            w_head_wrap: 0.65,
            w_dead_air: 0.5,
            w_bleed: 1.05,
            w_scroll: 3.8,
        }
    }

    pub(super) const fn compact() -> Self {
        Self { w_head_wrap: 0.35, ..Self::standard() }
    }
}

pub(super) struct WidthSolve {
    pub(super) idx: Vec<usize>,
    pub(super) sum_w: f32,
    pub(super) col_cost: f32,
}

/// Evaluates the perceptual column + row cost for breakpoint selection `idx`.
pub(super) fn eval_cols(prof: &OptimalProfile, idx: &[usize], w: &SolveWeights) -> f32 {
    let n = prof.n;
    let r_count = prof.row_count;
    let mut head_max = 1u16;
    let mut cell_pen = 0.0f32;
    let mut dead_pen = 0.0f32;
    for (j, col) in prof.cols.iter().enumerate() {
        let b = &col.bps[idx[j]];
        if b.head_lines > head_max {
            head_max = b.head_lines;
        }
        cell_pen += b.cell_pen;
        dead_pen += b.dead_pen;
    }

    let mut row_cost = 0.0f32;
    let void_scale = if n >= 5 { 1.0 + (n - 4) as f32 * 0.22 } else { 1.0 };
    let mut stack_max = [0u8; 64];
    let mut heap_max: Vec<u8> = if r_count > 64 { vec![0u8; r_count] } else { Vec::new() };
    let row_max: &mut [u8] = if r_count > 64 { &mut heap_max } else { &mut stack_max[..r_count] };

    for (r, slot) in row_max.iter_mut().enumerate() {
        let mut mx = 1u8;
        let mut mx2 = 1u8;
        for (j, col) in prof.cols.iter().enumerate() {
            let l = col.bps[idx[j]].rl[r];
            if l >= mx {
                mx2 = mx;
                mx = l;
            } else if l > mx2 {
                mx2 = l;
            }
        }
        *slot = mx;
        let mxf = f32::from(mx);
        let mut rc = if mx <= 3 {
            mxf - 1.0
        } else {
            let over5 = (mxf - 5.0).max(0.0);
            2.0 + (mxf - 3.0) * 1.35 + if over5 > 0.0 { over5.powf(1.55) * 0.95 } else { 0.0 }
        };
        if n >= 5 && mx >= 4 && mx > mx2 + 1 {
            rc += f32::from(mx - mx2 - 1) * 0.85 * void_scale;
        }
        row_cost += rc;
    }

    // Shadowed-row free-height discount: every entry in `shadow_save` has `rl[r] == 2`, so
    // `row_max[r] >= 3` implies another column on row `r` is already at least 3 lines tall.
    for (j, col) in prof.cols.iter().enumerate() {
        let b = &col.bps[idx[j]];
        for &(r, save) in &*b.shadow_save {
            if row_max[usize::from(r)] >= 3 {
                cell_pen -= save;
            }
        }
    }

    let extra_head = if head_max <= 1 {
        0.0
    } else if head_max == 2 {
        w.w_head_wrap
    } else {
        w.w_head_wrap + f32::from(head_max - 2) * 7.5
    };
    w.w_height * (row_cost + extra_head) + w.w_cramp * 0.55 * cell_pen + w.w_dead_air * dead_pen
}

/// Solves for the best discrete breakpoint index per column within `avail` inner points.
pub(super) fn solve_at_width(prof: &OptimalProfile, avail: f32, w: &SolveWeights) -> WidthSolve {
    let n = prof.n;
    let mut idx = vec![0usize; n];
    let mut sum_w: f32 = prof.cols.iter().map(|c| c.bps[0].outer).sum();
    let mut cur_cost = eval_cols(prof, &idx, w);
    if sum_w >= avail {
        return WidthSolve { idx, sum_w, col_cost: cur_cost };
    }

    // Stage 1: Exact breakpoint-jump steepest descent (max Δcost / Δw).
    for _ in 0..80 {
        let mut best: Option<(usize, usize, f32)> = None;
        let mut best_ratio = 0.0004f32;
        for j in 0..n {
            let bps = &prof.cols[j].bps;
            let cur_k = idx[j];
            let cur_w = bps[cur_k].outer;
            for (k, bp) in bps.iter().enumerate().skip(cur_k + 1) {
                let dw = bp.outer - cur_w;
                if sum_w + dw > avail + 0.5 {
                    break;
                }
                idx[j] = k;
                let nc = eval_cols(prof, &idx, w);
                let gain = cur_cost - nc;
                if gain > 0.0 {
                    let ratio = gain / dw.max(1.0);
                    if ratio > best_ratio {
                        best_ratio = ratio;
                        best = Some((j, k, nc));
                    }
                }
            }
            idx[j] = cur_k;
        }
        let Some((bj, bk, bcost)) = best else { break };
        sum_w += prof.cols[bj].bps[bk].outer - prof.cols[bj].bps[idx[bj]].outer;
        idx[bj] = bk;
        cur_cost = bcost;
    }

    // Stage 2a: 1-opt swap polish (shrink `a` by 1..=2 bps to grow `b` to the best fitting bp),
    // gated for wide tables.
    let mut swapped = false;
    if n <= 16 {
        for _ in 0..6 {
            let mut best_swap: Option<(usize, usize, usize, usize, f32, f32)> = None;
            for a in 0..n {
                let old_a = idx[a];
                if old_a == 0 {
                    continue;
                }
                let min_a = old_a.saturating_sub(2);
                for new_a in (min_a..old_a).rev() {
                    let freed = prof.cols[a].bps[old_a].outer - prof.cols[a].bps[new_a].outer;
                    idx[a] = new_a;
                    for b in 0..n {
                        if b == a {
                            continue;
                        }
                        let old_b = idx[b];
                        let bps_b = &prof.cols[b].bps;
                        for (kb, bp_b) in bps_b.iter().enumerate().skip(old_b + 1) {
                            let need = bp_b.outer - bps_b[old_b].outer;
                            let next_sum = sum_w - freed + need;
                            if next_sum > avail + 0.5 {
                                break;
                            }
                            idx[b] = kb;
                            let nc = eval_cols(prof, &idx, w);
                            let target = best_swap.map_or(cur_cost - 0.02, |s| s.5 - 0.001);
                            if nc < target {
                                best_swap = Some((a, new_a, b, kb, next_sum, nc));
                            }
                        }
                        idx[b] = old_b;
                    }
                }
                idx[a] = old_a;
            }
            let Some((a, new_a, b, kb, next_sum, nc)) = best_swap else { break };
            idx[a] = new_a;
            idx[b] = kb;
            sum_w = next_sum;
            cur_cost = nc;
            swapped = true;
        }
    }

    // Stage 2b: Lightweight 2-for-1 swap polish for `n <= 12`.
    if (3..=12).contains(&n) {
        for _ in 0..3 {
            let mut improved = false;
            'outer2: for a in 0..n {
                let old_a = idx[a];
                if old_a == 0 {
                    continue;
                }
                let freed_a = prof.cols[a].bps[old_a].outer - prof.cols[a].bps[old_a - 1].outer;
                idx[a] = old_a - 1;
                for c in (a + 1)..n {
                    let old_c = idx[c];
                    if old_c == 0 {
                        continue;
                    }
                    let freed = freed_a + (prof.cols[c].bps[old_c].outer - prof.cols[c].bps[old_c - 1].outer);
                    idx[c] = old_c - 1;
                    for b in 0..n {
                        if b == a || b == c {
                            continue;
                        }
                        let old_b = idx[b];
                        let bps_b = &prof.cols[b].bps;
                        let end_b = bps_b.len().min(old_b + 5);
                        for (kb, bp_b) in bps_b.iter().enumerate().take(end_b).skip(old_b + 1) {
                            let need = bp_b.outer - bps_b[old_b].outer;
                            if sum_w - freed + need > avail + 0.5 {
                                break;
                            }
                            idx[b] = kb;
                            let nc = eval_cols(prof, &idx, w);
                            if nc < cur_cost - 0.05 {
                                sum_w = sum_w - freed + need;
                                cur_cost = nc;
                                improved = true;
                                swapped = true;
                                break 'outer2;
                            }
                        }
                        idx[b] = old_b;
                    }
                    idx[c] = old_c;
                }
                idx[a] = old_a;
            }
            if !improved {
                break;
            }
        }
    }

    // If a swap freed leftover width, absorb it with a brief steepest-descent sweep.
    if swapped {
        for _ in 0..8 {
            let mut best: Option<(usize, usize, f32)> = None;
            let mut best_ratio = 0.0004f32;
            for j in 0..n {
                let bps = &prof.cols[j].bps;
                let cur_k = idx[j];
                let cur_w = bps[cur_k].outer;
                for (k, bp) in bps.iter().enumerate().skip(cur_k + 1) {
                    let dw = bp.outer - cur_w;
                    if sum_w + dw > avail + 0.5 {
                        break;
                    }
                    idx[j] = k;
                    let nc = eval_cols(prof, &idx, w);
                    let gain = cur_cost - nc;
                    if gain > 0.0 && gain / dw.max(1.0) > best_ratio {
                        best_ratio = gain / dw.max(1.0);
                        best = Some((j, k, nc));
                    }
                }
                idx[j] = cur_k;
            }
            let Some((bj, bk, bcost)) = best else { break };
            sum_w += prof.cols[bj].bps[bk].outer - prof.cols[bj].bps[idx[bj]].outer;
            idx[bj] = bk;
            cur_cost = bcost;
        }
    }

    WidthSolve { idx, sum_w, col_cost: cur_cost }
}

/// Weighted water-fill distributing `avail` across `[lo[j], hi[j]]` proportional to `weights[j]`.
pub(super) fn weighted_distribute(lo: &[f32], hi: &[f32], weights: &[f32], avail: f32) -> Vec<f32> {
    let n = lo.len();
    let mut out = lo.to_vec();
    let sum_lo: f32 = lo.iter().sum();
    if avail <= sum_lo {
        return out;
    }
    let sum_hi: f32 = hi.iter().sum();
    if avail >= sum_hi {
        return hi.to_vec();
    }
    let mut frozen = vec![false; n];
    let mut rem = avail - sum_lo;
    for _ in 0..(n + 2) {
        if rem <= 0.05 {
            break;
        }
        let mut w_sum = 0.0f32;
        for j in 0..n {
            if !frozen[j] && hi[j] > out[j] + 0.01 {
                w_sum += weights[j].max(0.0001);
            }
        }
        if w_sum <= 0.0 {
            break;
        }
        let mut any_capped = false;
        let rem_snap = rem;
        for j in 0..n {
            if frozen[j] || hi[j] <= out[j] + 0.01 {
                continue;
            }
            let add = rem_snap * (weights[j].max(0.0001) / w_sum);
            if out[j] + add >= hi[j] {
                rem -= hi[j] - out[j];
                out[j] = hi[j];
                frozen[j] = true;
                any_capped = true;
            }
        }
        if !any_capped {
            for j in 0..n {
                if !frozen[j] && hi[j] > out[j] + 0.01 {
                    out[j] += rem * (weights[j].max(0.0001) / w_sum);
                }
            }
            break;
        }
    }
    out
}

/// Gently equalizes runs of `>= 2` adjacent `Status` or `Num` columns whose widths are within 18%
/// of each other, raising narrower siblings toward the run's max only when the extra width fits
/// inside `max_total` (so no column shrinks, no wrapped line is added, and no regime is crossed).
pub(super) fn equalize_siblings(widths: &mut [f32], kinds: &[ColKind], max_total: f32) {
    let n = widths.len().min(kinds.len());
    if n < 2 {
        return;
    }
    let mut total: f32 = widths.iter().sum();
    if total >= max_total - 0.5 {
        return;
    }
    let mut i = 0;
    while i < n {
        let k = kinds[i];
        if !matches!(k, ColKind::Status | ColKind::Num | ColKind::NumList) {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < n && kinds[end] == k {
            end += 1;
        }
        if end - i >= 2 {
            let mut min_w = f32::MAX;
            let mut max_w = 0.0f32;
            for &w in &widths[i..end] {
                min_w = min_w.min(w);
                max_w = max_w.max(w);
            }
            if max_w > 0.0 && max_w > min_w + 0.5 && (max_w - min_w) / max_w <= 0.18 {
                let extra: f32 = widths[i..end].iter().map(|&w| max_w - w).sum();
                if total + extra <= max_total + 0.01 {
                    for w in &mut widths[i..end] {
                        *w = max_w;
                    }
                    total += extra;
                }
            }
        }
        i = end;
    }
}
/// Checks every sampled row to ensure no atomic cell wraps under `prev_w` when `new_w` would
/// actually give it more room (so an already-capped atomic cell never disables hysteresis for the
/// rest of the stream).
fn atomic_fits_prev(
    sample: &MeasuredSample,
    prev_w: &[f32],
    new_w: &[f32],
    pad_l: &[f32],
    pad_r: &[f32],
) -> bool {
    if prev_w.len() != sample.n || new_w.len() != sample.n {
        return false;
    }
    for r in 0..sample.eval_indices.len() {
        for j in 0..sample.n {
            if matches!(sample.cell_kind(r, j), CellKind::Num | CellKind::Id | CellKind::Status) {
                let need = sample.row_nat(r, j) + pad_l[j] + pad_r[j];
                if need > prev_w[j] + 0.5 && new_w[j] > prev_w[j] + 1.0 {
                    return false;
                }
            }
        }
    }
    true
}

/// Maps arbitrary column widths to the widest breakpoint index `<= w + 1.5` per column.
fn widths_to_bp_idx(prof: &OptimalProfile, ws: &[f32]) -> Vec<usize> {
    prof.cols
        .iter()
        .enumerate()
        .map(|(j, c)| {
            let w = ws[j] + 1.5;
            c.bps.partition_point(|bp| bp.outer <= w).saturating_sub(1)
        })
        .collect()
}

/// Penalty for shrinking already-rendered columns in a way that re-wraps earlier rows or flips
/// header line counts mid-stream.
fn reflow_churn(
    prof: &OptimalProfile,
    base_w: &[f32],
    base_idx: &[usize],
    new_w: &[f32],
    new_idx: &[usize],
) -> f32 {
    let earlier = prof.row_count.saturating_sub(1);
    let mut churn = 0.0f32;
    for (j, c) in prof.cols.iter().enumerate() {
        let pb = &c.bps[base_idx[j]];
        let nb = &c.bps[new_idx[j]];
        if nb.head_lines != pb.head_lines {
            churn += 8.0;
        }
        if new_w[j] < base_w[j] - 4.0 {
            let grown = (0..earlier).filter(|&r| nb.rl[r] > pb.rl[r]).count();
            churn += grown as f32 * 4.5;
        }
    }
    churn
}

/// Outcome of streaming column-width hysteresis evaluation.
pub(super) struct HysteresisResult {
    pub(super) prev_valid: bool,
    pub(super) cost_improves: bool,
    /// Minimal-churn repair of `hints.widths` when only 1+ columns fell below `lo` / atomic fit.
    pub(super) repaired: Option<Vec<f32>>,
}

/// Evaluates streaming cost-margin column-width hysteresis, with a minimal-churn repair fallback
/// when only specific columns need to grow to satisfy `c.lo` or atomic cell fit.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_prev_hysteresis(
    hints: &StreamHints,
    sample: &MeasuredSample,
    prof: Option<&OptimalProfile>,
    new_widths: &[f32],
    pad_l: &[f32],
    pad_r: &[f32],
    compact: bool,
    inset: f32,
    regime_ceil: f32,
    rescue_max_w: f32,
    proposed_regime: Regime,
) -> HysteresisResult {
    let accept = HysteresisResult { prev_valid: false, cost_improves: true, repaired: None };
    if hints.compact != compact || hints.regime != proposed_regime || hints.widths.len() != sample.n {
        return accept;
    }
    let prev_sum: f32 = hints.widths.iter().sum();
    if prev_sum + 2.0 * inset > rescue_max_w + 0.5 || prev_sum + 2.0 * inset > hints.card_w + 0.5 {
        return accept;
    }
    let Some(prof) = prof else {
        let all_fit = atomic_fits_prev(sample, &hints.widths, new_widths, pad_l, pad_r)
            && (0..sample.n).all(|j| {
                sample.head_nat[j].max(sample.body_max[j]) + pad_l[j] + pad_r[j] <= hints.widths[j] + 0.5
            });
        return HysteresisResult { prev_valid: all_fit, cost_improves: !all_fit, repaired: None };
    };

    let weights = if compact { SolveWeights::compact() } else { SolveWeights::standard() };
    let new_idx = widths_to_bp_idx(prof, new_widths);
    let new_cost = eval_cols(prof, &new_idx, &weights);

    let extra_hb = |cand_w: &[f32], cand_idx: &[usize]| -> bool {
        let (mut chb, mut nhb) = (0u32, 0u32);
        for (j, c) in prof.cols.iter().enumerate() {
            if new_widths[j] > cand_w[j] + 1.5 {
                chb += u32::from(c.bps[cand_idx[j]].hard_breaks);
                nhb += u32::from(c.bps[new_idx[j]].hard_breaks);
            }
        }
        chb > nhb
    };

    let fits_atomic = atomic_fits_prev(sample, &hints.widths, new_widths, pad_l, pad_r);
    let fits_lo = prof.cols.iter().enumerate().all(|(j, c)| hints.widths[j] + 1.0 >= c.lo);
    if fits_atomic && fits_lo {
        let prev_idx = widths_to_bp_idx(prof, &hints.widths);
        if extra_hb(&hints.widths, &prev_idx) {
            return accept;
        }
        let prev_cost = eval_cols(prof, &prev_idx, &weights);
        let churn = reflow_churn(prof, &hints.widths, &prev_idx, new_widths, &new_idx);
        return HysteresisResult {
            prev_valid: true,
            cost_improves: new_cost + churn < prev_cost * 0.80 - 3.0,
            repaired: None,
        };
    }

    // Minimal-churn repair: raise only under-width columns to their required floor, taking free
    // room up to `regime_ceil` first, then borrowing from the widest Prose/Mixed column that stays
    // `>= lo` without increasing `head_lines`.
    let n = sample.n;
    let mut rep = hints.widths.to_vec();
    let max_inner = (regime_ceil.min(rescue_max_w) - 2.0 * inset).max(0.0);
    let mut sum: f32 = rep.iter().sum();
    for j in 0..n {
        let mut need = prof.cols[j].lo;
        for r in 0..sample.eval_indices.len() {
            if matches!(sample.cell_kind(r, j), CellKind::Num | CellKind::Id | CellKind::Status) {
                let an = sample.row_nat(r, j) + pad_l[j] + pad_r[j];
                if an > rep[j] + 0.5 && new_widths[j] > rep[j] + 1.0 {
                    need = need.max(an.min(new_widths[j]));
                }
            }
        }
        if need <= rep[j] + 0.5 {
            continue;
        }
        let add = need - rep[j];
        let free = (max_inner - sum).max(0.0);
        if add <= free + 0.01 {
            rep[j] = need;
            sum += add;
            continue;
        }
        let rem = add - free;
        let donor = (0..n)
            .filter(|&k| {
                if k == j || !matches!(prof.cols[k].kind, ColKind::Prose | ColKind::Mixed) {
                    return false;
                }
                let after = rep[k] - rem;
                if after < prof.cols[k].lo {
                    return false;
                }
                let bps = &prof.cols[k].bps;
                let old_i = bps.partition_point(|bp| bp.outer <= rep[k] + 1.5).saturating_sub(1);
                let new_i = bps.partition_point(|bp| bp.outer <= after + 1.5).saturating_sub(1);
                bps[new_i].head_lines <= bps[old_i].head_lines
            })
            .max_by(|&a, &b| rep[a].total_cmp(&rep[b]));
        let Some(k) = donor else { return accept };
        rep[k] -= rem;
        rep[j] = need;
        sum += free;
    }
    if sum > max_inner + 0.5 {
        return accept;
    }
    let rep_idx = widths_to_bp_idx(prof, &rep);
    if extra_hb(&rep, &rep_idx) {
        return accept;
    }
    let rep_cost = eval_cols(prof, &rep_idx, &weights);
    let churn = reflow_churn(prof, &rep, &rep_idx, new_widths, &new_idx);
    if new_cost + churn >= rep_cost * 0.80 - 3.0 {
        HysteresisResult { prev_valid: false, cost_improves: true, repaired: Some(rep) }
    } else {
        accept
    }
}

/// Distributes slack up to `avail`: first finishes any wrapping column whose full `need <= rem`
/// (smallest `need` first, preferring `Label`/`NumList`/`Code` so near-1-line labels unwrap cleanly
/// instead of splitting slack across two still-wrapped columns), then runs `weighted_distribute`
/// across wrapping body columns and wrapped headers, and optionally scales proportionally.
#[allow(clippy::too_many_arguments)]
pub(super) fn fill_slack(
    mut ws: Vec<f32>,
    prof: &OptimalProfile,
    pad_l: &[f32],
    pad_r: &[f32],
    avail: f32,
    include_headers: bool,
    force_fill: bool,
) -> Vec<f32> {
    let n = ws.len();
    let body_hi: Vec<f32> = (0..n)
        .map(|j| ws[j].max(prof.cols[j].body_max + pad_l[j] + pad_r[j] + 2.0))
        .collect();
    let mut rem = avail - ws.iter().sum::<f32>();
    if rem > 1.0 {
        let mut order: Vec<(u8, f32, usize)> = (0..n)
            .filter_map(|j| {
                let need = body_hi[j] - ws[j];
                if need <= 1.0 {
                    return None;
                }
                let prio = match prof.cols[j].kind {
                    ColKind::Label | ColKind::NumList | ColKind::Code => 0,
                    _ => 1,
                };
                Some((prio, need, j))
            })
            .collect();
        order.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        for (_, need, j) in order {
            if need <= rem + 0.01 {
                ws[j] += need;
                rem -= need;
            }
        }
    }
    if rem > 1.0 {
        let wt: Vec<f32> = (0..n)
            .map(|j| {
                let need = (body_hi[j] - ws[j]).max(0.0);
                if need <= 1.0 {
                    return 0.0001;
                }
                let mult = match prof.cols[j].kind {
                    ColKind::Prose => 2.4,
                    ColKind::Mixed => 1.6,
                    _ => 1.0,
                };
                mult * need.sqrt()
            })
            .collect();
        ws = weighted_distribute(&ws, &body_hi, &wt, avail);
    }
    let mut got: f32 = ws.iter().sum();
    if include_headers && got < avail - 1.0 {
        let head_hi: Vec<f32> = (0..n)
            .map(|j| ws[j].max(prof.cols[j].head_full + pad_l[j] + pad_r[j] + 2.0))
            .collect();
        let wth: Vec<f32> = (0..n).map(|j| (head_hi[j] - ws[j]).max(0.0001)).collect();
        ws = weighted_distribute(&ws, &head_hi, &wth, avail);
        got = ws.iter().sum();
    }
    if force_fill && got < avail - 0.5 && got > 0.0 {
        let k = avail / got;
        for w in &mut ws {
            *w *= k;
        }
    }
    ws
}

