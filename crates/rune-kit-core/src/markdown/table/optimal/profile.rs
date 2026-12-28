//! Batched single-shaper measurement, unbiased quantile sampling, calibrated token wrapping,
//! and cached discrete breakpoint profiles for [`super::super::TableShrink::Optimal`].

use std::cell::RefCell;
use std::hash::Hash;
use std::mem::size_of;
use std::rc::Rc;

use super::classify::{
    CellKind, ColKind, classify_cell, classify_column, has_code_span, is_na_cell,
    is_single_code_inline,
};
use crate::budget::Budget;
use crate::markdown::cache::MARKDOWN_GAUGE;
use crate::markdown::memo::{self, PairHasher};
use crate::markdown::parser::SpanMap;
use crate::markdown::table::measure::{
    RowReq, RowWidths, SAMPLE_ROW_THRESHOLD, table_caches_slot,
};
use super::tokenize::{CellFonts, calibrate_tokens, min_width_for_lines, push_cell_breakpoints, tokenize_inline, wrap_lines_count};
use crate::markdown::{Inline, InlineBlockKind, Renderer};
pub(super) use super::tokenize::code_font_for;

const PROFILE_BYTES: usize = 512 << 10;
const SAMPLE_BYTES: usize = 256 << 10;
const UNIFORM_SAMPLE_ROWS: usize = 32;
const MAX_BPS: usize = 18;

#[derive(Clone, Copy, Debug)]
pub(super) struct ProfileCfg {
    pub(super) prose_min: f32,
    pub(super) prose_max: f32,
    pub(super) code_max: f32,
    pub(super) token_cap: f32,
    pub(super) compact: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Tok {
    pub(super) w: f32,
    pub(super) sp: f32,
    pub(super) seg: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WrapRes {
    pub(super) lines: u16,
    pub(super) hard_breaks: u16,
    pub(super) orphans: u16,
    pub(super) ragged2: u16,
    pub(super) word_count: u16,
}

pub(super) struct BpData {
    pub(super) outer: f32,
    pub(super) head_lines: u16,
    pub(super) hard_breaks: u16,
    pub(super) rl: Box<[u8]>,
    /// `(row_idx, penalty_saved)` for `Label` / `NumList` cells wrapping `1 -> 2` lines when
    /// another column in the same row is already `>= 3` lines tall.
    pub(super) shadow_save: Box<[(u16, f32)]>,
    pub(super) cell_pen: f32,
    pub(super) dead_pen: f32,
}

pub(super) struct ColProfile {
    pub(super) kind: ColKind,
    pub(super) body_max: f32,
    pub(super) head_full: f32,
    pub(super) lo: f32,
    pub(super) hi: f32,
    pub(super) scroll_w: f32,
    pub(super) bps: Box<[BpData]>,
}

pub(super) struct OptimalProfile {
    pub(super) n: usize,
    pub(super) row_count: usize,
    pub(super) cols: Box<[ColProfile]>,
}

struct ProfileCache {
    entries: Budget<(u64, u64), Rc<OptimalProfile>>,
    samples: Budget<(u64, u64), Rc<MeasuredSample>>,
}

impl ProfileCache {
    fn new() -> Self {
        Self {
            entries: Budget::per_runtime_with_gauge(PROFILE_BYTES, &MARKDOWN_GAUGE),
            samples: Budget::per_runtime_with_gauge(SAMPLE_BYTES, &MARKDOWN_GAUGE),
        }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.entries.rest_at(commit_gen);
        self.samples.rest_at(commit_gen);
    }

    fn trim_unused(&mut self, commit_gen: u64) {
        self.entries.trim_unused_at(commit_gen);
        self.samples.trim_unused_at(commit_gen);
    }
}

fn profile_slot() -> Rc<RefCell<ProfileCache>> {
    rune::runtime_slot_with_trim(ProfileCache::new, Some(ProfileCache::rest), Some(ProfileCache::trim_unused))
}

/// Measured unpadded widths and semantic metadata for a table's header and sampled body rows.
pub(super) struct MeasuredSample {
    pub(super) n: usize,
    pub(super) head_nat: Box<[f32]>,
    pub(super) eval_indices: Vec<usize>,
    pub(super) is_uniform: Vec<bool>,
    pub(super) row_widths: Vec<Rc<RowWidths>>,
    pub(super) head_rkey: (u64, u64),
    pub(super) row_rkeys: Vec<(u64, u64)>,
    pub(super) pre_epoch: u64,
    pub(super) pre_metrics: Option<crate::MetricsKey>,
    pub(super) body_max: Box<[f32]>,
    pub(super) body_p50: Box<[f32]>,
    pub(super) body_p85: Box<[f32]>,
    /// Flat `eval_indices.len() * n` matrix of per-cell kinds.
    pub(super) cell_kinds: Vec<CellKind>,
    pub(super) col_kinds: Box<[ColKind]>,
    pub(super) open_first: bool,
}

impl MeasuredSample {
    #[inline]
    pub(super) fn cell_kind(&self, r: usize, j: usize) -> CellKind {
        self.cell_kinds[r * self.n + j]
    }

    #[inline]
    pub(super) fn row_nat(&self, r: usize, j: usize) -> f32 {
        self.row_widths[r].natural.get(j).copied().unwrap_or(0.0)
    }
}

pub(in crate::markdown::table) use super::sample::{quantile, sample_unbiased_indices};
pub(super) use super::sample::fast_scroll_widths;

impl Renderer<'_> {
    #[inline]
    fn inline_code_key(&self) -> (u32, u32, u32, u32, bool, rune::Family, &'static str) {
        (
            self.s.inline_code_scale.to_bits(),
            self.s.inline_code_weight.to_bits(),
            self.s.inline_code_pad.to_bits(),
            self.s.strong_weight.to_bits(),
            self.s.shortcut_keycaps,
            self.s.body.family,
            self.s.code_block.features,
        )
    }

    /// Measures header and unbiased-sampled body rows through `measure.rs`'s batched row cache.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn measure_optimal_sample(
        &self,
        head_cells: &[Inline],
        rows: &[Vec<Inline>],
        pre_block: Option<&memo::PreBlock>,
        pre: Option<&memo::PreTable>,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        n: usize,
        open: bool,
        open_first: bool,
    ) -> Rc<MeasuredSample> {
        let (head_font, body_font) = (self.head_font(), self.body_font());
        let can_cache = self.can_memo_inline_text();
        let pre_epoch = rune::text::font_epoch();
        let pre_metrics = can_cache.then(crate::metrics_key).flatten();
        let sample_fast_key = (!open && !self.streaming)
            .then_some(pre_metrics)
            .flatten()
            .zip(pre_block.filter(|pb| pb.table().is_some_and(|pt| pt.rows.len() == rows.len())))
            .and_then(|(mk, pb)| {
                self.table_widths_fast_key(
                    pb, n, rows.len() > SAMPLE_ROW_THRESHOLD, rows.len(),
                    head_font, body_font, self.inline_code_key(), mk,
                    self.s.table_min_column, self.head_pad(),
                )
            });
        if let Some(fk) = sample_fast_key
            && let Some(hit) = profile_slot().borrow_mut().samples.get(&fk).cloned()
            && hit.n == n
        {
            return hit;
        }
        let (eval_indices, is_uniform) = sample_unbiased_indices(rows, n, self.streaming);
        let (head_rkey, row_rkeys) = if let Some(mk) = pre_metrics {
            let ick = self.inline_code_key();
            let hk = self.table_row_width_key(
                head_cells,
                pre.map(|p| &p.head),
                (n, true, self.s.table_head_text),
                head_font,
                ick,
                mk,
            );
            let rks = eval_indices
                .iter()
                .map(|&i| {
                    self.table_row_width_key(
                        &rows[i],
                        pre.and_then(|p| p.rows.get(i)),
                        (n, false, self.s.text),
                        body_font,
                        ick,
                        mk,
                    )
                })
                .collect();
            (hk, rks)
        } else {
            ((0, 0), vec![(0, 0); eval_indices.len()])
        };

        let mut reqs = Vec::with_capacity(1 + eval_indices.len());
        reqs.push(RowReq {
            rkey: head_rkey,
            cells: head_cells,
            maps: head_maps,
            font: head_font,
            kind: InlineBlockKind::TableHeader,
            color: self.s.table_head_text,
            store: true,
        });
        for (&i, &rkey) in eval_indices.iter().zip(&row_rkeys) {
            reqs.push(RowReq {
                rkey,
                cells: &rows[i],
                maps: row_maps.get(i).map_or(&[][..], Vec::as_slice),
                font: body_font,
                kind: InlineBlockKind::TableCell,
                color: self.s.text,
                store: !open_first,
            });
        }
        let caches = table_caches_slot();
        let mut settled_cache: Option<bool> = None;
        let mut is_settled = || -> bool {
            *settled_cache.get_or_insert_with(|| {
                pre_metrics.is_some() && crate::settled_metrics_key(pre_epoch) == pre_metrics
            })
        };
        let mut measured = self.measure_rows_batched(
            &reqs,
            n,
            head_font,
            body_font,
            pre_metrics.is_some(),
            &caches,
            &mut is_settled,
        );
        let head_rw = measured.remove(0);
        let mut head_nat = vec![0.0f32; n];
        if head_rw.natural.len() == n {
            head_nat.copy_from_slice(&head_rw.natural);
        }

        let r_len = eval_indices.len();
        let empty = Inline::default();
        let mut cell_kinds = vec![CellKind::Empty; r_len * n];
        let mut body_max = vec![0.0f32; n];
        let mut body_p50 = vec![0.0f32; n];
        let mut body_p85 = vec![0.0f32; n];
        let mut col_kinds = vec![ColKind::Empty; n];
        let mut col_buf = Vec::with_capacity(r_len);
        let mut uni_nats = Vec::with_capacity(UNIFORM_SAMPLE_ROWS);

        for j in 0..n {
            col_buf.clear();
            uni_nats.clear();
            let mut na_count = 0usize;
            let mut bmax = 0.0f32;
            for (r, &row_idx) in eval_indices.iter().enumerate() {
                let inl = rows[row_idx].get(j).unwrap_or(&empty);
                let kind = classify_cell(inl);
                cell_kinds[r * n + j] = kind;
                let nat = measured[r].natural.get(j).copied().unwrap_or(0.0);
                if nat > bmax {
                    bmax = nat;
                }
                if is_uniform[r] {
                    col_buf.push(kind);
                    if kind != CellKind::Empty {
                        uni_nats.push(nat);
                        if is_na_cell(inl) {
                            na_count += 1;
                        }
                    }
                }
            }
            uni_nats.sort_unstable_by(f32::total_cmp);
            body_max[j] = bmax;
            body_p50[j] = quantile(&uni_nats, 0.5);
            body_p85[j] = quantile(&uni_nats, 0.85);
            col_kinds[j] = classify_column(&col_buf, na_count).kind;
        }

        let sample = Rc::new(MeasuredSample {
            n,
            head_nat: head_nat.into_boxed_slice(),
            eval_indices,
            is_uniform,
            row_widths: measured,
            head_rkey,
            row_rkeys,
            pre_epoch,
            pre_metrics,
            body_max: body_max.into_boxed_slice(),
            body_p50: body_p50.into_boxed_slice(),
            body_p85: body_p85.into_boxed_slice(),
            cell_kinds,
            col_kinds: col_kinds.into_boxed_slice(),
            open_first,
        });
        if let Some(fk) = sample_fast_key
            && is_settled()
        {
            let bytes = size_of::<MeasuredSample>() + n * 20 + r_len * (n + 32);
            profile_slot().borrow_mut().samples.insert(fk, Rc::clone(&sample), bytes);
        }
        sample
    }

    /// Builds (or fetches from the per-runtime `Budget` cache) the discrete breakpoint profile.
    pub(super) fn build_optimal_profile(
        &self,
        head_cells: &[Inline],
        rows: &[Vec<Inline>],
        sample: &MeasuredSample,
        pad_l: &[f32],
        pad_r: &[f32],
        cfg: ProfileCfg,
    ) -> Rc<OptimalProfile> {
        let n = sample.n;
        let (head_font, body_font) = (self.head_font(), self.body_font());
        let cache_key = (!sample.open_first)
            .then_some(sample.pre_metrics)
            .flatten()
            .map(|mk| {
                let mut h = PairHasher::new();
                (
                    1u8,
                    mk,
                    n,
                    sample.head_rkey,
                    &sample.row_rkeys,
                    &sample.is_uniform,
                    head_font,
                    body_font,
                    self.inline_code_key(),
                    self.s.code_block.family,
                )
                    .hash(&mut h);
                (
                    cfg.prose_min.to_bits(),
                    cfg.prose_max.to_bits(),
                    cfg.code_max.to_bits(),
                    cfg.token_cap.to_bits(),
                    cfg.compact,
                )
                    .hash(&mut h);
                for j in 0..n {
                    (pad_l[j].to_bits(), pad_r[j].to_bits()).hash(&mut h);
                }
                h.finish128()
            });

        let slot = profile_slot();
        if let Some(key) = cache_key
            && let Some(hit) = slot.borrow_mut().entries.get(&key).cloned()
            && hit.n == n
        {
            return hit;
        }

        // All `ascii_metrics` / `rune::text::measure` calls happen strictly outside `with_content_widths`.
        let fonts = CellFonts::new(self.s, head_font, body_font);
        let empty = Inline::default();
        let r_len = sample.eval_indices.len();
        let mut cols = Vec::with_capacity(n);
        let mut heap_bytes = size_of::<OptimalProfile>() + n * size_of::<ColProfile>();

        for j in 0..n {
            let pad = pad_l[j] + pad_r[j];
            let kind = sample.col_kinds[j];
            let head_inl = head_cells.get(j).unwrap_or(&empty);
            let head_full = sample.head_nat[j];
            let (mut head_toks, _) = tokenize_inline(head_inl, true, &fonts);
            calibrate_tokens(&mut head_toks, head_full);
            let head_word = head_toks
                .iter()
                .flat_map(|l| l.iter())
                .map(|t| t.w)
                .fold(0.0f32, f32::max);
            let head_is_single_code = is_single_code_inline(head_inl);
            let head_has_code = has_code_span(head_inl);

            let mut body_toks: Vec<(Vec<Vec<Tok>>, bool)> = Vec::with_capacity(r_len);
            let mut max_soft_body_word = 0.0f32;
            for (r, &row_idx) in sample.eval_indices.iter().enumerate() {
                let inl = rows[row_idx].get(j).unwrap_or(&empty);
                let (mut toks, cjk) = tokenize_inline(inl, false, &fonts);
                calibrate_tokens(&mut toks, sample.row_nat(r, j));
                for t in toks.iter().flat_map(|l| l.iter()) {
                    if t.w > max_soft_body_word {
                        max_soft_body_word = t.w;
                    }
                }
                body_toks.push((toks, cjk));
            }

            let body_max = sample.body_max[j];
            let body_p85 = sample.body_p85[j];
            let body_p50 = sample.body_p50[j];
            let is_long_head =
                head_full > 72.0 && head_full > body_max.max(20.0) * 1.55 && head_full > head_word * 1.25;
            let cap_tok = cfg.token_cap;
            let head_lo_seed = (head_word + 2.0).min(cap_tok);
            let head2_w = if head_full > 0.0 {
                min_width_for_lines(&head_toks, 2, head_lo_seed, head_full + 3.0)
                    + if head_has_code { 8.0 } else { 0.0 }
            } else {
                0.0
            };
            let head3_w = if head_full > 0.0 {
                min_width_for_lines(&head_toks, 3, head_lo_seed, head_full + 3.0)
            } else {
                0.0
            };
            let min_head_inner = if head_is_single_code {
                (head_full + 2.0).min(if cfg.compact { cap_tok } else { cap_tok.max(220.0) })
            } else if head_full > 220.0 || cfg.compact {
                head3_w.min((head_word + 2.0).max(72.0))
            } else {
                (head_full + 2.0).min((head_word + 2.0).max(head2_w))
            };

            let min_body_inner = (max_soft_body_word + 2.0).min(cap_tok);
            let (lo_inner, hi_inner) = match kind {
                ColKind::Num | ColKind::Id | ColKind::Status | ColKind::Empty => {
                    let mut max_atomic = 0.0f32;
                    for r in 0..r_len {
                        if matches!(sample.cell_kind(r, j), CellKind::Num | CellKind::Id | CellKind::Status) {
                            max_atomic = max_atomic.max(sample.row_nat(r, j));
                        }
                    }
                    let atom_cap = if kind == ColKind::Num { 195.0 } else { 140.0 };
                    let body_floor = (max_atomic + 3.0).min(atom_cap);
                    let lo = 22.0f32.max(body_floor).max(min_head_inner);
                    let hi = lo.max((body_max.max(head_full) + 3.0).min((cfg.prose_max - pad).max(lo)));
                    (lo, hi)
                }
                ColKind::NumList => {
                    let single_tok = (max_soft_body_word + 3.0).min(120.0);
                    let pref = if cfg.compact { 62.0 } else { (body_p85 + 3.0).min(100.0) };
                    let lo = 48.0f32.max(single_tok).max(min_head_inner).max(pref);
                    let hi = lo.max((body_max.max(head_full) + 3.0).min(300.0));
                    (lo, hi)
                }
                ColKind::Label => {
                    let stub_boost = if j == 0 { 20.0 } else { 0.0 };
                    let min_lbl = if cfg.compact { 76.0 } else { 92.0 + stub_boost };
                    let lo = min_head_inner.max(min_body_inner).max((body_p85 + 3.0).min(min_lbl)).max(22.0);
                    let hi = lo.max((body_max.max(head_full) + 3.0).min(280.0));
                    (lo, hi)
                }
                ColKind::Code => {
                    let code_floor = if cfg.compact { 92.0 } else { cap_tok.min(130.0) };
                    let lo = min_head_inner
                        .max((max_soft_body_word + 3.0).min(cap_tok))
                        .max((body_p85 + 3.0).min(code_floor))
                        .max(22.0);
                    let code_cap = (cfg.code_max - pad).max((body_max + 3.0).min(420.0));
                    let hi = lo.max((body_max.max(head_full) + 3.0).min(code_cap));
                    (lo, hi)
                }
                ColKind::Prose | ColKind::Mixed => {
                    let heavy = body_p85 > 360.0 || body_max > 650.0;
                    let base_min = if cfg.compact {
                        if heavy { 140.0 } else { (cfg.prose_min - pad).max(88.0) }
                    } else if heavy {
                        (cfg.prose_min - pad).max(185.0)
                    } else {
                        (cfg.prose_min - pad - 20.0).max(130.0)
                    };
                    let p_max = base_min.max(cfg.prose_max - pad);
                    let lo = (body_max + 3.0)
                        .min(base_min)
                        .max(min_head_inner)
                        .max((max_soft_body_word + 3.0).min(cap_tok))
                        .max(22.0);
                    let hi = lo.max((body_max.max(head_full) + 3.0).min(p_max));
                    (lo, hi)
                }
            };

            let mut raw_bps = vec![lo_inner.ceil(), hi_inner.ceil()];
            for cand in [
                (head_full + 3.0).ceil(),
                head2_w,
                if cfg.compact { head3_w } else { -1.0 },
                (max_soft_body_word + 3.0).ceil(),
                (body_max + 3.0).ceil(),
                (body_p85 + 3.0).ceil(),
            ] {
                if cand >= lo_inner && cand <= hi_inner {
                    raw_bps.push(cand);
                }
            }
            let mut order: Vec<usize> = (0..r_len).collect();
            if order.len() > 14 {
                order.sort_unstable_by(|&a, &b| sample.row_nat(b, j).total_cmp(&sample.row_nat(a, j)));
                order.truncate(14);
            }
            let max_k = if kind == ColKind::Prose
                || (matches!(kind, ColKind::Code | ColKind::Mixed) && body_max > 240.0)
            {
                6
            } else {
                3
            };
            for r in order {
                let r_tok = body_toks[r].0.iter().flat_map(|l| l.iter()).map(|t| t.w).fold(0.0f32, f32::max);
                let r_bp = (r_tok + 3.0).ceil();
                if r_bp > lo_inner && r_bp < hi_inner {
                    raw_bps.push(r_bp);
                }
                push_cell_breakpoints(&body_toks[r].0, lo_inner, hi_inner, max_k, sample.row_nat(r, j), &mut raw_bps);
            }
            if matches!(kind, ColKind::Prose | ColKind::Mixed | ColKind::Code) {
                for a in [150.0, 190.0, 230.0, 270.0, 310.0, 360.0, 410.0, 460.0, 510.0] {
                    if a > lo_inner && a < hi_inner {
                        raw_bps.push(a);
                    }
                }
            }
            raw_bps.sort_unstable_by(f32::total_cmp);
            let mut bps: Vec<f32> = Vec::with_capacity(raw_bps.len());
            for x in raw_bps {
                let clamped = x.clamp(lo_inner, hi_inner);
                if bps.last().is_none_or(|&prev| clamped - prev >= 4.0) {
                    bps.push(clamped);
                } else if (clamped - hi_inner).abs() < 0.01 {
                    if bps.len() == 1 && hi_inner > lo_inner + 0.5 {
                        bps.push(hi_inner);
                    } else if bps.len() > 1
                        && let Some(last) = bps.last_mut()
                    {
                        *last = hi_inner;
                    }
                }
            }
            if bps.len() > MAX_BPS {
                let mut slim = Vec::with_capacity(MAX_BPS);
                slim.push(bps[0]);
                for i in 1..(MAX_BPS - 1) {
                    let pos = ((i * (bps.len() - 1)) as f32 / (MAX_BPS - 1) as f32).round() as usize;
                    slim.push(bps[pos]);
                }
                slim.push(*bps.last().expect("non-empty"));
                bps = slim;
            }

            let mut bp_data = Vec::with_capacity(bps.len());
            let ref_body = body_p85.max(body_p50).max(24.0);
            let row_scale = ((r_len.max(1) as f32) / 4.0).sqrt().min(2.0);
            let absurd_head = head_full > 220.0 && head_full > body_max.max(20.0) * 2.5;
            let head_row_scale = if absurd_head { row_scale.max(1.0) } else { row_scale };
            let prose_scale = ((r_len.max(1) as f32) / 3.0).sqrt().min(2.0);
            for inner in bps {
                let hw = wrap_lines_count(&head_toks, inner);
                let mut rl = vec![1u8; r_len];
                let mut shadow_save: Vec<(u16, f32)> = Vec::new();
                let mut cell_pen = 0.0f32;
                let mut hard_breaks = hw.hard_breaks;

                if hw.lines == 2 {
                    cell_pen += if head_is_single_code {
                        14.0
                    } else if cfg.compact {
                        0.12
                    } else if is_long_head {
                        0.35
                    } else {
                        0.9
                    };
                } else if hw.lines == 3 {
                    cell_pen += if cfg.compact { 1.8 } else if head_full > 220.0 { 3.5 } else { 10.0 };
                } else if hw.lines >= 4 {
                    cell_pen += 28.0 + f32::from(hw.lines - 3) * 12.0;
                }
                cell_pen += f32::from(hw.hard_breaks) * 16.0 + f32::from(hw.orphans) * 3.0;

                for (r, &row_idx) in sample.eval_indices.iter().enumerate() {
                    let (ref toks, cjk) = body_toks[r];
                    let res = wrap_lines_count(toks, inner);
                    rl[r] = res.lines.min(255) as u8;
                    let hard_n = toks.len().min(usize::from(u16::MAX)) as u16;
                    let extra = res.lines.saturating_sub(hard_n);
                    if extra > 0 {
                        let ef = f32::from(extra);
                        match sample.cell_kind(r, j) {
                            CellKind::Num => cell_pen += ef * 16.0,
                            CellKind::Id => cell_pen += ef * 14.0,
                            CellKind::Status => cell_pen += ef * 12.0,
                            CellKind::NumList => {
                                cell_pen += ef * 2.8;
                                if hard_n == 1 && res.lines == 2 {
                                    shadow_save.push((r as u16, 2.8 * 0.6));
                                }
                            }
                            CellKind::Label => {
                                let inl = rows[row_idx].get(j).unwrap_or(&empty);
                                let has_paren = res.lines == 2 && inl.text.contains(" (");
                                let base = if has_paren { 0.45 } else if j == 0 { 2.0 } else { 1.4 };
                                cell_pen += ef * base + f32::from(res.lines.saturating_sub(2)) * 4.0;
                                if hard_n == 1 && res.lines == 2 {
                                    let disc = if has_paren { 0.8 } else { 0.65 };
                                    shadow_save.push((r as u16, base * disc));
                                }
                            }
                            CellKind::Code => cell_pen += ef * 1.4,
                            CellKind::Prose | CellKind::Empty => cell_pen += ef * 0.06,
                        }
                    }
                    hard_breaks = hard_breaks.saturating_add(res.hard_breaks);
                    cell_pen += f32::from(res.hard_breaks) * 14.0;
                    cell_pen += f32::from(res.orphans) * 3.2;
                    cell_pen += f32::from(res.ragged2) * 1.6;
                    if !cjk
                        && hard_n == 1
                        && res.lines >= 3
                        && res.word_count >= 3
                        && (f32::from(res.word_count) / f32::from(res.lines)) < 1.8
                    {
                        cell_pen += f32::from(res.lines - 2) * 5.5;
                    }
                    if hard_n == 1 && res.lines >= 3 && inner < 105.0 {
                        cell_pen += f32::from(res.lines - 2) * 4.5;
                    }
                }

                if matches!(kind, ColKind::Prose | ColKind::Mixed) && body_max > 180.0 {
                    let sweet_lo = if body_max > 550.0 { 260.0 } else if body_max > 300.0 { 200.0 } else { 155.0 };
                    if inner < sweet_lo {
                        let d = (sweet_lo - inner) / 35.0;
                        cell_pen += d * d * 1.15 * prose_scale;
                    }
                    if inner > 520.0 {
                        cell_pen += ((inner - 520.0) / 45.0) * 1.6;
                    }
                }

                let head_air = (inner - body_max.max(ref_body) - 28.0).max(0.0);
                let outlier_air = if r_len >= 4 { (inner.min(body_max) - ref_body - 72.0).max(0.0) } else { 0.0 };
                let dead_pen = (head_air / 110.0) * 0.9 * head_row_scale
                    + (outlier_air / 280.0) * 0.45 * row_scale;

                heap_bytes += size_of::<BpData>() + rl.len() + shadow_save.len() * size_of::<(u16, f32)>();
                bp_data.push(BpData {
                    outer: inner + pad,
                    head_lines: hw.lines,
                    hard_breaks,
                    rl: rl.into_boxed_slice(),
                    shadow_save: shadow_save.into_boxed_slice(),
                    cell_pen,
                    dead_pen,
                });
            }

            let scroll_inner = match kind {
                ColKind::Prose | ColKind::Mixed | ColKind::Code => {
                    let want: f32 = if body_p85 > 260.0 { 340.0 } else { 240.0 };
                    (body_max.max(head_full) + 3.0).min(lo_inner.max(want.min(360.0)))
                }
                ColKind::NumList => (body_max + 3.0).min(lo_inner.max(210.0)),
                _ => (body_max.max(head2_w) + 3.0).min(lo_inner.max(180.0)),
            }
            .max(lo_inner);

            let lo = bp_data[0].outer;
            let hi = bp_data[bp_data.len() - 1].outer;
            cols.push(ColProfile {
                kind,
                body_max,
                head_full,
                lo,
                hi,
                scroll_w: (scroll_inner + pad).ceil(),
                bps: bp_data.into_boxed_slice(),
            });
        }

        let prof = Rc::new(OptimalProfile { n, row_count: r_len, cols: cols.into_boxed_slice() });
        if let Some(key) = cache_key
            && crate::settled_metrics_key(sample.pre_epoch) == sample.pre_metrics
        {
            slot.borrow_mut().entries.insert(key, Rc::clone(&prof), heap_bytes);
        }
        prof
    }
}
