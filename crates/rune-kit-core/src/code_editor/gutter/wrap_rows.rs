//! Incremental per-logical-line soft-wrap visual-row counting and bounded caching for
//! [`super::GutterPlan`].
//!
//! Caches compact per-logical-line `(hash, byte_len, visual_rows)` entries per
//! `(style, exact wrap_width, wrap_anywhere, font_epoch)` configuration and diffs edits via common
//! prefix/suffix matching so single-line edits re-measure only the `1..=2` changed logical lines
//! instead of re-shaping the entire document.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::rc::Rc;

use rune::text::RichLayoutOptions;
use rune::{Direction, TextStyle};

use super::gutter_caches_slot;
use crate::syntax::hash_of;

/// Byte budget for cached soft-wrap visual row counts per runtime.
pub(super) const WRAP_ROWS_BUDGET: usize = 512 * 1024;
/// Maximum distinct documents retained per `(style, width_bits, wrap_anywhere, font_epoch)` bucket.
const MAX_DOCS_PER_CONFIG: usize = 8;
/// Above this many changed logical lines (cold load, width resize, large paste/unfold), measure
/// the contiguous changed slice in one batched `measure_lines_with` call instead of per-line calls.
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
pub(super) fn take_measured_logical_lines() -> usize {
    MEASURED_LOGICAL_LINES.with(|c| c.replace(0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LineKey {
    hash: u64,
    byte_len: u32,
}

/// Measured per-logical-line visual row count and exact unrounded vertical heights.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LineRowMetrics {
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

/// Compact per-logical-line cache entry (16 bytes/line) paired with sparse height overrides.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LineWrapMeta {
    hash: u64,
    byte_len: u32,
    visual_rows: u32,
}

impl LineWrapMeta {
    #[inline]
    fn matches(self, key: LineKey) -> bool {
        self.hash == key.hash && self.byte_len == key.byte_len
    }
}

/// Shared handle to compact per-line visual row counts and sparse height overrides.
///
/// Uniform lines take 16 bytes/line in `lines` and 0 bytes in `height_overrides`; only lines whose
/// exact unrounded `(line_height, first_subrow_height)` differ from `(visual_rows * default_row_height,
/// default_row_height)` appear in the sorted `height_overrides` slice.
#[derive(Clone)]
pub(in crate::code_editor) struct CachedLineMetrics {
    lines: Rc<[LineWrapMeta]>,
    default_row_height: f32,
    /// Sorted by ascending 0-based logical line index: `(line_idx, line_height, first_subrow_height)`.
    height_overrides: Rc<[(u32, f32, f32)]>,
}

impl CachedLineMetrics {
    #[inline]
    pub(in crate::code_editor) fn line_count(&self) -> usize {
        self.lines.len()
    }

    #[inline]
    pub(in crate::code_editor) fn visual_rows(&self, idx: usize) -> usize {
        self.lines[idx].visual_rows.max(1) as usize
    }

    #[inline]
    pub(in crate::code_editor) fn total_rows(&self) -> usize {
        self.lines.iter().map(|m| m.visual_rows.max(1) as usize).sum()
    }

    #[inline]
    pub(in crate::code_editor) fn default_row_height(&self) -> f32 {
        self.default_row_height
    }

    #[inline]
    pub(in crate::code_editor) fn height_overrides(&self) -> &[(u32, f32, f32)] {
        &self.height_overrides
    }

    #[inline]
    pub(in crate::code_editor) fn has_inflated(&self, line_px: f32) -> bool {
        if !line_px.is_finite() || line_px <= 0.0 {
            return false;
        }
        self.default_row_height > line_px + 0.25
            || self.height_overrides.iter().any(|&(idx, lh, fh)| {
                let r = self.visual_rows(idx as usize) as f32;
                lh > r * line_px + 0.25 || fh > line_px + 0.25
            })
    }
}

#[derive(Clone)]
struct WrapRowsDoc {
    doc_hash: u64,
    edges: [u64; 2],
    byte_len: usize,
    line_count: usize,
    line_starts_hash: u64,
    cached: CachedLineMetrics,
}

impl WrapRowsDoc {
    #[inline]
    fn identity(&self) -> (u64, [u64; 2], usize, usize, u64) {
        (self.doc_hash, self.edges, self.byte_len, self.line_count, self.line_starts_hash)
    }

    fn estimated_bytes(&self) -> usize {
        self.cached
            .lines
            .len()
            .saturating_mul(size_of::<LineWrapMeta>())
            .saturating_add(self.cached.height_overrides.len().saturating_mul(size_of::<(u32, f32, f32)>()))
            .saturating_add(96)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct WrapRowsConfig {
    style: TextStyle,
    width_bits: Option<u32>,
    wrap_anywhere: bool,
    font_epoch: u64,
}

pub(super) struct WrapRowsBucket {
    config: WrapRowsConfig,
    /// Most-recently-used document at the back (`entries.last()`).
    entries: Vec<WrapRowsDoc>,
}

/// Counts visual lines per logical line at `wrap_width` points using Parley's own line breaker,
/// incrementally reusing unchanged prefix/suffix logical lines from the per-runtime cache keyed by
/// style, exact width, wrap mode, and font epoch.
#[cfg(test)]
pub(in crate::code_editor) fn visual_rows_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: f32,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> Rc<[usize]> {
    let cached = line_metrics_per_logical_line(display_text, line_count, style, Some(wrap_width), wrap_anywhere, line_starts);
    cached.lines.iter().map(|m| m.visual_rows.max(1) as usize).collect()
}

/// Incrementally measures compact per-logical-line visual row counts and sparse exact unrounded
/// heights at optional `wrap_width` points, reusing unchanged prefix/suffix lines from cache.
pub(in crate::code_editor) fn line_metrics_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    let line_px = style.line_px();
    if display_text.is_empty() {
        return CachedLineMetrics {
            lines: std::iter::repeat_n(LineWrapMeta { hash: 0, byte_len: 0, visual_rows: 1 }, line_count).collect(),
            default_row_height: line_px,
            height_overrides: Rc::from([]),
        };
    }
    let width_bits = wrap_width.map(|w| if w == 0.0 { 0u32 } else { w.to_bits() });
    let wrap_anywhere = wrap_width.is_some() && wrap_anywhere;
    let font_epoch = rune::text::font_epoch();
    let line_starts_hash = hash_line_starts(line_starts);
    let config = WrapRowsConfig { style, width_bits, wrap_anywhere, font_epoch };
    let config_key = hash_of((style, width_bits, wrap_anywhere, font_epoch));
    let doc_hash = hash_of((line_count, line_starts_hash, display_text));
    let edges = text_edges(display_text.as_bytes());
    let target_id = (doc_hash, edges, display_text.len(), line_count, line_starts_hash);

    let caches = gutter_caches_slot();
    let candidates: Vec<WrapRowsDoc> = {
        let mut guard = caches.borrow_mut();
        if let Some(bucket) = guard.wrap_rows.get(&config_key).filter(|b| b.config == config) {
            if let Some(hit) = bucket.entries.iter().find(|e| e.identity() == target_id) {
                return hit.cached.clone();
            }
            bucket.entries.clone()
        } else {
            Vec::new()
        }
    };

    let mut options = RichLayoutOptions::new().direction(Direction::Ltr);
    if wrap_anywhere {
        options = options.wrap_anywhere();
    }
    let Some(ranges) = logical_line_ranges(display_text, line_count, line_starts) else {
        return full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts);
    };

    let mut new_keys = Vec::with_capacity(line_count);
    for r in &ranges {
        new_keys.push(line_key(&display_text[r.start..r.end]));
    }

    // Pick the cached document under the same `(style, width_bits, wrap_anywhere, font_epoch)` that shares the
    // most leading + trailing logical lines.
    let mut best: Option<(usize, usize, usize)> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let old = &cand.cached.lines;
        if old.is_empty() {
            continue;
        }
        if !old[0].matches(new_keys[0]) && !old[old.len() - 1].matches(new_keys[line_count - 1]) {
            continue;
        }
        let (prefix, suffix) = common_prefix_suffix(old, &new_keys);
        let matched = prefix + suffix;
        if matched > 0 && best.is_none_or(|(_, bp, bs)| matched > bp + bs) {
            best = Some((idx, prefix, suffix));
        }
    }

    let (prefix, suffix, old_doc, replace_id) = match best {
        Some((cand_idx, prefix, suffix)) => {
            let cand = &candidates[cand_idx];
            let max_lines = cand.cached.lines.len().max(line_count);
            let len_delta = cand.cached.lines.len().abs_diff(line_count);
            let replace_id = ((prefix + suffix).saturating_mul(2) >= max_lines && len_delta <= 4)
                .then(|| cand.identity());
            (prefix, suffix, Some(&cand.cached), replace_id)
        }
        None => (0, 0, None, None),
    };

    let lo = prefix;
    let hi = line_count - suffix;
    let changed = measure_changed_range(display_text, &ranges, lo, hi, style, wrap_width, options);

    let mut default_row_height = if let Some(old) = old_doc {
        old.default_row_height
    } else {
        modal_row_height(changed.iter().map(|m| m.first_subrow_height), line_px)
    };

    let mut new_meta = Vec::with_capacity(line_count);
    let mut new_overrides: Vec<(u32, f32, f32)> = Vec::new();
    if let Some(old) = old_doc
        && prefix > 0
    {
        new_meta.extend_from_slice(&old.lines[..prefix]);
        for &(oi, lh, fh) in old.height_overrides.iter() {
            if (oi as usize) < prefix {
                new_overrides.push((oi, lh, fh));
            } else {
                break;
            }
        }
    }
    for (offset, &lm) in changed.iter().enumerate() {
        let idx = lo + offset;
        let key = new_keys[idx];
        let vis = lm.visual_rows.max(1);
        new_meta.push(LineWrapMeta { hash: key.hash, byte_len: key.byte_len, visual_rows: vis });
        let expected_lh = (f64::from(vis) * f64::from(default_row_height)) as f32;
        if ((lm.line_height - expected_lh).abs() > 1e-4 || (lm.first_subrow_height - default_row_height).abs() > 1e-4)
            && let Ok(idx_u32) = u32::try_from(idx)
        {
            new_overrides.push((idx_u32, lm.line_height, lm.first_subrow_height));
        }
    }
    if let Some(old) = old_doc
        && suffix > 0
    {
        let old_tail_start = old.lines.len() - suffix;
        new_meta.extend_from_slice(&old.lines[old_tail_start..]);
        let start_pos = old.height_overrides.partition_point(|&(oi, _, _)| (oi as usize) < old_tail_start);
        for &(oi, lh, fh) in &old.height_overrides[start_pos..] {
            let new_idx = hi + (oi as usize - old_tail_start);
            if let Ok(idx_u32) = u32::try_from(new_idx) {
                new_overrides.push((idx_u32, lh, fh));
            }
        }
    }

    rebase_overrides_if_dense(&new_meta, &mut default_row_height, &mut new_overrides, line_px);
    let cached = CachedLineMetrics {
        lines: new_meta.into(),
        default_row_height,
        height_overrides: new_overrides.into(),
    };
    let doc = WrapRowsDoc {
        doc_hash,
        edges,
        byte_len: display_text.len(),
        line_count,
        line_starts_hash,
        cached: cached.clone(),
    };
    let doc_bytes = doc.estimated_bytes();
    if doc_bytes <= WRAP_ROWS_BUDGET {
        let mut guard = caches.borrow_mut();
        let mut entries = guard
            .wrap_rows
            .get(&config_key)
            .filter(|b| b.config == config)
            .map(|b| b.entries.clone())
            .unwrap_or_default();
        if let Some(old_id) = replace_id
            && let Some(pos) = entries.iter().position(|e| e.identity() == old_id)
        {
            entries.remove(pos);
        }
        if let Some(pos) = entries.iter().position(|e| e.identity() == target_id) {
            entries.remove(pos);
        }
        entries.push(doc);
        while entries.len() > MAX_DOCS_PER_CONFIG {
            entries.remove(0);
        }
        let mut total_bytes: usize = entries.iter().map(WrapRowsDoc::estimated_bytes).sum();
        while total_bytes > WRAP_ROWS_BUDGET && entries.len() > 1 {
            let dropped = entries.remove(0);
            total_bytes = total_bytes.saturating_sub(dropped.estimated_bytes());
        }
        guard.wrap_rows.insert(config_key, WrapRowsBucket { config, entries }, total_bytes);
        guard.wrap_rows.evict_lru_to(WRAP_ROWS_BUDGET, &config_key);
    }
    cached
}

fn hash_line_starts(line_starts: Option<&[usize]>) -> u64 {
    match line_starts {
        None => 0,
        Some(starts) => {
            let base = starts[0];
            let mut h = DefaultHasher::new();
            starts.len().hash(&mut h);
            for &s in starts {
                s.saturating_sub(base).hash(&mut h);
            }
            h.finish() | 1
        }
    }
}

#[inline]
fn text_edges(bytes: &[u8]) -> [u64; 2] {
    let mut head = [0u8; 8];
    let mut tail = [0u8; 8];
    let n = bytes.len().min(8);
    head[..n].copy_from_slice(&bytes[..n]);
    tail[..n].copy_from_slice(&bytes[bytes.len() - n..]);
    [u64::from_le_bytes(head), u64::from_le_bytes(tail)]
}

#[inline]
fn line_key(line: &str) -> LineKey {
    let mut h = DefaultHasher::new();
    line.hash(&mut h);
    LineKey { hash: h.finish(), byte_len: line.len().min(u32::MAX as usize) as u32 }
}

fn common_prefix_suffix(old: &[LineWrapMeta], new: &[LineKey]) -> (usize, usize) {
    let min_len = old.len().min(new.len());
    let prefix = old.iter().zip(new.iter()).take_while(|(o, n)| o.matches(**n)).count();
    let max_suffix = min_len - prefix;
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take(max_suffix)
        .take_while(|(o, n)| o.matches(**n))
        .count();
    (prefix, suffix)
}

/// Computes each logical line's byte range inside `display_text` with a single trailing `\n` or
/// `\r\n` stripped. Returns `None` only if caller-provided `line_starts` land off a UTF-8 char
/// boundary.
fn logical_line_ranges(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
) -> Option<Vec<Range<usize>>> {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    let mut ranges = Vec::with_capacity(line_count);
    if let Some(starts) = line_starts {
        let base = starts[0];
        for i in 0..line_count {
            let s = starts[i].saturating_sub(base).min(len);
            let raw_e = if i + 1 < line_count { starts[i + 1].saturating_sub(base).min(len) } else { len };
            let mut e = raw_e.max(s);
            if e > s && bytes[e - 1] == b'\n' {
                e -= 1;
                if e > s && bytes[e - 1] == b'\r' {
                    e -= 1;
                }
            }
            if !display_text.is_char_boundary(s) || !display_text.is_char_boundary(e) {
                return None;
            }
            ranges.push(s..e);
        }
        return Some(ranges);
    }

    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let end = if idx > start && bytes[idx - 1] == b'\r' { idx - 1 } else { idx };
            ranges.push(start..end);
            start = idx + 1;
            if ranges.len() == line_count {
                return Some(ranges);
            }
        }
    }
    if ranges.len() < line_count {
        ranges.push(start..len);
    }
    while ranges.len() < line_count {
        ranges.push(len..len);
    }
    Some(ranges)
}

/// Picks the dominant (modal) positive finite row height by `f32::to_bits()` frequency,
/// falling back to `fallback` when empty.
fn modal_row_height(heights: impl Iterator<Item = f32>, fallback: f32) -> f32 {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for h in heights {
        if h.is_finite() && h > 0.0 {
            *counts.entry(h.to_bits()).or_insert(0) += 1;
        }
    }
    let fallback_bits = fallback.to_bits();
    counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| {
            ca.cmp(&cb)
                .then_with(|| (ba == fallback_bits).cmp(&(bb == fallback_bits)))
                .then_with(|| bb.cmp(&ba))
        })
        .map_or(fallback, |(bits, _)| f32::from_bits(bits))
}

/// When sparse `overrides` grow past half the document (e.g. a file that started with a tall CJK
/// line and later gained thousands of ASCII lines), switches `default_row_height` to the dominant
/// row height across all lines and rebases `overrides` cleanly.
fn rebase_overrides_if_dense(
    lines: &[LineWrapMeta],
    default_row_height: &mut f32,
    overrides: &mut Vec<(u32, f32, f32)>,
    line_px: f32,
) {
    if overrides.len() <= lines.len() / 2 {
        return;
    }
    let old_default = *default_row_height;
    let mut counts: HashMap<u32, usize> = HashMap::new();
    let non_overridden = lines.len().saturating_sub(overrides.len());
    if non_overridden > 0 && old_default.is_finite() && old_default > 0.0 {
        counts.insert(old_default.to_bits(), non_overridden);
    }
    for &(_, _, fh) in overrides.iter() {
        if fh.is_finite() && fh > 0.0 {
            *counts.entry(fh.to_bits()).or_insert(0) += 1;
        }
    }
    let fallback_bits = line_px.to_bits();
    let new_default = counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| {
            ca.cmp(&cb)
                .then_with(|| (ba == fallback_bits).cmp(&(bb == fallback_bits)))
                .then_with(|| bb.cmp(&ba))
        })
        .map_or(line_px, |(bits, _)| f32::from_bits(bits));
    if new_default.to_bits() == old_default.to_bits() {
        return;
    }
    let mut rebased = Vec::new();
    let mut ov_idx = 0usize;
    for (idx, meta) in lines.iter().enumerate() {
        let vis = meta.visual_rows.max(1);
        let (lh, fh) = if let Some(&(oi, olh, ofh)) = overrides.get(ov_idx)
            && oi as usize == idx
        {
            ov_idx += 1;
            (olh, ofh)
        } else {
            ((f64::from(vis) * f64::from(old_default)) as f32, old_default)
        };
        let expected_lh = (f64::from(vis) * f64::from(new_default)) as f32;
        if ((lh - expected_lh).abs() > 1e-4 || (fh - new_default).abs() > 1e-4)
            && let Ok(idx_u32) = u32::try_from(idx)
        {
            rebased.push((idx_u32, lh, fh));
        }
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

fn measure_changed_range(
    display_text: &str,
    ranges: &[Range<usize>],
    lo: usize,
    hi: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<LineRowMetrics> {
    let count = hi.saturating_sub(lo);
    if count == 0 {
        return Vec::new();
    }
    let line_px = style.line_px();
    if count > BATCH_MEASURE_THRESHOLD && ranges[lo..hi].windows(2).all(|w| w[0].end < w[1].start) {
        let slice_start = ranges[lo].start;
        let slice_end = ranges[hi - 1].end;
        let sub = &display_text[slice_start..slice_end];
        if sub.is_empty() {
            return vec![LineRowMetrics::uniform(1, line_px); count];
        }
        record_measured_lines(count);
        let lines = rune::text::measure_line_metrics_with(sub, style, wrap_width, options);
        let mut per_line: Vec<Vec<f32>> = vec![Vec::new(); count];
        let sub_bytes = sub.as_bytes();
        let trailing_nl = sub_bytes.last() == Some(&b'\n');
        let last_rel = ranges[hi - 1].start - slice_start;
        let mut rel_idx = 0usize;
        for line in lines {
            let start = line.range.start.min(sub_bytes.len());
            if line.range.is_empty() && start == sub_bytes.len() && trailing_nl && last_rel < sub_bytes.len() {
                continue;
            }
            while rel_idx + 1 < count && ranges[lo + rel_idx + 1].start - slice_start <= start {
                rel_idx += 1;
            }
            per_line[rel_idx].push(exact_subrow_height(&line, line_px));
        }
        return per_line.iter().map(|s| metrics_from_subrows(s, line_px)).collect();
    }

    let mut out = Vec::with_capacity(count);
    let mut subrows = Vec::new();
    for r in &ranges[lo..hi] {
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
    out
}

/// Full-document fallback used only when caller-provided `line_starts` land mid-UTF-8-codepoint.
fn full_measure_rows(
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
    let mut meta = Vec::with_capacity(line_count);
    let mut overrides = Vec::new();
    for (idx, &m) in measured.iter().enumerate() {
        let vis = m.visual_rows.max(1);
        meta.push(LineWrapMeta { hash: 0, byte_len: 0, visual_rows: vis });
        let expected_lh = (f64::from(vis) * f64::from(default_row_height)) as f32;
        if ((m.line_height - expected_lh).abs() > 1e-4 || (m.first_subrow_height - default_row_height).abs() > 1e-4)
            && let Ok(idx_u32) = u32::try_from(idx)
        {
            overrides.push((idx_u32, m.line_height, m.first_subrow_height));
        }
    }
    CachedLineMetrics { lines: meta.into(), default_row_height, height_overrides: overrides.into() }
}
