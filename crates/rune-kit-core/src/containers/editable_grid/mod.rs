//! EditableGrid: a reusable, virtualized, cell-navigable editable data grid built over
//! [`rune_headless::table`] and [`TextInput`](crate::TextInput).
//!
//! Unlike [`Table`](crate::Table) (which keeps row-centric selection and press semantics),
//! `EditableGrid` tracks a 2D [`CellSelection`], highlights selected cell ranges, draws an active
//! cell focus ring, and mounts a single inline editor (`O(1)` memory across virtualized rows) for
//! the cell currently being edited.
//!
//! Undo and redo remain **app-owned**: every committed inline edit, 2D TSV paste, or range clear
//! fires [`EditableGrid::on_commit_cell`] / [`EditableGrid::on_commit_batch`] atomically with
//! [`GridCommitKind`] (`Edit`, `Paste`, `Clear`) and `(coord, previous, value)` payloads.
//!
//! ```
//! # extern crate rune_kit_core as rune_kit;
//! use std::borrow::Cow;
//! use rune_kit::{
//!     EditableGrid, GridCellEdit, GridColumn, GridCommitKind, GridEditState, Kit,
//! };
//!
//! struct App {
//!     rows: Vec<[String; 2]>,
//!     grid: GridEditState,
//!     undo: Vec<(GridCommitKind, Vec<GridCellEdit>)>,
//! }
//!
//! let app = App {
//!     rows: vec![["Alpha".into(), "10".into()], ["Beta".into(), "20".into()]],
//!     grid: GridEditState::new().key("budget"),
//!     undo: Vec::new(),
//! };
//! let kit = Kit::neutral(true);
//! let _el = EditableGrid::new(
//!     |s: &App| &s.grid,
//!     |s: &mut App| &mut s.grid,
//!     |s: &App| s.rows.len(),
//!     |_: &App, i| Cow::Owned(format!("r{i}")),
//! )
//! .name("Budget")
//! .column(GridColumn::new("item", "Item").flex(1.0))
//! .column(GridColumn::new("qty", "Qty").width(96.0))
//! .cell_text(|s: &App, row, col| match col {
//!     "item" => s.rows[row][0].clone(),
//!     _ => s.rows[row][1].clone(),
//! })
//! .on_commit_batch(|s: &mut App, edits, kind, _| {
//!     for e in &edits {
//!         s.rows[e.coord.row][e.coord.col] = e.value.clone();
//!     }
//!     s.undo.push((kind, edits));
//! })
//! .build(&app, &kit);
//! ```

mod render;
mod view;
#[cfg(test)]
mod guard_tests;
#[cfg(test)]
mod tests;

use rune::{Align, Color, El, TextStyle};
use rune_headless::table::{TableColumnSpec, clamp_column_width};

use crate::Kit;
use crate::overlays::combobox::builder_setters;

pub use rune_headless::table::{
    CellCoord, CellSelection, GridCellEdit, GridCommitKind, GridCommitOutcome, GridEditEffect,
    GridEditEvent, GridEditKeyAction, GridEditPhase, GridEditState, GridEditorKeyOutcome, GridMove,
    format_tsv, format_tsv_range, parse_tsv, plan_tsv_paste, plan_tsv_paste_in_range,
    step_cell_coord, step_grid_edit,
};
pub use view::EditableGrid;

#[derive(Clone, Copy, Debug, PartialEq)]
enum GridWidth {
    Fixed(f32),
    Flex(f32),
}

/// Column definition for [`EditableGrid`]: id, header title, width/flex bounds, alignment,
/// editability, sortability, and inline editor placeholder.
#[derive(Clone, Debug)]
pub struct GridColumn {
    id: String,
    title: String,
    label: Option<String>,
    width: GridWidth,
    min: f32,
    max: f32,
    align: Align,
    editable: bool,
    sortable: bool,
    resizable: bool,
    placeholder: String,
}

impl GridColumn {
    /// Creates an editable flex column (weight `1.0`, minimum width `64.0` pt, resizable).
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            label: None,
            width: GridWidth::Flex(1.0),
            min: 64.0,
            max: f32::INFINITY,
            align: Align::Start,
            editable: true,
            sortable: false,
            resizable: true,
            placeholder: String::new(),
        }
    }

    /// Accessible name for this column's header and inline cell editors, defaulting to
    /// [`Self::title`]. Blank strings clear the override.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Sets a fixed column width in points. Non-finite values are ignored; negative values clamp
    /// to `0.0`.
    pub fn width(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.width = GridWidth::Fixed(w.max(0.0));
        }
        self
    }

    /// Sets a flex share of remaining horizontal space (weight `1.0` by default). Non-finite
    /// values are ignored; negative values clamp to `0.0`.
    pub fn flex(mut self, weight: f32) -> Self {
        if weight.is_finite() {
            self.width = GridWidth::Flex(weight.max(0.0));
        }
        self
    }

    /// Minimum width in points (`64.0` by default). Non-finite values are ignored; negative values
    /// clamp to `0.0`.
    pub fn min(mut self, w: f32) -> Self {
        if w.is_finite() {
            self.min = w.max(0.0);
        }
        self
    }

    /// Maximum width in points (`f32::INFINITY` by default). Accepts finite values or
    /// `f32::INFINITY` (clamping negative values to `0.0`); `NaN` and `f32::NEG_INFINITY` are
    /// ignored.
    pub fn max(mut self, w: f32) -> Self {
        if w.is_finite() || w == f32::INFINITY {
            self.max = w.max(0.0);
        }
        self
    }

    /// Placeholder text shown when an inline editor in this column is empty.
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    builder_setters! {
        /// Horizontal alignment for header and cell content.
        [set] align(a: Align) => align;
        /// Whether cells in this column can be edited (`true` by default).
        [set] editable(on: bool) => editable;
        /// Enables click-to-sort on this column's header (`false` by default).
        [flag] sortable() => sortable;
        /// Enables column-edge drag resizing (`true` by default).
        [set] resizable(on: bool) => resizable;
    }

    /// Stable column id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Visible column header title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Accessible column name: [`Self::label`] override when set, else [`Self::title`].
    pub fn accessible_label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.title)
    }

    /// Declared fixed width in points, or `None` for a flex column.
    pub fn fixed_width(&self) -> Option<f32> {
        match self.width {
            GridWidth::Fixed(w) => Some(w),
            GridWidth::Flex(_) => None,
        }
    }

    /// Declared flex weight, or `None` for a fixed-width column.
    pub fn flex_weight(&self) -> Option<f32> {
        match self.width {
            GridWidth::Flex(g) => Some(g),
            GridWidth::Fixed(_) => None,
        }
    }

    /// Minimum width in points.
    pub fn min_width(&self) -> f32 {
        self.min
    }

    /// Maximum width in points.
    pub fn max_width(&self) -> f32 {
        self.max
    }

    /// Cell and header alignment.
    pub fn alignment(&self) -> Align {
        self.align
    }

    /// Whether cells in this column are editable by default.
    pub fn is_editable(&self) -> bool {
        self.editable
    }

    /// Whether clicking this column's header sorts by it.
    pub fn is_sortable(&self) -> bool {
        self.sortable
    }

    /// Whether this column exposes a resize handle.
    pub fn is_resizable(&self) -> bool {
        self.resizable
    }

    /// Placeholder text used for inline editors in this column.
    pub fn placeholder_text(&self) -> &str {
        &self.placeholder
    }

    fn effective_max(&self) -> f32 {
        if self.max.is_finite() { self.max.max(self.min) } else { f32::INFINITY }
    }

    /// Sizes `el` to this column's width or flex weight, honoring any resized `override_width`.
    pub(super) fn size_el(&self, el: El, override_width: Option<f32>) -> El {
        let eff_max = self.effective_max();
        let el = match override_width {
            Some(w) => el.w(clamp_column_width(w, self.min, eff_max)),
            None => match self.width {
                GridWidth::Fixed(w) => el.w(clamp_column_width(w, self.min, eff_max)),
                GridWidth::Flex(g) => el.w(0.0).grow(g).shrink(),
            },
        };
        let el = el.min_w(self.min);
        if eff_max.is_finite() { el.max_w(eff_max) } else { el }
    }

    /// Converts this column into a headless [`TableColumnSpec`].
    pub(super) fn to_spec(&self) -> TableColumnSpec {
        let eff_max = self.effective_max();
        let max_bound = if eff_max.is_finite() { eff_max } else { 2000.0_f32.max(self.min) };
        let mut spec = TableColumnSpec::new(self.id.clone(), self.accessible_label())
            .sortable(self.sortable)
            .resizable(self.resizable)
            .width_bounds(self.min, max_bound);
        if let GridWidth::Fixed(w) = self.width {
            spec = spec.default_width(w);
        }
        spec
    }
}

/// Metrics and colors for [`EditableGrid`], resolved from a [`Kit`] via
/// [`EditableGridStyle::from_kit`].
#[derive(Clone, Copy, Debug)]
pub struct EditableGridStyle {
    pub row_height: f32,
    pub header_height: f32,
    pub cell_pad: f32,
    pub font: TextStyle,
    pub mono: TextStyle,
    pub header_font: TextStyle,
    pub text: Color,
    pub muted: Color,
    pub header_text: Color,
    pub bg: Color,
    pub header_bg: Color,
    pub stripe: Color,
    pub rule: Color,
    pub cell_selected: Color,
    pub active_ring: Color,
    pub invalid_ring: Color,
    pub editing_bg: Color,
}

impl EditableGridStyle {
    /// Derives editable-grid colors and metrics from `k`'s semantic theme tokens.
    pub fn from_kit(k: &Kit) -> Self {
        let c = &k.c;
        Self {
            row_height: k.text_size(30.0),
            header_height: k.text_size(30.0),
            cell_pad: 8.0,
            font: k.ty.text_small,
            mono: k.ty.mono.features("'tnum' 1"),
            header_font: k.ty.text_small_medium,
            text: c.text_base,
            muted: c.text_muted,
            header_text: c.text_muted,
            bg: c.bg_base,
            header_bg: c.layer_01,
            stripe: k.alpha(c.text_base, if k.dark { 0.03 } else { 0.025 }),
            rule: c.border_weak,
            cell_selected: k.alpha(c.text_accent, if k.dark { 0.22 } else { 0.16 }),
            active_ring: c.border_focus,
            invalid_ring: c.danger.fg,
            editing_bg: c.bg_base,
        }
    }
}