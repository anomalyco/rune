//! Optimal Markdown table layout engine ([`TableShrink::Optimal`]) and 3-regime start-anchored
//! bleed placement ([`TableBleed`]).

use std::rc::Rc;

use rune::{Align, Color, Direction};

use super::measure::start_at_measure;
use super::rows::Rows;
use crate::markdown::{Inline, MarkdownStyle, Renderer};

pub(super) mod classify;
pub(super) mod latch;
mod nowrap;
pub(super) mod profile;
mod render;
mod sample;
mod solve;
mod tokenize;

use classify::ColKind;
use latch::{Effect, Event, Regime};
use profile::{MeasuredSample, OptimalProfile, ProfileCfg, fast_scroll_widths};
pub(super) use render::{
    apply_cell_box, apply_cell_text, apply_scroll_fade, cell_pads, compute_pads, end_first_nudge,
};
use render::{bump_for_open_tail, geom_digest, sticky_fills};
use solve::{SolveWeights, check_prev_hysteresis, equalize_siblings, fill_slack, solve_at_width};

pub(super) const END_BLEED_CAP: f32 = 424.0;
const STD_BLEED_MAX: f32 = 1120.0;
const RESCUE_BLEED_MAX: f32 = 1440.0;
const HUG_SNAP: f32 = 64.0;
const DEADZONE_END: f32 = 40.0;
const DEADZONE_START: f32 = 48.0;
const MIN_START_OVERSHOOT: f32 = 32.0;

/// How a top-level Markdown table wider than [`MarkdownStyle::prose_width`] expands into the
/// surrounding gutters under [`MarkdownStyle::prose_center`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TableBleed {
    /// Expands evenly into both gutters once wider than the prose measure (the default).
    #[default]
    Symmetric,
    /// Keeps the inline-start edge anchored to the prose measure while expanding into the
    /// inline-end gutter (up to `min(gutter, 424)` points), then centres symmetrically as a wide
    /// plate once the table must break past that wall.
    EndFirst,
}

impl MarkdownStyle {
    /// How a top-level table wider than [`Self::prose_width`] bleeds into the surrounding gutters
    /// under [`Self::prose_center`] ([`TableBleed::Symmetric`] by default).
    pub fn table_bleed(mut self, bleed: TableBleed) -> Self {
        self.table_bleed = bleed;
        self.invalidate_digest();
        self
    }
}

/// Per-table rendering metadata attached to [`super::measure::Geometry`] when
/// [`super::TableShrink::Optimal`] runs.
#[derive(Clone, Debug)]
pub(super) struct OptimalGeom {
    pub(super) pad_l: Box<[f32]>,
    pub(super) pad_r: Box<[f32]>,
    /// Outer viewport width cap (may be narrower than `sum(widths) + 2 * inset` when scrolling).
    pub(super) card_w: f32,
    pub(super) sticky_first: bool,
    pub(super) sticky_head_fill: Color,
    pub(super) sticky_body_fill: Color,
    /// Keep `COL_SPRING` active on the single `Streaming -> Settled` commit when geometry changed.
    pub(super) settle_motion: bool,
    /// Skip `outer_motion` on the outer frame on the first streaming commit as a `Block::Table`.
    pub(super) snap_mount: bool,
    /// Compact digest covering `sticky_first`, `compact`, `over`, `pad_l`, and `pad_r` for row memo
    /// and windowed height-estimate invalidation.
    pub(super) digest: u64,
}

/// Result of [`Renderer::solve_optimal`].
pub(super) struct OptimalLayout {
    pub(super) widths: Vec<f32>,
    pub(super) over: bool,
    pub(super) nudge: f32,
    pub(super) geom: Box<OptimalGeom>,
}

struct PassResult {
    prof: Rc<OptimalProfile>,
    pad_l: Box<[f32]>,
    pad_r: Box<[f32]>,
    compact: bool,
    best_w: f32,
    best_cols: Vec<f32>,
    best_over: f32,
    best_lines: u32,
    best_max_row: u8,
    sum_lo: f32,
}

/// Pure content hash of a table's header cells, invariant across `streaming`, `code_link`,
/// `inline_text`, `pre` presence, and font-metric epochs so `latch_key` stays stable on settle.
fn head_content_hash(head: &[Inline]) -> (u64, u64) {
    use std::hash::Hash;
    let mut h = crate::markdown::memo::PairHasher::new();
    head.len().hash(&mut h);
    for c in head {
        c.text.hash(&mut h);
    }
    h.finish128()
}

#[inline]
fn classify_regime(card_w: f32, pw: f32, end_wall: f32, bleed: TableBleed) -> Regime {
    if card_w <= pw + 0.5 {
        Regime::InColumn
    } else if bleed == TableBleed::EndFirst && card_w <= end_wall + 0.5 {
        Regime::BleedEnd
    } else {
        Regime::Centered
    }
}

#[inline]
fn regime_ceiling(card_w: f32, pw: f32, end_wall: f32, std_max_w: f32, rescue_max_w: f32, bleed: TableBleed) -> f32 {
    if card_w <= pw + 0.5 {
        pw
    } else if bleed == TableBleed::EndFirst && card_w <= end_wall + 0.5 {
        end_wall.min(std_max_w.max(card_w))
    } else {
        std_max_w.max(card_w).min(rescue_max_w)
    }
}

impl Renderer<'_> {
    #[allow(clippy::too_many_arguments)]
    fn run_optimal_pass(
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
        end_cap: f32,
        local_max_w: f32,
        inset: f32,
        allow_bleed: bool,
    ) -> PassResult {
        let n = sample.n;
        let (pad_l, pad_r) = compute_pads(n, pad_x, self.s.table_flush_left, align, self.s.table_align, cfg.compact);
        let prof = self.build_optimal_profile(head_cells, rows, sample, &pad_l, &pad_r, cfg);
        let sum_lo: f32 = prof.cols.iter().map(|c| c.lo).sum();
        let sum_hi: f32 = prof.cols.iter().map(|c| c.hi).sum();
        let end_wall = local_max_w.min(pw + end_cap);
        let floor_w = pw.max(min_card_w.min(local_max_w));

        let mut cands = Vec::new();
        if sum_lo + 2.0 * inset >= local_max_w - 1.5 {
            // Even minimum column widths cannot fit below `local_max_w`; on narrow panes inside
            // `DEADZONE_END`, also keep `floor_w` so `scroll_pen` vs micro-bleed compares cleanly.
            if floor_w < local_max_w - 1.0
                && local_max_w < pw + DEADZONE_END
                && sum_lo + 2.0 * inset <= local_max_w + 0.5
            {
                cands.push(floor_w);
            }
            cands.push(local_max_w);
        } else {
            cands.push(floor_w);
            if allow_bleed && local_max_w > floor_w + 1.0 && sum_hi + 2.0 * inset > floor_w {
                let mut push_cand = |w: f32| {
                    let r = w.round().min(local_max_w);
                    if r >= floor_w - 0.5 && cands.last().is_none_or(|&prev| (r - prev).abs() > 1.0) {
                        cands.push(r);
                    }
                };
                let mut w = pw + DEADZONE_END;
                while w < end_wall - 8.0 {
                    push_cand(w);
                    w += 44.0;
                }
                if end_wall >= pw + DEADZONE_END {
                    push_cand(end_wall);
                }
                if local_max_w >= end_wall + DEADZONE_START {
                    let mut w = end_wall + DEADZONE_START;
                    while w < local_max_w - 8.0 {
                        push_cand(w);
                        w += 44.0;
                    }
                    push_cand(local_max_w);
                } else if local_max_w > end_wall + 8.0 && sum_lo + 2.0 * inset > end_wall {
                    push_cand(local_max_w);
                }
            }
        }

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

        let mut best_cost = f32::INFINITY;
        let mut best_w = floor_w;
        let mut best_cols: Vec<f32> = prof.cols.iter().map(|c| c.lo).collect();
        let mut best_over = (sum_lo - (floor_w - 2.0 * inset).max(0.0)).max(0.0);
        let mut best_lines = 0u32;
        let mut best_max_row = 1u8;

        for (ci, &cand_w) in cands.iter().enumerate() {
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
            let breaks_start = bleed_px > end_cap + 0.5;
            let b_end = if breaks_start { bleed_px * 0.5 } else { bleed_px };
            let b_start = if breaks_start { bleed_px * 0.5 } else { 0.0 };
            if ci > 0 && overflow == 0.0 {
                if !breaks_start && b_end > 0.0 && b_end < DEADZONE_END && sum_lo + 2.0 * inset <= pw {
                    continue;
                }
                if breaks_start && (bleed_px - end_cap) < MIN_START_OVERSHOOT && sum_lo + 2.0 * inset <= end_wall {
                    continue;
                }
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

            let end_pen = if b_end > 0.0 { 6.0 + (b_end / 100.0) * 0.45 } else { 0.0 };
            let start_pen = if b_start > 0.0 { 9.5 + (b_start / 100.0) * 1.15 } else { 0.0 };
            let bleed_pen = (end_pen + start_pen) * spine_mult * row_factor;
            let scroll_pen = if overflow > 0.0 { 22.0 + overflow / 16.0 } else { 0.0 };
            let total = res.col_cost + weights.w_bleed * bleed_pen + weights.w_scroll * scroll_pen;
            if total < best_cost {
                best_cost = total;
                best_w = eff_w;
                best_cols = prof.cols.iter().enumerate().map(|(j, c)| c.bps[res.idx[j]].outer).collect();
                best_over = overflow;
                best_lines = b_lines;
                best_max_row = max_r;
            }
        }

        PassResult {
            prof,
            pad_l,
            pad_r,
            compact: cfg.compact,
            best_w,
            best_cols,
            best_over,
            best_lines,
            best_max_row,
            sum_lo,
        }
    }

    /// Runs the full 4-tier optimal table layout solver and streaming/resize latch.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn solve_optimal(
        &self,
        data: Rows<'_>,
        n: usize,
        text: f32,
        inset: f32,
        top_level: bool,
        center: bool,
        dir: Option<Direction>,
    ) -> OptimalLayout {
        let s = self.s;
        let t = data.t;
        let open = self.streaming && t.open;
        let hold_tail = open && t.rows.len() > 1;
        let open_first = open && t.rows.len() == 1;
        let rows = if hold_tail { &t.rows[..t.rows.len() - 1] } else { t.rows.as_slice() };
        let tentative = self.streaming && (rows.is_empty() || open_first);

        let (pw, end_cap, phys_end_wall, std_max_w, rescue_max_w) = if center {
            let pw = s.prose_width.unwrap_or(text).min(text);
            let g = ((text - pw) * 0.5).max(0.0);
            let end_cap = if s.table_bleed == TableBleed::EndFirst { g.min(END_BLEED_CAP) } else { 0.0 };
            let std_w = text.min(pw.max(STD_BLEED_MAX));
            let rescue_w = text.min(std_w.max(RESCUE_BLEED_MAX));
            (pw, end_cap, pw + g, std_w, rescue_w)
        } else {
            let pw = s.prose_width.filter(|_| top_level).map_or(text, |p| p.min(text));
            let end_cap = if top_level && s.prose_width.is_some() { (text - pw).max(0.0) } else { 0.0 };
            (pw, end_cap, text, text, text)
        };
        let end_wall = pw + end_cap;

        let sample = self.measure_optimal_sample(
            &t.head, rows, data.pre_block, data.pre, data.head_maps, data.row_maps, n, open, open_first,
        );

        let latch_key = latch::make_key(
            self.doc_id.or(self.fence_doc),
            self.current_top_block.get(),
            self.block_tables.get(),
            top_level,
            self.active_table_filter_hash(),
            head_content_hash(&t.head),
            s.table_bleed,
            n,
        );
        let hints = if self.streaming && !tentative {
            latch_key.and_then(|k| latch::peek_streaming_hints(k, text, pw))
        } else {
            None
        };
        let latched_compact = hints.as_ref().is_some_and(|h| h.compact);
        let latched_snapped = hints.as_ref().is_some_and(|h| h.snapped_col);
        let min_card_w = hints.as_ref().map_or(0.0, |h| h.card_w.min(rescue_max_w));
        let allow_hug_snap = !tentative || latched_snapped;

        let base_pad_x = s.table_pad[0];
        let compact_pad_x = (if n >= 8 { 8.0f32 } else { 9.0 }).min(base_pad_x);
        let (base_pl, base_pr) = compute_pads(n, base_pad_x, s.table_flush_left, &t.align, s.table_align, false);
        let nat: Vec<f32> = (0..n)
            .map(|j| sample.head_nat[j].max(sample.body_max[j]) + base_pl[j] + base_pr[j])
            .collect();
        let total_nat: f32 = nat.iter().sum();
        let has_absurd_head = (0..n).any(|j| {
            let h = sample.head_nat[j];
            h > 220.0 && h > sample.body_max[j].max(20.0) * 2.5
        });
        let full = s.table_full_width;
        let must_scroll_wide = n as f32 * (22.0 + 2.0 * compact_pad_x) + 2.0 * inset > rescue_max_w;

        let (mut widths, mut target_card_w, pad_l, pad_r, compact, sum_lo_card, mut snapped, used_prof) =
            if must_scroll_wide {
                // Wide-table short-circuit (30–1024+ cols): skip building 18-breakpoint profiles.
                let scroll_pad_x = (if n >= 8 { 9.0f32 } else { 10.0 }).min(base_pad_x);
                let (spl, spr) = compute_pads(n, scroll_pad_x, s.table_flush_left, &t.align, s.table_align, false);
                let ws = fast_scroll_widths(&sample, &spl, &spr);
                let sum: f32 = ws.iter().sum();
                (ws, rescue_max_w, spl, spr, latched_compact, sum + 2.0 * inset, true, None)
            } else if !latched_compact && total_nat + 2.0 * inset <= pw && !has_absurd_head && min_card_w <= pw + 0.5 {
                // Rule A fast path: fits cleanly inside `pw` unwrapped.
                let mut ws = nat;
                let mut near_col = !full && allow_hug_snap && (pw - (total_nat + 2.0 * inset) <= HUG_SNAP);
                let mut snap = full || near_col || (self.streaming && latched_snapped);
                let target = if snap { pw } else { (total_nat + 2.0 * inset).max(min_card_w) };
                if target > total_nat + 2.0 * inset + 0.5 {
                    let avail = (target - 2.0 * inset).max(0.0);
                    equalize_siblings(&mut ws, &sample.col_kinds, avail);
                    let got: f32 = ws.iter().sum();
                    if got > 0.0 && got < avail - 0.5 {
                        let k = avail / got;
                        for w in &mut ws {
                            *w *= k;
                        }
                    }
                } else {
                    let avail = (pw - 2.0 * inset).max(0.0);
                    equalize_siblings(&mut ws, &sample.col_kinds, avail);
                    let got: f32 = ws.iter().sum();
                    if !full && allow_hug_snap && got > 0.0 && pw - (got + 2.0 * inset) <= HUG_SNAP {
                        let k = avail / got;
                        for w in &mut ws {
                            *w *= k;
                        }
                        near_col = true;
                        snap = true;
                    }
                }
                let card_w = if snap { pw } else { (ws.iter().sum::<f32>() + 2.0 * inset).max(min_card_w) };
                (ws, card_w, base_pl, base_pr, false, total_nat + 2.0 * inset, near_col || latched_snapped, None)
            } else {
                let base_cfg = ProfileCfg {
                    prose_min: 170.0,
                    prose_max: 520.0,
                    code_max: 360.0,
                    token_cap: 190.0,
                    compact: false,
                };
                let compact_cfg = ProfileCfg {
                    prose_min: 132.0,
                    prose_max: 520.0,
                    code_max: 420.0,
                    token_cap: 145.0,
                    compact: true,
                };
                let std_w = SolveWeights::standard();
                let cmp_w = SolveWeights::compact();

                let mut picked = if tentative {
                    // Header-only & `open_first`: NO voluntary bleed. Try `pw` (and `compact` at
                    // `pw` for `n >= 7` or overflow), then bleed only as far as `sum(lo)` forces.
                    let mut p = self.run_optimal_pass(
                        &t.head, rows, &t.align, &sample, base_pad_x, base_cfg, &std_w,
                        pw, 0.0, end_cap, pw, inset, false,
                    );
                    if p.best_over > 1.0 && n >= 7 {
                        let c = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, 0.0, end_cap, pw, inset, false,
                        );
                        if c.best_over <= 1.0 || c.sum_lo < p.sum_lo {
                            p = c;
                        }
                    }
                    if p.best_over > 1.0 && end_wall > pw + 1.0 {
                        let (px, cfg, wt) = if p.compact { (compact_pad_x, compact_cfg, &cmp_w) } else { (base_pad_x, base_cfg, &std_w) };
                        let wall = end_wall.min(std_max_w).max(pw);
                        let cap = (p.sum_lo + 2.0 * inset).ceil().clamp(pw, wall);
                        p = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, px, cfg, wt,
                            pw, 0.0, end_cap, cap, inset, cap > pw + 1.0,
                        );
                    }
                    if p.best_over > 1.0 && !p.compact {
                        let wall = end_wall.min(std_max_w).max(pw);
                        let c_probe = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, 0.0, end_cap, pw, inset, false,
                        );
                        let cap = (c_probe.sum_lo + 2.0 * inset).ceil().clamp(pw, wall);
                        let c = if cap > pw + 1.0 {
                            self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, end_cap, cap, inset, true,
                            )
                        } else {
                            c_probe
                        };
                        if c.best_over <= 1.0 {
                            p = c;
                        }
                    }
                    if p.best_over > 1.0 && rescue_max_w > end_wall.max(pw) + 1.0 {
                        let (px, cfg, wt) = if p.compact { (compact_pad_x, compact_cfg, &cmp_w) } else { (base_pad_x, base_cfg, &std_w) };
                        let cap = (p.sum_lo + 2.0 * inset).ceil().clamp(pw, rescue_max_w);
                        p = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, px, cfg, wt,
                            pw, 0.0, end_cap, cap, inset, true,
                        );
                        if p.best_over > 1.0 && !p.compact {
                            let c_probe = self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, end_cap, pw, inset, false,
                            );
                            let c_cap = (c_probe.sum_lo + 2.0 * inset).ceil().clamp(pw, rescue_max_w);
                            let c = self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, end_cap, c_cap, inset, true,
                            );
                            if c.best_over <= 1.0 {
                                p = c;
                            }
                        }
                    }
                    p
                } else if latched_compact {
                    let allow = rescue_max_w > pw + 1.0;
                    self.run_optimal_pass(
                        &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                        pw, min_card_w, end_cap, rescue_max_w, inset, allow,
                    )
                } else {
                    let allow_std = std_max_w > pw + 1.0;
                    let eff_std = std_max_w.max(min_card_w);
                    let mut p = self.run_optimal_pass(
                        &t.head, rows, &t.align, &sample, base_pad_x, base_cfg, &std_w,
                        pw, min_card_w, end_cap, eff_std, inset, allow_std || min_card_w > pw + 0.5,
                    );
                    // Tier 2b: Ultrawide rescue.
                    if (p.best_over > 1.0 || (n >= 6 && p.best_max_row >= 8)) && rescue_max_w > eff_std + 8.0 {
                        let wider = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, base_pad_x, base_cfg, &std_w,
                            pw, min_card_w, end_cap, rescue_max_w, inset, true,
                        );
                        if wider.best_over < p.best_over - 4.0
                            || (p.best_over <= 1.0 && wider.best_lines + 6 <= p.best_lines)
                        {
                            p = wider;
                        }
                    }
                    // Tier 3: Compact-before-scroll.
                    if p.best_over > 1.0 || (n >= 7 && p.best_max_row >= 6) {
                        let c = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, min_card_w, end_cap, rescue_max_w, inset, allow_std || p.sum_lo + 2.0 * inset > pw,
                        );
                        if c.best_over <= 1.0 && (p.best_over > 1.0 || c.best_lines + 3 < p.best_lines) {
                            p = c;
                        }
                    }
                    p
                };

                // Tier 4: Comfortable horizontal scroll (never crush off-screen columns into voids).
                if picked.best_over > 1.0 {
                    let scroll_pad_x = (if n >= 8 { 9.0f32 } else { 10.0 }).min(base_pad_x);
                    let scroll_cfg = ProfileCfg {
                        prose_min: 170.0,
                        prose_max: 520.0,
                        code_max: 360.0,
                        token_cap: 180.0,
                        compact: false,
                    };
                    let (spl, spr) =
                        compute_pads(n, scroll_pad_x, s.table_flush_left, &t.align, s.table_align, false);
                    let sp = self.build_optimal_profile(&t.head, rows, &sample, &spl, &spr, scroll_cfg);
                    let scroll_cols: Vec<f32> = sp.cols.iter().map(|c| c.scroll_w).collect();
                    let scroll_sum: f32 = scroll_cols.iter().sum();
                    picked = PassResult {
                        sum_lo: sp.cols.iter().map(|c| c.lo).sum(),
                        prof: sp,
                        pad_l: spl,
                        pad_r: spr,
                        compact: picked.compact,
                        best_w: rescue_max_w,
                        best_cols: scroll_cols,
                        best_over: (scroll_sum - (rescue_max_w - 2.0 * inset).max(0.0)).max(1.0),
                        best_lines: picked.best_lines,
                        best_max_row: picked.best_max_row,
                    };
                }

                let mut ws = picked.best_cols;
                let sum_best: f32 = ws.iter().sum();
                let any_body_wrap = (0..n).any(|j| {
                    let pad = picked.pad_l[j] + picked.pad_r[j];
                    picked.prof.cols[j].body_max > ws[j] - pad + 1.0
                });
                let mut did_snap = latched_snapped;
                let mut card_w = if picked.best_over > 1.0 {
                    rescue_max_w
                } else if sum_best + 2.0 * inset <= pw && min_card_w <= pw + 0.5 {
                    let near_col = !full && allow_hug_snap && (pw - (sum_best + 2.0 * inset) <= HUG_SNAP);
                    if full || any_body_wrap || near_col || (self.streaming && latched_snapped) {
                        let avail = (pw - 2.0 * inset).max(0.0);
                        ws = fill_slack(ws, &picked.prof, &picked.pad_l, &picked.pad_r, avail, true, false);
                        equalize_siblings(&mut ws, &sample.col_kinds, avail);
                        let got: f32 = ws.iter().sum();
                        if got < avail - 1.0 {
                            if full || (allow_hug_snap && pw - (got + 2.0 * inset) <= HUG_SNAP) || (self.streaming && latched_snapped) {
                                let k = avail / got.max(1.0);
                                for w in &mut ws {
                                    *w *= k;
                                }
                                did_snap = true;
                                pw
                            } else {
                                got + 2.0 * inset
                            }
                        } else {
                            if near_col {
                                did_snap = true;
                            }
                            pw
                        }
                    } else {
                        let avail = (pw - 2.0 * inset).max(0.0);
                        equalize_siblings(&mut ws, &sample.col_kinds, avail);
                        let got: f32 = ws.iter().sum();
                        if !full && allow_hug_snap && got > 0.0 && pw - (got + 2.0 * inset) <= HUG_SNAP {
                            let k = avail / got;
                            for w in &mut ws {
                                *w *= k;
                            }
                            did_snap = true;
                            pw
                        } else {
                            got + 2.0 * inset
                        }
                    }
                } else {
                    let cap = std_max_w.max(rescue_max_w.min(picked.best_w.max(min_card_w)));
                    let cw = cap.min(pw.max(picked.best_w.max(min_card_w)));
                    let avail = (cw - 2.0 * inset).max(0.0);
                    if sum_best < avail - 1.0 && any_body_wrap {
                        ws = fill_slack(ws, &picked.prof, &picked.pad_l, &picked.pad_r, avail, false, false);
                    }
                    let ceil = regime_ceiling(cw, pw, end_wall, std_max_w, rescue_max_w, s.table_bleed);
                    equalize_siblings(&mut ws, &sample.col_kinds, (ceil - 2.0 * inset).max(0.0));
                    cw.max(ws.iter().sum::<f32>() + 2.0 * inset).min(ceil)
                };

                // Strictly monotonic `card_w` while streaming completed rows.
                if picked.best_over <= 1.0 && min_card_w > 0.0 && ws.iter().sum::<f32>() + 2.0 * inset < min_card_w - 0.5 {
                    let avail = (min_card_w - 2.0 * inset).max(0.0);
                    ws = fill_slack(ws, &picked.prof, &picked.pad_l, &picked.pad_r, avail, true, true);
                    card_w = card_w.max(min_card_w);
                }

                (ws, card_w, picked.pad_l, picked.pad_r, picked.compact, picked.sum_lo + 2.0 * inset, did_snap, Some(picked.prof))
            };

        let content_w: f32 = widths.iter().sum();
        let mut avail = (target_card_w - 2.0 * inset).max(0.0);
        let mut over = content_w > avail + 0.5;
        if !over {
            target_card_w = if full {
                pw.min(target_card_w).max(content_w + 2.0 * inset)
            } else {
                target_card_w.min(content_w + 2.0 * inset).max(min_card_w)
            };
        }
        if !tentative && target_card_w >= pw - 0.5 {
            snapped = true;
        }

        let proposed_regime = classify_regime(target_card_w, pw, end_wall, s.table_bleed);
        let mut regime = proposed_regime;
        let mut settle_motion = false;
        let mut snap_mount = false;

        if let Some(key) = latch_key {
            let effects = if self.streaming {
                let ceil = regime_ceiling(target_card_w, pw, end_wall, std_max_w, rescue_max_w, s.table_bleed);
                let (prev_valid, cost_improves) = match hints.as_ref() {
                    Some(h) => {
                        let hr = check_prev_hysteresis(
                            h, &sample, used_prof.as_deref(), &widths, &pad_l, &pad_r,
                            compact, inset, ceil, rescue_max_w, proposed_regime,
                        );
                        if let Some(rep) = hr.repaired {
                            let sum: f32 = rep.iter().sum();
                            widths = rep;
                            target_card_w = (sum + 2.0 * inset).max(h.card_w).min(ceil);
                            avail = (target_card_w - 2.0 * inset).max(0.0);
                            over = sum > avail + 0.5;
                        }
                        (hr.prev_valid, hr.cost_improves)
                    }
                    None => (false, true),
                };
                latch::apply_event(
                    key,
                    Event::StreamFrame {
                        proposed_regime,
                        proposed_compact: compact,
                        proposed_snapped: snapped,
                        proposed_widths: &widths,
                        proposed_card_w: target_card_w,
                        proposed_over: over,
                        row_count: rows.len(),
                        open_first,
                        text_w: text,
                        pw,
                        end_wall,
                        phys_end_wall,
                        sum_lo_card,
                        prev_valid,
                        cost_improves,
                    },
                )
            } else {
                latch::apply_event(
                    key,
                    Event::SettleFrame {
                        proposed_regime,
                        proposed_compact: compact,
                        proposed_widths: &widths,
                        card_w: target_card_w,
                        text_w: text,
                        pw,
                        end_wall,
                        phys_end_wall,
                    },
                )
            };
            for eff in effects {
                match eff {
                    Effect::UseRegime(r) => regime = r,
                    Effect::KeepWidths => {
                        if let Some(h) = &hints
                            && h.widths.len() == widths.len()
                        {
                            widths.copy_from_slice(&h.widths);
                            target_card_w = h.card_w;
                            avail = (target_card_w - 2.0 * inset).max(0.0);
                            over = widths.iter().sum::<f32>() > avail + 0.5;
                        }
                    }
                    Effect::GlideSettle => settle_motion = self.streaming_motion,
                    Effect::SnapMount => snap_mount = true,
                }
            }
        }

        // Zero-shaping guard for the live `hold_tail` row (runs AFTER `Effect::KeepWidths` so
        // hysteresis never overwrites a bump for an already-finished word in the open tail row).
        if hold_tail && !over && let Some(tail_row) = t.rows.last() && !tail_row.is_empty() {
            let ceil = regime_ceiling(target_card_w, pw, end_wall, std_max_w, rescue_max_w, s.table_bleed);
            if bump_for_open_tail(
                tail_row, &mut widths, &pad_l, &pad_r, &sample.col_kinds, used_prof.as_deref(),
                self.body_font(), s.inline_code_pad, inset, ceil, 190.0,
            ) {
                let sum: f32 = widths.iter().sum();
                target_card_w = target_card_w.max(sum + 2.0 * inset).min(ceil);
                avail = (target_card_w - 2.0 * inset).max(0.0);
                over = sum > avail + 0.5;
            }
        }

        let (sticky_first, sticky_head_fill, sticky_body_fill) =
            if over && n >= 2 && widths[0] <= avail * 0.45
                && let Some((hf, bf)) = sticky_fills(s)
            {
                (true, hf, bf)
            } else {
                (false, Color::TRANSPARENT, Color::TRANSPARENT)
            };

        let nudge = if center {
            let hang = if s.table_hang_text { inset + pad_l.first().copied().unwrap_or(0.0) } else { 0.0 };
            let off = match s.table_bleed {
                TableBleed::Symmetric => start_at_measure(text, pw, target_card_w, hang),
                TableBleed::EndFirst => end_first_nudge(text, pw, target_card_w, hang, Some(regime)),
            };
            if dir == Some(Direction::Rtl) { -off } else { off }
        } else {
            0.0
        };

        let digest = geom_digest(sticky_first, compact, over, &pad_l, &pad_r);
        OptimalLayout {
            widths,
            over,
            nudge,
            geom: Box::new(OptimalGeom {
                pad_l,
                pad_r,
                card_w: target_card_w,
                sticky_first,
                sticky_head_fill,
                sticky_body_fill,
                settle_motion,
                snap_mount,
                digest,
            }),
        }
    }
}