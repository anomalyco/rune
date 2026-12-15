use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::el::TextStr;
use rune::{Align, Direction, El, MotionIntent, Spring, TextStyle, text};

use super::wrap_rows::{
    CachedLineMetrics, line_metrics_per_logical_line, line_metrics_per_logical_line_uncached,
};
use super::{resolve_gutter_digits, resolve_gutter_width_with_folds};
use crate::Kit;
use crate::code_editor::fold::{FoldByteMap, FoldMap, FoldMarker, resolve_line_starts};

/// One visible line number pinned to its measured vertical row when any row inflates above `line_px`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::code_editor) struct AlignedGutterLine {
    pub(in crate::code_editor) line_number: usize,
    pub(in crate::code_editor) y: f32,
    pub(in crate::code_editor) height: f32,
}

/// Inputs controlling line-number formatting, width, and wrap measurement for [`GutterPlan`].
#[derive(Clone, Copy)]
pub(in crate::code_editor) struct GutterOptions<'a> {
    pub(in crate::code_editor) first_line: usize,
    pub(in crate::code_editor) min_digits: Option<usize>,
    pub(in crate::code_editor) explicit_width: Option<f32>,
    pub(in crate::code_editor) active_line: Option<usize>,
    pub(in crate::code_editor) wrap_width: Option<f32>,
    pub(in crate::code_editor) wrap_anywhere: bool,
    pub(in crate::code_editor) line_starts: Option<&'a [usize]>,
    pub(in crate::code_editor) format_numbers: bool,
}

const MAX_PLAN_CACHE_ENTRIES: usize = 4;
const MAX_PLAN_CACHE_BYTES: usize = 256 * 1024;

fn empty_rows() -> Rc<[usize]> { thread_local! { static E: Rc<[usize]> = Rc::from([]); } E.with(Rc::clone) }
fn empty_row_ys() -> Rc<[f32]> { thread_local! { static E: Rc<[f32]> = Rc::from([]); } E.with(Rc::clone) }
fn empty_aligned_lines() -> Rc<[AlignedGutterLine]> {
    thread_local! { static E: Rc<[AlignedGutterLine]> = Rc::from([]); }
    E.with(Rc::clone)
}
#[inline]
fn effective_row_h(default_h: f32, line_px: f32) -> f32 {
    if default_h.is_finite() && default_h > 0.0 { default_h } else { line_px }
}

#[inline]
fn push_usize_decimal(out: &mut String, mut n: usize) {
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    loop {
        idx -= 1;
        buf[idx] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if let Ok(s) = std::str::from_utf8(&buf[idx..]) {
        out.push_str(s);
    }
}

/// Computes the exact byte range of 0-based line `active_vis` in a uniform `first_line..`
/// newline-separated decimal gutter string in `O(log10(line))` without allocating `num_ranges`.
fn uniform_gutter_num_range(first_line: usize, active_vis: usize) -> Range<usize> {
    let target = first_line + active_vis;
    let mut byte_off = 0usize;
    let mut cur = first_line;
    let mut digits = 1usize;
    let mut tier_end = 10usize;
    while cur < target {
        while cur >= tier_end {
            digits += 1;
            match tier_end.checked_mul(10) {
                Some(next) => tier_end = next,
                None => {
                    tier_end = usize::MAX;
                    break;
                }
            }
        }
        let end = target.min(tier_end);
        let count = end - cur;
        byte_off = byte_off.saturating_add(count.saturating_mul(digits + 1));
        cur = end;
        if tier_end == usize::MAX {
            break;
        }
    }
    while target >= tier_end && tier_end < usize::MAX {
        digits += 1;
        tier_end = tier_end.checked_mul(10).unwrap_or(usize::MAX);
    }
    byte_off..byte_off.saturating_add(digits)
}

#[derive(Clone)]
struct CachedGutterPlan {
    first_line: usize,
    vis_count: usize,
    line_px_bits: u32,
    line_metrics: CachedLineMetrics,
    gutter_text: Rc<str>,
    row_to_source_line: Rc<[usize]>,
    row_ys: Rc<[f32]>,
    uniform_rows: Option<(usize, f32)>,
    total_height: f32,
    aligned_lines: Rc<[AlignedGutterLine]>,
    num_ranges: Rc<[(u32, u32)]>,
    line_bounds: Rc<[(f32, f32)]>,
    bytes: usize,
}

impl CachedGutterPlan {
    #[inline]
    fn matches(&self, first_line: usize, vis_count: usize, line_px: f32, line_metrics: &CachedLineMetrics) -> bool {
        self.first_line == first_line
            && self.vis_count == vis_count
            && self.line_px_bits == line_px.to_bits()
            && self.line_metrics.same_layout(line_metrics)
    }
}

#[derive(Default)]
struct GutterPlanCache {
    entries: Vec<CachedGutterPlan>,
    bytes: usize,
}

impl GutterPlanCache {
    fn clear(&mut self, _commit_gen: u64) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.bytes = 0;
    }

    fn get(
        &mut self,
        first_line: usize,
        vis_count: usize,
        line_px: f32,
        line_metrics: &CachedLineMetrics,
    ) -> Option<CachedGutterPlan> {
        let pos = self.entries.iter().position(|e| e.matches(first_line, vis_count, line_px, line_metrics))?;
        let last = self.entries.len() - 1;
        if pos != last {
            self.entries.swap(pos, last);
        }
        self.entries.last().cloned()
    }

    fn insert(&mut self, entry: CachedGutterPlan) {
        if entry.bytes > MAX_PLAN_CACHE_BYTES {
            return;
        }
        let line_px = f32::from_bits(entry.line_px_bits);
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.matches(entry.first_line, entry.vis_count, line_px, &entry.line_metrics))
        {
            let old = self.entries.remove(pos);
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.entries.push(entry);
        while self.entries.len() > MAX_PLAN_CACHE_ENTRIES || (self.bytes > MAX_PLAN_CACHE_BYTES && self.entries.len() > 1) {
            let dropped = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(dropped.bytes);
        }
    }
}

fn plan_cache_slot() -> Rc<RefCell<GutterPlanCache>> {
    rune::runtime_slot_with_trim(
        GutterPlanCache::default,
        Some(GutterPlanCache::clear),
        Some(GutterPlanCache::clear),
    )
}

/// Geometry shared between the line-number gutter and the active-line band behind the editor.
pub(in crate::code_editor) struct GutterPlan {
    pub(in crate::code_editor) gutter_width: f32,
    pub(in crate::code_editor) gutter_text: TextStr,
    pub(in crate::code_editor) active_num_range: Range<usize>,
    pub(in crate::code_editor) active_vis: Option<usize>,
    pub(in crate::code_editor) active_y: f32,
    pub(in crate::code_editor) active_h: f32,
    pub(in crate::code_editor) has_folds: bool,
    pub(in crate::code_editor) fold_markers: Vec<FoldMarker>,
    pub(in crate::code_editor) first_line: usize,
    pub(in crate::code_editor) line_px: f32,
    pub(in crate::code_editor) row_to_source_line: Rc<[usize]>,
    pub(in crate::code_editor) row_ys: Rc<[f32]>,
    pub(in crate::code_editor) uniform_rows: Option<(usize, f32)>,
    pub(in crate::code_editor) total_height: f32,
    pub(in crate::code_editor) aligned_lines: Rc<[AlignedGutterLine]>,
    pub(in crate::code_editor) collapsed_fold_ends: Vec<(usize, usize)>,
}

impl Default for GutterPlan {
    fn default() -> Self {
        Self {
            gutter_width: 0.0,
            gutter_text: TextStr::default(),
            active_num_range: 0..0,
            active_vis: None,
            active_y: 0.0,
            active_h: 0.0,
            has_folds: false,
            fold_markers: Vec::new(),
            first_line: 0,
            line_px: 0.0,
            row_to_source_line: empty_rows(),
            row_ys: empty_row_ys(),
            uniform_rows: None,
            total_height: 0.0,
            aligned_lines: empty_aligned_lines(),
            collapsed_fold_ends: Vec::new(),
        }
    }
}

fn push_line_row_ys(
    rows: usize,
    raw_line_h: f32,
    raw_first_h: f32,
    line_px: f32,
    cursor_y: &mut f64,
    row_ys: Option<&mut Vec<f32>>,
) -> (f32, f32, f32) {
    let rows = rows.max(1);
    let row_y = *cursor_y as f32;
    let line_h = if raw_line_h.is_finite() && raw_line_h > 0.0 {
        raw_line_h
    } else {
        (rows as f64 * f64::from(line_px)) as f32
    };
    let first_h = if raw_first_h.is_finite() && raw_first_h > 0.0 {
        raw_first_h.min(line_h)
    } else {
        line_px.min(line_h)
    };
    if let Some(ys) = row_ys {
        ys.push(row_y);
        if rows > 1 {
            let rem_step = (f64::from(line_h) - f64::from(first_h)).max(0.0) / (rows - 1) as f64;
            for sub in 1..rows {
                ys.push((*cursor_y + f64::from(first_h) + (sub - 1) as f64 * rem_step) as f32);
            }
        }
    }
    *cursor_y += f64::from(line_h);
    (row_y, line_h, first_h)
}

/// Builds pinned right-aligned line-number elements at each visible line's measured `y` coordinate
/// when CJK/fallback font metrics inflate one or more rows above `line_px`.
pub(super) fn build_aligned_gutter_lines(
    k: &Kit,
    lines: &[AlignedGutterLine],
    style: TextStyle,
    pad_l: f32,
    pad_r: f32,
    pad_y: f32,
    active_vis: Option<usize>,
) -> Vec<El> {
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            let color = if active_vis == Some(idx) { k.c.text_base } else { k.c.text_faint };
            text(line.line_number.to_string())
                .key(format!("gutter-line-{idx}"))
                .dir(Direction::Ltr)
                .font(style)
                .align(Align::End)
                .color(color)
                .pin(Some(pad_l), Some(pad_y + line.y), Some(pad_r), None)
                .h(line.height)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP)
                .a11y_hidden()
        })
        .collect()
}

impl GutterPlan {
    /// Maps a gutter-local `y` coordinate (including top vertical padding `pad_y`) to its 0-based
    /// logical source line, clamping into `0..row_count`.
    ///
    /// Returns `None` when no visual rows were planned or `line_px` is non-positive.
    pub(in crate::code_editor) fn hit_source_line(&self, local_y: f32, pad_y: f32) -> Option<usize> {
        if !self.line_px.is_finite() || self.line_px <= 0.0 {
            return None;
        }
        let rel_y = if local_y.is_finite() && pad_y.is_finite() {
            (local_y - pad_y).max(0.0)
        } else {
            0.0
        };
        if let Some((count, row_h)) = self.uniform_rows {
            if count == 0 || !row_h.is_finite() || row_h <= 0.0 {
                return None;
            }
            let rh = f64::from(row_h);
            let max_idx = count - 1;
            let est = (f64::from(rel_y) / rh).floor();
            let mut idx = if !est.is_finite() || est <= 0.0 {
                0
            } else if est >= max_idx as f64 {
                max_idx
            } else {
                est as usize
            };
            while idx < max_idx && ((idx + 1) as f64 * rh) as f32 <= rel_y {
                idx += 1;
            }
            while idx > 0 && (idx as f64 * rh) as f32 > rel_y {
                idx -= 1;
            }
            return Some(idx);
        }
        if self.row_to_source_line.is_empty() {
            return None;
        }
        let idx = if self.row_ys.len() == self.row_to_source_line.len() {
            self.row_ys.partition_point(|&y| y <= rel_y).saturating_sub(1).min(self.row_to_source_line.len() - 1)
        } else {
            let row = (rel_y / self.line_px).floor() as usize;
            row.min(self.row_to_source_line.len() - 1)
        };
        Some(self.row_to_source_line[idx])
    }

    /// Returns the inclusive 0-based last source line covered by a collapsed fold starting at
    /// `src_line`, or `src_line` itself when no collapsed fold begins there.
    pub(in crate::code_editor) fn fold_end_for(&self, src_line: usize) -> usize {
        self.collapsed_fold_ends
            .binary_search_by_key(&src_line, |&(start, _)| start)
            .map_or(src_line, |idx| self.collapsed_fold_ends[idx].1)
    }

    /// Normalizes `src_line` to its enclosing collapsed fold header `start_line` when `src_line`
    /// lies inside a collapsed body (`start_line < src_line <= end_line`), otherwise returns
    /// `src_line` unchanged.
    pub(in crate::code_editor) fn collapsed_header_for(&self, src_line: usize) -> usize {
        let idx = self.collapsed_fold_ends.partition_point(|&(start, _)| start < src_line);
        if let Some(&(start, end)) = idx.checked_sub(1).and_then(|i| self.collapsed_fold_ends.get(i))
            && src_line <= end
        {
            return start;
        }
        src_line
    }

    /// Computes gutter text (when `format_numbers` is true), digit width, soft-wrap continuation
    /// lines, and active-line bounds starting from line `1` with word wrapping.
    #[cfg(test)]
    pub(in crate::code_editor) fn build(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        active_line: usize,
        wrap_width: Option<f32>,
        format_numbers: bool,
    ) -> GutterPlan {
        Self::build_with(
            display_text,
            line_count,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(active_line),
                wrap_width,
                wrap_anywhere: false,
                line_starts: None,
                format_numbers,
            },
        )
    }

    /// Computes gutter text (when `opts.format_numbers` is true), digit-lane width, soft-wrap
    /// continuation lines, and optional active-line bounds in a single pass.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::code_editor) fn build_with(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
    ) -> GutterPlan {
        Self::build_with_folds(display_text, display_text, line_count, style, opts, None, None)
    }

    /// Like [`Self::build_with`], projecting collapsed [`FoldMap`] lines out of `display_text`
    /// while preserving original 1-based source line numbers and recording aligned fold markers.
    pub(in crate::code_editor) fn build_with_folds(
        authored_source: &str,
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
        folds: Option<&FoldMap>,
        byte_map: Option<&FoldByteMap>,
    ) -> GutterPlan {
        Self::build_with_folds_inner(authored_source, display_text, line_count, style, opts, folds, byte_map, false)
    }

    /// Uncached variant of [`Self::build_with_folds`] for `.secure()` editors so plaintext never
    /// enters the shared wrap-row or gutter-plan caches.
    pub(in crate::code_editor) fn build_with_folds_secure(
        authored_source: &str,
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
        folds: Option<&FoldMap>,
        byte_map: Option<&FoldByteMap>,
    ) -> GutterPlan {
        Self::build_with_folds_inner(authored_source, display_text, line_count, style, opts, folds, byte_map, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_with_folds_inner(
        authored_source: &str,
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
        folds: Option<&FoldMap>,
        byte_map: Option<&FoldByteMap>,
        secure: bool,
    ) -> GutterPlan {
        if !opts.format_numbers && opts.active_line.is_none() {
            return GutterPlan::default();
        }
        let folds = folds.filter(|f| f.has_folds());
        let has_folds = folds.is_some();
        let line_starts = opts.line_starts.filter(|s| !s.is_empty());
        let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
        let first_line = opts.first_line.max(1);
        let line_px = style.line_px();

        let vis_sources: Option<Vec<usize>> = folds.map(FoldMap::visible_source_lines);
        let vis_count = vis_sources.as_ref().map_or(line_count, Vec::len).max(1);
        let active_vis = opts.active_line.map(|a| {
            let clamped = a.min(line_count - 1);
            folds.map_or(clamped, |f| f.source_to_visible_line(clamped)).min(vis_count - 1)
        });

        let projected_starts: Option<Vec<usize>> = match (folds, line_starts, vis_sources.as_ref()) {
            (Some(fm), Some(ls), Some(vs)) if fm.has_collapsed() && opts.wrap_width.is_some() => {
                let starts = resolve_line_starts(authored_source, Some(ls));
                let owned_map;
                let map = match byte_map {
                    Some(bm) => bm,
                    None => {
                        owned_map = fm.byte_map_with_starts(authored_source, &starts);
                        &owned_map
                    }
                };
                Some(
                    vs.iter()
                        .map(|&src| {
                            let s = starts.get(src).copied().unwrap_or(authored_source.len());
                            map.source_to_display_byte(s)
                        })
                        .collect(),
                )
            }
            _ => None,
        };
        let measure_starts =
            if folds.is_some_and(FoldMap::has_collapsed) { projected_starts.as_deref() } else { line_starts };

        let wrap_width = opts.wrap_width.filter(|&w| w > 0.0 && w.is_finite());
        let line_metrics = if secure {
            line_metrics_per_logical_line_uncached(display_text, vis_count, style, wrap_width, opts.wrap_anywhere, measure_starts)
        } else {
            line_metrics_per_logical_line(display_text, vis_count, style, wrap_width, opts.wrap_anywhere, measure_starts)
        };
        let default_h = line_metrics.default_row_height();
        let overrides = line_metrics.height_overrides();

        if !opts.format_numbers {
            let (active_y, active_h, total_height) = if line_metrics.is_uniform_one() && overrides.is_empty() {
                let row_h = effective_row_h(default_h, line_px);
                let (ay, ah) = match active_vis {
                    Some(al) => ((al as f64 * f64::from(row_h)) as f32, row_h),
                    None => (0.0, 0.0),
                };
                (ay, ah, (line_metrics.line_count() as f64 * f64::from(row_h)) as f32)
            } else {
                let mut cursor_y = 0.0f64;
                let mut active_y = 0.0f32;
                let mut active_h = 0.0f32;
                let mut ov_idx = 0usize;
                for vis_idx in 0..line_metrics.line_count() {
                    let rows = line_metrics.visual_rows(vis_idx);
                    let (raw_lh, raw_fh) = if let Some(&(oi, lh, fh)) = overrides.get(ov_idx)
                        && oi as usize == vis_idx
                    {
                        ov_idx += 1;
                        (lh, fh)
                    } else {
                        ((rows as f64 * f64::from(default_h)) as f32, default_h)
                    };
                    let (row_y, line_h, _) = push_line_row_ys(rows, raw_lh, raw_fh, line_px, &mut cursor_y, None);
                    if active_vis == Some(vis_idx) {
                        active_y = row_y;
                        active_h = line_h;
                    }
                }
                (active_y, active_h, cursor_y as f32)
            };
            return GutterPlan {
                active_vis, active_y, active_h, has_folds, first_line, line_px, total_height,
                ..GutterPlan::default()
            };
        }

        let digits = resolve_gutter_digits(first_line, line_count, opts.min_digits);
        let gutter_width =
            resolve_gutter_width_with_folds(first_line, line_count, style, opts.min_digits, opts.explicit_width, has_folds);

        let plan_cache = (!has_folds && !secure).then(plan_cache_slot);
        if let Some(slot) = &plan_cache
            && let Some(hit) = slot.borrow_mut().get(first_line, vis_count, line_px, &line_metrics)
        {
            let (active_num_range, active_y, active_h) = match (active_vis, hit.uniform_rows) {
                (Some(al), Some((_, row_h))) => (
                    uniform_gutter_num_range(first_line, al),
                    (al as f64 * f64::from(row_h)) as f32,
                    row_h,
                ),
                (Some(al), None) => {
                    let (s, e) = hit.num_ranges[al];
                    let (y, h) = hit.line_bounds[al];
                    (s as usize..e as usize, y, h)
                }
                (None, _) => (0..0, 0.0, line_px),
            };
            return GutterPlan {
                gutter_width,
                gutter_text: TextStr::from(hit.gutter_text),
                active_num_range,
                active_vis,
                active_y,
                active_h,
                has_folds: false,
                fold_markers: Vec::new(),
                first_line,
                line_px,
                row_to_source_line: hit.row_to_source_line,
                row_ys: hit.row_ys,
                uniform_rows: hit.uniform_rows,
                total_height: hit.total_height,
                aligned_lines: hit.aligned_lines,
                collapsed_fold_ends: Vec::new(),
            };
        }

        let has_inflated = line_metrics.has_inflated(line_px);
        let is_uniform = !has_folds
            && vis_sources.is_none()
            && line_metrics.is_uniform_one()
            && overrides.is_empty()
            && first_line.checked_add(vis_count).is_some();

        if is_uniform {
            let row_h = effective_row_h(default_h, line_px);
            let total_height = (vis_count as f64 * f64::from(row_h)) as f32;
            let (active_num_range, active_y, active_h) = match active_vis {
                Some(al) => (uniform_gutter_num_range(first_line, al), (al as f64 * f64::from(row_h)) as f32, row_h),
                None => (0..0, 0.0, line_px),
            };
            let text_bytes = uniform_gutter_num_range(first_line, vis_count - 1).end;
            let mut gutter_text = String::with_capacity(text_bytes);
            for vis_idx in 0..vis_count {
                push_usize_decimal(&mut gutter_text, first_line + vis_idx);
                if vis_idx + 1 < vis_count {
                    gutter_text.push('\n');
                }
            }
            let aligned_lines: Rc<[AlignedGutterLine]> = if has_inflated {
                (0..vis_count)
                    .map(|vis_idx| AlignedGutterLine {
                        line_number: first_line + vis_idx,
                        y: (vis_idx as f64 * f64::from(row_h)) as f32,
                        height: row_h,
                    })
                    .collect()
            } else {
                empty_aligned_lines()
            };
            let uniform_rows = Some((vis_count, row_h));
            let bytes = gutter_text
                .len()
                .saturating_add(aligned_lines.len().saturating_mul(size_of::<AlignedGutterLine>()))
                .saturating_add(96);
            let gutter_text = if let Some(slot) = plan_cache && bytes <= MAX_PLAN_CACHE_BYTES {
                let shared_text: Rc<str> = Rc::from(gutter_text);
                slot.borrow_mut().insert(CachedGutterPlan {
                    first_line,
                    vis_count,
                    line_px_bits: line_px.to_bits(),
                    line_metrics,
                    gutter_text: Rc::clone(&shared_text),
                    row_to_source_line: empty_rows(),
                    row_ys: empty_row_ys(),
                    uniform_rows,
                    total_height,
                    aligned_lines: Rc::clone(&aligned_lines),
                    num_ranges: Rc::from([]),
                    line_bounds: Rc::from([]),
                    bytes,
                });
                TextStr::from(shared_text)
            } else {
                TextStr::from(gutter_text)
            };
            return GutterPlan {
                gutter_width, gutter_text, active_num_range, active_vis, active_y, active_h, first_line, line_px,
                uniform_rows, total_height, aligned_lines, ..GutterPlan::default()
            };
        }

        let mut gutter_text = String::with_capacity(vis_count.saturating_mul(digits + 1));
        let mut fold_markers = Vec::with_capacity(folds.map_or(0, |f| f.ranges().len()));
        let total_rows = line_metrics.total_rows();
        let mut row_to_source_line = Vec::with_capacity(total_rows);
        let mut row_ys = Vec::with_capacity(total_rows);
        let mut aligned_lines = if has_inflated { Vec::with_capacity(vis_count) } else { Vec::new() };
        let mut collapsed_fold_ends = Vec::new();
        let est_cache_bytes = vis_count
            .saturating_mul(digits + 1)
            .saturating_add(total_rows.saturating_sub(vis_count))
            .saturating_add(total_rows.saturating_mul(size_of::<usize>() + size_of::<f32>()))
            .saturating_add(if has_inflated { vis_count.saturating_mul(size_of::<AlignedGutterLine>()) } else { 0 })
            .saturating_add(vis_count.saturating_mul(size_of::<(u32, u32)>() + size_of::<(f32, f32)>()))
            .saturating_add(96);
        let cache_plan = plan_cache.is_some() && est_cache_bytes <= MAX_PLAN_CACHE_BYTES;
        let mut num_ranges = if cache_plan { Vec::with_capacity(vis_count) } else { Vec::new() };
        let mut line_bounds = if cache_plan { Vec::with_capacity(vis_count) } else { Vec::new() };
        let mut active_num_range = 0..0;
        let mut cursor_y = 0.0f64;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;
        let mut ov_idx = 0usize;

        for vis_idx in 0..line_metrics.line_count() {
            let src_line = vis_sources.as_ref().and_then(|v| v.get(vis_idx).copied()).unwrap_or(vis_idx);
            let rows = line_metrics.visual_rows(vis_idx);
            let (raw_lh, raw_fh) = if let Some(&(oi, lh, fh)) = overrides.get(ov_idx)
                && oi as usize == vis_idx
            {
                ov_idx += 1;
                (lh, fh)
            } else {
                ((rows as f64 * f64::from(default_h)) as f32, default_h)
            };
            let (row_y, line_h, first_subrow_h) =
                push_line_row_ys(rows, raw_lh, raw_fh, line_px, &mut cursor_y, Some(&mut row_ys));
            let is_active = active_vis == Some(vis_idx);
            if is_active {
                active_y = row_y;
                active_h = line_h;
            }
            let line_number = first_line.saturating_add(src_line);
            if has_inflated {
                aligned_lines.push(AlignedGutterLine { line_number, y: row_y, height: first_subrow_h });
            }
            let num_start = gutter_text.len();
            push_usize_decimal(&mut gutter_text, line_number);
            let num_end = gutter_text.len();
            if is_active {
                active_num_range = num_start..num_end;
            }
            if cache_plan {
                num_ranges.push((
                    u32::try_from(num_start).unwrap_or(u32::MAX),
                    u32::try_from(num_end).unwrap_or(u32::MAX),
                ));
                line_bounds.push((row_y, line_h));
            }
            if let Some(fold) = folds.and_then(|f| f.fold_at(src_line)) {
                fold_markers.push(FoldMarker {
                    start_line: src_line,
                    line_number,
                    collapsed: fold.collapsed,
                    y: row_y,
                    height: first_subrow_h,
                });
                if fold.collapsed {
                    let end_line = folds
                        .and_then(|f| {
                            let hi = f.hidden_intervals();
                            hi.binary_search_by_key(&(src_line + 1), |r| r.start)
                                .ok()
                                .map(|idx| hi[idx].end.saturating_sub(1))
                        })
                        .map_or(fold.end_line, |end| end.max(fold.end_line));
                    collapsed_fold_ends.push((src_line, end_line));
                }
            }
            for _ in 0..rows {
                row_to_source_line.push(src_line);
            }
            for _ in 1..rows {
                gutter_text.push('\n');
            }
            if vis_idx + 1 < vis_count {
                gutter_text.push('\n');
            }
        }

        let total_height = cursor_y as f32;
        let row_to_source_line: Rc<[usize]> = row_to_source_line.into();
        let row_ys: Rc<[f32]> = row_ys.into();
        let aligned_lines: Rc<[AlignedGutterLine]> =
            if aligned_lines.is_empty() { empty_aligned_lines() } else { aligned_lines.into() };
        let gutter_text = if let Some(slot) = plan_cache && cache_plan && u32::try_from(gutter_text.len()).is_ok() {
            let shared_text: Rc<str> = Rc::from(gutter_text);
            let bytes = shared_text
                .len()
                .saturating_add(row_to_source_line.len().saturating_mul(size_of::<usize>()))
                .saturating_add(row_ys.len().saturating_mul(size_of::<f32>()))
                .saturating_add(aligned_lines.len().saturating_mul(size_of::<AlignedGutterLine>()))
                .saturating_add(num_ranges.len().saturating_mul(size_of::<(u32, u32)>()))
                .saturating_add(line_bounds.len().saturating_mul(size_of::<(f32, f32)>()))
                .saturating_add(96);
            slot.borrow_mut().insert(CachedGutterPlan {
                first_line,
                vis_count,
                line_px_bits: line_px.to_bits(),
                line_metrics,
                gutter_text: Rc::clone(&shared_text),
                row_to_source_line: Rc::clone(&row_to_source_line),
                row_ys: Rc::clone(&row_ys),
                uniform_rows: None,
                total_height,
                aligned_lines: Rc::clone(&aligned_lines),
                num_ranges: num_ranges.into(),
                line_bounds: line_bounds.into(),
                bytes,
            });
            TextStr::from(shared_text)
        } else {
            TextStr::from(gutter_text)
        };

        GutterPlan {
            gutter_width,
            gutter_text,
            active_num_range,
            active_vis,
            active_y,
            active_h,
            has_folds,
            fold_markers,
            first_line,
            line_px,
            row_to_source_line,
            row_ys,
            uniform_rows: None,
            total_height,
            aligned_lines,
            collapsed_fold_ends,
        }
    }
}