//! Headless table, grid, and treegrid primitives: sort-direction cycling, row and cell selection
//! helpers, column resize/reorder math, treegrid horizontal expand/collapse key decoding, and
//! WAI-ARIA `table` / `grid` / `treegrid` / `row` / `columnheader` / `rowheader` / `gridcell` /
//! `cell` wiring.

mod builder;
mod edit;
mod machine;
mod state;
mod treegrid;
mod tsv;

#[cfg(test)]
#[path = "table/tests.rs"]
mod builder_tests;
#[cfg(test)]
#[path = "table/edit_tests.rs"]
mod edit_tests;
#[cfg(test)]
#[path = "table/selection_tests.rs"]
mod selection_tests;
#[cfg(test)]
#[path = "table/tsv_fast_tests.rs"]
mod tsv_fast_tests;

pub use builder::{
    Table, TableCellSelectHandler, TableHeaderRender, TableHeaderRenderState, TableRowIdFn,
    TableRowNestingFn, TableRowRender, TableRowRenderState, TableSortHandler, TableStateRef,
    table_cell_key, table_row_key,
};
pub use edit::{GridEditKeyAction, GridEditState, GridEditorKeyOutcome};
pub use machine::{
    GridCellEdit, GridCommitKind, GridCommitOutcome, GridEditEffect, GridEditEvent, GridEditPhase,
    GridMove, step_cell_coord, step_grid_edit,
};
pub use state::{TableColumnSpec, TableState};
pub use treegrid::{
    TableRowNesting, TreeGridKeyAction, decide_treegrid_key, first_child_row, parent_row_of,
};
pub use tsv::{format_tsv, format_tsv_range, parse_tsv, plan_tsv_paste, plan_tsv_paste_in_range};

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rune::{Direction, Drag, El, Key, KeyEvent, Mods, Orientation, Phase};

use crate::Grip;
use crate::nonblank;

/// Pointer travel in points before a press on a column header becomes a reorder drag.
pub const COLUMN_DRAG_SLOP: f32 = 4.0;

/// Which way a column sorts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortDir {
    Ascending,
    Descending,
}

impl SortDir {
    /// Returns the opposite sort direction.
    pub fn flip(self) -> SortDir {
        match self {
            SortDir::Ascending => SortDir::Descending,
            SortDir::Descending => SortDir::Ascending,
        }
    }

    /// Applies the direction to an ascending comparison.
    pub fn apply(self, o: Ordering) -> Ordering {
        match self {
            SortDir::Ascending => o,
            SortDir::Descending => o.reverse(),
        }
    }

    /// `true` for [`SortDir::Ascending`], `false` for [`SortDir::Descending`].
    pub const fn is_ascending(self) -> bool {
        matches!(self, SortDir::Ascending)
    }
}

/// Computes the next sort direction when clicking `column`'s header (flips if `column` is already
/// the active sort column, otherwise starts [`SortDir::Ascending`]).
pub fn next_sort(current: Option<(&str, SortDir)>, column: &str) -> SortDir {
    match current {
        Some((c, d)) if c == column => d.flip(),
        _ => SortDir::Ascending,
    }
}

/// Three-state sort cycle (`None -> Ascending -> Descending -> None`) for tables that allow
/// clearing the sort by clicking a descending header.
pub fn cycle_sort_optional(current: Option<(&str, SortDir)>, column: &str) -> Option<SortDir> {
    match current {
        Some((c, SortDir::Ascending)) if c == column => Some(SortDir::Descending),
        Some((c, SortDir::Descending)) if c == column => None,
        _ => Some(SortDir::Ascending),
    }
}

/// Zero-based `(row, col)` coordinate of a cell in a grid or table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CellCoord {
    pub row: usize,
    pub col: usize,
}

impl CellCoord {
    /// Creates a coordinate at `(row, col)`.
    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// Lightweight 2D active-cell focus/selection controller for interactive grids (`role="grid"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellSelection {
    pub active: Option<CellCoord>,
    pub anchor: Option<CellCoord>,
}

impl CellSelection {
    /// Selects a single cell `(row, col)` and places both `active` and `anchor` on it.
    pub fn select(&mut self, coord: CellCoord) {
        self.active = Some(coord);
        self.anchor = Some(coord);
    }

    /// Extends the selection rectangle to `coord`, preserving the existing `anchor` (or setting
    /// `anchor` to `coord` when none is set).
    pub fn extend_to(&mut self, coord: CellCoord) {
        self.active = Some(coord);
        if self.anchor.is_none() {
            self.anchor = Some(coord);
        }
    }

    /// Applies a pointer press on `coord`: `Shift` extends from the existing `anchor` via
    /// [`Self::extend_to`], while a plain press selects `coord` via [`Self::select`].
    pub fn press(&mut self, coord: CellCoord, mods: Mods) -> CellCoord {
        if mods.shift {
            self.extend_to(coord);
        } else {
            self.select(coord);
        }
        coord
    }

    /// Clears active and anchor coordinates.
    pub fn clear(&mut self) {
        self.active = None;
        self.anchor = None;
    }

    /// Returns the inclusive rectangular bounds `(top_left, bottom_right)` spanned by `anchor`
    /// and `active`, when both are set.
    pub fn range(&self) -> Option<(CellCoord, CellCoord)> {
        let a = self.anchor?;
        let b = self.active?;
        Some((
            CellCoord::new(a.row.min(b.row), a.col.min(b.col)),
            CellCoord::new(a.row.max(b.row), a.col.max(b.col)),
        ))
    }

    /// Returns `true` when `coord` is the active cell.
    pub fn is_active(&self, coord: CellCoord) -> bool {
        self.active == Some(coord)
    }

    /// Returns `true` when `coord` lies inside the inclusive selection rectangle [`Self::range`].
    pub fn contains(&self, coord: CellCoord) -> bool {
        self.range().is_some_and(|(lo, hi)| {
            coord.row >= lo.row
                && coord.row <= hi.row
                && coord.col >= lo.col
                && coord.col <= hi.col
        })
    }

    /// Returns the 0-based active column when `row` holds the active cell.
    pub fn active_col_for_row(&self, row: usize) -> Option<usize> {
        self.active.and_then(|c| (c.row == row).then_some(c.col))
    }

    /// Returns the inclusive `(start_col, end_col)` 0-based column span selected on `row`, if
    /// `row` intersects [`Self::range`].
    pub fn selected_cols_for_row(&self, row: usize) -> Option<(usize, usize)> {
        self.range()
            .and_then(|(lo, hi)| (row >= lo.row && row <= hi.row).then_some((lo.col, hi.col)))
    }

    /// Handles arrow, `Home`, `End`, `PageUp`, and `PageDown` keys across a `rows × cols` grid,
    /// inverting horizontal arrows under [`Direction::Rtl`]. Returns the new active cell when handled.
    ///
    /// `Home`/`End` with a primary/control/logo shortcut modifier (`(cmd || ctrl || logo) && !alt`)
    /// jump to `(0, 0)` / `(rows - 1, cols - 1)` (handling real macOS `{ cmd, logo }` and
    /// Windows/Linux `{ cmd, ctrl }` events); arrows and `PageUp`/`PageDown` reject all non-`Shift`
    /// modifiers.
    pub fn handle_key(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        rows: usize,
        cols: usize,
        page_rows: usize,
    ) -> Option<CellCoord> {
        if rows == 0 || cols == 0 || ev.mods.alt {
            return None;
        }
        let jump_mod = ev.mods.cmd || ev.mods.ctrl || ev.mods.logo;
        let last_row = rows - 1;
        let last_col = cols - 1;
        let cur = self.active.unwrap_or(CellCoord::new(0, 0));
        let cur = CellCoord::new(cur.row.min(last_row), cur.col.min(last_col));
        let rtl = matches!(dir, Direction::Rtl);
        let step_col = |c: usize, forward: bool| {
            if forward { c.saturating_add(1).min(last_col) } else { c.saturating_sub(1) }
        };
        let page = page_rows.max(1);
        let next = match ev.key {
            Key::Up if !jump_mod => CellCoord::new(cur.row.saturating_sub(1), cur.col),
            Key::Down if !jump_mod => {
                CellCoord::new(cur.row.saturating_add(1).min(last_row), cur.col)
            }
            Key::Left if !jump_mod => CellCoord::new(cur.row, step_col(cur.col, rtl)),
            Key::Right if !jump_mod => CellCoord::new(cur.row, step_col(cur.col, !rtl)),
            Key::Home if jump_mod => CellCoord::new(0, 0),
            Key::End if jump_mod => CellCoord::new(last_row, last_col),
            Key::Home => CellCoord::new(cur.row, 0),
            Key::End => CellCoord::new(cur.row, last_col),
            Key::PageUp if !jump_mod => CellCoord::new(cur.row.saturating_sub(page), cur.col),
            Key::PageDown if !jump_mod => {
                CellCoord::new(cur.row.saturating_add(page).min(last_row), cur.col)
            }
            _ => return None,
        };
        if ev.mods.shift {
            self.extend_to(next);
        } else {
            self.select(next);
        }
        Some(next)
    }
}

/// Applies a pointer click on row `index` (`id`) to an ID-keyed selection set, supporting single
/// selection, `Cmd`-toggle, and `Shift`-range extension when `multi` is true.
///
/// Updates `cursor` and `anchor` IDs in place. Returns `(new_cursor_idx, new_anchor_idx)`.
#[allow(clippy::too_many_arguments)]
pub fn apply_row_click(
    selected: &mut HashSet<String>,
    cursor: &mut Option<String>,
    anchor: &mut Option<String>,
    anchor_index: Option<usize>,
    index: usize,
    multi: bool,
    mods: Mods,
    id_at: impl Fn(usize) -> String,
) -> (usize, usize) {
    let id = id_at(index);
    if multi && mods.shift {
        let a_idx = anchor_index.unwrap_or_else(|| {
            *anchor = Some(id.clone());
            index
        });
        let (lo, hi) = (a_idx.min(index), a_idx.max(index));
        *selected = (lo..=hi).map(&id_at).collect();
        *cursor = Some(id);
        return (index, a_idx);
    }
    if multi && mods.cmd {
        if !selected.remove(&id) {
            selected.insert(id.clone());
        }
        *cursor = Some(id.clone());
        *anchor = Some(id);
        return (index, index);
    }
    selected.clear();
    selected.insert(id.clone());
    *cursor = Some(id.clone());
    *anchor = Some(id);
    (index, index)
}

/// Clamps a column width `w` to `[min, max(min, max)]`, keeping the result finite and
/// non-negative when `w`, `min`, or `max` is non-finite. `max == f32::INFINITY` leaves the upper
/// bound open for finite `w`, while non-finite `w` clamps to the finite bound (or `min`, falling
/// back to `0.0` when `min` is non-finite).
pub fn clamp_column_width(w: f32, min: f32, max: f32) -> f32 {
    let lo = if min.is_finite() { min.max(0.0) } else { 0.0 };
    let hi = if max.is_finite() {
        max.max(lo)
    } else if max == f32::INFINITY {
        f32::INFINITY
    } else {
        lo
    };
    if w.is_finite() {
        w.clamp(lo, hi)
    } else if w == f32::INFINITY && hi.is_finite() {
        hi
    } else {
        lo
    }
}

/// Resolves the target slot when a column header at `from` is dropped `dx` points horizontally
/// from where it was pressed: past each neighbour whose midpoint its own midpoint crossed.
/// Returns `from` unchanged when `dx` or any width is non-finite.
pub fn target_column_slot(widths: &[f32], from: usize, dx: f32) -> usize {
    if widths.is_empty()
        || from >= widths.len()
        || !dx.is_finite()
        || widths.iter().any(|w| !w.is_finite())
    {
        return from;
    }
    let from_x: f64 = widths[..from].iter().map(|&w| f64::from(w.max(0.0))).sum();
    let dropped = from_x + f64::from(widths[from].max(0.0)) * 0.5 + f64::from(dx);
    let mut x = 0.0_f64;
    let mut count = 0;
    for (i, &w) in widths.iter().enumerate() {
        let w = f64::from(w.max(0.0));
        let m = x + w * 0.5;
        x += w;
        if i != from && m < dropped {
            count += 1;
        }
    }
    count
}

/// Returns indices into `declared_ids` ordered by `order` (skipping unknown or duplicate IDs),
/// followed by any unlisted declared columns in their original order.
pub fn ordered_column_indices(declared_ids: &[&str], order: &[String]) -> Vec<usize> {
    let len = declared_ids.len();
    if order.is_empty() || len == 0 {
        return (0..len).collect();
    }
    let mut out = Vec::with_capacity(len);
    let mut seen = SeenIndices::new(len);
    if len > 8 && order.len() > 4 {
        let mut first_index: HashMap<&str, usize> = HashMap::with_capacity(len);
        for (i, &id) in declared_ids.iter().enumerate() {
            first_index.entry(id).or_insert(i);
        }
        for id in order {
            if let Some(&idx) = first_index.get(id.as_str()) {
                if seen.insert(idx) {
                    out.push(idx);
                }
            }
        }
    } else {
        for id in order {
            let id = id.as_str();
            if let Some(idx) = declared_ids.iter().position(|&d| d == id) {
                if seen.insert(idx) {
                    out.push(idx);
                }
            }
        }
    }
    if out.len() < len {
        for idx in 0..len {
            if !seen.contains(idx) {
                out.push(idx);
            }
        }
    }
    out
}

enum SeenIndices {
    Inline([u64; 2]),
    Heap(Vec<bool>),
}

impl SeenIndices {
    fn new(len: usize) -> Self {
        if len <= 128 { Self::Inline([0; 2]) } else { Self::Heap(vec![false; len]) }
    }

    fn contains(&self, idx: usize) -> bool {
        match self {
            Self::Inline(bits) => (bits[idx >> 6] & (1_u64 << (idx & 63))) != 0,
            Self::Heap(seen) => seen[idx],
        }
    }

    fn insert(&mut self, idx: usize) -> bool {
        match self {
            Self::Inline(bits) => {
                let mask = 1_u64 << (idx & 63);
                let word = &mut bits[idx >> 6];
                let fresh = (*word & mask) == 0;
                *word |= mask;
                fresh
            }
            Self::Heap(seen) => {
                let slot = &mut seen[idx];
                let fresh = !*slot;
                *slot = true;
                fresh
            }
        }
    }
}

/// Reorders visible column `from` to `to` while preserving hidden columns beside their existing
/// neighbours. Returns `Some(new_full_order)` when changed, or `None` for no-op / out-of-range.
pub fn reorder_visible_columns(
    all_ordered: &[String],
    visible: &[String],
    from: usize,
    to: usize,
) -> Option<Vec<String>> {
    if from == to || from >= visible.len() || to >= visible.len() {
        return None;
    }
    // Reads `visible` with `from` removed in place instead of cloning every visible ID.
    let rest = |k: usize| visible.get(k + usize::from(k >= from));
    let id = &visible[from];
    let mut all = Vec::with_capacity(all_ordered.len() + 1);
    all.extend(all_ordered.iter().filter(|c| *c != id).cloned());
    let at = match rest(to) {
        Some(next) => all.iter().position(|c| c == next),
        None => rest(visible.len() - 2)
            .and_then(|last| all.iter().position(|c| c == last))
            .map(|i| i + 1),
    };
    all.insert(at.unwrap_or(all.len()), id.clone());
    Some(all)
}

/// Active column-edge resize drag payload held inside a [`Grip`].
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnResizeDrag {
    /// Column ID being resized.
    pub id: String,
    /// Previous explicit width restored if the drag is cancelled (`None` restores declared width).
    pub restore: Option<f32>,
    /// Starting width in points when the pointer went down.
    pub from: f32,
}

/// Width update produced by [`step_column_resize`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColumnResizeUpdate {
    /// Apply this explicit clamped width to the column.
    Set(f32),
    /// Reset the column back to its declared width (cancelled drag with no prior override).
    Reset,
}

/// Advances a column-edge resize [`Grip`] for pointer drag `d` within `[min, max]`.
pub fn step_column_resize(
    grip: &mut Grip<ColumnResizeDrag>,
    id: &str,
    current_override: Option<f32>,
    laid_out: Option<f32>,
    min: f32,
    max: f32,
    d: &Drag,
) -> Option<ColumnResizeUpdate> {
    match d.phase {
        Phase::Down => {
            grip.press(
                ColumnResizeDrag {
                    id: id.to_owned(),
                    restore: current_override,
                    from: current_override.or(laid_out).unwrap_or(min),
                },
                Some(d.window_point()),
            );
            None
        }
        Phase::Move => grip
            .moved(d.window_point())
            .map(|drag| ColumnResizeUpdate::Set(clamp_column_width(drag.from + d.dx, min, max))),
        Phase::Up => match grip.release() {
            Some(ColumnResizeDrag { restore: Some(w), .. }) if d.cancelled() => {
                Some(ColumnResizeUpdate::Set(w))
            }
            Some(_) if d.cancelled() => Some(ColumnResizeUpdate::Reset),
            Some(drag) => Some(ColumnResizeUpdate::Set(clamp_column_width(
                drag.from + d.dx,
                min,
                max,
            ))),
            None => None,
        },
    }
}

/// Container role for [`aria_table`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TableRole {
    /// Static, non-interactive tabular data (`role="table"`).
    Table,
    /// Interactive row/cell-navigable data grid (`role="grid"`).
    #[default]
    Grid,
    /// Hierarchical collapsible data grid (`role="treegrid"`).
    TreeGrid,
}

impl TableRole {
    /// ARIA role string passed to [`El::role`].
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Grid => "grid",
            Self::TreeGrid => "treegrid",
        }
    }
}

/// Decorates `el` as a WAI-ARIA `table`, `grid`, or `treegrid` with optional `label`,
/// `aria-rowcount`, and `aria-colcount`.
pub fn aria_table(
    el: El,
    role: TableRole,
    label: Option<&str>,
    row_count: Option<usize>,
    col_count: Option<usize>,
) -> El {
    let mut e = el.role(role.as_str());
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some(rc) = row_count {
        e = e.row_count(rc);
    }
    if let Some(cc) = col_count {
        e = e.column_count(cc);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `row`, applying optional selection (`focus_selected`), 1-based
/// `aria-rowindex`, and treegrid `aria-level` / `aria-expanded` metadata.
pub fn aria_row(
    el: El,
    selected: Option<bool>,
    row_index: Option<usize>,
    nesting: Option<TableRowNesting>,
) -> El {
    let mut e = el.role("row");
    if let Some(sel) = selected {
        e = e.focus_selected(sel);
    }
    if let Some(nest) = nesting {
        e = e.level(nest.depth().saturating_add(1));
        if let Some(open) = nest.expanded() {
            e = e.expanded(open);
        }
    }
    if let Some(ri) = row_index {
        e = e.row_index(ri);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `columnheader` with accessible `label`, `aria-sort`, and optional
/// 1-based `aria-colindex`.
pub fn aria_column_header(
    el: El,
    label: impl Into<String>,
    sort: Option<SortDir>,
    col_index: Option<usize>,
) -> El {
    let mut e = el
        .role("columnheader")
        .label(label)
        .sorted(sort.map(SortDir::is_ascending));
    if let Some(ci) = col_index {
        e = e.column_index(ci);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `rowheader` with an optional non-blank accessible `label` (blank
/// labels are omitted so assistive tech derives the name from descendant text) and optional
/// 1-based `aria-colindex`.
pub fn aria_row_header(el: El, label: impl Into<String>, col_index: Option<usize>) -> El {
    aria_row_header_inner(el, label.into(), col_index)
}

fn aria_row_header_inner(el: El, label: String, col_index: Option<usize>) -> El {
    let mut e = el.role("rowheader");
    if let Some(lbl) = nonblank(label) {
        e = e.label(lbl);
    }
    if let Some(ci) = col_index {
        e = e.column_index(ci);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `gridcell` (when `interactive_grid` is true) or `cell`, with
/// optional 1-based `aria-colindex` and `aria-colspan`.
pub fn aria_cell(
    el: El,
    interactive_grid: bool,
    col_index: Option<usize>,
    col_span: Option<usize>,
) -> El {
    let mut e = el.role(if interactive_grid { "gridcell" } else { "cell" });
    if let Some(span) = col_span {
        e = e.column_span(span);
    }
    if let Some(ci) = col_index {
        e = e.column_index(ci);
    }
    e
}

/// Like [`aria_cell`], also applying `aria-selected` (`Some(true)` / `Some(false)`) on
/// interactive `role="gridcell"` elements while omitting it on static `role="cell"` elements.
pub fn aria_cell_selected(
    el: El,
    interactive_grid: bool,
    col_index: Option<usize>,
    col_span: Option<usize>,
    selected: Option<bool>,
) -> El {
    let mut e = aria_cell(el, interactive_grid, col_index, col_span);
    if interactive_grid
        && let Some(sel) = selected
    {
        e = e.a11y_selected(sel).focus_selected(sel);
    }
    e
}

/// Decorates a column-edge resize handle with `role="separator"`, vertical orientation, and the
/// localized [`rune::Label::ResizeColumn`] name for `column_label` (English:
/// `"Resize {column_label}"`).
pub fn aria_resize_handle(el: El, column_label: &str) -> El {
    el.role("separator")
        .orientation(Orientation::Vertical)
        .label(rune::labels::label(rune::Label::ResizeColumn(column_label)))
}

#[cfg(test)]
#[path = "table/primitives_tests.rs"]
mod tests;
