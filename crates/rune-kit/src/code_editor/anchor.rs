//! Settled source-position scroll anchors ([`SourceAnchor`]), layout snapshots
//! ([`CodeLayoutSnapshot`]), and live query/restore handles ([`CodeLayoutHandle`]) for
//! [`CodeView`](super::CodeView) and [`CodeEditor`](super::CodeEditor).

use std::cell::RefCell;
use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use rune::text::RichLayoutOptions;
use rune::{TextStyle, Tx};

use super::fold::{
    FoldMap, FoldRange, line_content_end, map_display_to_source_byte, map_source_to_display_byte,
    resolve_line_starts, strip_byte_ranges,
};

/// Converts an authored UTF-8 `byte` offset in `source` to a 0-based `(line, col)` pair where
/// `col` is a UTF-8 byte offset within `line` (clamped to a valid char boundary).
pub fn byte_to_line_col(source: &str, byte: usize) -> (usize, usize) {
    let clamped = source.floor_char_boundary(byte.min(source.len()));
    let prefix = &source.as_bytes()[..clamped];
    let mut line = 0usize;
    let mut last_nl = 0usize;
    for (i, &b) in prefix.iter().enumerate() {
        if b == b'\n' {
            line += 1;
            last_nl = i + 1;
        }
    }
    (line, clamped - last_nl)
}

/// Converts a 0-based `(line, col)` pair (with `col` in UTF-8 bytes) to an authored UTF-8 byte
/// offset in `source`, clamping out-of-range lines/columns to the line's content end and flooring
/// to a valid char boundary.
pub fn line_col_to_byte(source: &str, line: usize, col: usize) -> usize {
    let mut cur_line = 0usize;
    let mut start = 0usize;
    let bytes = source.as_bytes();
    while cur_line < line {
        let Some(rel_nl) = bytes[start..].iter().position(|&b| b == b'\n') else {
            break;
        };
        start += rel_nl + 1;
        cur_line += 1;
    }
    let mut end = bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |rel| start + rel);
    if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    source.floor_char_boundary(start.saturating_add(col).min(end))
}

/// A source-position scroll anchor inside a [`CodeView`](super::CodeView) or
/// [`CodeEditor`](super::CodeEditor), invariant across word-wrap toggles, viewport width resizes,
/// line-height changes, and fold toggles.
///
/// Coordinates are 0-based relative to the authored (unfolded) source text. `pixel_offset` uses
/// the same sign convention as [`Tx::read_anchor`](rune::Tx::read_anchor) and
/// [`Tx::scroll_key_to`](rune::Tx::scroll_key_to): `row_content_y - scroll_y` (negative when the
/// anchored visual row is partially scrolled above the viewport top edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceAnchor {
    /// 0-based logical line index in the authored source.
    pub line: usize,
    /// UTF-8 byte offset within `line` (clamped to a valid char boundary by snapshots).
    pub col: usize,
    /// UTF-8 byte offset in the authored source.
    pub byte: usize,
    /// Visual row top minus scroll offset (`(pad_y + row.y) - scroll_y`), negative when clipped
    /// above the top of the scroll viewport.
    pub pixel_offset: f32,
}

impl SourceAnchor {
    /// Creates a [`SourceAnchor`] with explicit `line`, `col`, `byte`, and `pixel_offset`.
    pub const fn new(line: usize, col: usize, byte: usize, pixel_offset: f32) -> Self {
        Self { line, col, byte, pixel_offset }
    }

    /// Creates a [`SourceAnchor`] aligned with the top of 0-based logical `line` (`col = 0`,
    /// `pixel_offset = 0.0`).
    pub const fn at_line(line: usize) -> Self {
        Self { line, col: 0, byte: 0, pixel_offset: 0.0 }
    }

    /// Creates a [`SourceAnchor`] at 0-based `(line, col)` with `pixel_offset`.
    pub const fn at_line_col(line: usize, col: usize, pixel_offset: f32) -> Self {
        Self { line, col, byte: 0, pixel_offset }
    }
}

/// One rendered (wrapped or unwrapped) visual row in text-local coordinates (`y = 0.0` at the top
/// of the code text element, excluding `pad_y`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisualRow {
    /// 0-based visual row index in the rendered output.
    pub visual_row: usize,
    /// 0-based logical line index in the authored (unfolded) source.
    pub source_line: usize,
    /// 0-based sub-row index within `source_line` (`0` for the line's first visual row).
    pub sub_row: usize,
    /// Inclusive authored UTF-8 byte offset where this visual row begins.
    pub byte_start: usize,
    /// Exclusive authored UTF-8 byte offset where this visual row ends (without `\r`/`\n`).
    pub byte_end: usize,
    /// Top coordinate in points relative to the top of the code text element.
    pub y: f32,
    /// Height of this visual row in points (`style.line_px()`).
    pub height: f32,
}

/// Rendered metrics for one visible 0-based logical source line in text-local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleLineMetrics {
    /// 0-based logical line index in the authored source.
    pub source_line: usize,
    /// 1-based display line number (`first_line + source_line`).
    pub line_number: usize,
    /// First 0-based visual row index occupied by this logical line.
    pub first_visual_row: usize,
    /// Number of visual rows occupied by this logical line (`>= 1`).
    pub visual_row_count: usize,
    /// Authored UTF-8 byte offset where this logical line starts.
    pub byte_start: usize,
    /// Top coordinate in points relative to the top of the code text element.
    pub y: f32,
    /// Total height across all visual rows of this logical line in points.
    pub height: f32,
    /// Sanitized [`FoldRange`] starting at this line, if any.
    pub fold: Option<FoldRange>,
}

/// Parameters controlling [`CodeLayoutSnapshot::build`].
#[derive(Clone, Copy, Debug)]
pub struct CodeLayoutOptions<'a> {
    /// Monospace text style used to shape the code element.
    pub style: TextStyle,
    /// 1-based line number shown for logical line `0` (clamped to `>= 1`).
    pub first_line: usize,
    /// Shared vertical padding above the code element inside its scroll viewport.
    pub pad_y: f32,
    /// Effective wrap width in points, or `None` when unwrapped.
    pub wrap_width: Option<f32>,
    /// Whether unbroken tokens wrap anywhere ([`El::wrap_anywhere`](rune::El::wrap_anywhere)).
    pub wrap_anywhere: bool,
    /// Optional precomputed ascending line-start offsets (automatically rebased from `starts[0]`).
    pub line_starts: Option<&'a [usize]>,
}

impl<'a> CodeLayoutOptions<'a> {
    /// Creates default unwrapped options for `style` (`first_line = 1`, `pad_y = 0.0`).
    pub const fn new(style: TextStyle) -> Self {
        Self {
            style,
            first_line: 1,
            pad_y: 0.0,
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
        }
    }
}

/// Settled mapping between authored source coordinates (`(line, col)` / UTF-8 byte offset) and
/// rendered layout coordinates (`VisualRow` / `y` in points), computed with Parley's line breaker
/// over the fold-projected text.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeLayoutSnapshot {
    source_len: usize,
    first_line: usize,
    pad_y: f32,
    line_height: f32,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    line_starts: Box<[usize]>,
    line_ends: Box<[usize]>,
    folds: FoldMap,
    concealed: Box<[Range<usize>]>,
    visible_lines: Box<[VisibleLineMetrics]>,
    visual_rows: Box<[VisualRow]>,
    total_height: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CodeLayoutSnapshot>() <= 184);

impl CodeLayoutSnapshot {
    /// Builds a [`CodeLayoutSnapshot`] from `source`, optional `folds`, and `opts`.
    pub fn build(source: &str, folds: &[FoldRange], opts: CodeLayoutOptions<'_>) -> Self {
        let starts = resolve_line_starts(source, opts.line_starts);
        let line_count = starts.len().max(1);
        let fold_map = FoldMap::new(line_count, folds);
        Self::build_with_folds(source, starts, fold_map, opts)
    }

    pub(super) fn build_with_folds(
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
        let mut line_ends = Vec::with_capacity(line_count);
        for i in 0..line_count {
            line_ends.push(line_content_end(source, &starts, i));
        }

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
            line_ends: line_ends.into_boxed_slice(),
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

#[derive(Default)]
struct CodeLayoutHandleInner {
    snapshot: Option<Rc<CodeLayoutSnapshot>>,
    scroll_offset: [f32; 2],
    text_rect: Option<[f32; 4]>,
    wrap_settled: bool,
}

/// Cloneable handle attached to a [`CodeView`](super::CodeView) or
/// [`CodeEditor`](super::CodeEditor) via `.layout_handle(&handle)` to read its latest settled
/// [`CodeLayoutSnapshot`], live scroll offset, and top visible [`SourceAnchor`], and to restore
/// scroll position across wrap toggles, resizes, line-height changes, and folds.
///
/// Zero per-frame layout work occurs when no handle is attached.
#[derive(Clone, Default)]
pub struct CodeLayoutHandle(Rc<RefCell<CodeLayoutHandleInner>>);

impl fmt::Debug for CodeLayoutHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.0.borrow();
        f.debug_struct("CodeLayoutHandle")
            .field("has_snapshot", &inner.snapshot.is_some())
            .field("scroll_offset", &inner.scroll_offset)
            .field("text_rect", &inner.text_rect)
            .field("wrap_settled", &inner.wrap_settled)
            .finish()
    }
}

impl CodeLayoutHandle {
    /// Creates a new empty handle.
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn publish_snapshot(&self, snapshot: CodeLayoutSnapshot, wrap_settled: bool) {
        let mut inner = self.0.borrow_mut();
        inner.snapshot = Some(Rc::new(snapshot));
        inner.wrap_settled = wrap_settled;
    }

    pub(super) fn record_text_rect(&self, rect: [f32; 4], wrap_settled: bool) {
        let mut inner = self.0.borrow_mut();
        inner.text_rect = Some(rect);
        inner.wrap_settled = wrap_settled;
    }

    /// Returns the latest [`CodeLayoutSnapshot`], or `None` before the first build.
    pub fn snapshot(&self) -> Option<Rc<CodeLayoutSnapshot>> {
        self.0.borrow().snapshot.clone()
    }

    /// Returns whether word-wrap width has settled with the latest laid-out text box (`true`
    /// immediately when unwrapped or when an explicit `wrap_width` was supplied).
    pub fn is_wrap_settled(&self) -> bool {
        self.0.borrow().wrap_settled
    }

    /// Returns the inner text element's latest laid-out rect `[x, y, w, h]` in points, if laid out.
    pub fn text_rect(&self) -> Option<[f32; 4]> {
        self.0.borrow().text_rect
    }

    /// Returns the latest tracked scroll offset `[x, y]` in points.
    pub fn scroll_offset(&self) -> [f32; 2] {
        self.0.borrow().scroll_offset
    }

    /// Updates the tracked scroll offset `[x, y]` (called automatically for internal viewports;
    /// callers with an outer scroll viewport can forward `El::on_scroll_offset` here).
    pub fn set_scroll_offset(&self, offset: [f32; 2]) {
        let x = if offset[0].is_finite() { offset[0].max(0.0) } else { 0.0 };
        let y = if offset[1].is_finite() { offset[1].max(0.0) } else { 0.0 };
        self.0.borrow_mut().scroll_offset = [x, y];
    }

    /// Reads the top visible [`SourceAnchor`] at the currently tracked vertical scroll offset.
    pub fn read_anchor(&self) -> Option<SourceAnchor> {
        let inner = self.0.borrow();
        let snap = inner.snapshot.as_ref()?;
        Some(snap.anchor_at_scroll_y(inner.scroll_offset[1]))
    }

    /// Reads the top visible [`SourceAnchor`] at an explicit viewport vertical `scroll_y`.
    pub fn read_anchor_at(&self, scroll_y: f32) -> Option<SourceAnchor> {
        self.0.borrow().snapshot.as_ref().map(|s| s.anchor_at_scroll_y(scroll_y))
    }

    /// Computes the vertical `scroll_y` that restores `anchor` against the latest snapshot.
    pub fn scroll_y_for_anchor(&self, anchor: SourceAnchor) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.scroll_y_for_anchor(anchor))
    }

    /// Jumps `scroll_key` (for example `"my-code/scroll"` or an app-owned outer scroll viewport
    /// key) instantaneously to `anchor` via [`Tx::scroll_to_instant`], returning the target `y`.
    pub fn scroll_to_anchor(
        &self,
        tx: &mut Tx,
        scroll_key: impl Into<String>,
        anchor: SourceAnchor,
    ) -> Option<f32> {
        let (x, y) = {
            let inner = self.0.borrow();
            let snap = inner.snapshot.as_ref()?;
            (inner.scroll_offset[0], snap.scroll_y_for_anchor(anchor))
        };
        tx.scroll_to_instant(scroll_key, x, y);
        self.0.borrow_mut().scroll_offset[1] = y;
        Some(y)
    }

    /// Smoothly glides `scroll_key` vertically to `anchor` via [`Tx::scroll_to_y`], returning the
    /// target `y`.
    pub fn glide_to_anchor(
        &self,
        tx: &mut Tx,
        scroll_key: impl Into<String>,
        anchor: SourceAnchor,
    ) -> Option<f32> {
        let y = self.scroll_y_for_anchor(anchor)?;
        tx.scroll_to_y(scroll_key, y);
        Some(y)
    }

    /// Text-local `y` coordinate in points for authored UTF-8 `byte`.
    pub fn y_for_byte(&self, byte: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.y_for_byte(byte))
    }

    /// Text-local `y` coordinate in points for 0-based `(line, col)`.
    pub fn y_for_line_col(&self, line: usize, col: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.y_for_line_col(line, col))
    }

    /// Rendered [`VisualRow`] at text-local vertical coordinate `text_y`.
    pub fn visual_row_at_y(&self, text_y: f32) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_at_y(text_y))
    }

    /// Rendered [`VisualRow`] holding authored UTF-8 `byte`.
    pub fn visual_row_for_byte(&self, byte: usize) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_for_byte(byte))
    }

    /// Rendered [`VisualRow`] holding 0-based `(line, col)`.
    pub fn visual_row_for_line_col(&self, line: usize, col: usize) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_for_line_col(line, col))
    }
}
