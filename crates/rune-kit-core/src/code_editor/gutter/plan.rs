use std::cell::RefCell;
use std::fmt::Write as _;
use std::ops::Range;
use std::rc::Rc;

use rune::TextStyle;
use rune::el::TextStr;

use super::wrap_rows::visual_rows_per_logical_line_uncached;
use super::{resolve_gutter_digits, resolve_gutter_width_with_folds, visual_rows_per_logical_line};
use crate::code_editor::fold::{FoldByteMap, FoldMap, FoldMarker, resolve_line_starts};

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

fn empty_rows() -> Rc<[usize]> {
    thread_local! {
        static EMPTY: Rc<[usize]> = Rc::from([]);
    }
    EMPTY.with(Rc::clone)
}

#[derive(Clone)]
struct CachedGutterPlan {
    first_line: usize,
    vis_count: usize,
    visual_rows: Option<Rc<[usize]>>,
    gutter_text: Rc<str>,
    row_to_source_line: Rc<[usize]>,
    num_ranges: Rc<[(u32, u32)]>,
    row_offsets: Rc<[u32]>,
    bytes: usize,
}

impl CachedGutterPlan {
    #[inline]
    fn matches(&self, first_line: usize, vis_count: usize, visual_rows: Option<&Rc<[usize]>>) -> bool {
        if self.first_line != first_line || self.vis_count != vis_count {
            return false;
        }
        match (self.visual_rows.as_ref(), visual_rows) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a.as_ref() == b.as_ref(),
            _ => false,
        }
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

    fn get(&mut self, first_line: usize, vis_count: usize, visual_rows: Option<&Rc<[usize]>>) -> Option<CachedGutterPlan> {
        let pos = self.entries.iter().position(|e| e.matches(first_line, vis_count, visual_rows))?;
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
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.matches(entry.first_line, entry.vis_count, entry.visual_rows.as_ref()))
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
    pub(in crate::code_editor) active_y: f32,
    pub(in crate::code_editor) active_h: f32,
    pub(in crate::code_editor) has_folds: bool,
    pub(in crate::code_editor) fold_markers: Vec<FoldMarker>,
    pub(in crate::code_editor) first_line: usize,
    pub(in crate::code_editor) line_px: f32,
    pub(in crate::code_editor) row_to_source_line: Rc<[usize]>,
    pub(in crate::code_editor) collapsed_fold_ends: Vec<(usize, usize)>,
}

impl Default for GutterPlan {
    fn default() -> Self {
        Self {
            gutter_width: 0.0,
            gutter_text: TextStr::default(),
            active_num_range: 0..0,
            active_y: 0.0,
            active_h: 0.0,
            has_folds: false,
            fold_markers: Vec::new(),
            first_line: 0,
            line_px: 0.0,
            row_to_source_line: empty_rows(),
            collapsed_fold_ends: Vec::new(),
        }
    }
}

impl GutterPlan {
    /// Maps a gutter-local `y` coordinate (including top vertical padding `pad_y`) to its 0-based
    /// logical source line, clamping into `0..row_to_source_line.len()`.
    ///
    /// Returns `None` when no visual rows were planned or `line_px` is non-positive.
    pub(in crate::code_editor) fn hit_source_line(&self, local_y: f32, pad_y: f32) -> Option<usize> {
        if self.row_to_source_line.is_empty() || !self.line_px.is_finite() || self.line_px <= 0.0 {
            return None;
        }
        let rel_y = if local_y.is_finite() && pad_y.is_finite() {
            (local_y - pad_y).max(0.0)
        } else {
            0.0
        };
        let row = (rel_y / self.line_px).floor() as usize;
        let idx = row.min(self.row_to_source_line.len() - 1);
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

        let visual_rows = opts.wrap_width.filter(|&w| w > 0.0 && w.is_finite()).map(|w| {
            if secure {
                visual_rows_per_logical_line_uncached(
                    display_text,
                    vis_count,
                    style,
                    w,
                    opts.wrap_anywhere,
                    measure_starts,
                )
            } else {
                visual_rows_per_logical_line(display_text, vis_count, style, w, opts.wrap_anywhere, measure_starts)
            }
        });

        if !opts.format_numbers {
            let (active_y, active_h) = match (active_vis, visual_rows.as_deref()) {
                (Some(al), Some(rows)) => {
                    let before: usize = rows[..al].iter().sum();
                    (before as f32 * line_px, rows[al] as f32 * line_px)
                }
                (Some(al), None) => (al as f32 * line_px, line_px),
                (None, _) => (0.0, 0.0),
            };
            return GutterPlan {
                gutter_width: 0.0,
                gutter_text: TextStr::default(),
                active_num_range: 0..0,
                active_y,
                active_h,
                has_folds,
                fold_markers: Vec::new(),
                first_line,
                line_px,
                row_to_source_line: empty_rows(),
                collapsed_fold_ends: Vec::new(),
            };
        }

        let digits = resolve_gutter_digits(first_line, line_count, opts.min_digits);
        let gutter_width = resolve_gutter_width_with_folds(
            first_line,
            line_count,
            style,
            opts.min_digits,
            opts.explicit_width,
            has_folds,
        );

        let plan_cache = (!has_folds && !secure).then(plan_cache_slot);
        if let Some(slot) = &plan_cache
            && let Some(hit) = slot.borrow_mut().get(first_line, vis_count, visual_rows.as_ref())
        {
            let (active_num_range, active_y, active_h) = match active_vis {
                Some(al) => {
                    let (s, e) = hit.num_ranges[al];
                    let rows = visual_rows.as_deref().map_or(1, |v| v[al]).max(1);
                    (s as usize..e as usize, hit.row_offsets[al] as f32 * line_px, rows as f32 * line_px)
                }
                None => (0..0, 0.0, line_px),
            };
            return GutterPlan {
                gutter_width,
                gutter_text: TextStr::from(hit.gutter_text),
                active_num_range,
                active_y,
                active_h,
                has_folds: false,
                fold_markers: Vec::new(),
                first_line,
                line_px,
                row_to_source_line: hit.row_to_source_line,
                collapsed_fold_ends: Vec::new(),
            };
        }

        let mut gutter_text = String::with_capacity(vis_count.saturating_mul(digits + 1));
        let mut fold_markers = Vec::with_capacity(folds.map_or(0, |f| f.ranges().len()));
        let total_rows = visual_rows.as_deref().map_or(vis_count, |v| v.iter().copied().sum());
        let mut row_to_source_line = Vec::with_capacity(total_rows);
        let mut collapsed_fold_ends = Vec::new();
        let mut num_ranges = if plan_cache.is_some() { Vec::with_capacity(vis_count) } else { Vec::new() };
        let mut row_offsets = if plan_cache.is_some() { Vec::with_capacity(vis_count) } else { Vec::new() };
        let mut active_num_range = 0..0;
        let mut visual_row = 0usize;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;

        for vis_idx in 0..vis_count {
            let src_line = vis_sources.as_ref().and_then(|v| v.get(vis_idx).copied()).unwrap_or(vis_idx);
            let rows = visual_rows.as_deref().map_or(1, |v| v[vis_idx]).max(1);
            let row_y = visual_row as f32 * line_px;
            let is_active = active_vis == Some(vis_idx);
            if is_active {
                active_y = row_y;
                active_h = rows as f32 * line_px;
            }
            let line_number = first_line.saturating_add(src_line);
            let num_start = gutter_text.len();
            write!(&mut gutter_text, "{line_number}").ok();
            let num_end = gutter_text.len();
            if is_active {
                active_num_range = num_start..num_end;
            }
            if plan_cache.is_some() {
                num_ranges.push((
                    u32::try_from(num_start).unwrap_or(u32::MAX),
                    u32::try_from(num_end).unwrap_or(u32::MAX),
                ));
                row_offsets.push(u32::try_from(visual_row).unwrap_or(u32::MAX));
            }
            if let Some(fold) = folds.and_then(|f| f.fold_at(src_line)) {
                fold_markers.push(FoldMarker {
                    start_line: src_line,
                    line_number,
                    collapsed: fold.collapsed,
                    y: row_y,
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
            visual_row += rows;
        }

        let row_to_source_line: Rc<[usize]> = row_to_source_line.into();
        let gutter_text = if let Some(slot) = plan_cache
            && u32::try_from(gutter_text.len()).is_ok()
            && u32::try_from(visual_row).is_ok()
        {
            let shared_text: Rc<str> = Rc::from(gutter_text);
            let bytes = shared_text
                .len()
                .saturating_add(row_to_source_line.len().saturating_mul(size_of::<usize>()))
                .saturating_add(num_ranges.len().saturating_mul(size_of::<(u32, u32)>()))
                .saturating_add(row_offsets.len().saturating_mul(size_of::<u32>()))
                .saturating_add(96);
            slot.borrow_mut().insert(CachedGutterPlan {
                first_line,
                vis_count,
                visual_rows,
                gutter_text: Rc::clone(&shared_text),
                row_to_source_line: Rc::clone(&row_to_source_line),
                num_ranges: num_ranges.into(),
                row_offsets: row_offsets.into(),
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
            active_y,
            active_h,
            has_folds,
            fold_markers,
            first_line,
            line_px,
            row_to_source_line,
            collapsed_fold_ends,
        }
    }
}
