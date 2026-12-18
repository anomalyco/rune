//! Table: a virtualised data table over rows the app keeps, with a sticky header, sortable and
//! resizable columns, row selection and keyboard navigation.
//!
//! The app owns the rows and their order; [`TableState`] in its state keeps what the table adds
//! (the sort shown in the header, columns the user resized, the selection and the keyboard
//! cursor). Only the rows on screen are built ([`El::virtual_rows`]), so 100,000 rows cost what
//! the visible thirty do. A header click sets the sort and calls [`Table::on_sort`], where the
//! app reorders its rows. Dragging an interior header divider trades width between the two
//! adjacent resizable columns within each column's [`min`](TableColumn::min) and
//! [`max`](TableColumn::max), and a double click on the divider puts both back. With
//! [`Table::on_reorder`], dragging a header sideways moves its column. The table is
//! one focus stop: Up and Down move the selection, Home and End and Page Up and Page Down jump,
//! Return opens, and with [`TableState::multi_select`] Shift extends, Cmd-click toggles and Cmd-A
//! selects every row. An app that draws its own rows can put [`Table::header`] over them and lay
//! out their cells from [`Table::visible_columns`].
//!
//! ```
//! # use rune::Align;
//! # use rune_kit_core::{Cell, Kit, SortDir, Table, TableColumn, TableState};
//! # struct File { id: String, name: String, size: u64 }
//! # fn format_size(n: u64) -> String { format!("{n} B") }
//! struct App { files: Vec<File>, table: TableState }
//! # impl App { fn sort_files(&mut self, _: &str, _: SortDir) {} }
//! # let s = &App { files: Vec::new(), table: TableState::new() };
//! # let kit = Kit::neutral(true);
//! # let _ =
//! Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.files.len(), |s: &App, i| s.files[i].id.as_str().into())
//!     .column(TableColumn::new("name", "Name").flex(2.0).min(160.0).sortable())
//!     .column(TableColumn::new("size", "Size").width(90.0).align(Align::End).sortable())
//!     .cell(|s: &App, i, col| match col {
//!         "name" => Cell::text(&s.files[i].name),
//!         _ => Cell::text(format_size(s.files[i].size)).mono(),
//!     })
//!     .on_sort(|s: &mut App, col, dir, _| s.sort_files(col, dir))
//!     .build(s, &kit)
//! # ;
//! ```

use rune::{Align, Color, El, TextStyle};
use rune_headless::table as htable;

use crate::overlays::combobox::builder_setters;
use crate::{Kit, ScrollBarStyle};

mod fit;
mod order;
pub(crate) mod render;
mod resize;
mod state;
mod tree;
mod view;
mod window;
#[cfg(test)]
mod custom_tests;
#[cfg(test)]
mod fit_tests;
#[cfg(test)]
mod opt_tests;
#[cfg(test)]
mod resize_key_tests;
#[cfg(test)]
mod resize_tests;
#[cfg(test)]
mod selection_tests;
#[cfg(test)]
mod static_tests;

pub use fit::ColumnFit;
pub use resize::ColumnResizeMode;
pub use rune_headless::table::{SortDir, TableRole};
pub use state::TableState;
pub use tree::TableRowNesting;
pub use view::Table;

/// Per-view scroll bar configuration shared by virtualised container viewports (`Table`, `Tree`).
// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Default)]
pub(crate) enum ViewportScrollBar {
    #[default]
    None,
    Kit,
    Styled(ScrollBarStyle),
}

impl ViewportScrollBar {
    pub(crate) fn resolve(self, k: &Kit) -> Option<ScrollBarStyle> {
        match self {
            Self::None => None,
            Self::Kit => Some(ScrollBarStyle::from_kit(k)),
            Self::Styled(s) => Some(s),
        }
    }
}

/// Generates `scroll_bar` and `scroll_bar_styled` setters forwarding to a [`ViewportScrollBar`] field.
macro_rules! scroll_bar_setters {
    ($($path:ident).+) => {
        /// Draws a kit scroll bar on the viewport using [`crate::ScrollBarStyle::from_kit`] when
        /// `on` is true, following [`rune::system_scroll_bars`]. Off by default.
        pub fn scroll_bar(mut self, on: bool) -> Self {
            self.$($path).+ = if on {
                crate::containers::table::ViewportScrollBar::Kit
            } else {
                crate::containers::table::ViewportScrollBar::None
            };
            self
        }
        /// Draws a scroll bar on the viewport in `style`, following [`rune::system_scroll_bars`].
        pub fn scroll_bar_styled(mut self, style: crate::ScrollBarStyle) -> Self {
            self.$($path).+ = crate::containers::table::ViewportScrollBar::Styled(style);
            self
        }
    };
}
pub(crate) use scroll_bar_setters;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Width {
    Fixed(f32),
    Flex(f32),
}

/// A column: its id (what [`Table::cell`] and [`Table::on_sort`] receive), header title, width,
/// alignment and whether it sorts and resizes.
#[derive(Clone, Debug)]
pub struct TableColumn {
    id: String,
    title: String,
    label: Option<String>,
    width: Width,
    /// Effective flex weight computed by `TableState::visible_columns` so header, body, and
    /// custom-row cells (`size_el`) share identical flex sizing when sibling flex columns have
    /// explicit width overrides.
    layout_flex: Option<f32>,
    min: f32,
    max: f32,
    header_fit_width: Option<f32>,
    align: Align,
    sortable: bool,
    resizable: bool,
    row_header: bool,
}

impl TableColumn {
    /// A column sharing the free width with the other flex columns (weight 1), at least 48
    /// points wide, resizable and not sortable.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> TableColumn {
        TableColumn {
            id: id.into(), title: title.into(), label: None, width: Width::Flex(1.0),
            layout_flex: None,
            min: 48.0, max: f32::INFINITY, header_fit_width: None, align: Align::Start,
            sortable: false, resizable: true, row_header: false,
        }
    }
    /// Accessible name for this column's header and resize handle, defaulting to [`Self::title`].
    ///
    /// Use when the visible header is a symbol or blank (such as `"#"` for a row-number column)
    /// so assistive technology reads a descriptive name. Blank strings clear the override and
    /// fall back to [`Self::title`].
    pub fn label(mut self, label: impl Into<String>) -> Self { self.label = crate::nonblank(label); self }
    /// A fixed width in points. Non-finite values are ignored; negative values clamp to `0.0`.
    pub fn width(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.width = Width::Fixed(w.max(0.0));
            self.layout_flex = None;
        }
        self
    }
    /// A share of the width the fixed columns leave, by weight (1 by default). Non-finite values
    /// are ignored; negative values clamp to `0.0`.
    pub fn flex(mut self, weight: f32) -> Self {
        if weight.is_finite() {
            self.width = Width::Flex(weight.max(0.0));
            self.layout_flex = None;
        }
        self
    }
    /// The narrowest the column gets, by layout or by dragging. Non-finite values are ignored;
    /// negative values clamp to `0.0`.
    pub fn min(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.min = w.max(0.0);
        }
        self
    }
    /// The widest the column gets. Accepts finite values or `f32::INFINITY` (clamping negative
    /// values to `0.0`); `NaN` and `f32::NEG_INFINITY` are ignored.
    pub fn max(mut self, w: f32) -> Self {
        if w.is_finite() || w == f32::INFINITY {
            self.max = w.max(0.0);
        }
        self
    }
    builder_setters! {
        /// Where cells and the title sit: numbers read best at the end.
        [set] align(a: Align) => align;
        /// A header click sorts by this column.
        [flag] sortable() => sortable;
        /// Whether dragging the header's edge resizes the column (on by default).
        [set] resizable(on: bool) => resizable;
        /// Marks this column's body cells as WAI-ARIA `rowheader`s (`false` by default).
        [set] row_header(on: bool) => row_header;
    }
    /// Explicit inner width in points for custom column headers measured by
    /// [`Table::measure_column_fit`] and [`Table::fit_on_double_click`] (excluding horizontal cell
    /// padding and the sort chevron). Non-finite values are ignored; negative values clamp to `0.0`.
    pub fn header_fit_width(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.header_fit_width = Some(w.max(0.0));
        }
        self
    }
    /// The column's id (what [`Table::cell`], [`Table::on_sort`], and [`TableState`] use).
    pub fn id(&self) -> &str { &self.id }
    /// The column's header title.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// let col = TableColumn::new("size", "Size");
    /// assert_eq!(col.title(), "Size");
    /// ```
    pub fn title(&self) -> &str { &self.title }
    /// The column's accessible name: the override from [`Self::label`], else [`Self::title`].
    pub fn accessible_label(&self) -> &str { self.label.as_deref().unwrap_or(&self.title) }
    /// The declared fixed width in points, or `None` for a flex column.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert_eq!(TableColumn::new("size", "Size").width(90.0).fixed_width(), Some(90.0));
    /// assert_eq!(TableColumn::new("name", "Name").flex(2.0).fixed_width(), None);
    /// ```
    pub fn fixed_width(&self) -> Option<f32> {
        match self.width { Width::Fixed(w) => Some(w), Width::Flex(_) => None }
    }
    /// The declared flex weight, or `None` for a fixed-width column.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert_eq!(TableColumn::new("name", "Name").flex(2.0).flex_weight(), Some(2.0));
    /// assert_eq!(TableColumn::new("size", "Size").width(90.0).flex_weight(), None);
    /// ```
    pub fn flex_weight(&self) -> Option<f32> {
        match self.width { Width::Flex(g) => Some(g), Width::Fixed(_) => None }
    }
    /// The narrowest width in points (default `48.0`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert_eq!(TableColumn::new("name", "Name").min(120.0).min_width(), 120.0);
    /// ```
    pub fn min_width(&self) -> f32 { self.min }
    /// The widest width in points (default `f32::INFINITY`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert_eq!(TableColumn::new("size", "Size").max(240.0).max_width(), 240.0);
    /// ```
    pub fn max_width(&self) -> f32 { self.max }
    /// The cell and title alignment (default [`Align::Start`]).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Align;
    /// use rune_kit::TableColumn;
    /// assert_eq!(TableColumn::new("size", "Size").align(Align::End).alignment(), Align::End);
    /// ```
    pub fn alignment(&self) -> Align { self.align }
    /// Whether clicking this column's header sorts by it (default `false`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert!(TableColumn::new("name", "Name").sortable().is_sortable());
    /// assert!(!TableColumn::new("kind", "Kind").is_sortable());
    /// ```
    pub fn is_sortable(&self) -> bool { self.sortable }
    /// Whether dragging this column's header edge resizes it (default `true`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::TableColumn;
    /// assert!(TableColumn::new("name", "Name").is_resizable());
    /// assert!(!TableColumn::new("kind", "Kind").resizable(false).is_resizable());
    /// ```
    pub fn is_resizable(&self) -> bool { self.resizable }
    /// Whether this column's body cells emit WAI-ARIA `rowheader` instead of `cell`/`gridcell`
    /// (default `false`).
    pub fn is_row_header(&self) -> bool { self.row_header }
    /// Explicit inner header width override in points set via [`Self::header_fit_width`], if any.
    pub fn header_fit_width_override(&self) -> Option<f32> { self.header_fit_width }
    /// `w` within the column's min and max.
    pub fn clamp(&self, w: f32) -> f32 { htable::clamp_column_width(w, self.min, self.max) }
    /// Sizes `el` (a header or body cell) to this column's declared width or flex weight and
    /// min/max bounds, using `override_width` (for example from [`TableState::column_width`])
    /// clamped via [`Self::clamp`] when present.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::row;
    /// use rune_kit::{TableColumn, TableState};
    /// let col = TableColumn::new("name", "Name").flex(1.0).min(120.0).max(320.0);
    /// let state = TableState::new();
    /// let _cell = col.size_el(row(), state.column_width(col.id()));
    /// ```
    pub fn size_el(&self, el: El, override_width: Option<f32>) -> El {
        self.apply_width(el, self.resolved_width(override_width))
    }

    fn resolved_width(&self, override_width: Option<f32>) -> Width {
        match override_width {
            Some(w) => Width::Fixed(self.clamp(w)),
            None => match self.width {
                Width::Fixed(w) => Width::Fixed(w),
                Width::Flex(g) => Width::Flex(self.layout_flex.unwrap_or(g)),
            },
        }
    }

    fn apply_width(&self, el: El, w: Width) -> El {
        let el = match w {
            Width::Fixed(w) => el.w(w),
            Width::Flex(g) => el.w(0.0).grow(g).shrink(),
        };
        let el = el.min_w(self.min);
        if self.max.is_finite() { el.max_w(self.max) } else { el }
    }
}

/// A cell's content: text that truncates (its whole text shows as a tooltip when cut short), or
/// any element.
pub struct Cell {
    pub(crate) content: CellContent,
    pub(crate) label: Option<String>,
    pub(crate) color: Option<Color>,
    pub(crate) mono: bool,
    pub(crate) muted: bool,
    pub(crate) fit_width: Option<f32>,
}

pub(crate) enum CellContent {
    Text(String),
    El(El),
}

impl Cell {
    pub fn text(t: impl Into<String>) -> Cell {
        Cell { content: CellContent::Text(t.into()), label: None, color: None, mono: false, muted: false, fit_width: None }
    }
    pub fn el(e: El) -> Cell {
        Cell { content: CellContent::El(e), label: None, color: None, mono: false, muted: false, fit_width: None }
    }
    /// Explicit accessible label for this cell (for example on a [`TableColumn::row_header`] cell
    /// whose visible content is abbreviated or graphical). Blank strings clear the override so
    /// assistive technology derives the name from descendant text.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }
    builder_setters! {
        /// The monospaced face with tabular digits, for ids, hashes and sizes.
        [flag] mono() => mono;
        /// The theme's secondary text colour.
        [flag] muted() => muted;
        [some] color(c: Color) => color;
    }
    /// Explicit inner width in points used by [`Table::measure_column_fit`] and
    /// [`Table::fit_on_double_click`] (excluding horizontal cell padding and tree disclosure
    /// chrome). Overrides automatic text and [`Cell::el`] intrinsic-width measurement (unless
    /// [`Table::fit_measure`] returns a finite width for that row and column). Non-finite values
    /// are ignored; negative values clamp to `0.0`.
    pub fn fit_width(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.fit_width = Some(w.max(0.0));
        }
        self
    }
}

impl From<String> for Cell {
    fn from(t: String) -> Cell { Cell::text(t) }
}
impl From<&str> for Cell {
    fn from(t: &str) -> Cell { Cell::text(t) }
}

/// A table's metrics and colours. [`TableStyle::from_kit`] takes them from the theme;
/// `MarkdownStyle::table_like` draws Markdown tables with the same font, padding and rules.
#[derive(Clone, Copy, Debug)]
pub struct TableStyle {
    pub row_height: f32,
    pub header_height: f32,
    /// Space either side of a cell's content.
    pub cell_pad: f32,
    pub font: TextStyle,
    pub mono: TextStyle,
    pub header_font: TextStyle,
    pub text: Color,
    pub muted: Color,
    pub header_text: Color,
    /// The rule under the header and between header cells.
    pub rule: Color,
    pub selected: Color,
    /// Every other row's fill, when striped ([`Table::zebra`]).
    pub stripe: Color,
}

impl TableStyle {
    pub fn from_kit(k: &Kit) -> TableStyle {
        let c = &k.c;
        TableStyle {
            row_height: k.text_size(28.0),
            header_height: k.text_size(30.0),
            cell_pad: 10.0,
            font: k.ty.text_small,
            mono: k.ty.mono.features("'tnum' 1"),
            header_font: k.ty.text_small_medium,
            text: c.text_base,
            muted: c.text_muted,
            header_text: c.text_muted,
            rule: c.border_weak,
            selected: k.alpha(c.text_accent, if k.dark { 0.24 } else { 0.2 }),
            stripe: k.alpha(c.text_base, if k.dark { 0.035 } else { 0.03 }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_clamps_to_its_bounds() {
        let c = TableColumn::new("a", "A").min(60.0).max(200.0);
        assert_eq!(c.clamp(10.0), 60.0);
        assert_eq!(c.clamp(120.0), 120.0);
        assert_eq!(c.clamp(900.0), 200.0);
        let odd = TableColumn::new("b", "B").min(80.0).max(40.0);
        assert_eq!(odd.clamp(10.0), 80.0, "a max under the min yields to the min");
    }

    #[test]
    fn a_header_click_sorts_ascending_then_flips() {
        let mut st = TableState::new();
        assert_eq!(st.next_sort("size"), SortDir::Ascending);
        st.set_sort("size", SortDir::Ascending);
        assert_eq!(st.next_sort("size"), SortDir::Descending);
        assert_eq!(st.next_sort("name"), SortDir::Ascending, "another column starts ascending");
    }

    #[test]
    fn column_getters_reflect_defaults_and_builders() {
        let default = TableColumn::new("name", "Name");
        assert_eq!(default.id(), "name");
        assert_eq!(default.title(), "Name");
        assert_eq!(default.accessible_label(), "Name");
        assert_eq!(default.fixed_width(), None);
        assert_eq!(default.flex_weight(), Some(1.0));
        assert_eq!(default.min_width(), 48.0);
        assert_eq!(default.max_width(), f32::INFINITY);
        assert_eq!(default.alignment(), Align::Start);
        assert!(!default.is_sortable());
        assert!(default.is_resizable());

        let fixed = TableColumn::new("size", "Size")
            .width(96.0)
            .min(60.0)
            .max(180.0)
            .align(Align::End)
            .sortable()
            .resizable(false);
        assert_eq!(fixed.id(), "size");
        assert_eq!(fixed.title(), "Size");
        assert_eq!(fixed.fixed_width(), Some(96.0));
        assert_eq!(fixed.flex_weight(), None);
        assert_eq!(fixed.min_width(), 60.0);
        assert_eq!(fixed.max_width(), 180.0);
        assert_eq!(fixed.alignment(), Align::End);
        assert!(fixed.is_sortable());
        assert!(!fixed.is_resizable());

        let weighted = TableColumn::new("desc", "Description").flex(2.5);
        assert_eq!(weighted.fixed_width(), None);
        assert_eq!(weighted.flex_weight(), Some(2.5));
        let labelled = TableColumn::new("n", "#").label("Row");
        assert_eq!(labelled.title(), "#");
        assert_eq!(labelled.accessible_label(), "Row");
        assert_eq!(labelled.label("   ").accessible_label(), "#", "blank label falls back to title");
    }

    #[test]
    fn a_table_key_names_its_viewport_for_the_wide_layout_measure() {
        let st = TableState::new();
        assert_eq!(st.viewport_key, "table/viewport");
        assert_eq!(st.viewport_bar_key, "table/viewport-scroll-area/viewport");
        let st = st.key("log-table");
        assert_eq!(st.key, "log-table");
        assert_eq!(st.viewport_key, "log-table/viewport");
        assert_eq!(st.viewport_bar_key, "log-table/viewport-scroll-area/viewport");
    }

    #[test]
    fn hiding_and_showing_columns_preserves_resized_widths() {
        let mut st = TableState::new();
        assert!(!st.is_column_hidden("size"));
        st.set_column_width("size", 144.0);
        st.hide_column("size");
        assert!(st.is_column_hidden("size"));
        assert_eq!(st.column_width("size"), Some(144.0));
        st.show_column("size");
        assert!(!st.is_column_hidden("size"));
        assert_eq!(st.column_width("size"), Some(144.0));
        st.set_column_hidden("size", true);
        assert!(st.is_column_hidden("size"));
        st.set_column_hidden("size", false);
        assert!(!st.is_column_hidden("size"));
        assert_eq!(st.column_width("size"), Some(144.0));
    }
}