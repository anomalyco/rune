//! A terminal's screen as one element ([`grid`]): rows of cells on a fixed monospace grid,
//! painted directly instead of as an element per row and per wide cell.
//!
//! A row is its narrow cells' text with styled spans (one shaped line), the cells that must sit
//! exactly on their column (wide CJK, emoji, glyphs of other widths), background and selection
//! runs, and a vector layer over the text (box drawing, curly underlines). It draws exactly as
//! that row drew built from elements (`rich` line, a `text` per pinned cell, `el` fills, a
//! `canvas`): the same layouts, glyph masks and pixel snapping. A row is shaped once and keeps
//! its layout while the app hands back the same [`GridRow`], so a screen where one row changed
//! shapes that row only.

use std::cell::RefCell;
use std::rc::Rc;

use rune_layout::prelude::*;

use super::{El, TextSpec, base};
use crate::color::Color;
use crate::shape::Shape;
use std::any::Any;

use crate::text::{Span};
use crate::tok::TextStyle;

/// One row of a [`grid`]. Build it once per row the terminal shows and hand the same `Rc` back
/// while the row is unchanged: it keeps its shaped layout.
pub struct GridRow {
    #[doc(hidden)] pub line: TextSpec,
    pub cells: Vec<GridCell>,
    #[doc(hidden)] pub fills: Vec<GridFill>,
    pub over: Option<Shape>,
    /// [`GridRow::reading_line`].
    #[doc(hidden)] pub reading_line: Option<Box<str>>,
    /// The row's shaped line and cells at the scale, width, and text epoch they were shaped for.
    #[doc(hidden)] pub laid: RefCell<Option<Box<dyn ErasedLaidRow>>>,
    /// What the row drew last, to draw again while nothing it depends on changed.
    #[doc(hidden)] pub drawn: RefCell<Option<DrawnRow>>,
    /// [`GridRow::wraps`].
    #[doc(hidden)] pub wraps: bool,
    /// [`GridRow::wrap_spacer`].
    #[doc(hidden)] pub wrap_spacer: bool,
    /// [`GridRow::byte_order`].
    #[doc(hidden)] pub byte_order: bool,
}

#[doc(hidden)] pub struct GridCell {
    pub content: super::TextStr,
    #[doc(hidden)] pub style_ref: super::text_spec::StyleRef,
    pub color: Color,
    #[doc(hidden)] pub col: u16,
    pub width: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<GridCell>() == 56);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<GridCell>() == 36);

impl GridCell {
    #[inline]
    #[doc(hidden)] pub fn style(&self) -> TextStyle {
        self.style_ref.as_box().style
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct GridFill {
    pub start: u16,
    #[doc(hidden)] pub end: u16,
    pub color: Color,
}

/// A row's instances as it last painted them, keyed scroll-invariantly (without vertical
/// origin or vertical clip edges) so unchanged rows translate by integer device-pixel `dy` on
/// scroll while keeping their sampled atlas pages resident.
#[doc(hidden)] pub struct DrawnRow {
    pub key: u64,
    /// Snapped/exact row top `row_r[1]` (device px) where `instances` were recorded.
    #[doc(hidden)] pub y: f32,
    /// Vertical clip `[clip[1], clip[3]]` stored on `instances`.
    #[doc(hidden)] pub clip_y: [f32; 2],
    /// Minimum `rect[1] + rect[3]` across glyph instances (`+inf` if none).
    #[doc(hidden)] pub min_glyph_y1: f32,
    /// Maximum `rect[1]` across glyph instances (`-inf` if none).
    #[doc(hidden)] pub max_glyph_y0: f32,
    /// Minimum/maximum rounded y-coordinate relative to `y`, rejecting shifts that cross `0.0`
    /// where `f32::round()` flips half-away-from-zero rounding direction.
    #[doc(hidden)] pub min_rel_y: f32,
    pub max_rel_y: f32,
    /// True when `row.over` emitted instances that may store endpoints beyond `rect[1]`.
    #[doc(hidden)] pub has_shape: bool,
    /// True when `row.over` emitted a `KIND_RADIAL` gradient (center relative to `origin[1]`).
    #[doc(hidden)] pub has_radial: bool,
    pub instances: Vec<crate::render::Instance>,
    #[doc(hidden)] pub pages: Vec<(u16, u32)>,
    pub glyphs: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub hits: std::cell::Cell<u32>,
}

/// Type-erased cached row layout stored on [`GridRow::laid`] so `rune-el` stays independent of
/// `rune-text::BrokenParagraph`.
#[doc(hidden)]
pub trait ErasedLaidRow: Any {
    /// Heap bytes retained by the boxed row layout and its cached cell-layout vector.
    fn retained_vec_bytes(&self) -> usize;
    fn as_any(&self) -> &dyn Any;
}

impl GridRow {
    /// A row whose narrow cells read `text` (a space for each empty or pinned cell), styled by
    /// `spans` (colour, weight, italic, single underline) over `style`.
    #[inline]
    pub fn new(text: impl super::IntoTextStr, spans: Vec<Span>, style: TextStyle) -> GridRow {
        Self::new_inner(text.into_text_str(), spans, style)
    }

    fn new_inner(content: super::TextStr, spans: Vec<Span>, style: TextStyle) -> GridRow {
        crate::el::used::mark_grid();
        let mut line = TextSpec::new(content);
        if !spans.is_empty() {
            let flat = if super::spans_already_flat(&spans) {
                spans
            } else {
                crate::text::flatten_spans(&spans)
            };
            line.spans = super::SharedSpans::from_vec(flat);
        }
        line.set_style(style);
        line.truncate_fade = true;
        line.set_dir(super::TextDir::Fixed(super::Flow::Ltr));
        GridRow {
            line,
            cells: Vec::new(),
            fills: Vec::new(),
            over: None,
            reading_line: None,
            laid: RefCell::new(None),
            drawn: RefCell::new(None),
            wraps: false,
            wrap_spacer: false,
            byte_order: false,
        }
    }

    /// A cell drawn on its own at column `col`, `width` columns wide: a wide or fallback glyph
    /// that mustn't move the columns after it. The line holds a space for each of its columns.
    #[inline]
    pub fn cell(mut self, col: u16, width: u16, text: impl super::IntoTextStr, style: TextStyle, color: Color) -> GridRow {
        self.push_cell_inner(col, width, text.into_text_str(), style, color);
        self
    }

    fn push_cell_inner(&mut self, col: u16, width: u16, content: super::TextStr, style: TextStyle, color: Color) {
        let style_ref = self
            .cells
            .iter()
            .rev()
            .take(2)
            .find(|c| c.style_ref.matches(style))
            .map(|c| c.style_ref.clone())
            .unwrap_or_else(|| self.line.style_ref.reuse_or_intern(style));
        self.cells.push(GridCell { col, width: width.max(1), content, style_ref, color });
    }

    /// The row runs on into the next (the terminal wrapped a line longer than the screen is
    /// wide): a screen reader reads the two as one line of text, with no line break between
    /// them. Every other row ends its line.
    pub fn wraps(mut self, wraps: bool) -> GridRow {
        self.wraps = wraps;
        self
    }

    /// Draws this row's line and pinned cells strictly left-to-right in logical byte order when
    /// `enabled` is true, bypassing UAX #9 bidirectional reordering so monospace cells stay at
    /// their logical columns without pinning RTL cells individually. Off by default.
    pub fn byte_order(mut self, enabled: bool) -> GridRow {
        self.byte_order = enabled;
        let dir = if enabled { crate::el::TextDir::ByteOrder } else { crate::el::TextDir::Fixed(crate::el::Flow::Ltr) };
        self.line.set_dir(dir);
        self
    }

    /// Fills columns `start..end` (a background run, or the selection over one) under the text.
    pub fn fill(mut self, start: u16, end: u16, color: Color) -> GridRow {
        if end > start {
            self.fills.push(GridFill { start, end, color });
        }
        self
    }

    /// Vector strokes and fills over the text, in the row's points (box drawing, curly and
    /// double underlines, strikethrough).
    pub fn shape(mut self, shape: Shape) -> GridRow {
        crate::el::used::mark_vector();
        self.over = (!shape.is_empty()).then_some(shape);
        self
    }

    /// What a reader reads of the row: [`Self::reading_line`] (or the drawn line) with each
    /// pinned cell's text in its columns, trailing spaces dropped, and for each character the
    /// column it starts in and how many it spans.
    #[doc(hidden)] pub fn reading(&self) -> (String, Vec<(u16, u16)>) {
        let line = self.reading_line.as_deref().unwrap_or(&self.line.content);
        let mut cols: Vec<(&str, u16)> = line
            .char_indices().map(|(i, c)| (&line[i..i + c.len_utf8()], 1)).collect();
        for c in &self.cells {
            let (at, w) = (usize::from(c.col), usize::from(c.width));
            if cols.len() < at + w {
                cols.resize(at + w, (" ", 1));
            }
            cols[at] = (c.content.as_str(), c.width);
            cols[at + 1..at + w].iter_mut().for_each(|s| *s = ("", 0));
        }
        let end = cols.iter().rposition(|(s, _)| !s.trim().is_empty()).map_or(0, |i| i + 1);
        let (mut text, mut places) = (String::new(), Vec::new());
        for (col, (s, w)) in cols.into_iter().take(end).enumerate() {
            for (k, ch) in s.chars().enumerate() {
                text.push(ch);
                // Marks combining onto a cell's first character take no room of their own.
                places.push((col as u16, if k == 0 { w } else { 0 }));
            }
        }
        (text, places)
    }
}

/// What [`grid`] paints.
#[doc(hidden)] pub struct Grid {
    pub cols: u16,
    #[doc(hidden)] pub cell: [f32; 2],
    pub rows: Vec<Rc<GridRow>>,
    /// The cursor's cell (column, row), as the accessibility tree's caret.
    #[doc(hidden)] pub caret: Option<(u16, u16)>,
}

impl GridRow {
    fn retained_bytes(&self, seen: &mut rune_core::HashSet<usize>) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.line.retained_bytes(seen).saturating_sub(std::mem::size_of::<TextSpec>()))
            .saturating_add(self.cells.capacity().saturating_mul(std::mem::size_of::<GridCell>()))
            .saturating_add(self.fills.capacity().saturating_mul(std::mem::size_of::<GridFill>()));
        for cell in &self.cells {
            bytes = bytes.saturating_add(cell.content.retained_bytes(seen));
        }
        if let Some(shape) = &self.over {
            bytes = bytes.saturating_add(shape.retained_bytes());
        }
        if let Some(reading) = &self.reading_line {
            bytes = bytes.saturating_add(reading.len());
        }
        if let Ok(drawn) = self.drawn.try_borrow()
            && let Some(d) = drawn.as_ref()
        {
            bytes = bytes
                .saturating_add(d.instances.capacity().saturating_mul(std::mem::size_of::<crate::render::Instance>()))
                .saturating_add(d.pages.capacity().saturating_mul(std::mem::size_of::<(u16, u32)>()));
        }
        if let Ok(laid) = self.laid.try_borrow()
            && let Some(l) = laid.as_ref()
        {
            bytes = bytes.saturating_add(l.retained_vec_bytes());
        }
        bytes
    }
}

impl Grid {
    /// Approximate heap bytes owned by this [`Grid`] and its distinct [`GridRow`] entries
    /// (excluding the enclosing `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut seen = rune_core::HashSet::default();
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.rows.capacity().saturating_mul(std::mem::size_of::<Rc<GridRow>>()));
        for row in &self.rows {
            if seen.insert(Rc::as_ptr(row).addr()) {
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(row.retained_bytes(&mut seen));
            }
        }
        bytes
    }
}

/// A terminal's screen: `rows` top to bottom, each `cell_h` points tall and `cols` columns of`
/// `cell_w` points wide from the element's left edge. Size the element like any box; rows past its
/// height are clipped by it as any content is. Accessibility reads it as a terminal with a
/// text line per row, each ending in a line break unless it [wraps](GridRow::wraps) on.
pub fn grid(cols: u16, cell_w: f32, cell_h: f32, rows: Vec<Rc<GridRow>>) -> El {
    crate::el::used::mark_grid();
    let mut e = base(FlexDirection::Row);
    e.vis.cold_mut().grid = Some(Rc::new(Grid { cols, cell: [cell_w, cell_h], rows, caret: None }));
    e.set_role_name("terminal");
    e
}

impl El {
    /// The cell (`col`, `row`) a [`grid`]'s cursor is on, which a screen reader follows as its
    /// caret: it reads the character there and moves from it by character, word and line. It
    /// draws nothing; leave it unset while the program hides its cursor.
    pub fn grid_caret(mut self, col: u16, row: u16) -> Self {
        crate::el::used::mark_grid();
        if let Some(g) = self.vis.cold_mut().grid.as_mut().and_then(Rc::get_mut) {
            g.caret = Some((col, row));
        }
        self
    }
}

impl std::fmt::Debug for Grid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grid").field("cell", &self.cell).field("rows", &self.rows.len()).finish()
    }
}

impl GridRow {
    /// Marks the row's last column as left empty so a wide glyph could start the next row.
    /// When paired with [`Self::wraps`], accessibility padding stops at `cols - 1` instead of
    /// inserting a trailing space for that column.
    pub fn wrap_spacer(mut self) -> GridRow {
        self.wrap_spacer = true;
        self
    }

    /// Text a reader reads in place of the drawn line: one scalar per column (for example a
    /// vector glyph's character drawn via [`Self::shape`], or a space elsewhere). Pinned cells
    /// still supply their own text and widths, and painting stays unchanged.
    #[inline]
    pub fn reading_line(mut self, text: impl Into<Box<str>>) -> GridRow {
        self.set_reading_line_inner(text.into());
        self
    }

    fn set_reading_line_inner(&mut self, text: Box<str>) {
        self.reading_line = Some(text);
    }

    /// The index in [`Self::reading`]'s text of the character at column `col`: the one that
    /// starts there or covers it, or the end of the text past it.
    #[doc(hidden)] pub fn char_at(places: &[(u16, u16)], col: u16) -> usize {
        places.iter().position(|&(c, w)| c.saturating_add(w.max(1)) > col).unwrap_or(places.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_row_reading_preserves_multibyte_wide_cells_padding_and_combining_marks() {
        let style = TextStyle::new(13.0, 400.0);
        let row = GridRow::new("aé  z   ", Vec::new(), style)
            .cell(2, 2, "漢", style, Color::WHITE)
            .cell(6, 1, "e\u{0301}", style, Color::WHITE)
            .cell(9, 2, "🚀", style, Color::WHITE);
        let (text, places) = row.reading();
        assert_eq!(text, "aé漢z e\u{0301}  🚀");
        assert_eq!(
            places,
            vec![
                (0, 1),
                (1, 1),
                (2, 2),
                (4, 1),
                (5, 1),
                (6, 1),
                (6, 0),
                (7, 1),
                (8, 1),
                (9, 2),
            ],
        );
        assert_eq!(GridRow::char_at(&places, 2), 2);
        assert_eq!(GridRow::char_at(&places, 3), 2);
        assert_eq!(GridRow::char_at(&places, 6), 5);
        assert_eq!(GridRow::char_at(&places, 8), 8);
        assert_eq!(GridRow::char_at(&places, 10), 9);
    }
}

impl DrawnRow {
    #[doc(hidden)]
    pub fn new(
        key: u64,
        y: f32,
        clip_y: [f32; 2],
        min_glyph_y1: f32,
        max_glyph_y0: f32,
        min_rel_y: f32,
        max_rel_y: f32,
        has_shape: bool,
        has_radial: bool,
        instances: Vec<crate::render::Instance>,
        pages: Vec<(u16, u32)>,
        glyphs: usize,
    ) -> Self {
        Self {
            key, y, clip_y, min_glyph_y1, max_glyph_y0, min_rel_y, max_rel_y,
            has_shape, has_radial, instances, pages, glyphs,
            #[cfg(any(test, feature = "test-helpers"))]
            hits: std::cell::Cell::new(0),
        }
    }
}
