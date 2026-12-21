//! Cross-width monotone wrap-row reuse, dual width-anchor slots, and stepped lower-bound
//! anchoring for [`super::line_metrics_per_logical_line`].
//!
//! When no custom `TextMeasurer` is active, a logical line occupying 1 visual row at a finite
//! width `w_ref > 0` continues to occupy 1 visual row with identical metrics at every wider width
//! `w_new > w_ref` (and at `None`). Retaining at most two entries per document identity — the
//! active `mru` width (updated in place across consecutive resize frames) and an optional
//! lower-bound `floor` anchor at `w_floor <= w_current` — turns widening and bracketed narrowing
//! into `O(wrapped_lines)` incremental patching without re-scanning document fingerprints.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;

use rune::TextStyle;
use rune::text::RichLayoutOptions;

use super::compact::{DocFingerprints, SUPERBLOCK_GROUPS};
use super::measure::{full_measure_rows, measure_ranges_append, patch_measured_spans};
use super::scan::{find_next_newline, strip_line_ending};
use super::{CachedLineMetrics, MAX_DOCS_PER_CONFIG, WrapRowsScratch, return_scratch, take_scratch, wrap_rows_scratch_slot};
use crate::code_editor::gutter::GutterCaches;
use crate::syntax::hash_of;

const FLOOR_STEP_PT: f32 = 128.0;
const FLOOR_RATIO: f32 = 0.75;
const FLOOR_MIN_PT: f32 = 32.0;

pub(super) type DocIdentity = (u64, [u64; 2], usize, usize, u64);

#[derive(Clone)]
pub(super) struct WrapRowsDoc {
    pub(super) width_bits: Option<u32>,
    pub(super) doc_hash: u64,
    pub(super) edges: [u64; 2],
    pub(super) byte_len: usize,
    pub(super) line_count: usize,
    pub(super) line_starts_hash: u64,
    pub(super) fingerprints: DocFingerprints,
    pub(super) cached: CachedLineMetrics,
}

impl WrapRowsDoc {
    #[inline]
    pub(super) fn identity(&self) -> DocIdentity {
        (self.doc_hash, self.edges, self.byte_len, self.line_count, self.line_starts_hash)
    }

    #[inline]
    fn with_width_and_cached(&self, width_bits: Option<u32>, cached: CachedLineMetrics) -> Self {
        Self {
            width_bits,
            doc_hash: self.doc_hash,
            edges: self.edges,
            byte_len: self.byte_len,
            line_count: self.line_count,
            line_starts_hash: self.line_starts_hash,
            fingerprints: self.fingerprints.clone(),
            cached,
        }
    }

    fn estimated_bytes(&self) -> usize {
        self.cached
            .estimated_bytes()
            .saturating_add(self.fingerprints.estimated_bytes())
            .saturating_add(96)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct WrapRowsConfig {
    pub(super) style: TextStyle,
    pub(super) wrap_anywhere: bool,
    pub(super) metrics: crate::MetricsKey,
}

pub(in crate::code_editor::gutter) struct WrapRowsBucket {
    pub(super) config: WrapRowsConfig,
    /// Most-recently-used document slot at the back (`slots.back()`).
    pub(super) slots: VecDeque<WrapRowsSlot>,
}

impl WrapRowsBucket {
    #[cfg(test)]
    pub(in crate::code_editor::gutter) fn has_width(
        &self,
        style: TextStyle,
        wrap_anywhere: bool,
        metrics: crate::MetricsKey,
        width_bits: Option<u32>,
    ) -> bool {
        self.config == WrapRowsConfig { style, wrap_anywhere, metrics }
            && self.slots.iter().any(|s| s.has_width(width_bits))
    }
}

/// Up to two cached width entries for a single document identity inside one style bucket.
#[derive(Clone)]
pub(super) struct WrapRowsSlot {
    pub(super) mru: WrapRowsDoc,
    pub(super) floor: Option<WrapRowsDoc>,
}

impl WrapRowsSlot {
    #[inline]
    pub(super) fn single(mru: WrapRowsDoc) -> Self {
        Self { mru, floor: None }
    }

    #[inline]
    pub(super) fn identity(&self) -> DocIdentity {
        self.mru.identity()
    }

    #[inline]
    pub(super) fn exact_width(&self, width_bits: Option<u32>) -> Option<&WrapRowsDoc> {
        if self.mru.width_bits == width_bits {
            Some(&self.mru)
        } else {
            self.floor.as_ref().filter(|f| f.width_bits == width_bits)
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn has_width(&self, width_bits: Option<u32>) -> bool {
        self.exact_width(width_bits).is_some()
    }

    #[inline]
    pub(super) fn push_same_width(&self, width_bits: Option<u32>, out: &mut Vec<WrapRowsDoc>) {
        if self.mru.width_bits == width_bits {
            out.push(self.mru.clone());
        } else if let Some(floor) = self.floor.as_ref().filter(|f| f.width_bits == width_bits) {
            out.push(floor.clone());
        }
    }

    #[inline]
    fn has_monotone_anchor(&self) -> bool {
        is_monotone_width(decode_width(self.mru.width_bits))
            || self.floor.as_ref().is_some_and(|f| is_monotone_width(decode_width(f.width_bits)))
    }

    /// Estimated heap footprint, avoiding double-counting `Rc`-shared fingerprints and row storage.
    pub(super) fn estimated_bytes(&self) -> usize {
        let mut bytes = self.mru.estimated_bytes();
        if let Some(floor) = &self.floor {
            bytes = bytes
                .saturating_add(floor.cached.extra_bytes_over(&self.mru.cached))
                .saturating_add(96);
            if !self.mru.fingerprints.shares_storage(&floor.fingerprints) {
                bytes = bytes.saturating_add(floor.fingerprints.estimated_bytes());
            }
        }
        bytes
    }
}

/// Returns `true` when `w` is unbounded (`None`) or a strictly positive finite width eligible for
/// monotone cross-width reuse.
#[inline]
pub(super) fn is_monotone_width(w: Option<f32>) -> bool {
    match w {
        None => true,
        Some(v) => v.is_finite() && v > 0.0,
    }
}

#[inline]
fn decode_width(bits: Option<u32>) -> Option<f32> {
    bits.map(f32::from_bits)
}

#[inline]
fn is_strictly_wider(new_w: Option<f32>, old_w: Option<f32>) -> bool {
    match (new_w, old_w) {
        (None, Some(_)) => true,
        (Some(n), Some(o)) => n > o,
        _ => false,
    }
}

#[inline]
fn stepped_floor_width(w_new: f32) -> f32 {
    (w_new - FLOOR_STEP_PT).max(w_new * FLOOR_RATIO).max(FLOOR_MIN_PT)
}

/// Forward logical-line cursor reusing cached per-line lengths or superblock spans so sparse
/// cross-width re-measurement avoids hashing or scanning unchanged text bodies.
struct LineCursor<'a> {
    bytes: &'a [u8],
    line_count: usize,
    fingerprints: &'a DocFingerprints,
    line: usize,
    pos: usize,
    eof: bool,
}

impl<'a> LineCursor<'a> {
    #[inline]
    fn new(bytes: &'a [u8], line_count: usize, fingerprints: &'a DocFingerprints) -> Self {
        Self { bytes, line_count, fingerprints, line: 0, pos: 0, eof: false }
    }

    #[inline]
    fn step_one_scan(&mut self) -> Range<usize> {
        let len = self.bytes.len();
        self.line += 1;
        if self.eof {
            return len..len;
        }
        if let Some(nl) = find_next_newline(self.bytes, self.pos) {
            let end = if nl > self.pos && self.bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
            let r = self.pos..end;
            self.pos = nl + 1;
            r
        } else {
            let r = self.pos..len;
            self.pos = len;
            self.eof = true;
            r
        }
    }

    #[inline]
    fn step_one_per_line(&mut self, byte_lens: &[u32]) -> Range<usize> {
        let bl = byte_lens[self.line];
        let len = self.bytes.len();
        if bl < u32::MAX {
            let end = self.pos.saturating_add(bl as usize);
            if end < len {
                if self.bytes[end] == b'\n' {
                    let r = self.pos..end;
                    self.pos = end + 1;
                    self.line += 1;
                    return r;
                }
                if self.bytes[end] == b'\r' && end + 1 < len && self.bytes[end + 1] == b'\n' {
                    let r = self.pos..end;
                    self.pos = end + 2;
                    self.line += 1;
                    return r;
                }
            } else if end == len {
                let r = self.pos..len;
                self.pos = len;
                self.eof = true;
                self.line += 1;
                return r;
            }
        }
        self.step_one_scan()
    }

    fn advance_to(&mut self, target: usize) {
        if let DocFingerprints::Grouped { block_lines, superblocks: Some(sbs), .. } = self.fingerprints {
            let sb_lines = (*block_lines as usize).saturating_mul(SUPERBLOCK_GROUPS);
            if sb_lines > 0 {
                while !self.eof && self.line < target {
                    if self.line % sb_lines == 0
                        && self.line.saturating_add(sb_lines) <= target
                        && let Some(&d) = sbs.get(self.line / sb_lines)
                        && d.is_valid()
                    {
                        let next = self.pos.saturating_add(d.raw_len as usize);
                        if next > self.pos && next <= self.bytes.len() && self.bytes[next - 1] == b'\n' {
                            self.pos = next;
                            self.line += sb_lines;
                            continue;
                        }
                    }
                    let _ = self.step_one_scan();
                }
                return;
            }
        }
        if let DocFingerprints::PerLine { byte_lens, .. } = self.fingerprints
            && byte_lens.len() == self.line_count
        {
            let limit = target.min(self.line_count);
            while !self.eof && self.line < limit {
                let _ = self.step_one_per_line(byte_lens);
            }
            return;
        }
        while !self.eof && self.line < target {
            let _ = self.step_one_scan();
        }
    }

    #[inline]
    fn next_range(&mut self) -> Range<usize> {
        if self.eof {
            self.line += 1;
            return self.bytes.len()..self.bytes.len();
        }
        if let DocFingerprints::PerLine { byte_lens, .. } = self.fingerprints
            && byte_lens.len() == self.line_count
            && self.line < self.line_count
        {
            return self.step_one_per_line(byte_lens);
        }
        self.step_one_scan()
    }
}

fn extract_span_ranges(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    cursor: &mut LineCursor<'_>,
    lo: usize,
    hi: usize,
    out: &mut Vec<Range<usize>>,
) -> bool {
    out.clear();
    out.reserve(hi - lo);
    if let Some(starts) = line_starts {
        let bytes = display_text.as_bytes();
        let len = bytes.len();
        let base = starts[0];
        for i in lo..hi {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let e = strip_line_ending(bytes, s, raw_e);
            if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                return false;
            }
            out.push(s..e);
        }
        return true;
    }
    cursor.advance_to(lo);
    for _ in lo..hi {
        out.push(cursor.next_range());
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn measure_from_narrower(
    ref_cached: &CachedLineMetrics,
    fingerprints: &DocFingerprints,
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    scratch: &mut WrapRowsScratch,
) -> Option<CachedLineMetrics> {
    if ref_cached.is_uniform_one() {
        return Some(ref_cached.clone());
    }
    scratch.dirty_spans.clear();
    ref_cached.rows_ref().push_wrapped_spans(&mut scratch.dirty_spans);
    if scratch.dirty_spans.is_empty() {
        return Some(ref_cached.clone());
    }

    scratch.changed.clear();
    let mut span_offsets: Vec<(usize, usize, usize)> = Vec::with_capacity(scratch.dirty_spans.len());
    let mut cursor = LineCursor::new(display_text.as_bytes(), line_count, fingerprints);
    for i in 0..scratch.dirty_spans.len() {
        let (lo, raw_hi) = scratch.dirty_spans[i];
        let hi = raw_hi.min(line_count);
        if lo >= hi {
            continue;
        }
        if !extract_span_ranges(display_text, line_count, line_starts, &mut cursor, lo, hi, &mut scratch.ranges) {
            return None;
        }
        let out_start = scratch.changed.len();
        measure_ranges_append(display_text, &scratch.ranges, style, wrap_width, options, &mut scratch.changed);
        span_offsets.push((lo, out_start, scratch.changed.len()));
    }
    if span_offsets.is_empty() {
        return Some(ref_cached.clone());
    }
    Some(patch_measured_spans(ref_cached, &scratch.changed, &span_offsets, style.line_px()))
}

struct WidthReuseResult {
    cached: CachedLineMetrics,
    floor: Option<(Option<u32>, CachedLineMetrics)>,
    is_full_mru: bool,
}

/// Resolves a monotone cross-width transition against `slot`, guarding mid-pass `font_epoch`
/// changes identically to full/edit measurement, and updates the slot in place.
#[allow(clippy::too_many_arguments)]
pub(super) fn reuse_width_or_remeasure(
    caches: &RefCell<GutterCaches>,
    slot: &WrapRowsSlot,
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    config: WrapRowsConfig,
    wrap_width: Option<f32>,
    width_bits: Option<u32>,
    options: RichLayoutOptions,
    budget: usize,
) -> CachedLineMetrics {
    let scratch_slot = wrap_rows_scratch_slot();
    let mut scratch = take_scratch(&scratch_slot);
    let reused = resolve_width_reuse(
        slot, display_text, line_count, line_starts, config.style, wrap_width, options, &mut scratch,
    );
    return_scratch(&scratch_slot, scratch);
    let Some(WidthReuseResult { mut cached, mut floor, is_full_mru }) = reused else {
        return full_measure_rows(display_text, line_count, config.style, wrap_width, options, line_starts, false);
    };
    let Some((post_metrics, _)) = super::wrap_metrics_key() else {
        return cached;
    };
    if post_metrics != config.metrics {
        floor = None;
        if !(is_full_mru && config.metrics.0 == 0 && post_metrics.0 == 1 && post_metrics.1 == config.metrics.1) {
            cached =
                full_measure_rows(display_text, line_count, config.style, wrap_width, options, line_starts, false);
            if super::wrap_metrics_key().map(|(m, _)| m) != Some(post_metrics) {
                return cached;
            }
        }
    }
    let mru = slot.mru.with_width_and_cached(width_bits, cached.clone());
    let floor_doc = floor.map(|(fw_bits, f_cached)| slot.mru.with_width_and_cached(fw_bits, f_cached));
    insert_slot_into_bucket(
        caches,
        config.style,
        config.wrap_anywhere,
        post_metrics,
        WrapRowsSlot { mru, floor: floor_doc },
        None,
        budget,
    );
    cached
}

#[allow(clippy::too_many_arguments)]
fn resolve_width_reuse(
    slot: &WrapRowsSlot,
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    scratch: &mut WrapRowsScratch,
) -> Option<WidthReuseResult> {
    if !slot.has_monotone_anchor() {
        let cached = full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, false);
        return Some(WidthReuseResult { cached, floor: None, is_full_mru: true });
    }

    let mut best_lower: Option<(f32, &WrapRowsDoc)> = None;
    for cand in std::iter::once(&slot.mru).chain(slot.floor.iter()) {
        let cw = decode_width(cand.width_bits);
        if let Some(w_ref) = cw
            && is_monotone_width(cw)
            && is_strictly_wider(wrap_width, cw)
            && best_lower.is_none_or(|(best_w, _)| w_ref > best_w)
        {
            best_lower = Some((w_ref, cand));
        }
    }

    if let Some((_, ref_doc)) = best_lower {
        let cached = measure_from_narrower(
            &ref_doc.cached,
            &ref_doc.fingerprints,
            display_text,
            line_count,
            line_starts,
            style,
            wrap_width,
            options,
            scratch,
        )?;
        let existing_floor = slot.floor.as_ref().filter(|f| {
            let fw = decode_width(f.width_bits);
            fw.is_some() && is_monotone_width(fw) && is_strictly_wider(wrap_width, fw)
        });
        let floor = if let Some(f) = existing_floor {
            Some((f.width_bits, f.cached.clone()))
        } else {
            let mw = decode_width(slot.mru.width_bits);
            (mw.is_some() && is_monotone_width(mw) && is_strictly_wider(wrap_width, mw))
                .then(|| (slot.mru.width_bits, slot.mru.cached.clone()))
        };
        return Some(WidthReuseResult { cached, floor, is_full_mru: false });
    }

    if let Some(w_new) = wrap_width {
        let w_floor = stepped_floor_width(w_new);
        if w_floor < w_new {
            let floor_cached =
                full_measure_rows(display_text, line_count, style, Some(w_floor), options, line_starts, false);
            let cached = measure_from_narrower(
                &floor_cached,
                &slot.mru.fingerprints,
                display_text,
                line_count,
                line_starts,
                style,
                wrap_width,
                options,
                scratch,
            )?;
            return Some(WidthReuseResult {
                cached,
                floor: Some((Some(w_floor.to_bits()), floor_cached)),
                is_full_mru: false,
            });
        }
    }

    let cached = full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts, false);
    Some(WidthReuseResult { cached, floor: None, is_full_mru: true })
}

/// Inserts or updates `new_slot` in place inside the `(style, wrap_anywhere, metrics)` bucket,
/// enforcing `MAX_DOCS_PER_CONFIG` and `budget` while shedding older sibling floors before
/// evicting any sibling's active `mru` entry.
pub(super) fn insert_slot_into_bucket(
    caches: &RefCell<GutterCaches>,
    style: TextStyle,
    wrap_anywhere: bool,
    metrics: crate::MetricsKey,
    mut new_slot: WrapRowsSlot,
    replace_id: Option<DocIdentity>,
    budget: usize,
) {
    if new_slot.mru.estimated_bytes() > budget {
        return;
    }
    if new_slot.estimated_bytes() > budget {
        new_slot.floor = None;
    }
    let target_id = new_slot.identity();
    let config = WrapRowsConfig { style, wrap_anywhere, metrics };
    let config_key = hash_of((style, wrap_anywhere, metrics));
    let mut guard = caches.borrow_mut();
    let mut slots = guard
        .wrap_rows
        .get(&config_key)
        .filter(|b| b.config == config)
        .map(|b| b.slots.clone())
        .unwrap_or_default();
    if let Some(old_id) = replace_id
        && old_id != target_id
        && let Some(pos) = slots.iter().position(|s| s.identity() == old_id)
    {
        slots.remove(pos);
    }
    if let Some(pos) = slots.iter().position(|s| s.identity() == target_id) {
        slots.remove(pos);
    }
    slots.push_back(new_slot);
    while slots.len() > MAX_DOCS_PER_CONFIG {
        slots.pop_front();
    }
    let mut total_bytes: usize = slots.iter().map(WrapRowsSlot::estimated_bytes).sum();
    if total_bytes > budget && slots.len() > 1 {
        let keep_idx = slots.len() - 1;
        for slot in slots.iter_mut().take(keep_idx) {
            if total_bytes <= budget {
                break;
            }
            if slot.floor.is_some() {
                let before = slot.estimated_bytes();
                slot.floor = None;
                total_bytes = total_bytes.saturating_sub(before.saturating_sub(slot.estimated_bytes()));
            }
        }
    }
    while total_bytes > budget
        && slots.len() > 1
        && let Some(dropped) = slots.pop_front()
    {
        total_bytes = total_bytes.saturating_sub(dropped.estimated_bytes());
    }
    guard.wrap_rows.insert(config_key, WrapRowsBucket { config, slots }, total_bytes);
    guard.wrap_rows.evict_lru_to(budget, &config_key);
}
