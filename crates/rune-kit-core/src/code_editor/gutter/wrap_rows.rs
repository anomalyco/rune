//! Incremental per-logical-line soft-wrap visual-row counting and bounded caching for
//! [`super::GutterPlan`].
//!
//! Caches compact per-logical-line `(hash, byte_len, visual_rows)` entries (16 bytes/line) paired
//! with sparse height overrides per `(style, exact wrap_width, wrap_anywhere, font_epoch)`
//! configuration and diffs edits via common prefix/suffix matching so single-line edits re-measure
//! only the `1..=2` changed logical lines instead of re-shaping the entire document.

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
/// Above this many changed logical lines, measure the contiguous changed slice in one batched call.
const BATCH_MEASURE_THRESHOLD: usize = 8;
const MAX_SCRATCH_CAP: usize = 4096;

#[derive(Default)]
struct WrapRowsScratch {
    ranges: Vec<Range<usize>>,
    keys: Vec<LineKey>,
    changed: Vec<LineRowMetrics>,
}

thread_local! {
    static WRAP_SCRATCH: std::cell::RefCell<WrapRowsScratch> = std::cell::RefCell::new(WrapRowsScratch::default());
}

fn take_scratch() -> WrapRowsScratch {
    WRAP_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default())
        .unwrap_or_default()
}

fn return_scratch(mut s: WrapRowsScratch) {
    s.ranges.clear();
    s.keys.clear();
    s.changed.clear();
    if s.ranges.capacity() > MAX_SCRATCH_CAP { s.ranges = Vec::new(); }
    if s.keys.capacity() > MAX_SCRATCH_CAP { s.keys = Vec::new(); }
    if s.changed.capacity() > MAX_SCRATCH_CAP { s.changed = Vec::new(); }
    WRAP_SCRATCH.try_with(|cell| { if let Ok(mut slot) = cell.try_borrow_mut() { *slot = s; } }).ok();
}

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
#[derive(Clone)]
pub(in crate::code_editor) struct CachedLineMetrics {
    lines: Rc<[LineWrapMeta]>,
    default_row_height: f32,
    /// Sorted by ascending 0-based logical line index: `(line_idx, line_height, first_subrow_height)`.
    height_overrides: Rc<[(u32, f32, f32)]>,
}

impl CachedLineMetrics {
    fn empty_uniform(line_count: usize, line_px: f32) -> Self {
        Self {
            lines: std::iter::repeat_n(LineWrapMeta { hash: 0, byte_len: 0, visual_rows: 1 }, line_count).collect(),
            default_row_height: line_px,
            height_overrides: Rc::from([]),
        }
    }

    #[inline]
    pub(in crate::code_editor) fn line_count(&self) -> usize { self.lines.len() }

    #[inline]
    pub(in crate::code_editor) fn visual_rows(&self, idx: usize) -> usize { self.lines[idx].visual_rows.max(1) as usize }

    #[inline]
    pub(in crate::code_editor) fn total_rows(&self) -> usize {
        self.lines.iter().map(|m| m.visual_rows.max(1) as usize).sum()
    }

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
        if self.default_row_height.to_bits() != other.default_row_height.to_bits()
            || self.lines.len() != other.lines.len()
        {
            return false;
        }
        let ov_same = Rc::ptr_eq(&self.height_overrides, &other.height_overrides)
            || (self.height_overrides.len() == other.height_overrides.len()
                && self.height_overrides.iter().zip(other.height_overrides.iter()).all(|(a, b)| {
                    a.0 == b.0 && a.1.to_bits() == b.1.to_bits() && a.2.to_bits() == b.2.to_bits()
                }));
        ov_same
            && (Rc::ptr_eq(&self.lines, &other.lines)
                || self.lines.iter().zip(other.lines.iter()).all(|(a, b)| a.visual_rows == b.visual_rows))
    }

    #[inline]
    fn override_at(&self, idx: usize) -> Option<(f32, f32)> {
        let key = u32::try_from(idx).ok()?;
        self.height_overrides
            .binary_search_by_key(&key, |&(i, _, _)| i)
            .ok()
            .map(|p| (self.height_overrides[p].1, self.height_overrides[p].2))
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

#[inline]
fn layout_options(wrap_width: Option<f32>, wrap_anywhere: bool) -> RichLayoutOptions {
    let mut opts = RichLayoutOptions::new().direction(Direction::Ltr);
    if wrap_width.is_some() && wrap_anywhere {
        opts = opts.wrap_anywhere();
    }
    opts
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
    if ((lh - expected_lh).abs() > 1e-4 || (fh - default_h).abs() > 1e-4)
        && let Ok(idx_u32) = u32::try_from(idx)
    {
        out.push((idx_u32, lh, fh));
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
    cached.lines.iter().map(|m| m.visual_rows.max(1) as usize).collect()
}

/// Uncached counterpart of [`line_metrics_per_logical_line`] for `.secure()` editors: measures
/// line metrics directly without reading, writing, or retaining plaintext in caches or scratch.
pub(super) fn line_metrics_per_logical_line_uncached(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> CachedLineMetrics {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    if display_text.is_empty() {
        return CachedLineMetrics::empty_uniform(line_count, style.line_px());
    }
    let options = layout_options(wrap_width, wrap_anywhere);
    full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts)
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
        return CachedLineMetrics::empty_uniform(line_count, line_px);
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

    let options = layout_options(wrap_width, wrap_anywhere);
    let mut scratch = take_scratch();
    if !logical_line_ranges_into(display_text, line_count, line_starts, &mut scratch.ranges) {
        return_scratch(scratch);
        return full_measure_rows(display_text, line_count, style, wrap_width, options, line_starts);
    }

    scratch.keys.clear();
    scratch.keys.reserve(line_count.saturating_sub(scratch.keys.capacity()));
    for r in &scratch.ranges {
        scratch.keys.push(line_key(&display_text[r.start..r.end]));
    }

    let mut best: Option<(usize, usize, usize)> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let old = &cand.cached.lines;
        if old.is_empty()
            || (!old[0].matches(scratch.keys[0]) && !old[old.len() - 1].matches(scratch.keys[line_count - 1]))
        {
            continue;
        }
        let (prefix, suffix) = common_prefix_suffix(old, &scratch.keys);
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
    measure_changed_range_into(display_text, &scratch.ranges, lo, hi, style, wrap_width, options, &mut scratch.changed);

    let mut default_row_height = if let Some(old) = old_doc {
        old.default_row_height
    } else {
        modal_row_height(scratch.changed.iter().map(|m| m.first_subrow_height), line_px)
    };

    let overrides_unchanged = old_doc.is_some_and(|old| {
        old.lines.len() == line_count
            && scratch.changed.iter().enumerate().all(|(offset, &lm)| {
                let idx = lo + offset;
                let vis = lm.visual_rows.max(1);
                if vis != old.lines[idx].visual_rows {
                    return false;
                }
                let expected_lh = (f64::from(vis) * f64::from(default_row_height)) as f32;
                let need_ov = (lm.line_height - expected_lh).abs() > 1e-4
                    || (lm.first_subrow_height - default_row_height).abs() > 1e-4;
                match (old.override_at(idx), need_ov) {
                    (None, false) => true,
                    (Some((olh, ofh)), true) => {
                        olh.to_bits() == lm.line_height.to_bits() && ofh.to_bits() == lm.first_subrow_height.to_bits()
                    }
                    _ => false,
                }
            })
    });

    let mut new_meta = Vec::with_capacity(line_count);
    let height_overrides: Rc<[(u32, f32, f32)]> = if let Some(old) = old_doc.filter(|_| overrides_unchanged) {
        if prefix > 0 {
            new_meta.extend_from_slice(&old.lines[..prefix]);
        }
        for (offset, &lm) in scratch.changed.iter().enumerate() {
            let key = scratch.keys[lo + offset];
            new_meta.push(LineWrapMeta { hash: key.hash, byte_len: key.byte_len, visual_rows: lm.visual_rows.max(1) });
        }
        if suffix > 0 {
            new_meta.extend_from_slice(&old.lines[old.lines.len() - suffix..]);
        }
        Rc::clone(&old.height_overrides)
    } else {
        let mut new_overrides: Vec<(u32, f32, f32)> = Vec::new();
        if let Some(old) = old_doc
            && prefix > 0
        {
            new_meta.extend_from_slice(&old.lines[..prefix]);
            for &(oi, lh, fh) in old.height_overrides.iter() {
                if (oi as usize) < prefix { new_overrides.push((oi, lh, fh)); } else { break; }
            }
        }
        for (offset, &lm) in scratch.changed.iter().enumerate() {
            let idx = lo + offset;
            let key = scratch.keys[idx];
            let vis = lm.visual_rows.max(1);
            new_meta.push(LineWrapMeta { hash: key.hash, byte_len: key.byte_len, visual_rows: vis });
            push_override_if_needed(idx, vis, lm.line_height, lm.first_subrow_height, default_row_height, &mut new_overrides);
        }
        if let Some(old) = old_doc
            && suffix > 0
        {
            let old_tail_start = old.lines.len() - suffix;
            new_meta.extend_from_slice(&old.lines[old_tail_start..]);
            let start_pos = old.height_overrides.partition_point(|&(oi, _, _)| (oi as usize) < old_tail_start);
            for &(oi, lh, fh) in &old.height_overrides[start_pos..] {
                if let Ok(idx_u32) = u32::try_from(hi + (oi as usize - old_tail_start)) {
                    new_overrides.push((idx_u32, lh, fh));
                }
            }
        }
        rebase_overrides_if_dense(&new_meta, &mut default_row_height, &mut new_overrides, line_px);
        new_overrides.into()
    };
    return_scratch(scratch);

    let cached = CachedLineMetrics { lines: new_meta.into(), default_row_height, height_overrides };
    let doc = WrapRowsDoc {
        doc_hash,
        edges,
        byte_len: display_text.len(),
        line_count,
        line_starts_hash,
        cached: cached.clone(),
    };
    if doc.estimated_bytes() <= WRAP_ROWS_BUDGET {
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
            total_bytes = total_bytes.saturating_sub(entries.remove(0).estimated_bytes());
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

/// Populates `ranges` with each logical line's byte range inside `display_text` with a single
/// trailing `\n` or `\r\n` stripped. Returns `false` if `line_starts` land mid-UTF-8-codepoint.
fn logical_line_ranges_into(
    display_text: &str,
    line_count: usize,
    line_starts: Option<&[usize]>,
    ranges: &mut Vec<Range<usize>>,
) -> bool {
    let bytes = display_text.as_bytes();
    let len = bytes.len();
    ranges.clear();
    ranges.reserve(line_count.saturating_sub(ranges.capacity()));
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
                return false;
            }
            ranges.push(s..e);
        }
        return true;
    }

    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let end = if idx > start && bytes[idx - 1] == b'\r' { idx - 1 } else { idx };
            ranges.push(start..end);
            start = idx + 1;
            if ranges.len() == line_count {
                return true;
            }
        }
    }
    if ranges.len() < line_count {
        ranges.push(start..len);
    }
    while ranges.len() < line_count {
        ranges.push(len..len);
    }
    true
}

fn pick_modal_bits(counts: HashMap<u32, usize>, fallback: f32) -> f32 {
    let fb = fallback.to_bits();
    counts
        .into_iter()
        .max_by(|&(ba, ca), &(bb, cb)| ca.cmp(&cb).then_with(|| (ba == fb).cmp(&(bb == fb))).then_with(|| bb.cmp(&ba)))
        .map_or(fallback, |(bits, _)| f32::from_bits(bits))
}

fn modal_row_height(heights: impl Iterator<Item = f32>, fallback: f32) -> f32 {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for h in heights {
        if h.is_finite() && h > 0.0 {
            *counts.entry(h.to_bits()).or_insert(0) += 1;
        }
    }
    pick_modal_bits(counts, fallback)
}

/// Rebases dense sparse overrides (`> lines.len() / 2`) onto the dominant row height across all lines.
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
    let new_default = pick_modal_bits(counts, line_px);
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
        push_override_if_needed(idx, vis, lh, fh, new_default, &mut rebased);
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

#[allow(clippy::too_many_arguments)]
fn measure_changed_range_into(
    display_text: &str,
    ranges: &[Range<usize>],
    lo: usize,
    hi: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    options: RichLayoutOptions,
    out: &mut Vec<LineRowMetrics>,
) {
    out.clear();
    let count = hi.saturating_sub(lo);
    if count == 0 {
        return;
    }
    let line_px = style.line_px();
    if count > BATCH_MEASURE_THRESHOLD && ranges[lo..hi].windows(2).all(|w| w[0].end < w[1].start) {
        let slice_start = ranges[lo].start;
        let sub = &display_text[slice_start..ranges[hi - 1].end];
        if sub.is_empty() {
            out.resize(count, LineRowMetrics::uniform(1, line_px));
            return;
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
        out.extend(per_line.iter().map(|s| metrics_from_subrows(s, line_px)));
        return;
    }

    out.reserve(count.saturating_sub(out.capacity()));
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
}

/// Full-document fallback used when `line_starts` land mid-UTF-8-codepoint or for `.secure()` editors.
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
        push_override_if_needed(idx, vis, m.line_height, m.first_subrow_height, default_row_height, &mut overrides);
    }
    CachedLineMetrics { lines: meta.into(), default_row_height, height_overrides: overrides.into() }
}
