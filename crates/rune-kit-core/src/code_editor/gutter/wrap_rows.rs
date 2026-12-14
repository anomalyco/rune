//! Incremental per-logical-line soft-wrap visual-row counting and bounded caching for
//! [`super::GutterPlan`].
//!
//! Caches compact per-logical-line `(hash, byte_len, visual_rows)` entries per
//! `(style, exact wrap_width, wrap_anywhere, font_epoch)` configuration and diffs edits via common
//! prefix/suffix matching so single-line edits re-measure only the `1..=2` changed logical lines
//! instead of re-shaping the entire document.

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

/// Measured per-logical-line visual row count and vertical heights cached incrementally across edits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::code_editor) struct LineRowMetrics {
    pub(in crate::code_editor) visual_rows: u32,
    pub(in crate::code_editor) line_height: f32,
    pub(in crate::code_editor) first_subrow_height: f32,
}

impl LineRowMetrics {
    #[inline]
    pub(in crate::code_editor) fn uniform(rows: u32, line_px: f32) -> Self {
        let r = rows.max(1);
        Self { visual_rows: r, line_height: r as f32 * line_px, first_subrow_height: line_px }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct LineWrapMeta {
    hash: u64,
    byte_len: u32,
    metrics: LineRowMetrics,
}

impl LineWrapMeta {
    #[inline]
    fn matches(self, key: LineKey) -> bool {
        self.hash == key.hash && self.byte_len == key.byte_len
    }
}

#[derive(Clone)]
struct WrapRowsDoc {
    doc_hash: u64,
    edges: [u64; 2],
    byte_len: usize,
    line_count: usize,
    line_starts_hash: u64,
    lines: Rc<[LineWrapMeta]>,
    rows: Rc<[usize]>,
    metrics: Rc<[LineRowMetrics]>,
}

impl WrapRowsDoc {
    #[inline]
    fn identity(&self) -> (u64, [u64; 2], usize, usize, u64) {
        (self.doc_hash, self.edges, self.byte_len, self.line_count, self.line_starts_hash)
    }

    fn estimated_bytes(&self) -> usize {
        self.lines
            .len()
            .saturating_mul(size_of::<LineWrapMeta>())
            .saturating_add(self.rows.len().saturating_mul(size_of::<usize>()))
            .saturating_add(self.metrics.len().saturating_mul(size_of::<LineRowMetrics>()))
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
    cached_wrap_doc(display_text, line_count, style, Some(wrap_width), wrap_anywhere, line_starts).0
}

/// Incrementally measures per-logical-line visual row count, total height, and first-subrow height
/// at optional `wrap_width` points, reusing unchanged prefix/suffix lines from the per-runtime cache.
pub(in crate::code_editor) fn line_metrics_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> Rc<[LineRowMetrics]> {
    cached_wrap_doc(display_text, line_count, style, wrap_width, wrap_anywhere, line_starts).1
}

fn cached_wrap_doc(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> (Rc<[usize]>, Rc<[LineRowMetrics]>) {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    let line_px = style.line_px();
    if display_text.is_empty() {
        let rows: Rc<[usize]> = std::iter::repeat_n(1usize, line_count).collect();
        let metrics: Rc<[LineRowMetrics]> = std::iter::repeat_n(LineRowMetrics::uniform(1, line_px), line_count).collect();
        return (rows, metrics);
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
                return (hit.rows.clone(), hit.metrics.clone());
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
        let old = &cand.lines;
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

    let (prefix, suffix, old_ref, replace_id) = match best {
        Some((cand_idx, prefix, suffix)) => {
            let cand = &candidates[cand_idx];
            let max_lines = cand.lines.len().max(line_count);
            let len_delta = cand.lines.len().abs_diff(line_count);
            let replace_id = ((prefix + suffix).saturating_mul(2) >= max_lines && len_delta <= 4)
                .then(|| cand.identity());
            (prefix, suffix, Some(cand.lines.as_ref()), replace_id)
        }
        None => (0, 0, None, None),
    };

    let lo = prefix;
    let hi = line_count - suffix;
    let changed = measure_changed_range(display_text, &ranges, lo, hi, style, wrap_width, options);

    let mut new_meta = Vec::with_capacity(line_count);
    let mut counts = Vec::with_capacity(line_count);
    let mut line_metrics = Vec::with_capacity(line_count);
    if let Some(old) = old_ref
        && prefix > 0
    {
        for &m in &old[..prefix] {
            new_meta.push(m);
            counts.push(m.metrics.visual_rows as usize);
            line_metrics.push(m.metrics);
        }
    }
    for (offset, &lm) in changed.iter().enumerate() {
        let key = new_keys[lo + offset];
        new_meta.push(LineWrapMeta { hash: key.hash, byte_len: key.byte_len, metrics: lm });
        counts.push(lm.visual_rows as usize);
        line_metrics.push(lm);
    }
    if let Some(old) = old_ref
        && suffix > 0
    {
        let tail_start = old.len() - suffix;
        for &m in &old[tail_start..] {
            new_meta.push(m);
            counts.push(m.metrics.visual_rows as usize);
            line_metrics.push(m.metrics);
        }
    }

    let rows: Rc<[usize]> = counts.into();
    let metrics: Rc<[LineRowMetrics]> = line_metrics.into();
    let doc = WrapRowsDoc {
        doc_hash,
        edges,
        byte_len: display_text.len(),
        line_count,
        line_starts_hash,
        lines: new_meta.into(),
        rows: rows.clone(),
        metrics: metrics.clone(),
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
    (rows, metrics)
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

fn metrics_from_subrows(subrows: &[(f32, f32)], line_px: f32) -> LineRowMetrics {
    if subrows.is_empty() {
        return LineRowMetrics::uniform(1, line_px);
    }
    let mut prev_y = 0.0f32;
    let mut cursor_y = 0.0f32;
    let mut first_y = 0.0f32;
    let mut first_h = line_px;
    for (idx, &(bmin, bmax)) in subrows.iter().enumerate() {
        let raw_y = if bmin.is_finite() { bmin.max(0.0) } else { cursor_y };
        let y = if idx == 0 { raw_y } else { raw_y.max(prev_y) };
        let raw_h = if bmax.is_finite() { bmax - raw_y } else { f32::NAN };
        let h = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_px };
        if idx == 0 {
            first_y = y;
            first_h = h;
        }
        prev_y = y;
        cursor_y = cursor_y.max(y + h);
    }
    let line_height = (cursor_y - first_y).max(0.0);
    LineRowMetrics {
        visual_rows: subrows.len().min(u32::MAX as usize) as u32,
        line_height: if line_height > 0.0 { line_height } else { line_px },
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
        let mut per_line: Vec<Vec<(f32, f32)>> = vec![Vec::new(); count];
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
            per_line[rel_idx].push((line.block_min, line.block_max));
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
            subrows.extend(measured.into_iter().map(|l| (l.block_min, l.block_max)));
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
) -> (Rc<[usize]>, Rc<[LineRowMetrics]>) {
    record_measured_lines(line_count);
    let line_px = style.line_px();
    let lines = rune::text::measure_line_metrics_with(display_text, style, wrap_width, options);
    let mut per_line: Vec<Vec<(f32, f32)>> = vec![Vec::new(); line_count];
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
                per_line[logical].push((line.block_min, line.block_max));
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
                    slot.push((line.block_min, line.block_max));
                }
            }
        }
    }
    let metrics: Rc<[LineRowMetrics]> = per_line.iter().map(|s| metrics_from_subrows(s, line_px)).collect();
    let rows: Rc<[usize]> = metrics.iter().map(|m| m.visual_rows as usize).collect();
    (rows, metrics)
}
