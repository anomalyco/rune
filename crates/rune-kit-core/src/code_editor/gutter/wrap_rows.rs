//! Incremental per-logical-line soft-wrap visual-row counting and bounded caching for
//! [`super::GutterPlan`].
//!
//! Stores compact [`compact::VisualRowCounts`] (`UniformOne` at 0 heap bytes, `Sparse`, or
//! `Packed`) paired with two-tier [`compact::DocFingerprints`] (Tier 1 per-line at 12 B/line up to
//! 256 KiB; Tier 2 adaptive power-of-two blocks at 12 B/block above 256 KiB, optionally paired
//! with 16-block content-verified superblock digests at 16 B/superblock, keeping fingerprint
//! tables `<= 104 KiB` even at 1M+ lines). Complete entries (including densely wrapped `Packed`
//! row arrays or dense `height_overrides`) remain capped by `WRAP_ROWS_BUDGET` (512 KiB) and
//! safely drop superblocks or bypass cache admission if an individual entry exceeds 512 KiB.

mod compact;
mod measure;
mod scan;
mod width_reuse;
#[cfg(test)]
#[path = "wrap_rows_large_tests.rs"]
mod large_tests;
#[cfg(test)]
#[path = "gutter_perf_tests.rs"]
mod perf_tests;
#[cfg(test)]
mod width_drag_tests;

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{TextStyle, WordBreak};

use self::compact::{
    DocFingerprints, MAX_BLOCKS_BEFORE_DOUBLE, SUPERBLOCK_GROUPS, SuperblockDigest, VisualRowCounts,
    choose_block_lines, doc_identity_hash, fold_block_tree, fold_per_line_range, hash_line_starts, text_edges,
};
use self::measure::{
    LineRowMetrics, build_same_len_blocks, build_spliced, full_measure_rows, layout_options,
};
#[cfg(test)]
pub(super) use self::measure::take_measured_logical_lines;
use self::scan::{
    SuperblockCandidate, hash_line_span_direct, match_grouped_shifted_suffix, scan_grouped_with_superblocks,
    scan_per_line_into,
};
pub(super) use self::width_reuse::WrapRowsBucket;
use self::width_reuse::{
    WrapRowsConfig, WrapRowsDoc, WrapRowsSlot, insert_slot_into_bucket, is_monotone_width, reuse_width_or_remeasure,
};
use super::gutter_caches_slot;
use crate::syntax::hash_of;

/// Byte budget for cached soft-wrap visual row counts per runtime.
pub(super) const WRAP_ROWS_BUDGET: usize = 512 * 1024;
/// Maximum distinct documents retained per `(style, wrap_anywhere, metrics)` bucket.
const MAX_DOCS_PER_CONFIG: usize = 8;
const MAX_SCRATCH_CAP: usize = 4096;
const MAX_FP_SCRATCH_CAP: usize = MAX_BLOCKS_BEFORE_DOUBLE + 1;
const MAX_SUPERBLOCK_SCRATCH_CAP: usize = MAX_BLOCKS_BEFORE_DOUBLE / SUPERBLOCK_GROUPS + 1;

#[derive(Default)]
struct WrapRowsScratch {
    hashes: Vec<u64>,
    lens: Vec<u32>,
    block_byte_starts: Vec<usize>,
    superblocks: Vec<SuperblockDigest>,
    ranges: Vec<Range<usize>>,
    changed: Vec<LineRowMetrics>,
    dirty_spans: Vec<(usize, usize)>,
}

impl WrapRowsScratch {
    fn clear_and_shrink(&mut self, _commit_gen: u64) {
        *self = Self::default();
    }
}

fn wrap_rows_scratch_slot() -> Rc<RefCell<WrapRowsScratch>> {
    rune::runtime_slot_with_trim(
        WrapRowsScratch::default,
        Some(WrapRowsScratch::clear_and_shrink),
        Some(WrapRowsScratch::clear_and_shrink),
    )
}

fn take_scratch(slot: &RefCell<WrapRowsScratch>) -> WrapRowsScratch {
    slot.try_borrow_mut().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default()
}

fn return_scratch(slot: &RefCell<WrapRowsScratch>, mut s: WrapRowsScratch) {
    s.hashes.clear();
    s.lens.clear();
    s.block_byte_starts.clear();
    s.superblocks.clear();
    s.ranges.clear();
    s.changed.clear();
    s.dirty_spans.clear();
    if s.hashes.capacity() > MAX_FP_SCRATCH_CAP { s.hashes = Vec::new(); }
    if s.lens.capacity() > MAX_FP_SCRATCH_CAP { s.lens = Vec::new(); }
    if s.block_byte_starts.capacity() > MAX_FP_SCRATCH_CAP { s.block_byte_starts = Vec::new(); }
    if s.superblocks.capacity() > MAX_SUPERBLOCK_SCRATCH_CAP { s.superblocks = Vec::new(); }
    if s.ranges.capacity() > MAX_SCRATCH_CAP { s.ranges = Vec::new(); }
    if s.changed.capacity() > MAX_SCRATCH_CAP { s.changed = Vec::new(); }
    if s.dirty_spans.capacity() > MAX_SCRATCH_CAP { s.dirty_spans = Vec::new(); }
    if let Ok(mut guard) = slot.try_borrow_mut() {
        *guard = s;
    }
}

/// Shared handle to compact per-line visual row counts and sparse height overrides.
#[derive(Clone)]
pub(in crate::code_editor) struct CachedLineMetrics {
    rows: VisualRowCounts,
    default_row_height: f32,
    /// Sorted by ascending 0-based logical line index: `(line_idx, line_height, first_subrow_height)`.
    height_overrides: Rc<[(u32, f32, f32)]>,
}

impl CachedLineMetrics {
    fn from_parts(
        rows: VisualRowCounts,
        default_row_height: f32,
        height_overrides: Rc<[(u32, f32, f32)]>,
    ) -> Self {
        Self { rows, default_row_height, height_overrides }
    }

    pub(in crate::code_editor) fn empty_uniform(line_count: usize, line_px: f32) -> Self {
        Self {
            rows: VisualRowCounts::uniform_one(line_count),
            default_row_height: line_px,
            height_overrides: Rc::from([]),
        }
    }

    #[inline]
    fn rows_ref(&self) -> &VisualRowCounts { &self.rows }

    #[inline]
    fn visual_rows_u32(&self, idx: usize) -> u32 { self.rows.get(idx) }

    #[inline]
    pub(in crate::code_editor) fn line_count(&self) -> usize { self.rows.line_count() }

    #[inline]
    pub(in crate::code_editor) fn is_uniform_one(&self) -> bool { self.rows.is_uniform_one() }

    #[inline]
    pub(in crate::code_editor) fn visual_rows(&self, idx: usize) -> usize { self.rows.get(idx) as usize }

    #[inline]
    pub(in crate::code_editor) fn total_rows(&self) -> usize { self.rows.total_rows() }

    #[inline]
    pub(in crate::code_editor) fn default_row_height(&self) -> f32 { self.default_row_height }

    #[inline]
    pub(in crate::code_editor) fn height_overrides(&self) -> &[(u32, f32, f32)] { &self.height_overrides }

    #[inline]
    pub(in crate::code_editor) fn has_inflated(&self, line_px: f32) -> bool {
        line_px.is_finite()
            && line_px > 0.0
            && (self.default_row_height > line_px + 0.25
                || self.height_overrides.iter().any(|&(idx, lh, fh)| {
                    let r = self.visual_rows(idx as usize) as f32;
                    lh > r * line_px + 0.25 || fh > line_px + 0.25
                }))
    }

    /// True when two line-metric snapshots share identical per-line visual row counts and heights.
    pub(in crate::code_editor) fn same_layout(&self, other: &Self) -> bool {
        if self.default_row_height.to_bits() != other.default_row_height.to_bits() {
            return false;
        }
        let ov_same = Rc::ptr_eq(&self.height_overrides, &other.height_overrides)
            || (self.height_overrides.len() == other.height_overrides.len()
                && self.height_overrides.iter().zip(other.height_overrides.iter()).all(|(a, b)| {
                    a.0 == b.0 && a.1.to_bits() == b.1.to_bits() && a.2.to_bits() == b.2.to_bits()
                }));
        ov_same && self.rows.same_counts(&other.rows)
    }

    #[inline]
    fn override_at(&self, idx: usize) -> Option<(f32, f32)> {
        let key = u32::try_from(idx).ok()?;
        self.height_overrides
            .binary_search_by_key(&key, |&(i, _, _)| i)
            .ok()
            .map(|p| (self.height_overrides[p].1, self.height_overrides[p].2))
    }

    fn estimated_bytes(&self) -> usize {
        self.rows
            .estimated_bytes()
            .saturating_add(self.height_overrides.len().saturating_mul(size_of::<(u32, f32, f32)>()))
    }

    fn extra_bytes_over(&self, base: &Self) -> usize {
        let rows = if self.rows.shares_storage(&base.rows) { 0 } else { self.rows.estimated_bytes() };
        let ov = if Rc::ptr_eq(&self.height_overrides, &base.height_overrides) {
            0
        } else {
            self.height_overrides.len().saturating_mul(size_of::<(u32, f32, f32)>())
        };
        rows.saturating_add(ov)
    }
}

enum DiffPlan {
    SameLenBlocks { cand_idx: usize, matched_lines: usize },
    Splice { cand_idx: usize, prefix: usize, suffix: usize },
}

impl DiffPlan {
    #[inline]
    fn matched_lines(&self) -> usize {
        match *self {
            Self::SameLenBlocks { matched_lines, .. } => matched_lines,
            Self::Splice { prefix, suffix, .. } => prefix + suffix,
        }
    }

    #[inline]
    fn cand_idx(&self) -> usize {
        match *self {
            Self::SameLenBlocks { cand_idx, .. } | Self::Splice { cand_idx, .. } => cand_idx,
        }
    }
}

/// Counts visual lines per logical line at `wrap_width` points using Parley's own line breaker.
#[cfg(test)]
pub(in crate::code_editor) fn visual_rows_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: f32,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> Rc<[usize]> {
    let cached =
        line_metrics_per_logical_line(display_text, line_count, style, Some(wrap_width), wrap_anywhere, line_starts);
    (0..cached.line_count()).map(|i| cached.visual_rows(i)).collect()
}

#[cfg(test)]
pub(super) fn line_metrics_per_logical_line_uncached(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    line_metrics_per_logical_line_uncached_with(
        display_text, line_count, style, wrap_width, wrap_anywhere, WordBreak::Normal, line_starts,
    )
}

/// Uncached counterpart of [`line_metrics_per_logical_line_with`] for `.secure()` editors:
/// measures line metrics directly without reading, writing, or retaining plaintext in caches or
/// scratch.
pub(super) fn line_metrics_per_logical_line_uncached_with(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    word_break: WordBreak,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    if display_text.is_empty() {
        return CachedLineMetrics::empty_uniform(line_count, style.line_px());
    }
    let options = layout_options(wrap_width, wrap_anywhere, word_break);
    full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, true)
}

/// Chooses the best same-`block_lines` cached candidate for forward superblock skip-scanning,
/// ranking by matching head/tail edges, line-count proximity, and MRU order.
fn select_superblock_candidate<'a>(
    candidates: &'a [WrapRowsDoc],
    edges: [u64; 2],
    line_count: usize,
    block_lines: u32,
) -> Option<SuperblockCandidate<'a>> {
    let mut best_rank: Option<(u8, usize, usize)> = None;
    let mut best_cand: Option<SuperblockCandidate<'a>> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let DocFingerprints::Grouped {
            block_lines: obs,
            hashes,
            byte_lens,
            superblocks: Some(sbs),
        } = &cand.fingerprints
        else {
            continue;
        };
        if *obs != block_lines || sbs.is_empty() {
            continue;
        }
        let edge_matches = u8::from(cand.edges[0] == edges[0]) + u8::from(cand.edges[1] == edges[1]);
        let proximity = usize::MAX - cand.line_count.abs_diff(line_count);
        let rank = (edge_matches, proximity, idx);
        if best_rank.is_none_or(|b| rank > b) {
            best_rank = Some(rank);
            best_cand = Some(SuperblockCandidate {
                block_hashes: hashes,
                block_lens: byte_lens,
                superblocks: sbs,
            });
        }
    }
    best_cand
}

/// Returns `(metrics_key, settled)` for `wrap_rows` buckets: the settled [`crate::metrics_key`]
/// when no fallback is unresolved or pending, otherwise the active `TextSystem`'s local
/// `(instance_id, text_epoch, pretty_wrap)` scope via `rune::text::metrics_scope_stamp()` so
/// incremental edits and width drags keep caching when a document contains permanent `.notdef`
/// glyphs while still invalidating on every fallback arrival (including staggered pending families)
/// and `font_epoch()` change. Returns `None` only on re-entrancy or thread-local teardown.
#[inline]
pub(super) fn wrap_metrics_key() -> Option<(crate::MetricsKey, bool)> {
    if let Some(metrics) = crate::metrics_key() {
        return Some((metrics, true));
    }
    let stamp = rune::text::metrics_scope_stamp()?;
    Some(((rune::text::font_epoch(), stamp), false))
}

#[cfg(test)]
fn cached_entry_has_superblocks(style: TextStyle, wrap_width: Option<f32>, wrap_anywhere: bool) -> Option<bool> {
    let width_bits = wrap_width.map(|w| if w == 0.0 { 0u32 } else { w.to_bits() });
    let wrap_anywhere = wrap_width.is_some() && wrap_anywhere;
    let (metrics, _) = wrap_metrics_key()?;
    let config_key = hash_of((style, wrap_anywhere, WordBreak::Normal, metrics));
    let caches = gutter_caches_slot();
    let mut guard = caches.borrow_mut();
    let bucket = guard.wrap_rows.get(&config_key)?;
    let doc = bucket.slots.iter().rev().find_map(|s| s.exact_width(width_bits))?;
    match &doc.fingerprints {
        DocFingerprints::Grouped { superblocks, .. } => Some(superblocks.is_some()),
        DocFingerprints::PerLine { .. } => None,
    }
}

#[cfg(test)]
pub(in crate::code_editor) fn line_metrics_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    line_metrics_per_logical_line_with(
        display_text, line_count, style, wrap_width, wrap_anywhere, WordBreak::Normal, line_starts,
    )
}

/// Incrementally measures compact per-logical-line visual row counts and sparse exact unrounded
/// heights at optional `wrap_width` points, reusing unchanged lines or blocks from cache.
pub(in crate::code_editor) fn line_metrics_per_logical_line_with(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    word_break: WordBreak,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    line_metrics_per_logical_line_in_budget(
        display_text, line_count, style, wrap_width, wrap_anywhere, word_break, line_starts, WRAP_ROWS_BUDGET,
    )
}

#[allow(clippy::too_many_arguments)]
fn line_metrics_per_logical_line_in_budget(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    word_break: WordBreak,
    line_starts: Option<&[usize]>,
    budget: usize,
) -> CachedLineMetrics {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    let line_px = style.line_px();
    if display_text.is_empty() {
        return CachedLineMetrics::empty_uniform(line_count, line_px);
    }
    let width_bits = wrap_width.map(|w| if w == 0.0 { 0u32 } else { w.to_bits() });
    let wrap_anywhere = wrap_width.is_some() && wrap_anywhere;
    let word_break = if wrap_width.is_some() { word_break } else { WordBreak::Normal };
    let pre = wrap_metrics_key();
    let pre_metrics = pre.map(|(m, _)| m);
    let line_starts_hash = hash_line_starts(line_starts);
    let config = pre_metrics.map(|metrics| WrapRowsConfig { style, wrap_anywhere, word_break, metrics });
    let doc_hash = doc_identity_hash(display_text, line_count, line_starts_hash);
    let edges = text_edges(display_text.as_bytes());
    let target_id = (doc_hash, edges, display_text.len(), line_count, line_starts_hash);

    let caches = gutter_caches_slot();
    let (same_doc_slot, candidates): (Option<WrapRowsSlot>, Vec<WrapRowsDoc>) = if let Some(config) = config {
        let config_key = hash_of((style, wrap_anywhere, word_break, config.metrics));
        let mut guard = caches.borrow_mut();
        if let Some(bucket) = guard.wrap_rows.get(&config_key).filter(|b| b.config == config) {
            let matched = bucket.slots.iter().find(|s| s.identity() == target_id);
            if let Some(hit) = matched.and_then(|s| s.exact_width(width_bits)) {
                return hit.cached.clone();
            }
            if let Some(slot) = matched
                && is_monotone_width(wrap_width)
                && rune::text::active_measurer().is_none()
            {
                (Some(slot.clone()), Vec::new())
            } else {
                let mut cands = Vec::new();
                for s in &bucket.slots {
                    s.push_same_width(width_bits, &mut cands);
                }
                (None, cands)
            }
        } else {
            (None, Vec::new())
        }
    } else {
        (None, Vec::new())
    };

    let options = layout_options(wrap_width, wrap_anywhere, word_break);
    if let (Some(slot), Some(config)) = (same_doc_slot, config) {
        return reuse_width_or_remeasure(
            &caches,
            &slot,
            display_text,
            line_count,
            line_starts,
            config,
            wrap_width,
            width_bits,
            options,
            budget,
        );
    }
    let scratch_slot = wrap_rows_scratch_slot();
    let mut scratch = take_scratch(&scratch_slot);
    let new_block_lines = choose_block_lines(line_count);
    let scan_ok = match new_block_lines {
        None => scan_per_line_into(
            display_text,
            line_count,
            line_starts,
            &mut scratch.hashes,
            &mut scratch.lens,
            &mut scratch.ranges,
        ),
        Some(bs) => {
            let sb_cand =
                line_starts.is_none().then(|| select_superblock_candidate(&candidates, edges, line_count, bs)).flatten();
            scan_grouped_with_superblocks(
                display_text,
                line_count,
                line_starts,
                bs,
                sb_cand,
                &mut scratch.hashes,
                &mut scratch.lens,
                &mut scratch.block_byte_starts,
                &mut scratch.superblocks,
            )
        }
    };
    if !scan_ok {
        return_scratch(&scratch_slot, scratch);
        return full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, false);
    }

    let best = select_best_candidate(
        &candidates,
        display_text.as_bytes(),
        line_count,
        line_starts,
        new_block_lines,
        &scratch,
    );

    let replace_id = best.as_ref().and_then(|plan| {
        let cand = &candidates[plan.cand_idx()];
        let max_lines = cand.line_count.max(line_count);
        let len_delta = cand.line_count.abs_diff(line_count);
        (plan.matched_lines().saturating_mul(2) >= max_lines && len_delta <= 4).then(|| cand.identity())
    });

    let is_full = best.is_none();
    let pre_invalidation = if is_full && pre.is_some_and(|(_, settled)| settled) {
        rune::text::metrics_invalidation_epoch()
    } else {
        None
    };
    let mut cached = match best {
        Some(DiffPlan::SameLenBlocks { cand_idx, .. }) => build_same_len_blocks(
            &candidates[cand_idx],
            display_text,
            line_count,
            line_starts,
            new_block_lines.unwrap_or(32),
            style,
            wrap_width,
            options,
            &mut scratch,
        ),
        Some(DiffPlan::Splice { cand_idx, prefix, suffix }) => build_spliced(
            &candidates[cand_idx].cached,
            prefix,
            suffix,
            display_text,
            line_count,
            line_starts,
            new_block_lines,
            style,
            wrap_width,
            options,
            &mut scratch,
        ),
        None => full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, false),
    };
    let Some((post_metrics, _)) = wrap_metrics_key() else {
        return_scratch(&scratch_slot, scratch);
        return cached;
    };
    // A cold full pass starting settled can trigger lazy synchronous additive font loads (such as
    // `ui-monospace`, bundled Inter weights, or script/CJK fallbacks) or record a `.notdef` glyph
    // without invalidating earlier lines; keep it under `post_metrics` only when the non-additive
    // invalidation epoch (`font_epoch`, `fallback_chain.0`, config/language, `pretty_wrap`, and
    // shared non-additive mutation epoch) stayed unchanged.
    let same_metrics = pre_metrics == Some(post_metrics);
    let additive_cold_full = !same_metrics
        && pre_invalidation.is_some()
        && pre_invalidation == rune::text::metrics_invalidation_epoch();
    if !same_metrics && !additive_cold_full {
        cached = full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, false);
        if wrap_metrics_key().map(|(m, _)| m) != Some(post_metrics) {
            return_scratch(&scratch_slot, scratch);
            return cached;
        }
    }

    let base_fp_bytes = scratch.hashes.len().saturating_mul(size_of::<u64>() + size_of::<u32>());
    let base_doc_bytes = cached.estimated_bytes().saturating_add(base_fp_bytes).saturating_add(96);
    let fingerprints = match new_block_lines {
        None => DocFingerprints::PerLine {
            hashes: Rc::from(scratch.hashes.as_slice()),
            byte_lens: Rc::from(scratch.lens.as_slice()),
        },
        Some(block_lines) => {
            let sb_bytes = scratch.superblocks.len().saturating_mul(size_of::<SuperblockDigest>());
            let keep_sbs = scratch.superblocks.iter().any(|d| d.is_valid())
                && base_doc_bytes.saturating_add(sb_bytes) <= budget;
            DocFingerprints::Grouped {
                block_lines,
                hashes: Rc::from(scratch.hashes.as_slice()),
                byte_lens: Rc::from(scratch.lens.as_slice()),
                superblocks: keep_sbs.then(|| Rc::from(scratch.superblocks.as_slice())),
            }
        }
    };
    return_scratch(&scratch_slot, scratch);

    let doc = WrapRowsDoc {
        width_bits,
        doc_hash,
        edges,
        byte_len: display_text.len(),
        line_count,
        line_starts_hash,
        fingerprints,
        cached: cached.clone(),
    };
    insert_slot_into_bucket(
        &caches,
        WrapRowsConfig { style, wrap_anywhere, word_break, metrics: post_metrics },
        WrapRowsSlot::single(doc),
        if same_metrics { replace_id } else { None },
        budget,
    );
    cached
}

fn select_best_candidate(
    candidates: &[WrapRowsDoc],
    bytes: &[u8],
    line_count: usize,
    line_starts: Option<&[usize]>,
    new_block_lines: Option<u32>,
    scratch: &WrapRowsScratch,
) -> Option<DiffPlan> {
    let (nh, nl) = (&scratch.hashes, &scratch.lens);
    let mut best: Option<DiffPlan> = None;
    for (cand_idx, cand) in candidates.iter().enumerate() {
        let plan = match (&cand.fingerprints, new_block_lines) {
            (DocFingerprints::PerLine { hashes: oh, byte_lens: ol }, None) => {
                if oh.is_empty()
                    || ((oh[0], ol[0]) != (nh[0], nl[0])
                        && (oh[oh.len() - 1], ol[ol.len() - 1]) != (nh[line_count - 1], nl[line_count - 1]))
                {
                    None
                } else {
                    let (prefix, suffix) = common_prefix_suffix_slices(oh, ol, nh, nl);
                    (prefix + suffix > 0).then_some(DiffPlan::Splice { cand_idx, prefix, suffix })
                }
            }
            (
                DocFingerprints::Grouped { block_lines: obs, hashes: oh, byte_lens: ol, superblocks: osb },
                Some(nbs),
            ) => {
                if *obs == nbs && cand.line_count == line_count {
                    let bs = nbs as usize;
                    let mut matched_lines = 0usize;
                    for b in 0..oh.len().min(nh.len()) {
                        if oh[b] == nh[b] && ol[b] == nl[b] {
                            matched_lines += ((b + 1) * bs).min(line_count) - b * bs;
                        }
                    }
                    (matched_lines > 0).then_some(DiffPlan::SameLenBlocks { cand_idx, matched_lines })
                } else if *obs == nbs {
                    let (prefix, suffix) = match_grouped_shifted(
                        cand.line_count,
                        oh,
                        ol,
                        osb.as_deref(),
                        line_count,
                        nh,
                        nl,
                        nbs,
                        bytes,
                        line_starts,
                        &scratch.block_byte_starts,
                    );
                    (prefix + suffix > 0).then_some(DiffPlan::Splice { cand_idx, prefix, suffix })
                } else {
                    let (prefix, suffix) = match_grouped_cross_size(
                        cand.line_count, *obs, oh, ol, line_count, nbs, nh, nl, bytes, line_starts,
                        &scratch.block_byte_starts,
                    );
                    (prefix + suffix > 0).then_some(DiffPlan::Splice { cand_idx, prefix, suffix })
                }
            }
            (DocFingerprints::PerLine { hashes: oh, byte_lens: ol }, Some(nbs)) => {
                let (prefix, suffix) = match_cross_tier(cand.line_count, oh, ol, line_count, nh, nl, nbs);
                (prefix + suffix > 0).then_some(DiffPlan::Splice { cand_idx, prefix, suffix })
            }
            (DocFingerprints::Grouped { block_lines: obs, hashes: oh, byte_lens: ol, .. }, None) => {
                let (prefix, suffix) = match_cross_tier(line_count, nh, nl, cand.line_count, oh, ol, *obs);
                (prefix + suffix > 0).then_some(DiffPlan::Splice { cand_idx, prefix, suffix })
            }
        };
        if let Some(p) = plan
            && best.as_ref().is_none_or(|b| p.matched_lines() > b.matched_lines())
        {
            best = Some(p);
        }
    }
    best
}

fn common_prefix_suffix_slices(oh: &[u64], ol: &[u32], nh: &[u64], nl: &[u32]) -> (usize, usize) {
    let min_len = oh.len().min(nh.len());
    let mut prefix = 0usize;
    while prefix < min_len && oh[prefix] == nh[prefix] && ol[prefix] == nl[prefix] {
        prefix += 1;
    }
    let max_suffix = min_len - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix {
        let oi = oh.len() - 1 - suffix;
        let ni = nh.len() - 1 - suffix;
        if oh[oi] != nh[ni] || ol[oi] != nl[ni] {
            break;
        }
        suffix += 1;
    }
    (prefix, suffix)
}

fn match_grouped_shifted(
    old_n: usize,
    oh: &[u64],
    ol: &[u32],
    old_superblocks: Option<&[SuperblockDigest]>,
    new_n: usize,
    nh: &[u64],
    nl: &[u32],
    block_lines: u32,
    bytes: &[u8],
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
) -> (usize, usize) {
    let bs = block_lines as usize;
    let min_n = old_n.min(new_n);
    let mut prefix_blocks = 0usize;
    while (prefix_blocks + 1) * bs <= min_n
        && oh[prefix_blocks] == nh[prefix_blocks]
        && ol[prefix_blocks] == nl[prefix_blocks]
    {
        prefix_blocks += 1;
    }
    let prefix = prefix_blocks * bs;
    let delta = new_n as isize - old_n as isize;
    if line_starts.is_none()
        && delta.rem_euclid(bs as isize) != 0
        && let Some(old_sbs) = old_superblocks
        && !old_sbs.is_empty()
    {
        let suffix = match_grouped_shifted_suffix(
            old_n, oh, ol, old_sbs, new_n, block_lines, bytes, block_byte_starts, prefix,
        );
        return (prefix, suffix);
    }

    let mut suffix = 0usize;
    for b in (0..oh.len()).rev() {
        let (s, e) = (b * bs, ((b + 1) * bs).min(old_n));
        if s < prefix {
            break;
        }
        let s_new_i = s as isize + delta;
        if s_new_i < prefix as isize {
            break;
        }
        let (s_new, e_new) = (s_new_i as usize, (e as isize + delta) as usize);
        let (sh, sl) = if s_new % bs == 0 {
            let nb = s_new / bs;
            (nh[nb], nl[nb])
        } else {
            hash_line_span_direct(bytes, new_n, line_starts, block_byte_starts, block_lines, s_new, e_new)
        };
        if oh[b] != sh || ol[b] != sl {
            break;
        }
        suffix += e - s;
    }
    (prefix, suffix)
}

/// Cross-block-size matching between two `Grouped` tiers (e.g. `32 <-> 64` at 262,144 lines).
fn match_grouped_cross_size(
    old_n: usize,
    obs: u32,
    oh: &[u64],
    ol: &[u32],
    new_n: usize,
    nbs: u32,
    nh: &[u64],
    nl: &[u32],
    bytes: &[u8],
    line_starts: Option<&[usize]>,
    block_byte_starts: &[usize],
) -> (usize, usize) {
    let (obs_u, nbs_u) = (obs as usize, nbs as usize);
    let diff_bs = obs_u.max(nbs_u);
    let min_n = old_n.min(new_n);
    let mut prefix_blocks = 0usize;
    if obs_u < nbs_u {
        let ratio = nbs_u / obs_u;
        while (prefix_blocks + 1) * nbs_u <= min_n {
            let (fh, fl) = fold_block_tree(oh, ol, prefix_blocks * ratio, (prefix_blocks + 1) * ratio);
            if fh != nh[prefix_blocks] || fl != nl[prefix_blocks] { break; }
            prefix_blocks += 1;
        }
    } else {
        let ratio = obs_u / nbs_u;
        while (prefix_blocks + 1) * obs_u <= min_n {
            let (fh, fl) = fold_block_tree(nh, nl, prefix_blocks * ratio, (prefix_blocks + 1) * ratio);
            if fh != oh[prefix_blocks] || fl != ol[prefix_blocks] { break; }
            prefix_blocks += 1;
        }
    }
    let prefix = prefix_blocks * diff_bs;
    let delta = new_n as isize - old_n as isize;
    let mut suffix = 0usize;
    for ob in (0..oh.len()).rev() {
        let (s, e) = (ob * obs_u, ((ob + 1) * obs_u).min(old_n));
        if s < prefix { break; }
        let s_new_i = s as isize + delta;
        if s_new_i < prefix as isize { break; }
        let (s_new, e_new) = (s_new_i as usize, (e as isize + delta) as usize);
        let (sh, sl) = if obs_u > nbs_u && s_new % nbs_u == 0 && (e_new == new_n || e_new % nbs_u == 0) {
            fold_block_tree(nh, nl, s_new / nbs_u, e_new.div_ceil(nbs_u).min(nh.len()))
        } else {
            hash_line_span_direct(bytes, new_n, line_starts, block_byte_starts, nbs, s_new, e_new)
        };
        if oh[ob] != sh || ol[ob] != sl { break; }
        suffix += e - s;
    }
    (prefix, suffix)
}

/// Cross-tier prefix/suffix matching between one `PerLine` fingerprint set (`pl_*`) and one
/// `Grouped` fingerprint set (`gr_*`), symmetric in both `PerLine -> Grouped` and `Grouped -> PerLine`.
fn match_cross_tier(
    pl_n: usize,
    pl_h: &[u64],
    pl_l: &[u32],
    gr_n: usize,
    gr_h: &[u64],
    gr_l: &[u32],
    block_lines: u32,
) -> (usize, usize) {
    let bs = block_lines as usize;
    let min_n = pl_n.min(gr_n);
    let mut prefix_blocks = 0usize;
    while (prefix_blocks + 1) * bs <= min_n {
        let lo = prefix_blocks * bs;
        let (fh, fl) = fold_per_line_range(pl_h, pl_l, lo, lo + bs);
        if fh != gr_h[prefix_blocks] || fl != gr_l[prefix_blocks] {
            break;
        }
        prefix_blocks += 1;
    }
    let prefix = prefix_blocks * bs;
    let delta = gr_n as isize - pl_n as isize;
    let mut suffix = 0usize;
    for gb in (0..gr_h.len()).rev() {
        let (s_gr, e_gr) = (gb * bs, ((gb + 1) * bs).min(gr_n));
        if s_gr < prefix {
            break;
        }
        let (s_pl_i, e_pl_i) = (s_gr as isize - delta, e_gr as isize - delta);
        if s_pl_i < prefix as isize || e_pl_i < 0 || e_pl_i as usize > pl_n {
            break;
        }
        let (fh, fl) = fold_per_line_range(pl_h, pl_l, s_pl_i as usize, e_pl_i as usize);
        if fh != gr_h[gb] || fl != gr_l[gb] {
            break;
        }
        suffix += e_gr - s_gr;
    }
    (prefix, suffix)
}
