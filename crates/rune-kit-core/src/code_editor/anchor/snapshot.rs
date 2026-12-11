//! Build the fold-projected layout and map between source bytes, visual rows, and scroll offsets.

use super::{CodeLayoutOptions, CodeLayoutSnapshot, SourceAnchor, VisibleLineMetrics, VisualRow};
use crate::code_editor::fold::{
    FoldMap, FoldRange, line_content_end, map_display_to_source_byte, map_source_to_display_byte,
    resolve_line_starts, strip_byte_ranges,
};
use rune::text::RichLayoutOptions;
use std::ops::Range;

impl CodeLayoutSnapshot {
    /// Builds a [`CodeLayoutSnapshot`] from `source`, optional `folds`, and `opts`.
    pub fn build(source: &str, folds: &[FoldRange], opts: CodeLayoutOptions<'_>) -> Self {
        let starts = resolve_line_starts(source, opts.line_starts);
        let line_count = starts.len().max(1);
        let fold_map = FoldMap::new(line_count, folds);
        Self::build_with_folds(source, starts, fold_map, opts)
    }

    pub(in crate::code_editor) fn build_with_folds(
        source: &str,
        starts: Vec<usize>,
        folds: FoldMap,
        opts: CodeLayoutOptions<'_>,
    ) -> Self {
        let first_line = opts.first_line.max(1);
        let pad_y = if opts.pad_y.is_finite() { opts.pad_y.max(0.0) } else { 0.0 };
        let line_height = {
            let h = opts.style.line_px();
            if h.is_finite() && h > 0.0 { h } else { 1.0 }
        };
        let wrap_width = opts.wrap_width.filter(|&w| w.is_finite() && w > 0.0);
        let line_count = starts.len();
        let line_ends: Box<[usize]> =
            (0..line_count).map(|i| line_content_end(source, &starts, i)).collect();

        let concealed = folds.concealed_byte_ranges_with_starts(source, &starts);
        let vis_sources = folds.visible_source_lines();
        let vis_count = vis_sources.len();

        let mut visible_lines = Vec::with_capacity(vis_count);
        let mut visual_rows = Vec::with_capacity(vis_count);

        if let Some(w) = wrap_width {
            let display = strip_byte_ranges(source, &concealed);
            let disp_bytes = display.as_bytes();
            let disp_starts: Vec<usize> = vis_sources
                .iter()
                .map(|&src_line| map_source_to_display_byte(&concealed, starts[src_line]))
                .collect();

            let layout_opts = if opts.wrap_anywhere {
                RichLayoutOptions::new().wrap_anywhere()
            } else {
                RichLayoutOptions::default()
            };
            let measured = if display.is_empty() {
                Vec::new()
            } else {
                rune::text::measure_lines_with(&display, opts.style, Some(w), layout_opts)
            };

            let mut per_line_ranges: Vec<Vec<Range<usize>>> = vec![Vec::new(); vis_count];
            if !measured.is_empty() && !disp_starts.is_empty() {
                let trailing_nl = disp_bytes.last() == Some(&b'\n');
                let last_disp = disp_starts[disp_starts.len() - 1];
                let mut vis_idx = 0usize;
                for (range, _) in measured {
                    let start = range.start.min(disp_bytes.len());
                    let end = range.end.min(disp_bytes.len()).max(start);
                    if range.is_empty()
                        && start == disp_bytes.len()
                        && trailing_nl
                        && last_disp < disp_bytes.len()
                    {
                        continue;
                    }
                    while vis_idx + 1 < disp_starts.len() && disp_starts[vis_idx + 1] <= start {
                        vis_idx += 1;
                    }
                    let src_start = source.floor_char_boundary(map_display_to_source_byte(
                        &concealed,
                        start,
                        source.len(),
                    ));
                    let src_end = source
                        .floor_char_boundary(map_display_to_source_byte(
                            &concealed,
                            end,
                            source.len(),
                        ))
                        .max(src_start);
                    per_line_ranges[vis_idx].push(src_start..src_end);
                }
            }

            for (vis_idx, &src_line) in vis_sources.iter().enumerate() {
                let first_vr = visual_rows.len();
                let line_y = first_vr as f32 * line_height;
                let ranges = &per_line_ranges[vis_idx];
                if ranges.is_empty() {
                    visual_rows.push(VisualRow {
                        visual_row: first_vr,
                        source_line: src_line,
                        sub_row: 0,
                        byte_start: starts[src_line],
                        byte_end: line_ends[src_line],
                        y: line_y,
                        height: line_height,
                    });
                } else {
                    for (sub_row, r) in ranges.iter().enumerate() {
                        let vr = visual_rows.len();
                        visual_rows.push(VisualRow {
                            visual_row: vr,
                            source_line: src_line,
                            sub_row,
                            byte_start: r.start,
                            byte_end: r.end,
                            y: vr as f32 * line_height,
                            height: line_height,
                        });
                    }
                }
                let row_count = visual_rows.len() - first_vr;
                visible_lines.push(VisibleLineMetrics {
                    source_line: src_line,
                    line_number: first_line.saturating_add(src_line),
                    first_visual_row: first_vr,
                    visual_row_count: row_count,
                    byte_start: starts[src_line],
                    y: line_y,
                    height: row_count as f32 * line_height,
                    fold: folds.fold_at(src_line),
                });
            }
        } else {
            for (vis_idx, &src_line) in vis_sources.iter().enumerate() {
                let y = vis_idx as f32 * line_height;
                visual_rows.push(VisualRow {
                    visual_row: vis_idx,
                    source_line: src_line,
                    sub_row: 0,
                    byte_start: starts[src_line],
                    byte_end: line_ends[src_line],
                    y,
                    height: line_height,
                });
                visible_lines.push(VisibleLineMetrics {
                    source_line: src_line,
                    line_number: first_line.saturating_add(src_line),
                    first_visual_row: vis_idx,
                    visual_row_count: 1,
                    byte_start: starts[src_line],
                    y,
                    height: line_height,
                    fold: folds.fold_at(src_line),
                });
            }
        }

        let total_height = visual_rows.len() as f32 * line_height;
        Self {
            source_len: source.len(),
            first_line,
            pad_y,
            line_height,
            wrap_width,
            wrap_anywhere: opts.wrap_anywhere,
            line_starts: starts.into_boxed_slice(),
            line_ends,
            folds,
            concealed: concealed.into_boxed_slice(),
            visible_lines: visible_lines.into_boxed_slice(),
            visual_rows: visual_rows.into_boxed_slice(),
            total_height,
        }
    }

    /// Authored source length in UTF-8 bytes.
    pub const fn source_len(&self) -> usize {
        self.source_len
    }

    /// 1-based line number of logical line `0`.
    pub const fn first_line(&self) -> usize {
        self.first_line
    }

    /// Vertical padding in points above the first visual row inside the scroll viewport.
    pub const fn pad_y(&self) -> f32 {
        self.pad_y
    }

    /// Height of one visual row in points (`style.line_px()`).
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
        self.line_starts.len()
    }

    /// Number of visible logical lines after collapsed folds.
    pub fn visible_line_count(&self) -> usize {
        self.visible_lines.len()
    }

    /// Number of rendered visual rows after wrapping and collapsed folds.
    pub fn visual_row_count(&self) -> usize {
        self.visual_rows.len()
    }

    /// All visible logical line metrics in ascending order.
    pub fn visible_lines(&self) -> &[VisibleLineMetrics] {
        &self.visible_lines
    }

    /// All rendered visual rows in ascending order.
    pub fn visual_rows(&self) -> &[VisualRow] {
        &self.visual_rows
    }

    /// Sanitized [`FoldMap`] used for this snapshot.
    pub const fn folds(&self) -> &FoldMap {
        &self.folds
    }

    /// Metrics for the `visible_idx`-th visible logical line.
    pub fn visible_line(&self, visible_idx: usize) -> Option<VisibleLineMetrics> {
        self.visible_lines.get(visible_idx).copied()
    }

    /// Metrics for the visible logical line corresponding to authored `source_line` (hidden lines
    /// snap to their enclosing visible fold header).
    pub fn visible_line_for_source(&self, source_line: usize) -> Option<VisibleLineMetrics> {
        if self.visible_lines.is_empty() {
            return None;
        }
        let vis_idx = self.folds.source_to_visible_line(source_line);
        self.visible_lines.get(vis_idx).copied()
    }

    /// Maps an authored UTF-8 `byte` offset (clamped to `source_len`) to 0-based `(line, col)`.
    pub fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        if self.line_starts.is_empty() {
            return (0, 0);
        }
        let clamped = byte.min(self.source_len);
        let next = self.line_starts.partition_point(|&s| s <= clamped);
        let line = next.saturating_sub(1);
        (line, clamped.saturating_sub(self.line_starts[line]))
    }

    /// Maps a 0-based `(line, col)` pair to an authored UTF-8 byte offset, clamping `line` to the
    /// last line and `col` to that line's content end (so out-of-range columns stay on `line`).
    pub fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        if self.line_starts.is_empty() {
            return 0;
        }
        let idx = line.min(self.line_starts.len() - 1);
        self.line_starts[idx].saturating_add(col).min(self.line_ends[idx])
    }

    /// Maps an authored byte offset to a displayed byte offset across collapsed folds.
    pub fn source_byte_to_display(&self, source_byte: usize) -> usize {
        map_source_to_display_byte(&self.concealed, source_byte.min(self.source_len))
    }

    /// Maps a displayed byte offset back to an authored byte offset across collapsed folds.
    pub fn display_byte_to_source(&self, display_byte: usize) -> usize {
        map_display_to_source_byte(&self.concealed, display_byte, self.source_len)
    }

    /// Returns the rendered [`VisualRow`] at text-local vertical coordinate `text_y` (clamped to
    /// the first/last row; non-finite values map to row `0`).
    pub fn visual_row_at_y(&self, text_y: f32) -> Option<VisualRow> {
        if self.visual_rows.is_empty() {
            return None;
        }
        if !text_y.is_finite() || text_y <= 0.0 {
            return Some(self.visual_rows[0]);
        }
        let idx = ((text_y / self.line_height).floor() as usize).min(self.visual_rows.len() - 1);
        Some(self.visual_rows[idx])
    }

    /// Returns the rendered [`VisualRow`] holding authored UTF-8 `byte` (clamped to `source_len`;
    /// bytes inside a collapsed fold body snap to the first visual row of the enclosing header).
    pub fn visual_row_for_byte(&self, byte: usize) -> Option<VisualRow> {
        if self.visual_rows.is_empty() {
            return None;
        }
        let clamped = byte.min(self.source_len);
        let (src_line, _) = self.byte_to_line_col(clamped);
        let metrics = self.visible_line_for_source(src_line)?;
        if self.folds.is_line_hidden(src_line) {
            return self.visual_rows.get(metrics.first_visual_row).copied();
        }
        let end = metrics.first_visual_row + metrics.visual_row_count;
        let slice = &self.visual_rows[metrics.first_visual_row..end];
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

    /// Text-local `y` coordinate in points for authored UTF-8 `byte`.
    pub fn y_for_byte(&self, byte: usize) -> f32 {
        self.visual_row_for_byte(byte).map_or(0.0, |r| r.y)
    }

    /// Text-local `y` coordinate in points for 0-based `(line, col)`.
    pub fn y_for_line_col(&self, line: usize, col: usize) -> f32 {
        self.visual_row_for_line_col(line, col).map_or(0.0, |r| r.y)
    }

    /// Builds a [`SourceAnchor`] for authored UTF-8 `byte` with `pixel_offset`.
    pub fn anchor_for_byte(&self, byte: usize, pixel_offset: f32) -> SourceAnchor {
        let clamped = byte.min(self.source_len);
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
        let line_start = self.line_starts.get(row.source_line).copied().unwrap_or(0);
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
