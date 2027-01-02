//! Optimal Markdown table layout engine ([`TableShrink::Optimal`]) and 3-regime start-anchored
//! bleed placement ([`TableBleed`]).

use rune::{Color, Direction};

use super::measure::start_at_measure;
use super::rows::Rows;
use crate::markdown::{Inline, MarkdownStyle, Renderer};

pub(super) mod classify;
pub(super) mod latch;
mod nowrap;
mod pass;
pub(super) mod profile;
#[cfg(test)]
mod outline_tests;
mod render;
#[cfg(test)]
mod resize_tests;
mod sample;
mod solve;
mod tokenize;

use latch::{Effect, Event, Regime};
use pass::{BleedPricing, PassResult};
use profile::{ProfileCfg, fast_scroll_widths};
pub(super) use render::{
    append_outline_overlays, apply_cell_box, apply_cell_text, apply_scroll_fade, cell_pads,
    compute_pads, end_first_nudge, has_sticky_fills,
};
use render::{bump_for_open_tail, geom_digest, sticky_fills};
use solve::{SolveWeights, check_prev_hysteresis, equalize_siblings, fill_slack};

pub(super) const END_BLEED_CAP: f32 = 424.0;
const STD_BLEED_MAX: f32 = 1120.0;
const RESCUE_BLEED_MAX: f32 = 1440.0;
const HUG_SNAP: f32 = 64.0;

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
    /// Skip `outer_motion` on the outer frame on the first streaming commit as a `Block::Table`.
    pub(super) snap_mount: bool,
    /// Compact digest covering `sticky_first`, `compact`, `over`, `pad_l`, and `pad_r` for row memo
    /// and windowed height-estimate invalidation.
    pub(super) digest: u64,
    /// Settled font/metrics key captured when this geometry was solved; `None` while font fallbacks
    /// are unresolved so `collect_no_wrap_ranges` measurements are never memoized on stale metrics.
    pub(super) metrics: Option<crate::MetricsKey>,
}

/// Result of [`Renderer::solve_optimal`].
pub(super) struct OptimalLayout {
    pub(super) widths: Vec<f32>,
    pub(super) over: bool,
    pub(super) nudge: f32,
    pub(super) geom: Box<OptimalGeom>,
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
fn classify_regime(card_w: f32, ideal_w: f32, pw: f32, end_wall: f32, bleed: TableBleed) -> Regime {
    if card_w <= pw + 0.5 {
        Regime::InColumn
    } else if bleed == TableBleed::EndFirst && card_w.max(ideal_w) <= end_wall + 0.5 {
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

        let cfg_pw = if center || top_level { s.prose_width.unwrap_or(text) } else { text };
        let (pw, end_cap, phys_end_wall, std_max_w, rescue_max_w, pricing) = if center {
            let pw = cfg_pw.min(text);
            let g = ((text - pw) * 0.5).max(0.0);
            let end_cap = if s.table_bleed == TableBleed::EndFirst { g.min(END_BLEED_CAP) } else { 0.0 };
            let std_w = text.min(pw.max(STD_BLEED_MAX));
            let rescue_w = text.min(std_w.max(RESCUE_BLEED_MAX));
            let pricing = match s.table_bleed {
                TableBleed::EndFirst => BleedPricing::EndFirst,
                TableBleed::Symmetric => BleedPricing::Symmetric,
            };
            (pw, end_cap, pw + g, std_w, rescue_w, pricing)
        } else {
            let pw = cfg_pw.min(text);
            let end_cap = if top_level && s.prose_width.is_some() { (text - pw).max(0.0) } else { 0.0 };
            (pw, end_cap, text, text, text, BleedPricing::EndOnly)
        };
        let end_wall = pw + end_cap;
        let track_end_first = center && s.table_bleed == TableBleed::EndFirst;
        let std_horizon = if track_end_first && !tentative && std_max_w > pw + 1.0 {
            pw.max(STD_BLEED_MAX)
        } else {
            0.0
        };

        let sample = self.measure_optimal_sample(
            &t.head, rows, data.pre_block, data.pre, data.head_maps, data.row_maps, n, open, open_first,
        );

        let latch_doc = self.doc_id.or(self.fence_doc);
        let top_block = self.current_top_block.get();
        let latch_key = latch::make_key(
            latch_doc,
            top_block,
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

        let (mut widths, mut target_card_w, raw_ideal_w, pad_l, pad_r, compact, sum_lo_card, mut snapped, used_prof) =
            if must_scroll_wide {
                // Wide-table short-circuit (30–1024+ cols): skip building 18-breakpoint profiles.
                let scroll_pad_x = (if n >= 8 { 9.0f32 } else { 10.0 }).min(base_pad_x);
                let (spl, spr) = compute_pads(n, scroll_pad_x, s.table_flush_left, &t.align, s.table_align, false);
                let ws = fast_scroll_widths(&sample, &spl, &spr);
                let sum: f32 = ws.iter().sum();
                let sum_card = sum + 2.0 * inset;
                (ws, rescue_max_w, sum_card.max(rescue_max_w), spl, spr, latched_compact, sum_card, true, None)
            } else if !latched_compact && total_nat + 2.0 * inset <= pw && !has_absurd_head && min_card_w <= pw + 0.5 {
                // Rule A fast path: fits cleanly inside `pw` unwrapped.
                let mut ws = nat;
                let mut near_col = !full && allow_hug_snap && (cfg_pw - (total_nat + 2.0 * inset) <= HUG_SNAP);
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
                    if !full && allow_hug_snap && got > 0.0 && cfg_pw - (got + 2.0 * inset) <= HUG_SNAP {
                        let k = avail / got;
                        for w in &mut ws {
                            *w *= k;
                        }
                        near_col = true;
                        snap = true;
                    }
                }
                let card_w = if snap { pw } else { (ws.iter().sum::<f32>() + 2.0 * inset).max(min_card_w) };
                (ws, card_w, card_w, base_pl, base_pr, false, total_nat + 2.0 * inset, near_col || latched_snapped, None)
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
                        pw, 0.0, pricing, pw, 0.0, inset, false,
                    );
                    if p.best_over > 1.0 && n >= 7 {
                        let c = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, 0.0, pricing, pw, 0.0, inset, false,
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
                            pw, 0.0, pricing, cap, 0.0, inset, cap > pw + 1.0,
                        );
                    }
                    if p.best_over > 1.0 && !p.compact {
                        let wall = end_wall.min(std_max_w).max(pw);
                        let c_probe = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, 0.0, pricing, pw, 0.0, inset, false,
                        );
                        let cap = (c_probe.sum_lo + 2.0 * inset).ceil().clamp(pw, wall);
                        let c = if cap > pw + 1.0 {
                            self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, pricing, cap, 0.0, inset, true,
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
                            pw, 0.0, pricing, cap, 0.0, inset, true,
                        );
                        if p.best_over > 1.0 && !p.compact {
                            let c_probe = self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, pricing, pw, 0.0, inset, false,
                            );
                            let c_cap = (c_probe.sum_lo + 2.0 * inset).ceil().clamp(pw, rescue_max_w);
                            let c = self.run_optimal_pass(
                                &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                                pw, 0.0, pricing, c_cap, 0.0, inset, true,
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
                        pw, min_card_w, pricing, rescue_max_w, std_horizon, inset, allow,
                    )
                } else {
                    let allow_std = std_max_w > pw + 1.0;
                    let eff_std = std_max_w.max(min_card_w);
                    let mut p = self.run_optimal_pass(
                        &t.head, rows, &t.align, &sample, base_pad_x, base_cfg, &std_w,
                        pw, min_card_w, pricing, eff_std, std_horizon, inset, allow_std || min_card_w > pw + 0.5,
                    );
                    let std_ideal_w = p.ideal_w;
                    // Tier 2b: Ultrawide rescue.
                    if (p.best_over > 1.0 || (n >= 6 && p.best_max_row >= 8)) && rescue_max_w > eff_std + 8.0 {
                        let mut wider = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, base_pad_x, base_cfg, &std_w,
                            pw, min_card_w, pricing, rescue_max_w, 0.0, inset, true,
                        );
                        if wider.best_over < p.best_over - 4.0
                            || (p.best_over <= 1.0 && wider.best_lines + 6 <= p.best_lines)
                        {
                            wider.ideal_w = std_ideal_w.max(wider.ideal_w);
                            p = wider;
                        }
                    }
                    // Tier 3: Compact-before-scroll.
                    if p.best_over > 1.0 || (n >= 7 && p.best_max_row >= 6) {
                        let mut c = self.run_optimal_pass(
                            &t.head, rows, &t.align, &sample, compact_pad_x, compact_cfg, &cmp_w,
                            pw, min_card_w, pricing, rescue_max_w, 0.0, inset, allow_std || p.sum_lo + 2.0 * inset > pw,
                        );
                        if c.best_over <= 1.0 && (p.best_over > 1.0 || c.best_lines + 3 < p.best_lines) {
                            c.ideal_w = std_ideal_w.max(c.ideal_w);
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
                    let sp_sum_lo: f32 = sp.cols.iter().map(|c| c.lo).sum();
                    picked = PassResult {
                        sum_lo: sp_sum_lo,
                        prof: sp,
                        pad_l: spl,
                        pad_r: spr,
                        compact: picked.compact,
                        best_w: rescue_max_w,
                        best_cols: scroll_cols,
                        best_over: (scroll_sum - (rescue_max_w - 2.0 * inset).max(0.0)).max(1.0),
                        best_lines: picked.best_lines,
                        best_max_row: picked.best_max_row,
                        ideal_w: picked.ideal_w.max(sp_sum_lo + 2.0 * inset).max(rescue_max_w),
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
                    let near_col = !full && allow_hug_snap && (cfg_pw - (sum_best + 2.0 * inset) <= HUG_SNAP);
                    if full || any_body_wrap || near_col || (self.streaming && latched_snapped) {
                        let avail = (pw - 2.0 * inset).max(0.0);
                        ws = fill_slack(ws, &picked.prof, &picked.pad_l, &picked.pad_r, avail, true, false);
                        equalize_siblings(&mut ws, &sample.col_kinds, avail);
                        let got: f32 = ws.iter().sum();
                        if got < avail - 1.0 {
                            if full || (allow_hug_snap && cfg_pw - (got + 2.0 * inset) <= HUG_SNAP) || (self.streaming && latched_snapped) {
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
                        if !full && allow_hug_snap && got > 0.0 && cfg_pw - (got + 2.0 * inset) <= HUG_SNAP {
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
                    let ceil = if tentative {
                        regime_ceiling(cw, pw, end_wall, std_max_w, rescue_max_w, s.table_bleed)
                    } else {
                        std_max_w.max(cw).min(rescue_max_w)
                    };
                    equalize_siblings(&mut ws, &sample.col_kinds, (ceil - 2.0 * inset).max(0.0));
                    cw.max(ws.iter().sum::<f32>() + 2.0 * inset).min(ceil)
                };

                // Strictly monotonic `card_w` while streaming completed rows.
                if picked.best_over <= 1.0 && min_card_w > 0.0 && ws.iter().sum::<f32>() + 2.0 * inset < min_card_w - 0.5 {
                    let avail = (min_card_w - 2.0 * inset).max(0.0);
                    ws = fill_slack(ws, &picked.prof, &picked.pad_l, &picked.pad_r, avail, true, true);
                    card_w = card_w.max(min_card_w);
                }

                (ws, card_w, picked.ideal_w, picked.pad_l, picked.pad_r, picked.compact, picked.sum_lo + 2.0 * inset, did_snap, Some(picked.prof))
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

        let ideal_w = raw_ideal_w.max(target_card_w);
        let proposed_regime = classify_regime(target_card_w, ideal_w, pw, end_wall, s.table_bleed);
        let mut regime = proposed_regime;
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
                    latch_doc,
                    top_block,
                    track_end_first,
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
                    latch_doc,
                    top_block,
                    track_end_first,
                    Event::SettleFrame {
                        proposed_regime,
                        proposed_compact: compact,
                        card_w: target_card_w,
                        ideal_w,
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
                snap_mount,
                digest,
                metrics: crate::metrics_key(),
            }),
        }
    }
}