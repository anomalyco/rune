use std::fmt::Write as _;
use std::ops::Range;

use rune::text::RichLayoutOptions;
use rune::{Direction, TextStyle};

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

/// Geometry shared between the line-number gutter and the active-line band behind the editor.
#[derive(Default)]
pub(in crate::code_editor) struct GutterPlan {
    pub(in crate::code_editor) gutter_width: f32,
    pub(in crate::code_editor) gutter_text: String,
    pub(in crate::code_editor) active_num_range: Range<usize>,
    pub(in crate::code_editor) active_y: f32,
    pub(in crate::code_editor) active_h: f32,
    pub(in crate::code_editor) has_folds: bool,
    pub(in crate::code_editor) fold_markers: Vec<FoldMarker>,
    pub(in crate::code_editor) first_line: usize,
    pub(in crate::code_editor) line_px: f32,
    pub(in crate::code_editor) row_to_source_line: Vec<usize>,
    pub(in crate::code_editor) row_ys: Vec<f32>,
    pub(in crate::code_editor) total_height: f32,
    pub(in crate::code_editor) collapsed_fold_ends: Vec<(usize, usize)>,
}

fn measure_per_line_metrics(
    display_text: &str,
    vis_count: usize,
    style: TextStyle,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    measure_starts: Option<&[usize]>,
) -> Vec<Vec<(f32, f32)>> {
    let mut per_line: Vec<Vec<(f32, f32)>> = vec![Vec::new(); vis_count];
    if display_text.is_empty() {
        return per_line;
    }
    let mut layout_opts = RichLayoutOptions::new().direction(Direction::Ltr);
    if wrap_width.is_some() && wrap_anywhere {
        layout_opts = layout_opts.wrap_anywhere();
    }
    let measured = rune::text::measure_line_metrics_with(display_text, style, wrap_width, layout_opts);
    if measured.is_empty() {
        return per_line;
    }
    let disp_bytes = display_text.as_bytes();
    let disp_starts = resolve_line_starts(display_text, measure_starts);
    if disp_starts.is_empty() {
        return per_line;
    }
    let trailing_nl = disp_bytes.last() == Some(&b'\n');
    let last_disp = disp_starts[disp_starts.len() - 1];
    let mut vis_idx = 0usize;
    for line in measured {
        let start = line.range.start.min(disp_bytes.len());
        if line.range.is_empty()
            && start == disp_bytes.len()
            && trailing_nl
            && last_disp < disp_bytes.len()
        {
            continue;
        }
        while vis_idx + 1 < disp_starts.len() && disp_starts[vis_idx + 1] <= start {
            vis_idx += 1;
        }
        if vis_idx < vis_count {
            per_line[vis_idx].push((line.block_min, line.block_max));
        }
    }
    per_line
}

fn advance_line_rows(
    metrics: &[(f32, f32)],
    rows: usize,
    line_px: f32,
    prev_row_y: &mut f32,
    cursor_y: &mut f32,
    mut row_ys: Option<&mut Vec<f32>>,
) -> (f32, f32, f32) {
    let mut row_y = 0.0f32;
    let mut first_subrow_h = line_px;
    let mut last_end = 0.0f32;
    for sub in 0..rows {
        let (y, h) = if let Some(&(block_min, block_max)) = metrics.get(sub) {
            let raw_y = if block_min.is_finite() { block_min.max(0.0) } else { *cursor_y };
            let y = raw_y.max(*prev_row_y);
            let raw_h = if block_max.is_finite() { block_max - raw_y } else { f32::NAN };
            let h = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_px };
            (y, h)
        } else {
            let y = (*cursor_y).max(*prev_row_y);
            (y, line_px)
        };
        if sub == 0 {
            row_y = y;
            first_subrow_h = h;
        }
        if let Some(ys) = row_ys.as_deref_mut() {
            ys.push(y);
        }
        *prev_row_y = y;
        *cursor_y = (*cursor_y).max(y + h);
        last_end = y + h;
    }
    let line_h = (last_end - row_y).max(0.0);
    (row_y, line_h, first_subrow_h)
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
        let visual_rows = wrap_width.map(|w| {
            visual_rows_per_logical_line(display_text, vis_count, style, w, opts.wrap_anywhere, measure_starts)
        });
        let per_line_metrics =
            measure_per_line_metrics(display_text, vis_count, style, wrap_width, opts.wrap_anywhere, measure_starts);

        if !opts.format_numbers {
            let mut prev_row_y = 0.0f32;
            let mut cursor_y = 0.0f32;
            let mut active_y = 0.0f32;
            let mut active_h = 0.0f32;
            for (vis_idx, metrics) in per_line_metrics.iter().enumerate() {
                let rows = visual_rows.as_deref().map_or(1, |v| v[vis_idx]).max(1);
                let (row_y, line_h, _) =
                    advance_line_rows(metrics, rows, line_px, &mut prev_row_y, &mut cursor_y, None);
                if active_vis == Some(vis_idx) {
                    active_y = row_y;
                    active_h = line_h;
                }
            }
            return GutterPlan {
                gutter_width: 0.0,
                gutter_text: String::new(),
                active_num_range: 0..0,
                active_y,
                active_h,
                has_folds,
                fold_markers: Vec::new(),
                first_line,
                line_px,
                row_to_source_line: Vec::new(),
                row_ys: Vec::new(),
                total_height: cursor_y,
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
        let mut gutter_text = String::with_capacity(vis_count.saturating_mul(digits + 1));
        let mut fold_markers = Vec::with_capacity(folds.map_or(0, |f| f.ranges().len()));
        let total_rows = visual_rows.as_deref().map_or(vis_count, |v| v.iter().copied().sum());
        let mut row_to_source_line = Vec::with_capacity(total_rows);
        let mut row_ys = Vec::with_capacity(total_rows);
        let mut collapsed_fold_ends = Vec::new();
        let mut active_num_range = 0..0;
        let mut prev_row_y = 0.0f32;
        let mut cursor_y = 0.0f32;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;

        for (vis_idx, metrics) in per_line_metrics.iter().enumerate() {
            let src_line = vis_sources.as_ref().and_then(|v| v.get(vis_idx).copied()).unwrap_or(vis_idx);
            let rows = visual_rows.as_deref().map_or(1, |v| v[vis_idx]).max(1);
            let (row_y, line_h, first_subrow_h) =
                advance_line_rows(metrics, rows, line_px, &mut prev_row_y, &mut cursor_y, Some(&mut row_ys));
            let is_active = active_vis == Some(vis_idx);
            if is_active {
                active_y = row_y;
                active_h = line_h;
            }
            let line_number = first_line.saturating_add(src_line);
            let num_start = gutter_text.len();
            write!(&mut gutter_text, "{line_number}").ok();
            let num_end = gutter_text.len();
            if is_active {
                active_num_range = num_start..num_end;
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
            row_ys,
            total_height: cursor_y,
            collapsed_fold_ends,
        }
    }
}
