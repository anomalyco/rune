//! Headless table, grid, and treegrid primitives: sort-direction cycling, row and cell selection
//! helpers, column resize/reorder math, treegrid horizontal expand/collapse key decoding, and
//! WAI-ARIA `table` / `grid` / `treegrid` / `row` / `columnheader` / `gridcell` / `cell` wiring.

mod builder;
mod state;

#[cfg(test)]
#[path = "table/tests.rs"]
mod builder_tests;

pub use builder::{
    Table, TableHeaderRender, TableHeaderRenderState, TableRowIdFn, TableRowNestingFn,
    TableRowRender, TableRowRenderState, TableSortHandler, TableStateRef,
};
pub use state::{TableColumnSpec, TableState};

use std::cmp::Ordering;
use std::collections::HashSet;

use rune::{Direction, Drag, El, Key, KeyEvent, Mods, Phase};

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

    /// Handles arrow, `Home`, `End`, `PageUp`, and `PageDown` keys across a `rows × cols` grid,
    /// inverting horizontal arrows under [`Direction::Rtl`]. Returns the new active cell when handled.
    pub fn handle_key(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        rows: usize,
        cols: usize,
        page_rows: usize,
    ) -> Option<CellCoord> {
        if rows == 0 || cols == 0 || ev.mods.alt || ev.mods.ctrl || ev.mods.logo {
            return None;
        }
        let cur = self.active.unwrap_or(CellCoord::new(0, 0));
        let cur = CellCoord::new(cur.row.min(rows - 1), cur.col.min(cols - 1));
        let (left_step, right_step): (isize, isize) = match dir {
            Direction::Rtl => (1, -1),
            Direction::Ltr | Direction::Auto => (-1, 1),
        };
        let step_col = |c: usize, d: isize| (c as isize + d).clamp(0, (cols - 1) as isize) as usize;
        let page = page_rows.max(1);
        let next = match ev.key {
            Key::Up if !ev.mods.cmd => CellCoord::new(cur.row.saturating_sub(1), cur.col),
            Key::Down if !ev.mods.cmd => CellCoord::new((cur.row + 1).min(rows - 1), cur.col),
            Key::Left if !ev.mods.cmd => CellCoord::new(cur.row, step_col(cur.col, left_step)),
            Key::Right if !ev.mods.cmd => CellCoord::new(cur.row, step_col(cur.col, right_step)),
            Key::Home if ev.mods.cmd => CellCoord::new(0, 0),
            Key::End if ev.mods.cmd => CellCoord::new(rows - 1, cols - 1),
            Key::Home => CellCoord::new(cur.row, 0),
            Key::End => CellCoord::new(cur.row, cols - 1),
            Key::PageUp if !ev.mods.cmd => CellCoord::new(cur.row.saturating_sub(page), cur.col),
            Key::PageDown if !ev.mods.cmd => CellCoord::new((cur.row + page).min(rows - 1), cur.col),
            _ => return None,
        };
        self.active = Some(next);
        if !ev.mods.shift || self.anchor.is_none() {
            self.anchor = Some(next);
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

/// Clamps a column width `w` to `[min, max(min, max)]`.
pub fn clamp_column_width(w: f32, min: f32, max: f32) -> f32 {
    w.max(min).min(max.max(min))
}

/// Resolves the target slot when a column header at `from` is dropped `dx` points horizontally
/// from where it was pressed: past each neighbour whose midpoint its own midpoint crossed.
pub fn target_column_slot(widths: &[f32], from: usize, dx: f32) -> usize {
    if widths.is_empty() || from >= widths.len() {
        return from;
    }
    let from_x: f32 = widths[..from].iter().sum();
    let dropped = from_x + widths[from] / 2.0 + dx;
    let mut x = 0.0;
    let mut count = 0;
    for (i, &w) in widths.iter().enumerate() {
        let m = x + w / 2.0;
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
    let mut out = Vec::with_capacity(declared_ids.len());
    let listed = order.iter().filter_map(|id| declared_ids.iter().position(|d| *d == id));
    for idx in listed.chain(0..declared_ids.len()) {
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
    out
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

/// Hierarchy metadata for one visible row in a nested table (`role="treegrid"`).
///
/// `depth` is 0-based and maps to 1-based ARIA `aria-level` (`depth + 1`). `expanded` is
/// `Some(true)` for an open branch, `Some(false)` for a closed branch, and `None` for a leaf row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRowNesting {
    depth: u32,
    expanded: Option<bool>,
    span_columns: bool,
    parent: Option<usize>,
}

impl TableRowNesting {
    /// Hierarchy metadata for a row at 0-based `depth` (`expanded`: `Some(open)` for a branch,
    /// `None` for a leaf).
    pub const fn new(depth: u32, expanded: Option<bool>) -> Self {
        Self { depth, expanded, span_columns: false, parent: None }
    }

    /// A leaf row at 0-based `depth` (no disclosure chevron and no `aria-expanded` state).
    pub const fn leaf(depth: u32) -> Self {
        Self::new(depth, None)
    }

    /// A collapsible branch (group) row at 0-based `depth`.
    pub const fn branch(depth: u32, expanded: bool) -> Self {
        Self::new(depth, Some(expanded))
    }

    /// Marks this row as spanning all visible columns (`aria-colspan`).
    pub const fn span_columns(mut self, span: bool) -> Self {
        self.span_columns = span;
        self
    }

    /// Explicitly identifies this row's visible parent row index for collapse/parent navigation,
    /// overriding the default backwards scan for the nearest preceding row with smaller depth.
    pub const fn parent(mut self, row: usize) -> Self {
        self.parent = Some(row);
        self
    }

    /// 0-based nesting depth (`0` for top-level rows; exposed as 1-based `aria-level`).
    pub const fn depth(self) -> u32 {
        self.depth
    }

    /// `Some(true)` for an open branch, `Some(false)` for a closed branch, or `None` for a leaf.
    pub const fn expanded(self) -> Option<bool> {
        self.expanded
    }

    /// Whether this row is a collapsible branch (`expanded().is_some()`).
    pub const fn is_branch(self) -> bool {
        self.expanded.is_some()
    }

    /// Whether this row spans all visible columns.
    pub const fn is_spanned(self) -> bool {
        self.span_columns
    }

    /// Explicit visible parent row index set via [`Self::parent`], if any.
    pub const fn parent_row(self) -> Option<usize> {
        self.parent
    }
}

/// Finds the first visible child row immediately following `parent`, if any.
pub fn first_child_row(
    parent: usize,
    parent_depth: u32,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> Option<usize> {
    let next = parent + 1;
    if next >= len {
        return None;
    }
    let child = nesting_at(next);
    let is_child = match child.parent_row() {
        Some(p) => p == parent,
        None => child.depth() > parent_depth,
    };
    is_child.then_some(next)
}

/// Finds the visible parent row of `cur_idx`, respecting an explicit [`TableRowNesting::parent_row`]
/// override or scanning backward for the nearest preceding row with smaller depth.
pub fn parent_row_of(
    cur_idx: usize,
    cur: TableRowNesting,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> Option<usize> {
    if let Some(p) = cur.parent_row() {
        return (p < len && p != cur_idx).then_some(p);
    }
    if cur.depth() == 0 {
        return None;
    }
    (0..cur_idx).rev().find(|&j| nesting_at(j).depth() < cur.depth())
}

/// Action decoded for horizontal arrow keys inside a treegrid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeGridKeyAction {
    Ignored,
    Consume,
    Toggle { row: usize, open: bool },
    Move { target: usize },
}

/// Decodes `Left` / `Right` (RTL-aware) inside a `treegrid`: expand closed branch, move to first
/// child of open branch, collapse open branch, or move to parent row.
pub fn decide_treegrid_key(
    ev: &KeyEvent,
    dir: Direction,
    key_repeat: bool,
    cursor_row: usize,
    len: usize,
    nesting_at: impl Fn(usize) -> TableRowNesting,
) -> TreeGridKeyAction {
    if !matches!(ev.key, Key::Left | Key::Right)
        || ev.mods.shift
        || ev.mods.cmd
        || ev.mods.alt
        || ev.mods.ctrl
        || cursor_row >= len
    {
        return TreeGridKeyAction::Ignored;
    }
    let expand_key = match dir {
        Direction::Rtl => ev.key == Key::Left,
        Direction::Ltr | Direction::Auto => ev.key == Key::Right,
    };
    let cur = nesting_at(cursor_row);
    if expand_key {
        match cur.expanded() {
            Some(false) if key_repeat => TreeGridKeyAction::Consume,
            Some(false) => TreeGridKeyAction::Toggle { row: cursor_row, open: true },
            Some(true) => match first_child_row(cursor_row, cur.depth(), len, nesting_at) {
                Some(target) => TreeGridKeyAction::Move { target },
                None => TreeGridKeyAction::Ignored,
            },
            None => TreeGridKeyAction::Ignored,
        }
    } else if cur.expanded() == Some(true) {
        if key_repeat {
            TreeGridKeyAction::Consume
        } else {
            TreeGridKeyAction::Toggle { row: cursor_row, open: false }
        }
    } else {
        match parent_row_of(cursor_row, cur, len, nesting_at) {
            Some(target) => TreeGridKeyAction::Move { target },
            None => TreeGridKeyAction::Ignored,
        }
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

/// Decorates a column-edge resize handle with `role="separator"` and `"Resize {column_label}"`.
pub fn aria_resize_handle(el: El, column_label: &str) -> El {
    el.role("separator").label(["Resize ", column_label].concat())
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col, row, text};

    use super::*;

    fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    #[test]
    fn sort_dir_cycling_and_ordering() {
        assert_eq!(next_sort(None, "name"), SortDir::Ascending);
        assert_eq!(next_sort(Some(("name", SortDir::Ascending)), "name"), SortDir::Descending);
        assert_eq!(next_sort(Some(("name", SortDir::Descending)), "name"), SortDir::Ascending);
        assert_eq!(next_sort(Some(("name", SortDir::Descending)), "size"), SortDir::Ascending);

        assert_eq!(cycle_sort_optional(None, "a"), Some(SortDir::Ascending));
        assert_eq!(cycle_sort_optional(Some(("a", SortDir::Ascending)), "a"), Some(SortDir::Descending));
        assert_eq!(cycle_sort_optional(Some(("a", SortDir::Descending)), "a"), None);

        assert_eq!(SortDir::Ascending.apply(Ordering::Less), Ordering::Less);
        assert_eq!(SortDir::Descending.apply(Ordering::Less), Ordering::Greater);
    }

    #[test]
    fn row_and_cell_selection_handle_modifiers_and_rtl() {
        let ids = ["r0", "r1", "r2", "r3"];
        let id_at = |i: usize| ids[i].to_owned();
        let mut sel = HashSet::new();
        let (mut cur, mut anc) = (None, None);
        let plain = Mods::default();
        let shift = Mods { shift: true, ..plain };
        let cmd = Mods { cmd: true, ..plain };

        let (_, a) = apply_row_click(&mut sel, &mut cur, &mut anc, None, 1, true, plain, id_at);
        assert_eq!(sel, HashSet::from(["r1".to_owned()]));
        apply_row_click(&mut sel, &mut cur, &mut anc, Some(a), 3, true, shift, id_at);
        assert_eq!(sel, HashSet::from(["r1".into(), "r2".into(), "r3".into()]));
        apply_row_click(&mut sel, &mut cur, &mut anc, Some(a), 2, true, cmd, id_at);
        assert_eq!(sel, HashSet::from(["r1".into(), "r3".into()]));

        let mut cells = CellSelection::default();
        cells.select(CellCoord::new(0, 1));
        let ev_right = KeyEvent { key: Key::Right, mods: plain };
        assert_eq!(cells.handle_key(&ev_right, Direction::Ltr, 4, 3, 2), Some(CellCoord::new(0, 2)));
        assert_eq!(cells.handle_key(&ev_right, Direction::Rtl, 4, 3, 2), Some(CellCoord::new(0, 1)));
        assert_eq!(
            cells.handle_key(&KeyEvent { key: Key::Down, mods: shift }, Direction::Ltr, 4, 3, 2),
            Some(CellCoord::new(1, 1))
        );
        assert_eq!(cells.range(), Some((CellCoord::new(0, 1), CellCoord::new(1, 1))));
    }

    #[test]
    fn column_ordering_and_midpoint_reorder_preserve_hidden_columns() {
        let declared = ["a", "b", "c", "d"];
        let order = vec!["c".into(), "unknown".into(), "a".into(), "c".into()];
        assert_eq!(ordered_column_indices(&declared, &order), vec![2, 0, 1, 3]);

        let all = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        let vis = vec!["a".into(), "c".into(), "d".into()];
        assert_eq!(
            reorder_visible_columns(&all, &vis, 0, 2),
            Some(vec!["b".into(), "c".into(), "d".into(), "a".into()])
        );
        assert_eq!(reorder_visible_columns(&all, &vis, 0, 0), None);
        assert_eq!(target_column_slot(&[100.0, 100.0, 100.0], 0, 110.0), 1);
        assert_eq!(target_column_slot(&[100.0, 100.0, 100.0], 2, -210.0), 0);
        assert_eq!(clamp_column_width(20.0, 48.0, 200.0), 48.0);
        assert_eq!(clamp_column_width(300.0, 48.0, 200.0), 200.0);
    }

    #[test]
    fn treegrid_key_decoder_handles_ltr_and_rtl() {
        let rows = [
            TableRowNesting::branch(0, false),
            TableRowNesting::branch(0, true),
            TableRowNesting::leaf(1),
        ];
        let right = KeyEvent { key: Key::Right, mods: Mods::default() };
        let left = KeyEvent { key: Key::Left, mods: Mods::default() };
        assert_eq!(
            decide_treegrid_key(&right, Direction::Ltr, false, 0, 3, |i| rows[i]),
            TreeGridKeyAction::Toggle { row: 0, open: true }
        );
        assert_eq!(
            decide_treegrid_key(&right, Direction::Ltr, false, 1, 3, |i| rows[i]),
            TreeGridKeyAction::Move { target: 2 }
        );
        assert_eq!(
            decide_treegrid_key(&left, Direction::Ltr, false, 2, 3, |i| rows[i]),
            TreeGridKeyAction::Move { target: 1 }
        );
        assert_eq!(
            decide_treegrid_key(&left, Direction::Ltr, false, 1, 3, |i| rows[i]),
            TreeGridKeyAction::Toggle { row: 1, open: false }
        );
        // RTL swaps Left/Right.
        assert_eq!(
            decide_treegrid_key(&left, Direction::Rtl, false, 0, 3, |i| rows[i]),
            TreeGridKeyAction::Toggle { row: 0, open: true }
        );
    }

    #[test]
    fn aria_table_helpers_emit_expected_roles_and_coords() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let hdr = aria_row(row().key("hdr"), None, None, None).child(
                aria_column_header(row().key("col-a").size(80.0, 24.0), "Name", Some(SortDir::Ascending), Some(1))
                    .child(text("Name")),
            );
            let body = aria_row(
                row().key("row-1"),
                Some(true),
                Some(1),
                Some(TableRowNesting::branch(0, true)),
            )
            .child(aria_cell(row().key("cell-1").size(80.0, 24.0), true, Some(1), None).child(text("Alpha")));
            let static_cell = aria_cell(row().key("static-cell").size(80.0, 24.0), false, Some(1), Some(2)).child(text("Static"));
            col()
                .child(aria_table(col().key("tg"), TableRole::TreeGrid, Some("Files"), Some(10), Some(2)).child(hdr).child(body))
                .child(aria_table(col().key("tbl"), TableRole::Table, Some("Summary"), None, None).child(aria_row(row().key("sr"), None, None, None).child(static_cell)))
        }

        let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        assert_eq!(find_a11y(&tree, "tg").unwrap()["role"], "tree-grid");
        assert_eq!(find_a11y(&tree, "col-a").unwrap()["role"], "column-header");
        assert_eq!(find_a11y(&tree, "row-1").unwrap()["level"], 1);
        assert_eq!(find_a11y(&tree, "cell-1").unwrap()["role"], "grid-cell");
        assert_eq!(find_a11y(&tree, "tbl").unwrap()["role"], "table");
        assert_eq!(find_a11y(&tree, "static-cell").unwrap()["role"], "cell");
    }
}