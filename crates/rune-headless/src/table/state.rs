//! Caller-owned headless [`TableState`] and [`TableColumnSpec`] managing sort state, column
//! visibility, column order, column resize overrides/drags, row selection, and 2D cell selection.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use rune::{Direction, Drag, KeyEvent, Mods, Tx};

use crate::Grip;

use super::{
    CellCoord, CellSelection, ColumnResizeDrag, ColumnResizeUpdate, SortDir, apply_row_click,
    clamp_column_width, cycle_sort_optional, next_sort, ordered_column_indices,
    reorder_visible_columns, step_column_resize,
};

/// Declarative headless specification for one table column.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TableColumnSpec {
    /// Stable column identifier.
    pub id: String,
    /// Accessible column header label.
    pub label: String,
    /// Whether clicking the header toggles/cycles sorting (`false` by default).
    pub sortable: bool,
    /// Whether the column exposes a resize handle (`false` by default).
    pub resizable: bool,
    /// Minimum width in points when resizing (`40.0` by default).
    pub min_width: f32,
    /// Maximum width in points when resizing (`1000.0` by default).
    pub max_width: f32,
    /// Optional default width in points used before any user resize override.
    pub default_width: Option<f32>,
}

impl TableColumnSpec {
    /// Creates a non-sortable, non-resizable column spec with sensible resize clamp bounds.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            sortable: false,
            resizable: false,
            min_width: 40.0,
            max_width: 1000.0,
            default_width: None,
        }
    }

    /// Marks the column sortable.
    pub fn sortable(mut self, sortable: bool) -> Self {
        self.sortable = sortable;
        self
    }

    /// Marks the column resizable.
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// Sets clamped `(min_width, max_width)` resize bounds in points.
    pub fn width_bounds(mut self, min_width: f32, max_width: f32) -> Self {
        let min_w = if min_width.is_finite() { min_width.max(1.0) } else { 40.0 };
        let max_w = if max_width.is_finite() { max_width.max(min_w) } else { min_w.max(1000.0) };
        self.min_width = min_w;
        self.max_width = max_w;
        self
    }

    /// Sets the initial default width in points.
    pub fn default_width(mut self, width: f32) -> Self {
        self.default_width = width.is_finite().then(|| width.max(1.0));
        self
    }
}

/// Caller-owned headless table/grid state: sort column & direction, column order, hidden columns,
/// explicit column widths & active resize grip, ID-keyed row selection, and 2D [`CellSelection`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableState {
    sort: Option<(String, SortDir)>,
    order: Vec<String>,
    hidden: BTreeSet<String>,
    widths: BTreeMap<String, f32>,
    resize_grip: Grip<ColumnResizeDrag>,
    selected_rows: HashSet<String>,
    row_cursor: Option<String>,
    row_anchor: Option<String>,
    focused_row: Option<usize>,
    cells: CellSelection,
    cell_dragging: bool,
}

impl TableState {
    /// Creates an empty [`TableState`] in declared column order with no sort or selection.
    pub fn new() -> Self {
        Self::default()
    }

    // ---- Sorting ----

    /// Active `(column_id, SortDir)` when sorted.
    pub fn sort(&self) -> Option<(&str, SortDir)> {
        self.sort.as_ref().map(|(id, dir)| (id.as_str(), *dir))
    }

    /// Sort direction for `column_id`, or `None` when unsorted or sorted by another column.
    pub fn sort_for(&self, column_id: &str) -> Option<SortDir> {
        self.sort.as_ref().and_then(|(id, dir)| (id == column_id).then_some(*dir))
    }

    /// Sets or clears the active sort explicitly.
    pub fn set_sort(&mut self, sort: Option<(String, SortDir)>) {
        self.sort = sort;
    }

    /// Toggles sorting on `column_id` (`Asc -> Desc -> Asc`, or `Asc` on a new column).
    pub fn toggle_sort(&mut self, column_id: &str) -> SortDir {
        let next = next_sort(self.sort(), column_id);
        self.sort = Some((column_id.to_owned(), next));
        next
    }

    /// Cycles sorting on `column_id` through `None -> Asc -> Desc -> None`.
    pub fn cycle_sort(&mut self, column_id: &str) -> Option<SortDir> {
        let next = cycle_sort_optional(self.sort(), column_id);
        self.sort = next.map(|d| (column_id.to_owned(), d));
        next
    }

    // ---- Column visibility & ordering ----

    /// Returns `true` when `column_id` is hidden.
    pub fn is_column_hidden(&self, column_id: &str) -> bool {
        self.hidden.contains(column_id)
    }

    /// Hides `column_id`.
    pub fn hide_column(&mut self, column_id: impl Into<String>) {
        self.hidden.insert(column_id.into());
    }

    /// Shows `column_id` if hidden.
    pub fn show_column(&mut self, column_id: &str) {
        self.hidden.remove(column_id);
    }

    /// Toggles visibility of `column_id` and returns whether it is now **visible**.
    pub fn toggle_column_visibility(&mut self, column_id: impl Into<String>) -> bool {
        let id = column_id.into();
        if self.hidden.remove(&id) {
            true
        } else {
            self.hidden.insert(id);
            false
        }
    }

    /// Iterates over hidden column IDs in deterministic sorted order.
    pub fn hidden_columns(&self) -> impl Iterator<Item = &str> {
        self.hidden.iter().map(String::as_str)
    }

    /// Custom column order by ID (empty while columns stay in declared order).
    pub fn column_order(&self) -> &[String] {
        &self.order
    }

    /// Sets a custom column order by ID (unlisted declared columns follow in declared order).
    pub fn set_column_order<I, T>(&mut self, order: I)
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        self.order = order.into_iter().map(Into::into).collect();
    }

    /// Restores declared column order.
    pub fn reset_column_order(&mut self) {
        self.order.clear();
    }

    /// Indices into `declared_ids` for every currently visible column, ordered by
    /// [`Self::column_order`].
    pub fn visible_column_indices(&self, declared_ids: &[&str]) -> Vec<usize> {
        let mut indices = ordered_column_indices(declared_ids, &self.order);
        if !self.hidden.is_empty() {
            indices.retain(|&idx| !self.hidden.contains(declared_ids[idx]));
        }
        indices
    }

    /// Reorders visible column `from_visible` to `to_visible` while preserving hidden columns next
    /// to their neighbours. Returns `true` when the column order changed.
    pub fn reorder_visible(
        &mut self,
        declared_ids: &[&str],
        from_visible: usize,
        to_visible: usize,
    ) -> bool {
        let all_ordered: Vec<String> = ordered_column_indices(declared_ids, &self.order)
            .into_iter()
            .map(|i| declared_ids[i].to_owned())
            .collect();
        let visible: Vec<String> = all_ordered
            .iter()
            .filter(|id| !self.hidden.contains(id.as_str()))
            .cloned()
            .collect();
        if let Some(next) = reorder_visible_columns(&all_ordered, &visible, from_visible, to_visible)
        {
            self.order = next;
            true
        } else {
            false
        }
    }

    // ---- Column widths & resize drag ----

    /// Returns the user-resized explicit width override for `column_id`, if any.
    pub fn column_width(&self, column_id: &str) -> Option<f32> {
        self.widths.get(column_id).copied()
    }

    /// Resolves effective width: explicit override, falling back to `spec.default_width`.
    pub fn effective_column_width(&self, spec: &TableColumnSpec) -> Option<f32> {
        self.column_width(&spec.id).or(spec.default_width)
    }

    /// Sets an explicit clamped width override for `column_id`.
    pub fn set_column_width(
        &mut self,
        column_id: impl Into<String>,
        width: f32,
        min_w: f32,
        max_w: f32,
    ) -> f32 {
        let clamped = clamp_column_width(width, min_w, max_w);
        self.widths.insert(column_id.into(), clamped);
        clamped
    }

    /// Removes the explicit width override for `column_id`.
    pub fn reset_column_width(&mut self, column_id: &str) {
        self.widths.remove(column_id);
    }

    /// Clears all explicit column width overrides.
    pub fn reset_column_widths(&mut self) {
        self.widths.clear();
    }

    /// Column ID currently being resized via pointer drag, if any.
    pub fn active_resize_column(&self) -> Option<&str> {
        self.resize_grip.get().map(|g| g.id.as_str())
    }

    /// Steps a column-edge resize drag for `spec` and applies any resulting width update directly.
    pub fn step_resize(
        &mut self,
        spec: &TableColumnSpec,
        laid_out: Option<f32>,
        drag: &Drag,
    ) -> Option<ColumnResizeUpdate> {
        let cur = self.widths.get(&spec.id).copied();
        let update = step_column_resize(
            &mut self.resize_grip,
            &spec.id,
            cur,
            laid_out.or(spec.default_width),
            spec.min_width,
            spec.max_width,
            drag,
        );
        match update {
            Some(ColumnResizeUpdate::Set(w)) => {
                self.widths.insert(spec.id.clone(), w);
            }
            Some(ColumnResizeUpdate::Reset) => {
                self.widths.remove(&spec.id);
            }
            None => {}
        }
        update
    }

    // ---- Row selection ----

    /// Returns whether row `id` is selected.
    pub fn is_row_selected(&self, id: &str) -> bool {
        self.selected_rows.contains(id)
    }

    /// Number of currently selected rows.
    pub fn selected_row_count(&self) -> usize {
        self.selected_rows.len()
    }

    /// Set of selected row IDs.
    pub fn selected_rows(&self) -> &HashSet<String> {
        &self.selected_rows
    }

    /// Replaces row selection with a single row `id`.
    pub fn select_row(&mut self, id: impl Into<String>) {
        let id = id.into();
        self.selected_rows.clear();
        self.selected_rows.insert(id.clone());
        self.row_cursor = Some(id.clone());
        self.row_anchor = Some(id);
    }

    /// Clears all selected rows, [`Self::row_cursor`], and [`Self::row_anchor`] (and
    /// [`Self::focused_row`] when no active 2D grid cell is set).
    ///
    /// Preserves column widths, order, visibility, sort, active resize drag, and 2D cell
    /// selection. Use [`Self::reset_selection`] to clear both row and 2D cell selection together.
    pub fn clear_row_selection(&mut self) {
        self.selected_rows.clear();
        self.clear_row_cursor();
    }

    /// Current row cursor ID, if set.
    pub fn row_cursor(&self) -> Option<&str> {
        self.row_cursor.as_deref()
    }

    /// Current multi-select row range anchor ID, if set.
    pub fn row_anchor(&self) -> Option<&str> {
        self.row_anchor.as_deref()
    }

    /// Clears [`Self::row_anchor`] without changing selected rows, [`Self::row_cursor`],
    /// [`Self::focused_row`], or 2D cell selection.
    pub fn clear_row_anchor(&mut self) {
        self.row_anchor = None;
    }

    /// Clears [`Self::row_cursor`] and [`Self::row_anchor`] without changing selected rows or 2D
    /// cell selection.
    ///
    /// Also clears [`Self::focused_row`] when no active 2D grid cell is set.
    pub fn clear_row_cursor(&mut self) {
        self.row_cursor = None;
        self.row_anchor = None;
        if self.cells.active.is_none() {
            self.focused_row = None;
        }
    }

    /// Clears the 2D [`CellSelection`] and ends any active cell drag without changing row
    /// selection or column/sort state.
    ///
    /// Also clears [`Self::focused_row`] when no [`Self::row_cursor`] is set.
    pub fn clear_cell_selection(&mut self) {
        self.cells.clear();
        self.cell_dragging = false;
        if self.row_cursor.is_none() {
            self.focused_row = None;
        }
    }

    /// Clears all row and 2D cell selection, cursors, range anchors, [`Self::focused_row`], and
    /// active cell-drag state while preserving column widths, order, visibility, sort, and any
    /// active column resize grip.
    pub fn reset_selection(&mut self) {
        self.selected_rows.clear();
        self.row_cursor = None;
        self.row_anchor = None;
        self.cells.clear();
        self.cell_dragging = false;
        self.focused_row = None;
    }

    /// Currently focused 0-based row index, if tracked.
    pub fn focused_row(&self) -> Option<usize> {
        self.focused_row
    }

    /// Sets the focused 0-based row index.
    pub fn set_focused_row(&mut self, row: Option<usize>) {
        self.focused_row = row;
    }

    /// Applies a pointer click on row `index` using [`apply_row_click`] (single select,
    /// `Cmd`-toggle, and `Shift`-range extension when `multi` is `true`).
    pub fn click_row(
        &mut self,
        row_count: usize,
        index: usize,
        multi: bool,
        mods: Mods,
        id_at: impl Fn(usize) -> String,
    ) -> Option<(usize, usize)> {
        if index >= row_count {
            return None;
        }
        let anchor_index = (multi && mods.shift)
            .then(|| {
                self.row_anchor
                    .as_deref()
                    .and_then(|a| (0..row_count).find(|&i| id_at(i) == a))
            })
            .flatten();
        self.click_row_with_anchor(row_count, index, anchor_index, multi, mods, id_at)
    }

    pub(super) fn click_row_with_anchor(
        &mut self,
        row_count: usize,
        index: usize,
        anchor_index: Option<usize>,
        multi: bool,
        mods: Mods,
        id_at: impl Fn(usize) -> String,
    ) -> Option<(usize, usize)> {
        if index >= row_count {
            return None;
        }
        let res = apply_row_click(
            &mut self.selected_rows,
            &mut self.row_cursor,
            &mut self.row_anchor,
            anchor_index,
            index,
            multi,
            mods,
            id_at,
        );
        self.focused_row = Some(index);
        Some(res)
    }

    // ---- Cell selection & keyboard navigation ----

    /// Immutable access to the 2D [`CellSelection`].
    pub fn cells(&self) -> &CellSelection {
        &self.cells
    }

    /// Mutable access to the 2D [`CellSelection`].
    pub fn cells_mut(&mut self) -> &mut CellSelection {
        &mut self.cells
    }

    /// Currently active grid cell coordinate, if set.
    pub fn active_cell(&self) -> Option<CellCoord> {
        self.cells.active
    }

    /// Returns `true` when `coord` is the active grid cell.
    pub fn is_cell_active(&self, coord: CellCoord) -> bool {
        self.cells.is_active(coord)
    }

    /// Returns `true` when `coord` lies inside the active [`CellSelection`] rectangle.
    pub fn is_cell_selected(&self, coord: CellCoord) -> bool {
        self.cells.contains(coord)
    }

    /// Applies a pointer press on `coord` (`Shift` extends from the existing anchor; a plain press
    /// places both `active` and `anchor` on `coord`), updates [`Self::focused_row`], and arms
    /// drag-over selection until [`Self::end_cell_drag`] is called.
    pub fn press_cell(&mut self, coord: CellCoord, mods: Mods) -> CellCoord {
        let next = self.cells.press(coord, mods);
        self.focused_row = Some(next.row);
        self.cell_dragging = true;
        next
    }

    /// Extends the active [`CellSelection`] rectangle to `coord` while a pointer drag initiated by
    /// [`Self::press_cell`] is active. Returns `true` when the active cell changed.
    pub fn drag_over_cell(&mut self, coord: CellCoord) -> bool {
        if !self.cell_dragging || self.cells.active == Some(coord) {
            return false;
        }
        self.cells.extend_to(coord);
        self.focused_row = Some(coord.row);
        true
    }

    /// Ends an active pointer cell-selection drag.
    pub fn end_cell_drag(&mut self) {
        self.cell_dragging = false;
    }

    /// Returns `true` while a pointer cell-selection drag is in progress.
    pub fn is_cell_dragging(&self) -> bool {
        self.cell_dragging
    }

    /// Handles arrow/`Home`/`End`/`PageUp`/`PageDown` navigation over `(rows, cols)` cells,
    /// updating [`Self::focused_row`] to match when handled.
    pub fn handle_cell_key(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        rows: usize,
        cols: usize,
        page_rows: usize,
    ) -> Option<CellCoord> {
        let next = self.cells.handle_key(ev, dir, rows, cols, page_rows)?;
        self.focused_row = Some(next.row);
        self.cell_dragging = false;
        Some(next)
    }

    /// Like [`Self::handle_cell_key`], and when handled also queues [`Tx::scroll_into_view`] (or
    /// [`Tx::scroll_into_view_in`] when `scope` is non-empty) for the destination row key produced
    /// by `row_key`, revealing both normal and virtualized rows.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_cell_key_and_reveal(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        rows: usize,
        cols: usize,
        page_rows: usize,
        scope: Option<&str>,
        row_key: impl FnOnce(usize) -> String,
        tx: &mut Tx,
    ) -> Option<CellCoord> {
        let next = self.handle_cell_key(ev, dir, rows, cols, page_rows)?;
        let key = row_key(next.row);
        match scope.filter(|s| !s.is_empty()) {
            Some(s) => tx.scroll_into_view_in(s, key),
            None => tx.scroll_into_view(key),
        }
        Some(next)
    }

    /// Advances the active cell in row-major order (`Tab` when `!backward`, `Shift+Tab` when
    /// `backward`), wrapping across row boundaries and updating [`Self::focused_row`]. Returns
    /// `None` when the grid is empty or already at the first/last cell.
    pub fn step_cell_tab(
        &mut self,
        backward: bool,
        rows: usize,
        cols: usize,
    ) -> Option<CellCoord> {
        let cur = self.cells.active.unwrap_or(CellCoord::new(0, 0));
        let mv = if backward { super::GridMove::PrevCell } else { super::GridMove::NextCell };
        let next = super::step_cell_coord(cur, mv, rows, cols)?;
        self.cells.select(next);
        self.focused_row = Some(next.row);
        self.cell_dragging = false;
        Some(next)
    }

    /// Queues scoped `Tx::scroll_into_view_in` requests for both the target virtual row and cell
    /// inside `scope` (falling back to unscoped `Tx::scroll_into_view` when `scope` is empty).
    pub fn reveal_cell_in(
        &self,
        scope: &str,
        row_key: String,
        cell_key: String,
        tx: &mut Tx,
    ) {
        if scope.is_empty() {
            tx.scroll_into_view(row_key);
            tx.scroll_into_view(cell_key);
        } else {
            tx.scroll_into_view_in(scope, row_key);
            tx.scroll_into_view_in(scope, cell_key);
        }
    }
}