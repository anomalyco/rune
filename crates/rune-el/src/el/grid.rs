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

use crate::text::{Link, Span, TextDecoration};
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

impl std::fmt::Debug for GridCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GridCell")
            .field("col", &self.col)
            .field("width", &self.width)
            .field("content", &self.content.as_str())
            .field("color", &self.color)
            .finish()
    }
}

/// Optional spans and styled line decorations attached to a pinned [`GridCell`], stored
/// out-of-line in [`GridRow::line`]'s cold text storage (`TextExtra`) so [`GridRow`] and
/// [`GridCell`] keep their exact layouts and plain rows/cells allocate nothing.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct GridCellExtra {
    /// Index of the owning cell in [`GridRow::cells`].
    #[doc(hidden)] pub cell_index: u32,
    #[doc(hidden)] pub spans: Vec<Span>,
    #[doc(hidden)] pub decorations: Vec<TextDecoration>,
}

#[derive(Clone, Copy, Debug)]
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
    /// Heap bytes retained by the boxed row layout and its cached cell-layout slice.
    fn retained_vec_bytes(&self) -> usize;
    fn as_any(&self) -> &dyn Any;
}

impl GridRow {
    /// A row whose narrow cells read `text` (a space for each empty or pinned cell), styled by
    /// `spans` (colour, weight, italic, single underline) over `style`.
    ///
    /// `text` is shaped as a single line using the font's own glyph advances rather than
    /// [`grid`]'s `cell_w`; match `style`'s advance plus `tracking` to `cell_w` so columns stay
    /// aligned with [`Self::fill`], [`Self::cell`], and [`El::grid_caret`] (see [`grid`]).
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

    /// Sets the default ink colour for unspanned text in this row, overriding the enclosing
    /// [`grid`]'s [`El::color`] and [`Cx::foreground`](crate::Cx::foreground).
    #[inline]
    pub fn color(mut self, color: Color) -> GridRow {
        self.line.color = color;
        self.line.set_inked(true);
        self
    }

    /// Like [`Self::cell`], but attaches styled UTF-8 byte [`Span`]s (colour, weight, italic,
    /// background, single underline) to the pinned cell without growing [`GridCell`].
    #[inline]
    pub fn cell_rich(
        mut self,
        col: u16,
        width: u16,
        text: impl super::IntoTextStr,
        spans: Vec<Span>,
        style: TextStyle,
        color: Color,
    ) -> GridRow {
        self.push_cell_rich_inner(col, width, text.into_text_str(), spans, style, color);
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

    fn push_cell_rich_inner(
        &mut self,
        col: u16,
        width: u16,
        content: super::TextStr,
        spans: Vec<Span>,
        style: TextStyle,
        color: Color,
    ) {
        self.push_cell_inner(col, width, content, style, color);
        if !spans.is_empty() {
            let flat = if super::spans_already_flat(&spans) {
                spans
            } else {
                crate::text::flatten_spans(&spans)
            };
            let cell_index = (self.cells.len() - 1) as u32;
            self.line.cold.grid_cell_extras.push(GridCellExtra { cell_index, spans: flat, decorations: Vec::new() });
        }
    }

    fn cell_extra_mut(&mut self, cell_index: u32) -> &mut GridCellExtra {
        let extras = &mut self.line.cold.grid_cell_extras;
        match extras.binary_search_by_key(&cell_index, |e| e.cell_index) {
            Ok(pos) => &mut extras[pos],
            Err(pos) => {
                extras.insert(pos, GridCellExtra { cell_index, spans: Vec::new(), decorations: Vec::new() });
                &mut extras[pos]
            }
        }
    }

    /// Attaches a styled [`TextDecoration`] (underline, overline, or strikethrough in solid,
    /// double, dotted, dashed, or wavy style) over UTF-8 bytes of the pinned cell at column
    /// `col`. Ignored when no pinned cell sits at `col` or when `decoration` is empty.
    pub fn cell_decoration(mut self, col: u16, decoration: TextDecoration) -> GridRow {
        if decoration.start < decoration.end
            && let Some(idx) = self.cells.iter().rposition(|c| c.col == col)
        {
            self.cell_extra_mut(idx as u32).decorations.push(decoration);
        }
        self
    }

    /// Attaches multiple styled [`TextDecoration`]s to the pinned cell at column `col` (see
    /// [`Self::cell_decoration`]).
    pub fn cell_decorations(
        mut self,
        col: u16,
        decorations: impl IntoIterator<Item = TextDecoration>,
    ) -> GridRow {
        let mut iter = decorations.into_iter().filter(|d| d.start < d.end);
        if let Some(first) = iter.next()
            && let Some(idx) = self.cells.iter().rposition(|c| c.col == col)
        {
            let out = &mut self.cell_extra_mut(idx as u32).decorations;
            out.push(first);
            out.extend(iter);
        }
        self
    }

    /// Returns the optional out-of-line spans and decorations for `self.cells[cell_index]`.
    #[inline]
    #[doc(hidden)] pub fn cell_extra(&self, cell_index: usize) -> Option<&GridCellExtra> {
        let extras = &self.line.cold.grid_cell_extras;
        if extras.is_empty() {
            return None;
        }
        let idx = u32::try_from(cell_index).ok()?;
        let pos = extras.binary_search_by_key(&idx, |e| e.cell_index).ok()?;
        Some(&extras[pos])
    }

    /// Adds a paint-only styled line decoration ([`TextDecoration`]: underline, overline, or
    /// strikethrough in solid, double, dotted, dashed, or wavy style) over UTF-8 bytes of the
    /// row's line, mirroring [`El::text_decoration`].
    pub fn text_decoration(mut self, decoration: TextDecoration) -> GridRow {
        if decoration.start < decoration.end {
            self.line.cold.text_decorations.push(decoration);
        }
        self
    }

    /// Adds multiple paint-only styled line decorations ([`TextDecoration`]) over UTF-8 bytes
    /// of the row's line (see [`Self::text_decoration`]).
    pub fn text_decorations(mut self, decorations: impl IntoIterator<Item = TextDecoration>) -> GridRow {
        let mut iter = decorations.into_iter().filter(|d| d.start < d.end);
        if let Some(first) = iter.next() {
            let out = &mut self.line.cold.text_decorations;
            out.push(first);
            out.extend(iter);
        }
        self
    }

    /// Records a hyperlink ([`Link`], for example from an OSC 8 sequence) over UTF-8 bytes of
    /// the row's line for inspection via [`Self::links`] and semantic snapshots
    /// (`PaintTextRun::link_url`). Interactive pointer/keyboard link dispatch and scrollback
    /// selection remain on the enclosing [`grid`] element (for example via [`El::on_press`]).
    pub fn link(mut self, link: Link) -> GridRow {
        if link.start < link.end {
            self.line.cold.links.push(link);
        }
        self
    }

    /// The row's narrow-cell line text (with placeholder spaces for empty or pinned cells).
    #[inline]
    pub fn text(&self) -> &str { self.line.content_str() }

    /// The flattened [`Span`]s styling the row's narrow-cell line.
    #[inline]
    pub fn spans(&self) -> &[Span] { self.line.spans.as_slice() }

    /// The base [`TextStyle`] of the row's line.
    #[inline]
    pub fn style(&self) -> TextStyle { self.line.style }

    /// The explicit default ink colour set via [`Self::color`], or `None` when inheriting from
    /// the enclosing [`grid`]'s [`El::color`] / [`Cx::foreground`](crate::Cx::foreground).
    #[inline]
    pub fn default_color(&self) -> Option<Color> { self.line.inked().then_some(self.line.color) }

    /// Styled [`TextDecoration`]s attached to the row's line.
    #[inline]
    pub fn decorations(&self) -> &[TextDecoration] { &self.line.cold.text_decorations }

    /// Hyperlink [`Link`] annotations attached to the row's line via [`Self::link`].
    #[inline]
    pub fn links(&self) -> &[Link] { &self.line.cold.links }

    /// Number of pinned cells attached via [`Self::cell`] or [`Self::cell_rich`].
    #[inline]
    pub fn cell_count(&self) -> usize { self.cells.len() }

    /// Number of non-empty background fill runs attached via [`Self::fill`].
    #[inline]
    pub fn fill_count(&self) -> usize { self.fills.len() }

    /// Optional vector overlay set via [`Self::shape`].
    #[inline]
    pub fn overlay_shape(&self) -> Option<&Shape> { self.over.as_ref() }

    /// Optional accessibility reading override set via [`Self::reading_line`].
    #[inline]
    pub fn reading_line_text(&self) -> Option<&str> { self.reading_line.as_deref() }

    /// Whether this row wraps logically into the next row ([`Self::wraps`]).
    #[inline]
    pub fn is_wrapped(&self) -> bool { self.wraps }

    /// Whether this row's trailing column is a wide-glyph wrap spacer ([`Self::wrap_spacer`]).
    #[inline]
    pub fn has_wrap_spacer(&self) -> bool { self.wrap_spacer }

    /// Whether this row bypasses bidirectional reordering ([`Self::byte_order`]).
    #[inline]
    pub fn is_byte_order(&self) -> bool { self.byte_order }

    /// Spans attached to the pinned cell at column `col`, or an empty slice.
    #[inline]
    pub fn cell_spans(&self, col: u16) -> &[Span] {
        self.cells
            .iter()
            .rposition(|c| c.col == col)
            .and_then(|idx| self.cell_extra(idx))
            .map_or(&[], |ex| ex.spans.as_slice())
    }

    /// Styled decorations attached to the pinned cell at column `col`, or an empty slice.
    #[inline]
    pub fn cell_decorations_at(&self, col: u16) -> &[TextDecoration] {
        self.cells
            .iter()
            .rposition(|c| c.col == col)
            .and_then(|idx| self.cell_extra(idx))
            .map_or(&[], |ex| ex.decorations.as_slice())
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

impl std::fmt::Debug for GridRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GridRow")
            .field("text", &self.text())
            .field("color", &self.default_color())
            .field("spans", &self.spans())
            .field("decorations", &self.decorations())
            .field("links", &self.links())
            .field("cells", &self.cells.len())
            .field("fills", &self.fills.len())
            .field("has_shape", &self.over.is_some())
            .field("reading_line", &self.reading_line)
            .field("wraps", &self.wraps)
            .field("wrap_spacer", &self.wrap_spacer)
            .field("byte_order", &self.byte_order)
            .finish()
    }
}

/// What [`grid`] paints.
#[derive(Clone)]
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

/// A terminal's screen: `rows` top to bottom, each `cell_h` points tall and `cols` columns of
/// `cell_w` points wide from the element's left edge. Defaults to the intrinsic grid size
/// `(cols * cell_w, rows.len() * cell_h)` points (clamped to `0.0` for non-positive or non-finite
/// extents) and can be resized with [`El::size`], [`El::w`], [`El::h`], or flex sizing; rows past
/// its height are clipped as any content is. Accessibility reads it as a terminal with a text line
/// per row, each ending in a line break unless it [wraps](GridRow::wraps) on.
///
/// `cell_w` places [`GridRow::fill`] runs, pinned [`GridRow::cell`] entries, and
/// [`El::grid_caret`] at `col * cell_w`, while each row's [`GridRow::new`] text is shaped as one
/// line that advances by the font and ignores `cell_w`. When `cell_w` differs from the monospace
/// face's advance (for example, after rounding to whole device pixels), row text drifts away from
/// fills, pinned cells, and the caret across columns. Measure the face and add the difference as
/// `tracking` to keep it on the columns (characters missing from the monospace face still need
/// their own [`GridRow::cell`]):
///
/// ```
/// # use rune::TextStyle;
/// # let scale = 2.0_f32;
/// let style = TextStyle::new(14.0, 400.0).mono();
/// let advance = rune::text::advance("0", style);
/// let cell_w = (advance * scale).round() / scale; // whole device pixels
/// let style = TextStyle { tracking: cell_w - advance, ..style };
/// # let _ = style;
/// ```
pub fn grid(cols: u16, cell_w: f32, cell_h: f32, rows: Vec<Rc<GridRow>>) -> El {
    crate::el::used::mark_grid();
    let raw_w = f32::from(cols) * cell_w;
    let raw_h = rows.len() as f32 * cell_h;
    let w = if cell_w.is_finite() && cell_w > 0.0 && raw_w.is_finite() { raw_w } else { 0.0 };
    let h = if cell_h.is_finite() && cell_h > 0.0 && raw_h.is_finite() { raw_h } else { 0.0 };
    let mut e = base(FlexDirection::Row).size(w, h);
    e.vis.cold_mut().grid = Some(Rc::new(Grid { cols, cell: [cell_w, cell_h], rows, caret: None }));
    e.set_role_name("terminal");
    e
}

impl El {
    /// The cell (`col`, `row`) a [`grid`]'s cursor is on, which a screen reader follows as its
    /// caret: it reads the character there and moves from it by character, word and line. When
    /// paired with [`Self::ime_cursor`], it also positions the active IME candidate area on that
    /// cell. It draws nothing unless [`Self::grid_caret_color`] is set; leave it unset while the
    /// program hides its cursor.
    pub fn grid_caret(mut self, col: u16, row: u16) -> Self {
        crate::el::used::mark_grid();
        if self.vis.cold.rare_get().is_some_and(|r| r.grid.is_some())
            && let Some(g) = self.vis.cold.rare_get_mut_if_some().and_then(|r| r.grid.as_mut())
        {
            Rc::make_mut(g).caret = Some((col, row));
        }
        self
    }

    /// Enables opt-in rendering of a [`grid`]'s [`Self::grid_caret`] cell as a solid cell-sized
    /// block in `color` (and emits `PaintCommand::Caret` in headless snapshots). When unset,
    /// [`Self::grid_caret`] draws nothing.
    pub fn grid_caret_color(mut self, color: Color) -> Self {
        crate::el::used::mark_grid();
        if self.vis.cold.rare_get().is_some_and(|r| r.grid.is_some())
            && let Some(rare) = self.vis.cold.rare_get_mut_if_some()
        {
            rare.grid_caret_color = Some(color);
        }
        self
    }
}

impl std::fmt::Debug for Grid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grid")
            .field("cols", &self.cols)
            .field("cell", &self.cell)
            .field("rows", &self.rows.len())
            .field("caret", &self.caret)
            .finish()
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

    #[test]
    fn grid_row_debug_accessors_color_decorations_links_and_cell_extras() {
        let style = TextStyle::new(13.0, 400.0);
        let ink = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
        let red = Color { r: 0.9, g: 0.1, b: 0.1, a: 1.0 };
        let bare = GridRow::new("hello   ", Vec::new(), style)
            .text_decoration(TextDecoration::underline(2..2))
            .text_decorations(std::iter::empty())
            .cell_decoration(0, TextDecoration::underline(0..1))
            .link(Link::new(1..1, "https://example.com"));
        assert!(bare.line.cold.get().is_none(), "empty decorations/links must keep TextCold unallocated");
        assert!(bare.line.cold.grid_cell_extras.is_empty());
        assert!(bare.cell_extra(0).is_none());
        let plain_rich = GridRow::new("hello   ", Vec::new(), style)
            .cell_rich(0, 1, "h", Vec::new(), style, Color::WHITE);
        assert!(plain_rich.line.cold.get().is_none(), "empty cell_rich spans must keep TextCold unallocated");
        assert_eq!(bare.text(), "hello   ");
        assert_eq!(bare.default_color(), None);
        assert!(bare.spans().is_empty());
        assert!(bare.decorations().is_empty());
        assert!(bare.links().is_empty());
        assert_eq!(bare.cell_count(), 0);
        assert_eq!(bare.fill_count(), 0);
        assert!(bare.overlay_shape().is_none());
        assert_eq!(bare.reading_line_text(), None);
        assert!(!bare.is_wrapped());
        assert!(!bare.has_wrap_spacer());
        assert!(!bare.is_byte_order());
        assert!(format!("{bare:?}").contains("GridRow"));

        let deco = TextDecoration::underline(0..5).wavy().color(red);
        let cell_deco = TextDecoration::strikethrough(0.."漢".len()).color(red);
        let row = GridRow::new("hello   ", vec![Span::new(0, 2).bold()], style)
            .color(ink)
            .text_decoration(deco)
            .text_decorations([TextDecoration::overline(2..5), TextDecoration::overline(4..4)])
            .link(Link::new(0..5, "https://example.com"))
            .cell_rich(5, 2, "漢", vec![Span::new(0, "漢".len()).underline(red)], style, ink)
            .cell_decoration(5, cell_deco)
            .fill(0, 5, red)
            .shape(Shape::new().stroke([[0.0, 0.0], [10.0, 0.0]], 1.0, red))
            .reading_line("hello漢")
            .wraps(true)
            .wrap_spacer()
            .byte_order(true);
        assert_eq!(row.default_color(), Some(ink));
        assert_eq!(row.spans().len(), 1);
        assert_eq!(row.decorations().len(), 2);
        assert_eq!(row.links().len(), 1);
        assert_eq!(row.cell_count(), 1);
        assert_eq!(row.fill_count(), 1);
        assert!(row.overlay_shape().is_some());
        assert_eq!(row.reading_line_text(), Some("hello漢"));
        assert!(row.is_wrapped());
        assert!(row.has_wrap_spacer());
        assert!(row.is_byte_order());
        assert_eq!(row.cell_spans(5).len(), 1);
        assert_eq!(row.cell_decorations_at(5), &[cell_deco]);
        assert!(row.cell_spans(0).is_empty());
        assert!(format!("{:?}", &row.cells[0]).contains("GridCell"));
    }

    #[test]
    fn grid_caret_and_color_clone_on_write_and_intrinsic_size() {
        let style = TextStyle::new(13.0, 400.0);
        let fg = Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 };
        let caret = Color { r: 0.9, g: 0.8, b: 0.1, a: 1.0 };
        let rows = vec![
            Rc::new(GridRow::new("abc", Vec::new(), style)),
            Rc::new(GridRow::new("def", Vec::new(), style)),
        ];
        let base_el = grid(10, 8.0, 16.0, rows);
        assert_eq!(base_el.style.size().width, Dimension::length(80.0));
        assert_eq!(base_el.style.size().height, Dimension::length(32.0));

        let invalid = grid(10, -4.0, f32::NAN, Vec::new());
        assert_eq!(invalid.style.size().width, Dimension::length(0.0));
        assert_eq!(invalid.style.size().height, Dimension::length(0.0));

        let shared = base_el.clone();
        let updated = shared.color(fg).grid_caret(3, 1).grid_caret_color(caret);
        let (orig_grid, new_grid) = (base_el.vis.grid.as_deref().unwrap(), updated.vis.grid.as_deref().unwrap());
        assert_eq!((base_el.vis.grid_color, orig_grid.caret, base_el.vis.grid_caret_color), (None, None, None));
        assert_eq!((updated.vis.grid_color, new_grid.caret, updated.vis.grid_caret_color), (Some(fg), Some((3, 1)), Some(caret)));
        assert!(format!("{new_grid:?}").contains("cols: 10"));

        // Non-grid elements stay unallocated when `grid_caret` / `grid_caret_color` are called.
        let plain = base(FlexDirection::Row).grid_caret(1, 2).grid_caret_color(caret);
        assert!(plain.vis.cold.get().is_none());
    }

    #[test]
    fn grid_and_grid_row_original_struct_literals_compile() {
        let row = GridRow {
            line: TextSpec::new(super::super::IntoTextStr::into_text_str("abc")),
            cells: Vec::new(),
            fills: Vec::new(),
            over: None,
            reading_line: None,
            laid: RefCell::new(None),
            drawn: RefCell::new(None),
            wraps: false,
            wrap_spacer: false,
            byte_order: false,
        };
        let g = Grid {
            cols: 80,
            cell: [8.0, 16.0],
            rows: vec![Rc::new(row)],
            caret: None,
        };
        assert_eq!((g.cols, g.rows.len(), g.caret), (80, 1, None));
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

    /// Returns this row's cleared `instances` and `pages` backing buffers for reuse across
    /// invalidations.
    #[inline]
    #[doc(hidden)]
    pub fn into_buffers(mut self) -> (Vec<crate::render::Instance>, Vec<(u16, u32)>) {
        self.instances.clear();
        self.pages.clear();
        (self.instances, self.pages)
    }
}
