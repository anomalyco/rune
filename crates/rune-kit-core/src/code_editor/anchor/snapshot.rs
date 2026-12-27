//! Build the fold-projected layout and map between source bytes, visual rows, and scroll offsets.

use std::ops::Range;
use std::rc::Rc;

use rune::Direction;
use rune::text::RichLayoutOptions;

use super::{
    CodeLayoutOptions, CodeLayoutSnapshot, LayoutRows, SnapshotMeasurer, SourceAnchor,
    VisibleLineMetrics, VisualRow, line_index_for_byte, normalize_pad_y, normalize_wrap_width,
};
use crate::code_editor::fold::{FoldByteMap, FoldMap, FoldRange, line_content_end, resolve_line_starts};

struct MeasuredRow {
    range: Range<usize>,
    block_min: f32,
    block_max: f32,
}

impl CodeLayoutSnapshot {
    /// Builds a [`CodeLayoutSnapshot`] from `source`, optional `folds`, and `opts`.
    pub fn build(source: &str, folds: &[FoldRange], opts: CodeLayoutOptions<'_>) -> Self {
        let starts = resolve_line_starts(source, opts.line_starts);
        let line_count = starts.len().max(1);
        let fold_map = FoldMap::new(line_count, folds);
        Self::build_with_folds_inner(source, starts, fold_map, None, opts, rune::WordBreak::Normal, true, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::code_editor) fn build_with_folds_inner(
        source: &str,
        starts: Vec<usize>,
        folds: FoldMap,
        byte_map: Option<FoldByteMap>,
        opts: CodeLayoutOptions<'_>,
        word_break: rune::WordBreak,
        measure_rows: bool,
        secure: bool,
    ) -> Self {
        let first_line = opts.first_line.max(1);
        let pad_y = normalize_pad_y(opts.pad_y);
        let line_height = {
            let h = opts.style.line_px();
            if h.is_finite() && h > 0.0 { h } else { 1.0 }
        };
        let wrap_width = normalize_wrap_width(opts.wrap_width);
        let line_count = starts.len();
        let line_ends: Box<[usize]> =
            (0..line_count).map(|i| line_content_end(source, &starts, i)).collect();

        let byte_map = byte_map.unwrap_or_else(|| folds.byte_map_with_starts(source, &starts));
        let vis_sources = folds.visible_source_lines();
        let vis_count = vis_sources.len();

        let mut visible_lines = Vec::with_capacity(vis_count);
        let mut visual_rows = Vec::with_capacity(vis_count);

        let display = byte_map.display_text(source);
        let measurer = SnapshotMeasurer(rune::text::active_measurer());
        let mut measured_rows: Vec<MeasuredRow> = Vec::new();
        let mut line_row_spans: Vec<(u32, u32)> = Vec::new();
        if measure_rows && !display.is_empty() && vis_count > 0 {
            let mut layout_opts = RichLayoutOptions::new().direction(Direction::Ltr);
            if wrap_width.is_some() {
                if opts.wrap_anywhere {
                    layout_opts = layout_opts.wrap_anywhere();
                }
                layout_opts = layout_opts.word_break(word_break);
            }
            let disp_bytes = display.as_bytes();
            let disp_starts: Vec<usize> = vis_sources
                .iter()
                .map(|&src_line| byte_map.source_to_display_byte(starts[src_line]))
                .collect();
            measured_rows = Vec::with_capacity(vis_count);
            line_row_spans = vec![(0, 0); vis_count];
            let trailing_nl = disp_bytes.last() == Some(&b'\n');
            let last_disp = disp_starts[disp_starts.len() - 1];
            let mut vis_idx = 0usize;
            rune::text::stream_line_metrics_with(
                &display,
                opts.style,
                wrap_width,
                layout_opts,
                secure,
                |line| {
                    let start = line.range.start.min(disp_bytes.len());
                    let end = line.range.end.min(disp_bytes.len()).max(start);
                    if line.range.is_empty()
                        && start == disp_bytes.len()
                        && trailing_nl
                        && last_disp < disp_bytes.len()
                    {
                        return;
                    }
                    while vis_idx + 1 < disp_starts.len() && disp_starts[vis_idx + 1] <= start {
                        vis_idx += 1;
                    }
                    let src_start =
                        source.floor_char_boundary(byte_map.display_to_source_byte(start));
                    let src_end = source
                        .floor_char_boundary(byte_map.display_to_source_byte(end))
                        .max(src_start);
                    // `vis_idx` only advances forward, so each line's rows stay contiguous.
                    let row_idx = u32::try_from(measured_rows.len())
                        .expect("measured visual row count exceeds u32::MAX");
                    let span = &mut line_row_spans[vis_idx];
                    if span.1 == 0 {
                        span.0 = row_idx;
                    }
                    debug_assert_eq!(span.0.checked_add(span.1), Some(row_idx));
                    span.1 = span.1.checked_add(1).expect("measured rows per line exceed u32::MAX");
                    measured_rows.push(MeasuredRow {
                        range: src_start..src_end,
                        block_min: line.block_min,
                        block_max: line.block_max,
                    });
                },
            );
        }

        let mut prev_row_y = 0.0f32;
        let mut cursor_y = 0.0f32;
        for (vis_idx, &src_line) in vis_sources.iter().enumerate() {
            let first_vr = visual_rows.len();
            let rows_for_line = line_row_spans.get(vis_idx).map_or(&[][..], |&(start, len)| {
                let start = start as usize;
                &measured_rows[start..start + len as usize]
            });
            if rows_for_line.is_empty() {
                let y = cursor_y.max(prev_row_y);
                visual_rows.push(VisualRow {
                    visual_row: first_vr,
                    source_line: src_line,
                    sub_row: 0,
                    byte_start: starts[src_line],
                    byte_end: line_ends[src_line],
                    y,
                    height: line_height,
                });
                prev_row_y = y;
                cursor_y = cursor_y.max(y + line_height);
            } else {
                for (sub_row, mr) in rows_for_line.iter().enumerate() {
                    let vr = visual_rows.len();
                    let raw_y = if mr.block_min.is_finite() { mr.block_min.max(0.0) } else { cursor_y };
                    let y = raw_y.max(prev_row_y);
                    let raw_h = if mr.block_max.is_finite() { mr.block_max - raw_y } else { f32::NAN };
                    let height = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_height };
                    visual_rows.push(VisualRow {
                        visual_row: vr,
                        source_line: src_line,
                        sub_row,
                        byte_start: mr.range.start,
                        byte_end: mr.range.end,
                        y,
                        height,
                    });
                    prev_row_y = y;
                    cursor_y = cursor_y.max(y + height);
                }
            }
            let row_count = visual_rows.len() - first_vr;
            let first_row = visual_rows[first_vr];
            let last_row = visual_rows[visual_rows.len() - 1];
            let line_y = first_row.y;
            let line_h = ((last_row.y + last_row.height) - line_y).max(0.0);
            visible_lines.push(VisibleLineMetrics {
                source_line: src_line,
                line_number: first_line.saturating_add(src_line),
                first_visual_row: first_vr,
                visual_row_count: row_count,
                byte_start: starts[src_line],
                y: line_y,
                height: line_h,
                fold: folds.fold_at(src_line),
            });
        }

        let total_height = visual_rows.iter().fold(0.0f32, |acc, r| acc.max(r.y + r.height));
        let rows = Box::new(LayoutRows {
            style: opts.style,
            measurer,
            display: display.into_owned().into_boxed_str(),
            folded_source: (folds.has_collapsed() || !byte_map.is_empty()).then(|| Box::from(source)),
            line_starts: starts.into_boxed_slice(),
            line_ends,
            visible_lines: visible_lines.into_boxed_slice(),
            visual_rows: visual_rows.into_boxed_slice(),
        });
        Self {
            first_line,
            pad_y,
            line_height,
            wrap_width,
            wrap_anywhere: opts.wrap_anywhere,
            folds,
            byte_map,
            rows,
            total_height,
        }
    }

    /// Authored source length in UTF-8 bytes.
    pub const fn source_len(&self) -> usize {
        self.byte_map.source_len()
    }

    /// 1-based line number of logical line `0`.
    pub const fn first_line(&self) -> usize {
        self.first_line
    }

    /// Vertical padding in points above the first visual row inside the scroll viewport.
    pub const fn pad_y(&self) -> f32 {
        self.pad_y
    }

    /// Nominal height of one visual row in points (`style.line_px()`).
    pub const fn line_height(&self) -> f32 {
        self.line_height
    }

    /// Effective wrap width in points used for this snapshot (`None` when unwrapped).
    pub const fn wrap_width(&self) -> Option<f32> {
        self.wrap_width
    }

    /// Whether [`El::wrap_anywhere`](rune::El::wrap_anywhere) was active for this snapshot.
    pub const fn wrap_anywhere(&self) -> bool {
        self.wrap_anywhere
    }

    /// Total rendered text height in points (excluding top/bottom `pad_y`).
    pub const fn total_height(&self) -> f32 {
        self.total_height
    }

    /// Total authored (unfolded) logical line count.
    pub fn line_count(&self) -> usize {
        self.rows.line_starts.len()
    }

    /// Number of visible logical lines after collapsed folds.
    pub fn visible_line_count(&self) -> usize {
        self.rows.visible_lines.len()
    }

    /// Number of rendered visual rows after wrapping and collapsed folds.
    pub fn visual_row_count(&self) -> usize {
        self.rows.visual_rows.len()
    }

    /// All visible logical line metrics in ascending order.
    pub fn visible_lines(&self) -> &[VisibleLineMetrics] {
        &self.rows.visible_lines
    }

    /// All rendered visual rows in ascending order.
    pub fn visual_rows(&self) -> &[VisualRow] {
        &self.rows.visual_rows
    }

    /// Sanitized [`FoldMap`] used for this snapshot.
    pub const fn folds(&self) -> &FoldMap {
        &self.folds
    }

    /// Precomputed `O(log F)` [`FoldByteMap`] used for display/source byte projection.
    pub const fn byte_map(&self) -> &FoldByteMap {
        &self.byte_map
    }

    /// Metrics for the `visible_idx`-th visible logical line.
    pub fn visible_line(&self, visible_idx: usize) -> Option<VisibleLineMetrics> {
        self.rows.visible_lines.get(visible_idx).copied()
    }

    /// Metrics for the visible logical line corresponding to authored `source_line` (hidden lines
    /// snap to their enclosing visible fold header).
    pub fn visible_line_for_source(&self, source_line: usize) -> Option<VisibleLineMetrics> {
        if self.rows.visible_lines.is_empty() {
            return None;
        }
        let vis_idx = self.folds.source_to_visible_line(source_line);
        self.rows.visible_lines.get(vis_idx).copied()
    }

    #[inline]
    pub(in crate::code_editor) fn source_text(&self) -> &str {
        self.rows.folded_source.as_deref().unwrap_or(&self.rows.display)
    }

    #[inline]
    pub(in crate::code_editor) fn line_starts(&self) -> &[usize] {
        &self.rows.line_starts
    }

    #[inline]
    pub(in crate::code_editor) fn clone_line_starts_or(
        cached: Option<&Rc<Self>>,
        owned: Option<Vec<usize>>,
        resolve: impl FnOnce() -> Vec<usize>,
    ) -> Vec<usize> {
        owned.unwrap_or_else(|| cached.map_or_else(resolve, |s| s.line_starts().to_vec()))
    }

    #[inline]
    pub(in crate::code_editor) fn clone_byte_map_for(
        cached: Option<&Rc<Self>>,
        owned: Option<FoldByteMap>,
        folds: &FoldMap,
    ) -> Option<FoldByteMap> {
        owned.or_else(|| cached.filter(|s| folds.has_collapsed() && s.folds() == folds).map(|s| s.byte_map().clone()))
    }

    fn floor_source_char_boundary(&self, byte: usize) -> usize {
        self.source_text().floor_char_boundary(byte.min(self.source_len()))
    }

    /// Maps an authored UTF-8 `byte` offset (clamped to `source_len` and floored to a valid char
    /// boundary) to 0-based `(line, col)`.
    pub fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        if self.rows.line_starts.is_empty() {
            return (0, 0);
        }
        let clamped = self.floor_source_char_boundary(byte);
        let line = line_index_for_byte(&self.rows.line_starts, clamped);
        (line, clamped.saturating_sub(self.rows.line_starts[line]))
    }

    /// Maps a 0-based `(line, col)` pair to an authored UTF-8 byte offset, clamping `line` to the
    /// last line and `col` to that line's content end (floored to a valid char boundary so
    /// out-of-range columns stay on `line`).
    pub fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        if self.rows.line_starts.is_empty() {
            return 0;
        }
        let idx = line.min(self.rows.line_starts.len() - 1);
        let raw = self.rows.line_starts[idx].saturating_add(col).min(self.rows.line_ends[idx]);
        self.floor_source_char_boundary(raw)
    }

    /// Maps an authored byte offset to a displayed byte offset across collapsed folds in
    /// `O(log F)` without heap allocation.
    pub fn source_byte_to_display(&self, source_byte: usize) -> usize {
        self.byte_map.source_to_display_byte(source_byte)
    }

    /// Maps a displayed byte offset back to an authored byte offset across collapsed folds in
    /// `O(log F)` without heap allocation.
    pub fn display_byte_to_source(&self, display_byte: usize) -> usize {
        self.byte_map.display_to_source_byte(display_byte)
    }

    /// Returns the rendered [`VisualRow`] at text-local vertical coordinate `text_y` (clamped to
    /// the first/last row; non-finite values map to row `0`).
    pub fn visual_row_at_y(&self, text_y: f32) -> Option<VisualRow> {
        let rows = &self.rows.visual_rows;
        if rows.is_empty() {
            return None;
        }
        if !text_y.is_finite() || text_y <= rows[0].y {
            return Some(rows[0]);
        }
        let next = rows.partition_point(|r| r.y <= text_y);
        Some(rows[next.saturating_sub(1).min(rows.len() - 1)])
    }

    /// Returns the rendered [`VisualRow`] holding authored UTF-8 `byte` (clamped to `source_len`
    /// and floored to a valid char boundary;
    /// bytes inside a collapsed fold body snap to the first visual row of the enclosing header).
    pub fn visual_row_for_byte(&self, byte: usize) -> Option<VisualRow> {
        if self.rows.visual_rows.is_empty() {
            return None;
        }
        let clamped = self.floor_source_char_boundary(byte);
        let (src_line, _) = self.byte_to_line_col(clamped);
        let metrics = self.visible_line_for_source(src_line)?;
        if self.folds.is_line_hidden(src_line) {
            return self.rows.visual_rows.get(metrics.first_visual_row).copied();
        }
        let end = metrics.first_visual_row + metrics.visual_row_count;
        let slice = &self.rows.visual_rows[metrics.first_visual_row..end];
        let mut chosen = slice[0];
        for &row in &slice[1..] {
            if row.byte_start <= clamped {
                chosen = row;
            } else {
                break;
            }
        }
        Some(chosen)
    }

    /// Returns the rendered [`VisualRow`] holding 0-based `(line, col)`.
    pub fn visual_row_for_line_col(&self, line: usize, col: usize) -> Option<VisualRow> {
        self.visual_row_for_byte(self.line_col_to_byte(line, col))
    }

    /// Text-local `[x, y]` coordinates in points for authored UTF-8 `byte` (clamped to
    /// `source_len` and floored to a valid char boundary; bytes inside a collapsed fold body snap
    /// to the start of the enclosing fold
    /// header's first visual row).
    pub fn position_for_byte(&self, byte: usize) -> [f32; 2] {
        if self.rows.visual_rows.is_empty() {
            return [0.0, 0.0];
        }
        let clamped = self.floor_source_char_boundary(byte);
        let Some(row) = self.visual_row_for_byte(clamped) else {
            return [0.0, 0.0];
        };
        let (src_line, _) = self.byte_to_line_col(clamped);
        if self.folds.is_line_hidden(src_line) {
            return [0.0, row.y];
        }
        let display = &self.rows.display;
        let row_disp_start = display.floor_char_boundary(
            self.byte_map.source_to_display_byte(row.byte_start).min(display.len()),
        );
        let row_disp_end = display
            .floor_char_boundary(
                self.byte_map.source_to_display_byte(row.byte_end).min(display.len()),
            )
            .max(row_disp_start);
        let target_src = clamped.clamp(row.byte_start, row.byte_end);
        let target_disp = display
            .floor_char_boundary(
                self.byte_map.source_to_display_byte(target_src).min(row_disp_end),
            )
            .max(row_disp_start);
        let rel = target_disp - row_disp_start;
        let x = if rel == 0 {
            0.0
        } else {
            let line_slice = &display[row_disp_start..row_disp_end];
            let opts = RichLayoutOptions::new().direction(Direction::Ltr);
            rune::text::measure_byte_x_with_measurer(
                line_slice,
                rel,
                self.rows.style,
                opts,
                self.rows.measurer.as_deref(),
            )
        };
        [x, row.y]
    }

    /// Text-local `[x, y]` coordinates in points for 0-based `(line, col)`.
    pub fn position_for_line_col(&self, line: usize, col: usize) -> [f32; 2] {
        self.position_for_byte(self.line_col_to_byte(line, col))
    }

    /// Text-local `x` coordinate in points for authored UTF-8 `byte`.
    pub fn x_for_byte(&self, byte: usize) -> f32 {
        self.position_for_byte(byte)[0]
    }

    /// Text-local `x` coordinate in points for 0-based `(line, col)`.
    pub fn x_for_line_col(&self, line: usize, col: usize) -> f32 {
        self.position_for_line_col(line, col)[0]
    }

    /// Text-local `y` coordinate in points for authored UTF-8 `byte`.
    pub fn y_for_byte(&self, byte: usize) -> f32 {
        self.visual_row_for_byte(byte).map_or(0.0, |r| r.y)
    }

    /// Text-local `y` coordinate in points for 0-based `(line, col)`.
    pub fn y_for_line_col(&self, line: usize, col: usize) -> f32 {
        self.visual_row_for_line_col(line, col).map_or(0.0, |r| r.y)
    }

    /// Builds a [`SourceAnchor`] for authored UTF-8 `byte` (clamped to `source_len` and floored
    /// to a valid char boundary) with `pixel_offset`.
    pub fn anchor_for_byte(&self, byte: usize, pixel_offset: f32) -> SourceAnchor {
        let clamped = self.floor_source_char_boundary(byte);
        let (line, col) = self.byte_to_line_col(clamped);
        let offset = if pixel_offset.is_finite() { pixel_offset } else { 0.0 };
        SourceAnchor { line, col, byte: clamped, pixel_offset: offset }
    }

    /// Builds a [`SourceAnchor`] for 0-based `(line, col)` with `pixel_offset`.
    pub fn anchor_for_line_col(&self, line: usize, col: usize, pixel_offset: f32) -> SourceAnchor {
        let byte = self.line_col_to_byte(line, col);
        self.anchor_for_byte(byte, pixel_offset)
    }

    /// Captures the top visible [`SourceAnchor`] at vertical scroll offset `scroll_y` (in the
    /// code viewport's coordinate space, which includes `pad_y`).
    pub fn anchor_at_scroll_y(&self, scroll_y: f32) -> SourceAnchor {
        let sy = if scroll_y.is_finite() && scroll_y > 0.0 { scroll_y } else { 0.0 };
        let Some(row) = self.visual_row_at_y(sy - self.pad_y) else {
            return SourceAnchor::new(0, 0, 0, self.pad_y - sy);
        };
        let row_content_y = self.pad_y + row.y;
        let max_neg = -(row.height * 0.999);
        let pixel_offset = (row_content_y - sy).max(max_neg);
        let line_start = self.rows.line_starts.get(row.source_line).copied().unwrap_or(0);
        SourceAnchor {
            line: row.source_line,
            col: row.byte_start.saturating_sub(line_start),
            byte: row.byte_start,
            pixel_offset,
        }
    }

    /// Computes the vertical scroll offset `scroll_y` (`>= 0.0`, including `pad_y`) that restores
    /// `anchor` in this settled layout.
    ///
    /// Negative `pixel_offset` values deeper than the anchored row's new height (for example after
    /// shrinking font size / line height) are clamped inside the row so the anchored source line
    /// stays visible at the viewport top.
    pub fn scroll_y_for_anchor(&self, anchor: SourceAnchor) -> f32 {
        let byte = self.line_col_to_byte(anchor.line, anchor.col);
        let Some(row) = self.visual_row_for_byte(byte) else {
            return 0.0;
        };
        let raw_off = if anchor.pixel_offset.is_finite() { anchor.pixel_offset } else { 0.0 };
        let clamped_off = if raw_off < 0.0 {
            raw_off.max(-(row.height * 0.999))
        } else {
            raw_off
        };
        (self.pad_y + row.y - clamped_off).max(0.0)
    }

    /// Captures the top visible [`SourceAnchor`] at text-local vertical offset `text_y` (ignoring
    /// `pad_y`, useful when embedding inside an app-owned outer scroll container).
    pub fn anchor_at_text_y(&self, text_y: f32) -> SourceAnchor {
        let ty = if text_y.is_finite() && text_y > 0.0 { text_y } else { 0.0 };
        self.anchor_at_scroll_y(ty + self.pad_y)
    }

    /// Computes the text-local vertical offset `text_y` (`>= 0.0`, excluding `pad_y`) for `anchor`.
    pub fn text_y_for_anchor(&self, anchor: SourceAnchor) -> f32 {
        let byte = self.line_col_to_byte(anchor.line, anchor.col);
        let Some(row) = self.visual_row_for_byte(byte) else {
            return 0.0;
        };
        let raw_off = if anchor.pixel_offset.is_finite() { anchor.pixel_offset } else { 0.0 };
        let clamped_off = if raw_off < 0.0 {
            raw_off.max(-(row.height * 0.999))
        } else {
            raw_off
        };
        (row.y - clamped_off).max(0.0)
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod snapshot_tests;
