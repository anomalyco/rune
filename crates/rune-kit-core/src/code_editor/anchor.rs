//! Settled source-position scroll anchors ([`SourceAnchor`]), layout snapshots
//! ([`CodeLayoutSnapshot`]), and live query/restore handles ([`CodeLayoutHandle`]) for
//! [`CodeView`](super::CodeView) and [`CodeEditor`](super::CodeEditor).

mod snapshot;

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use rune::text::TextMeasurer;
use rune::{TextStyle, Tx};

use super::fold::{FoldByteMap, FoldMap, FoldRange};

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
    /// Height of this visual row in points (measured from Parley line bounds when available,
    /// falling back to `style.line_px()`).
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

/// Captures the active pluggable [`TextMeasurer`] used when building a [`CodeLayoutSnapshot`] so
/// later horizontal byte queries reuse the same measurer even after the originating `lend` scope
/// ends (or while another measurer is active).
#[derive(Clone, Default)]
struct SnapshotMeasurer(Option<Rc<dyn TextMeasurer>>);

impl SnapshotMeasurer {
    fn as_deref(&self) -> Option<&dyn TextMeasurer> {
        self.0.as_deref()
    }
}

impl fmt::Debug for SnapshotMeasurer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SnapshotMeasurer")
            .field(&self.0.as_ref().map(|_| ".."))
            .finish()
    }
}

impl PartialEq for SnapshotMeasurer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b)),
            _ => false,
        }
    }
}

/// Settled mapping between authored source coordinates (`(line, col)` / UTF-8 byte offset) and
/// rendered layout coordinates (`VisualRow` / `y` in points), computed with Parley's line breaker
/// over the fold-projected text.
#[derive(Clone, Debug, PartialEq)]
struct LayoutRows {
    style: TextStyle,
    measurer: SnapshotMeasurer,
    display: Box<str>,
    folded_source: Option<Box<str>>,
    line_starts: Box<[usize]>,
    line_ends: Box<[usize]>,
    visible_lines: Box<[VisibleLineMetrics]>,
    visual_rows: Box<[VisualRow]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodeLayoutSnapshot {
    first_line: usize,
    pad_y: f32,
    line_height: f32,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    folds: FoldMap,
    byte_map: FoldByteMap,
    rows: Box<LayoutRows>,
    total_height: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CodeLayoutSnapshot>() <= 184);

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

    /// Text-local `[x, y]` coordinates in points for authored UTF-8 `byte`.
    pub fn position_for_byte(&self, byte: usize) -> Option<[f32; 2]> {
        self.0.borrow().snapshot.as_ref().map(|s| s.position_for_byte(byte))
    }

    /// Text-local `[x, y]` coordinates in points for 0-based `(line, col)`.
    pub fn position_for_line_col(&self, line: usize, col: usize) -> Option<[f32; 2]> {
        self.0.borrow().snapshot.as_ref().map(|s| s.position_for_line_col(line, col))
    }

    /// Text-local `x` coordinate in points for authored UTF-8 `byte`.
    pub fn x_for_byte(&self, byte: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.x_for_byte(byte))
    }

    /// Text-local `x` coordinate in points for 0-based `(line, col)`.
    pub fn x_for_line_col(&self, line: usize, col: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.x_for_line_col(line, col))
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
