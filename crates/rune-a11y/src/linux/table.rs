//! Scoped AT-SPI2 `TableCell` position, span, enclosing table, and column/row header resolution
//! (does not cross nested tables).

use core::ops::Range;
use std::cell::{Cell, RefCell};

use rune_core::fx::FxHashMap;

use crate::filter::{FilterResult, common_filter as filter};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::{A11yTree, NodeRef};

use super::wrapper::NodeWrapper;

const MAX_EXPANDED_SPAN_AREA: usize = 64;
const MAX_CACHED_CELLS: usize = 1 << 18;
const MAX_CACHED_COORDS: usize = 1 << 18;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey { rev: u64, focus: NodeId, host_focused: bool, table: NodeId }

struct CacheEntry { key: CacheKey, index: TableIndex }

struct TableCache { slots: [Option<CacheEntry>; 2], next_victim: usize }

impl TableCache {
    const fn new() -> Self { Self { slots: [None, None], next_victim: 0 } }
    fn slot_of(&self, key: CacheKey) -> Option<usize> {
        self.slots.iter().position(|slot| slot.as_ref().is_some_and(|e| e.key == key))
    }
    fn clear(&mut self) { self.slots = [None, None]; self.next_victim = 0; }
}

rune_core::tls::thread_local! {
    static TABLE_CACHE: RefCell<TableCache> = const { RefCell::new(TableCache::new()) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
rune_core::tls::thread_local! {
    static SCAN_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn cache_key(table: NodeRef<'_>) -> Option<CacheKey> {
    let (rev, focus, host_focused) = table.table_cache_key()?;
    Some(CacheKey { rev, focus, host_focused, table: table.id() })
}

fn clear_table_cache() {
    TABLE_CACHE.try_with(|c| { if let Ok(mut cache) = c.try_borrow_mut() { cache.clear(); } }).ok();
}

fn register_rest_hook_once() {
    let register = REST_REGISTERED.try_with(|f| !f.replace(true)).unwrap_or(false);
    if register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_table_cache);
    }
}

pub(crate) fn is_table_role(role: Role) -> bool {
    matches!(role, Role::Table | Role::Grid | Role::TreeGrid)
}

pub(crate) fn is_table_cell_role(role: Role) -> bool {
    matches!(
        role,
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

/// A cell's row index, else its row's: ARIA's `aria-rowindex` on a row applies to its cells.
pub(crate) fn cell_row_index(node: &NodeRef<'_>) -> Option<usize> {
    node.data().row_index().or_else(|| {
        node.filtered_parent(&filter)
            .filter(|p| p.role() == Role::Row)
            .and_then(|p| p.data().row_index())
    })
}

pub(crate) fn is_table_cell(node: &NodeRef<'_>) -> bool {
    is_table_cell_role(node.role())
        && cell_row_index(node).is_some()
        && node.data().column_index().is_some()
}

pub(crate) fn enclosing_table<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut up = node.filtered_parent(&filter);
    while let Some(p) = up {
        if is_table_role(p.role()) {
            return Some(p);
        }
        up = p.filtered_parent(&filter);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableHeaderAxis {
    Column,
    Row,
}

struct TableCellInfo {
    id: NodeId,
    role: Role,
    row_range: Option<Range<usize>>,
    col_range: Option<Range<usize>>,
}

struct TableScan {
    next_row_index: usize,
    row_spans: Vec<(Range<usize>, Range<usize>)>,
    allow_prune: Option<bool>,
    rows: Vec<(usize, NodeId)>,
    cells: Vec<TableCellInfo>,
    direct_cell_at: FxHashMap<u32, NodeId>,
    direct_cell_pos: FxHashMap<NodeId, u32>,
}

struct TableIndex {
    rows: Vec<(usize, NodeId)>,
    cells: Vec<TableCellInfo>,
    max_cell_row: usize,
    max_row_node: usize,
    max_cell_col: usize,
    coords_capped: bool,
    cell_by_id: FxHashMap<NodeId, u32>,
    row_by_index: FxHashMap<usize, NodeId>,
    by_coord: FxHashMap<(u32, u32), u32>,
    wide_cells: Vec<u32>,
    col_headers: Vec<u32>,
    row_headers: Vec<u32>,
    direct_cell_at: FxHashMap<u32, NodeId>,
    direct_cell_pos: FxHashMap<NodeId, u32>,
}

fn ranges_overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

fn advance_past_occupied(
    mut col: usize,
    row: usize,
    row_spans: &[(Range<usize>, Range<usize>)],
) -> usize {
    loop {
        let Some((_, cols)) = row_spans
            .iter()
            .find(|(rows, cols)| rows.contains(&row) && cols.contains(&col))
        else {
            return col;
        };
        if cols.end <= col {
            return col;
        }
        col = cols.end;
    }
}

fn scan_table_row(
    node: NodeRef<'_>,
    mut row_idx: usize,
    col_cursor: &mut usize,
    scan: &mut TableScan,
) {
    enum Step<'a> {
        Visit(NodeRef<'a>),
        Restore(usize, usize),
    }
    let mut stack: Vec<Step<'_>> = node.filtered_children(&filter).rev().map(Step::Visit).collect();
    while let Some(step) = stack.pop() {
        let child = match step {
            Step::Visit(c) => c,
            Step::Restore(prev_row, prev_col) => { row_idx = prev_row; *col_cursor = prev_col; continue; }
        };
        let role = child.role();
        if is_table_role(role) {
            continue;
        }
        if role == Role::Row {
            let nested_row = child.data().row_index().unwrap_or(scan.next_row_index);
            scan.next_row_index = nested_row.saturating_add(1);
            scan.rows.push((nested_row, child.id()));
            stack.push(Step::Restore(row_idx, *col_cursor));
            row_idx = nested_row;
            *col_cursor = 0;
            stack.extend(child.filtered_children(&filter).rev().map(Step::Visit));
        } else if is_table_cell_role(role) {
            let d = child.data();
            let row_span = d.row_span().unwrap_or(1).max(1);
            let col_span = d.column_span().unwrap_or(1).max(1);
            let r = d.row_index().unwrap_or(row_idx);
            let row_range = r..r.saturating_add(row_span);
            let c = d
                .column_index()
                .unwrap_or_else(|| advance_past_occupied(*col_cursor, r, &scan.row_spans));
            let col_range = c..c.saturating_add(col_span);
            *col_cursor = col_range.end;
            if row_span > 1 {
                scan.row_spans.push((row_range.clone(), col_range.clone()));
            }
            scan.cells.push(TableCellInfo {
                id: child.id(),
                role,
                row_range: Some(row_range),
                col_range: Some(col_range),
            });
        } else {
            stack.extend(child.filtered_children(&filter).rev().map(Step::Visit));
        }
    }
}

fn has_explicit_row_index(node: NodeRef<'_>) -> bool {
    let mut stack: Vec<NodeRef<'_>> = node.filtered_children(&filter).rev().collect();
    while let Some(child) = stack.pop() {
        let role = child.role();
        if is_table_role(role) {
            continue;
        }
        let is_cell = is_table_cell_role(role);
        if (role == Role::Row || is_cell) && child.data().row_index().is_some() {
            return true;
        }
        if !is_cell {
            stack.extend(child.filtered_children(&filter).rev());
        }
    }
    false
}

fn scan_table_descendants(table: NodeRef<'_>, node: NodeRef<'_>, scan: &mut TableScan) {
    let is_root = node.id() == table.id();
    let mut stack: Vec<(NodeRef<'_>, Option<usize>)> = node
        .filtered_children(&filter)
        .enumerate()
        .map(|(pos, c)| (c, is_root.then_some(pos)))
        .collect();
    stack.reverse();
    while let Some((child, direct_pos)) = stack.pop() {
        let role = child.role();
        if is_table_role(role) {
            continue;
        }
        if role == Role::Row {
            let row_idx = child.data().row_index().unwrap_or(scan.next_row_index);
            scan.next_row_index = row_idx.saturating_add(1);
            scan.rows.push((row_idx, child.id()));
            if !scan.row_spans.is_empty()
                && *scan.allow_prune.get_or_insert_with(|| !has_explicit_row_index(table))
            {
                scan.row_spans.retain(|(rows, _)| rows.end > row_idx);
            }
            let mut col_cursor = 0;
            scan_table_row(child, row_idx, &mut col_cursor, scan);
        } else if is_table_cell_role(role) {
            if let Some(child_pos) = direct_pos {
                let pos = u32::try_from(child_pos).expect("direct child count exceeds u32::MAX");
                scan.direct_cell_at.insert(pos, child.id());
                scan.direct_cell_pos.entry(child.id()).or_insert(pos);
            }
            let d = child.data();
            let row_span = d.row_span().unwrap_or(1).max(1);
            let col_span = d.column_span().unwrap_or(1).max(1);
            let row_range = d.row_index().map(|r| r..r.saturating_add(row_span));
            let col_range = d.column_index().map(|c| c..c.saturating_add(col_span));
            if row_span > 1
                && let (Some(rows), Some(cols)) = (&row_range, &col_range)
            {
                scan.row_spans.push((rows.clone(), cols.clone()));
            }
            scan.cells.push(TableCellInfo {
                id: child.id(),
                role,
                row_range,
                col_range,
            });
        } else {
            stack.extend(child.filtered_children(&filter).rev().map(|c| (c, None)));
        }
    }
}

pub(crate) fn table_cell_headers(node: &NodeRef<'_>, axis: TableHeaderAxis) -> Vec<NodeId> {
    if !is_table_cell_role(node.role()) {
        return Vec::new();
    }
    let Some(table) = enclosing_table(node) else {
        return Vec::new();
    };
    let target_id = node.id();
    with_table_index(table, |idx| {
        let Some(target) = cell_by_id(idx, target_id) else {
            return Vec::new();
        };
        let (header_role, headers, target_primary, target_secondary) = match axis {
            TableHeaderAxis::Column => (
                Role::ColumnHeader,
                idx.col_headers.as_slice(),
                &target.col_range,
                &target.row_range,
            ),
            TableHeaderAxis::Row => (
                Role::RowHeader,
                idx.row_headers.as_slice(),
                &target.row_range,
                &target.col_range,
            ),
        };
        let Some(target_primary) = target_primary.as_ref() else {
            return Vec::new();
        };
        let target_is_same_header = target.role == header_role;
        headers
            .iter()
            .map(|&i| &idx.cells[i as usize])
            .filter(|cell| {
                if cell.id == target_id {
                    return false;
                }
                let (cell_primary, cell_secondary) = match axis {
                    TableHeaderAxis::Column => (&cell.col_range, &cell.row_range),
                    TableHeaderAxis::Row => (&cell.row_range, &cell.col_range),
                };
                let Some(cell_primary) = cell_primary.as_ref() else {
                    return false;
                };
                if !ranges_overlap(cell_primary, target_primary) {
                    return false;
                }
                if target_is_same_header {
                    match (cell_secondary.as_ref(), target_secondary.as_ref()) {
                        (Some(hdr_sec), Some(tgt_sec)) => hdr_sec.end <= tgt_sec.start,
                        _ => false,
                    }
                } else {
                    true
                }
            })
            .map(|cell| cell.id)
            .collect()
    })
}

const INVALID_EXTENTS: (bool, i32, i32, i32, i32, bool) = (false, -1, -1, 0, 0, false);

fn to_i32_nonneg(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn checked_axis(index: i32, limit: i32) -> Option<usize> {
    if index < 0 || index >= limit {
        return None;
    }
    usize::try_from(index).ok()
}

fn checked_coords(row: i32, col: i32, (n_rows, n_cols): (i32, i32)) -> Option<(usize, usize)> {
    Some((checked_axis(row, n_rows)?, checked_axis(col, n_cols)?))
}

fn checked_axis_span(range: &Range<usize>, limit: i32) -> Option<(i32, i32)> {
    let start = i32::try_from(range.start).ok()?;
    if start >= limit {
        return None;
    }
    let max_extent = limit.checked_sub(start)?;
    let raw_extent = range.end.checked_sub(range.start)?;
    if raw_extent == 0 || max_extent <= 0 {
        return None;
    }
    let extent = i32::try_from(raw_extent).map_or(max_extent, |ext| ext.min(max_extent));
    Some((start, extent))
}

fn cell_extents_in_bounds(
    (n_rows, n_cols): (i32, i32),
    cell: &TableCellInfo,
) -> Option<(i32, i32, i32, i32)> {
    let (row, row_extent) = checked_axis_span(cell.row_range.as_ref()?, n_rows)?;
    let (col, col_extent) = checked_axis_span(cell.col_range.as_ref()?, n_cols)?;
    Some((row, col, row_extent, col_extent))
}

fn index_cell_coords(
    idx: u32,
    rr: &Range<usize>,
    cr: &Range<usize>,
    by_coord: &mut FxHashMap<(u32, u32), u32>,
    wide_cells: &mut Vec<u32>,
    coords_capped: &mut bool,
) {
    let limit = i32::MAX as usize;
    let (r_end, c_end) = (rr.end.min(limit), cr.end.min(limit));
    let (r_len, c_len) = (r_end.saturating_sub(rr.start), c_end.saturating_sub(cr.start));
    if r_len == 0 || c_len == 0 {
        return;
    }
    if let Some(area) = r_len.checked_mul(c_len).filter(|&a| a <= MAX_EXPANDED_SPAN_AREA) {
        if by_coord.len().saturating_add(area) <= MAX_CACHED_COORDS {
            for r in rr.start..r_end {
                for c in cr.start..c_end {
                    by_coord.entry((r as u32, c as u32)).or_insert(idx);
                }
            }
            return;
        }
        *coords_capped = true;
    }
    wide_cells.push(idx);
}

fn scan_table(table: NodeRef<'_>) -> TableIndex {
    #[cfg(test)]
    SCAN_BUILDS.with(|c| c.set(c.get() + 1));
    let mut scan = TableScan {
        next_row_index: 0,
        row_spans: Vec::new(),
        allow_prune: None,
        rows: Vec::new(),
        cells: Vec::new(),
        direct_cell_at: FxHashMap::default(),
        direct_cell_pos: FxHashMap::default(),
    };
    scan_table_descendants(table, table, &mut scan);
    let mut max_row_node = 0usize;
    let mut row_by_index = FxHashMap::default();
    for &(r, id) in &scan.rows {
        max_row_node = max_row_node.max(r.saturating_add(1));
        row_by_index.entry(r).or_insert(id);
    }
    let (mut max_cell_row, mut max_cell_col, mut coords_capped) = (0usize, 0usize, false);
    let (mut cell_by_id, mut by_coord) = (FxHashMap::default(), FxHashMap::default());
    let (mut wide_cells, mut col_headers, mut row_headers) = (Vec::new(), Vec::new(), Vec::new());
    for (i, cell) in scan.cells.iter().enumerate() {
        let idx = u32::try_from(i).expect("table cell count exceeds u32::MAX");
        cell_by_id.entry(cell.id).or_insert(idx);
        match cell.role {
            Role::ColumnHeader => col_headers.push(idx),
            Role::RowHeader => row_headers.push(idx),
            _ => {}
        }
        if let Some(rr) = &cell.row_range { max_cell_row = max_cell_row.max(rr.end); }
        if let Some(cr) = &cell.col_range { max_cell_col = max_cell_col.max(cr.end); }
        if let (Some(rr), Some(cr)) = (&cell.row_range, &cell.col_range) {
            index_cell_coords(idx, rr, cr, &mut by_coord, &mut wide_cells, &mut coords_capped);
        }
    }
    TableIndex {
        rows: scan.rows, cells: scan.cells, max_cell_row, max_row_node, max_cell_col,
        coords_capped, cell_by_id, row_by_index, by_coord, wide_cells, col_headers, row_headers,
        direct_cell_at: scan.direct_cell_at, direct_cell_pos: scan.direct_cell_pos,
    }
}

fn with_table_index<R>(table: NodeRef<'_>, f: impl FnOnce(&TableIndex) -> R) -> R {
    let Some(key) = cache_key(table) else {
        return f(&scan_table(table));
    };
    let mut cb = Some(f);
    let hit = TABLE_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            let idx = cache.slot_of(key)?;
            cache.next_victim = 1 - idx;
            let entry = cache.slots[idx].as_ref()?;
            cb.take().map(|run| run(&entry.index))
        })
        .ok()
        .flatten();
    if let Some(res) = hit {
        return res;
    }
    let built = scan_table(table);
    let res = cb.expect("callback unused on cache miss")(&built);
    if !built.coords_capped
        && built.cells.len() <= MAX_CACHED_CELLS
        && built.rows.len() <= MAX_CACHED_CELLS
    {
        register_rest_hook_once();
        TABLE_CACHE
            .try_with(|cell| {
                if let Ok(mut cache) = cell.try_borrow_mut() {
                    let victim = cache.slot_of(key).unwrap_or(cache.next_victim);
                    cache.slots[victim] = Some(CacheEntry { key, index: built });
                    cache.next_victim = 1 - victim;
                }
            })
            .ok();
    }
    res
}

fn scan_dimensions(table: NodeRef<'_>, idx: &TableIndex) -> (i32, i32) {
    let rows = table
        .data()
        .row_count()
        .unwrap_or(idx.max_cell_row.max(idx.max_row_node));
    let cols = table.data().column_count().unwrap_or(idx.max_cell_col);
    (to_i32_nonneg(rows), to_i32_nonneg(cols))
}

fn cell_by_id(idx: &TableIndex, id: NodeId) -> Option<&TableCellInfo> {
    idx.cell_by_id.get(&id).map(|&i| &idx.cells[i as usize])
}

fn cell_at(idx: &TableIndex, row: usize, col: usize) -> Option<&TableCellInfo> {
    let key = (u32::try_from(row).ok()?, u32::try_from(col).ok()?);
    let mut best = idx.by_coord.get(&key).copied();
    for &wi in &idx.wide_cells {
        if best.is_some_and(|b| wi >= b) {
            break;
        }
        let cell = &idx.cells[wi as usize];
        if cell.row_range.as_ref().is_some_and(|r| r.contains(&row))
            && cell.col_range.as_ref().is_some_and(|c| c.contains(&col))
        {
            best = Some(wi);
            break;
        }
    }
    best.map(|i| &idx.cells[i as usize])
}

fn row_header_id(idx: &TableIndex, row: usize) -> Option<NodeId> {
    idx.row_headers
        .iter()
        .map(|&i| &idx.cells[i as usize])
        .find(|c| c.row_range.as_ref().is_some_and(|rr| rr.contains(&row)))
        .map(|c| c.id)
}

fn col_header_id(idx: &TableIndex, col: usize) -> Option<NodeId> {
    idx.col_headers
        .iter()
        .map(|&i| &idx.cells[i as usize])
        .find(|c| c.col_range.as_ref().is_some_and(|cr| cr.contains(&col)))
        .map(|c| c.id)
}

fn direct_cell_extents(table: NodeRef<'_>, index: i32) -> Option<(i32, i32, i32, i32)> {
    let idx_u32 = u32::try_from(index).ok()?;
    with_table_index(table, |idx| {
        let &child_id = idx.direct_cell_at.get(&idx_u32)?;
        cell_extents_in_bounds(scan_dimensions(table, idx), cell_by_id(idx, child_id)?)
    })
}

fn row_node_selected(tree: &A11yTree, idx: &TableIndex, row: usize) -> bool {
    idx.row_by_index
        .get(&row)
        .and_then(|&id| tree.node_by_id(id))
        .is_some_and(|n| n.is_selected() == Some(true))
}

fn cell_selected(tree: &A11yTree, idx: &TableIndex, cell_id: NodeId, row: usize) -> bool {
    tree.node_by_id(cell_id)
        .and_then(|n| n.is_selected())
        .unwrap_or_else(|| row_node_selected(tree, idx, row))
}

fn header_node_description(tree: &A11yTree, header_id: Option<NodeId>) -> String {
    let Some(hdr) = header_id.and_then(|id| tree.node_by_id(id)) else {
        return String::new();
    };
    hdr.description()
        .filter(|s| !s.is_empty())
        .or_else(|| NodeWrapper(&hdr).name())
        .unwrap_or_default()
}

pub(crate) fn table_dimensions(table: NodeRef<'_>) -> (i32, i32) {
    if let (Some(rows), Some(cols)) = (table.data().row_count(), table.data().column_count()) {
        return (to_i32_nonneg(rows), to_i32_nonneg(cols));
    }
    with_table_index(table, |idx| scan_dimensions(table, idx))
}

pub(crate) fn table_caption(table: NodeRef<'_>, tree: &A11yTree) -> Option<NodeId> {
    table.data().labelled_by().iter().copied().find(|&id| {
        tree.node_by_id(id)
            .is_some_and(|n| filter(&n) == FilterResult::Include)
    })
}

pub(crate) fn table_accessible_at(table: NodeRef<'_>, row: i32, col: i32) -> Option<NodeId> {
    if row < 0 || col < 0 {
        return None;
    }
    with_table_index(table, |idx| {
        let (r, c) = checked_coords(row, col, scan_dimensions(table, idx))?;
        cell_at(idx, r, c).map(|cell| cell.id)
    })
}

/// Returns the 0-based direct-child index usable with `Accessible.GetChildAtIndex`, or `-1` when
/// `(row, col)` is out of bounds, empty, or covered by a cell nested inside a `Row` container.
pub(crate) fn table_index_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    if row < 0 || col < 0 {
        return -1;
    }
    with_table_index(table, |idx| {
        let Some((r, c)) = checked_coords(row, col, scan_dimensions(table, idx)) else {
            return -1;
        };
        let Some(cell) = cell_at(idx, r, c) else {
            return -1;
        };
        idx.direct_cell_pos
            .get(&cell.id)
            .and_then(|&pos| i32::try_from(pos).ok())
            .unwrap_or(-1)
    })
}

pub(crate) fn table_row_at_index(table: NodeRef<'_>, index: i32) -> i32 {
    direct_cell_extents(table, index).map_or(-1, |(row, _, _, _)| row)
}

pub(crate) fn table_column_at_index(table: NodeRef<'_>, index: i32) -> i32 {
    direct_cell_extents(table, index).map_or(-1, |(_, col, _, _)| col)
}

fn cell_extent_at(table: NodeRef<'_>, row: i32, col: i32, is_row: bool) -> i32 {
    if row < 0 || col < 0 {
        return 0;
    }
    with_table_index(table, |idx| {
        let dims = scan_dimensions(table, idx);
        let Some((r, c)) = checked_coords(row, col, dims) else {
            return 0;
        };
        cell_at(idx, r, c)
            .and_then(|cell| cell_extents_in_bounds(dims, cell))
            .map_or(0, |(_, _, re, ce)| if is_row { re } else { ce })
    })
}

pub(crate) fn table_row_extent_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    cell_extent_at(table, row, col, true)
}

pub(crate) fn table_column_extent_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    cell_extent_at(table, row, col, false)
}

pub(crate) fn table_row_header(table: NodeRef<'_>, row: i32) -> Option<NodeId> {
    if row < 0 {
        return None;
    }
    with_table_index(table, |idx| {
        let (n_rows, _) = scan_dimensions(table, idx);
        row_header_id(idx, checked_axis(row, n_rows)?)
    })
}

pub(crate) fn table_column_header(table: NodeRef<'_>, col: i32) -> Option<NodeId> {
    if col < 0 {
        return None;
    }
    with_table_index(table, |idx| {
        let (_, n_cols) = scan_dimensions(table, idx);
        col_header_id(idx, checked_axis(col, n_cols)?)
    })
}

pub(crate) fn table_row_description(table: NodeRef<'_>, tree: &A11yTree, row: i32) -> String {
    if row < 0 {
        return String::new();
    }
    let (row_id, hdr_id) = with_table_index(table, |idx| {
        let (n_rows, _) = scan_dimensions(table, idx);
        let Some(r) = checked_axis(row, n_rows) else {
            return (None, None);
        };
        (idx.row_by_index.get(&r).copied(), row_header_id(idx, r))
    });
    if let Some(desc) = row_id
        .and_then(|id| tree.node_by_id(id))
        .and_then(|n| n.description())
        .filter(|s| !s.is_empty())
    {
        return desc;
    }
    header_node_description(tree, hdr_id)
}

pub(crate) fn table_column_description(table: NodeRef<'_>, tree: &A11yTree, col: i32) -> String {
    header_node_description(tree, table_column_header(table, col))
}

pub(crate) fn table_row_node(table: NodeRef<'_>, row: i32) -> Option<NodeId> {
    if row < 0 {
        return None;
    }
    with_table_index(table, |idx| {
        let (n_rows, _) = scan_dimensions(table, idx);
        idx.row_by_index.get(&checked_axis(row, n_rows)?).copied()
    })
}

pub(crate) fn table_selected_rows(table: NodeRef<'_>, tree: &A11yTree) -> Vec<i32> {
    let mut out: Vec<i32> = with_table_index(table, |idx| {
        let (n_rows, _) = scan_dimensions(table, idx);
        idx.rows
            .iter()
            .filter_map(|&(r_idx, id)| {
                let row = i32::try_from(r_idx).ok().filter(|&r| r < n_rows)?;
                if tree
                    .node_by_id(id)
                    .is_some_and(|n| n.is_selected() == Some(true))
                {
                    Some(row)
                } else {
                    None
                }
            })
            .collect()
    });
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    out.dedup();
    out
}

pub(crate) fn table_is_row_selected(table: NodeRef<'_>, tree: &A11yTree, row: i32) -> bool {
    if row < 0 {
        return false;
    }
    with_table_index(table, |idx| {
        let (n_rows, _) = scan_dimensions(table, idx);
        checked_axis(row, n_rows).is_some_and(|r| row_node_selected(tree, idx, r))
    })
}

pub(crate) fn table_is_selected(table: NodeRef<'_>, tree: &A11yTree, row: i32, col: i32) -> bool {
    if row < 0 || col < 0 {
        return false;
    }
    with_table_index(table, |idx| {
        let Some((r, c)) = checked_coords(row, col, scan_dimensions(table, idx)) else {
            return false;
        };
        let Some(cell) = cell_at(idx, r, c) else {
            return false;
        };
        cell_selected(tree, idx, cell.id, r)
    })
}

pub(crate) fn table_row_column_extents_at_index(
    table: NodeRef<'_>,
    tree: &A11yTree,
    index: i32,
) -> (bool, i32, i32, i32, i32, bool) {
    let Ok(idx_u32) = u32::try_from(index) else {
        return INVALID_EXTENTS;
    };
    with_table_index(table, |idx| {
        let Some(&child_id) = idx.direct_cell_at.get(&idx_u32) else {
            return INVALID_EXTENTS;
        };
        let Some(cell) = cell_by_id(idx, child_id) else {
            return INVALID_EXTENTS;
        };
        let Some((row, col, row_extent, col_extent)) =
            cell_extents_in_bounds(scan_dimensions(table, idx), cell)
        else {
            return INVALID_EXTENTS;
        };
        let Ok(row_usize) = usize::try_from(row) else {
            return INVALID_EXTENTS;
        };
        (
            true,
            row,
            col,
            row_extent,
            col_extent,
            cell_selected(tree, idx, cell.id, row_usize),
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::model::{Node, TreeId, TreeInfo, TreeUpdate, UpdateKind};
    use crate::tree::{BridgeChangeHandler, ChangeFlags, DetachMode, NoopChangeHandler};

    use super::*;

    fn scan_builds() -> usize {
        SCAN_BUILDS.with(Cell::get)
    }

    fn make_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
        A11yTree::new(
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Full,
            },
            true,
        )
    }

    #[test]
    fn cache_hits_and_invalidates_on_rev_focus_and_lru_eviction() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
        let mut t1 = Node::new(Role::Grid);
        t1.set_children(vec![NodeId(10), NodeId(11)]);
        let mut hdr = Node::new(Role::ColumnHeader);
        hdr.set_row_index(0);
        hdr.set_column_index(0);
        let mut cell = Node::new(Role::GridCell);
        cell.set_row_index(1);
        cell.set_column_index(0);
        let mut t2 = Node::new(Role::Table);
        t2.set_children(vec![NodeId(20)]);
        let mut t3 = Node::new(Role::Table);
        t3.set_children(vec![NodeId(30)]);
        let mut tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), t1),
            (NodeId(10), hdr),
            (NodeId(11), cell),
            (NodeId(2), t2),
            (NodeId(20), Node::new(Role::Row)),
            (NodeId(3), t3),
            (NodeId(30), Node::new(Role::Row)),
        ]);

        let base = scan_builds();
        let n1 = tree.node_by_id(NodeId(1)).unwrap();
        assert_eq!(table_dimensions(n1), (2, 1));
        assert_eq!(table_accessible_at(n1, 1, 0), Some(NodeId(11)));
        assert_eq!(table_index_at(n1, 1, 0), 1);
        assert_eq!(table_row_at_index(n1, 1), 1);
        assert_eq!(table_column_header(n1, 0), Some(NodeId(10)));
        assert_eq!(
            table_cell_headers(&tree.node_by_id(NodeId(11)).unwrap(), TableHeaderAxis::Column),
            vec![NodeId(10)]
        );
        assert_eq!(scan_builds(), base + 1);

        // 2-slot LRU: load T2, touch T1 (MRU), load T3 (evicts T2).
        assert_eq!(table_dimensions(tree.node_by_id(NodeId(2)).unwrap()), (1, 0));
        assert_eq!(table_accessible_at(n1, 0, 0), Some(NodeId(10)));
        assert_eq!(table_dimensions(tree.node_by_id(NodeId(3)).unwrap()), (1, 0));
        assert_eq!(scan_builds(), base + 3);
        assert_eq!(table_accessible_at(n1, 0, 0), Some(NodeId(10)));
        assert_eq!(scan_builds(), base + 3);
        assert_eq!(table_dimensions(tree.node_by_id(NodeId(2)).unwrap()), (1, 0));
        assert_eq!(scan_builds(), base + 4);

        // Mutation bumps structural_rev; set_host_focused invalidates key.
        let mut t1_new = Node::new(Role::Grid);
        t1_new.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
        let mut extra = Node::new(Role::GridCell);
        extra.set_row_index(1);
        extra.set_column_index(1);
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Auto,
            NodeId(0),
            |tx| {
                tx.upsert(NodeId(1), t1_new, 0, 0, false);
                tx.upsert(NodeId(12), extra, 0, 0, false);
            },
            &mut NoopChangeHandler,
        );
        let n1 = tree.node_by_id(NodeId(1)).unwrap();
        assert_eq!(table_accessible_at(n1, 1, 1), Some(NodeId(12)));
        assert_eq!(scan_builds(), base + 5);

        tree.set_host_focused(false);
        assert_eq!(table_accessible_at(tree.node_by_id(NodeId(1)).unwrap(), 1, 1), Some(NodeId(12)));
        assert_eq!(scan_builds(), base + 6);

        clear_table_cache();
        assert_eq!(table_accessible_at(tree.node_by_id(NodeId(1)).unwrap(), 1, 1), Some(NodeId(12)));
        assert_eq!(scan_builds(), base + 7);
    }

    #[test]
    fn row_spans_pruning_and_wide_span_overlap_parity() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2)]);
        let mut t1 = Node::new(Role::Table);
        t1.set_children(vec![NodeId(10), NodeId(20), NodeId(30), NodeId(40)]);
        let mut r0 = Node::new(Role::Row);
        r0.set_children(vec![NodeId(11), NodeId(12), NodeId(13)]);
        let mut c11 = Node::new(Role::Cell);
        c11.set_row_span(2);
        c11.set_column_span(2);
        let mut c13 = Node::new(Role::Cell);
        c13.set_row_span(3);
        let mut r1 = Node::new(Role::Row);
        r1.set_children(vec![NodeId(21)]);
        let mut r2 = Node::new(Role::Row);
        r2.set_children(vec![NodeId(31), NodeId(32), NodeId(33)]);
        let mut r3 = Node::new(Role::Row);
        r3.set_children(vec![NodeId(41), NodeId(42), NodeId(43), NodeId(44)]);

        let mut t2 = Node::new(Role::Grid);
        t2.set_children(vec![NodeId(50), NodeId(51), NodeId(52)]);
        let mut first_small = Node::new(Role::GridCell);
        first_small.set_row_index(0);
        first_small.set_column_index(0);
        let mut wide = Node::new(Role::GridCell);
        wide.set_row_index(0);
        wide.set_column_index(0);
        wide.set_row_span(100);
        wide.set_column_span(100);
        let mut later_small = Node::new(Role::GridCell);
        later_small.set_row_index(5);
        later_small.set_column_index(5);

        let tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), t1),
            (NodeId(10), r0),
            (NodeId(11), c11),
            (NodeId(12), Node::new(Role::Cell)),
            (NodeId(13), c13),
            (NodeId(20), r1),
            (NodeId(21), Node::new(Role::Cell)),
            (NodeId(30), r2),
            (NodeId(31), Node::new(Role::Cell)),
            (NodeId(32), Node::new(Role::Cell)),
            (NodeId(33), Node::new(Role::Cell)),
            (NodeId(40), r3),
            (NodeId(41), Node::new(Role::Cell)),
            (NodeId(42), Node::new(Role::Cell)),
            (NodeId(43), Node::new(Role::Cell)),
            (NodeId(44), Node::new(Role::Cell)),
            (NodeId(2), t2),
            (NodeId(50), first_small),
            (NodeId(51), wide),
            (NodeId(52), later_small),
        ]);

        let n1 = tree.node_by_id(NodeId(1)).unwrap();
        assert_eq!(table_dimensions(n1), (4, 4));
        for (r, c, id) in [
            (0, 0, 11), (1, 1, 11), (0, 2, 12), (0, 3, 13), (1, 2, 21), (1, 3, 13),
            (2, 0, 31), (2, 1, 32), (2, 2, 33), (2, 3, 13),
            (3, 0, 41), (3, 1, 42), (3, 2, 43), (3, 3, 44),
        ] {
            assert_eq!(table_accessible_at(n1, r, c), Some(NodeId(id)), "({r},{c})");
        }

        let n2 = tree.node_by_id(NodeId(2)).unwrap();
        assert_eq!(table_accessible_at(n2, 0, 0), Some(NodeId(50)));
        assert_eq!(table_accessible_at(n2, 5, 5), Some(NodeId(51)));
        assert_eq!(table_accessible_at(n2, 99, 99), Some(NodeId(51)));
    }

    #[test]
    fn live_selection_and_delta_overlay_bypass() {
        struct Spy {
            seen: Option<(Option<NodeId>, Option<NodeId>)>,
        }
        impl BridgeChangeHandler for Spy {
            fn node_added(&mut self, _: &NodeRef<'_>) {}
            fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>, _: ChangeFlags) {
                if old.id() == NodeId(10) {
                    let old_c = table_accessible_at(old.tree.node_by_id(NodeId(1)).unwrap(), 0, 0);
                    let new_c = table_accessible_at(new.tree.node_by_id(NodeId(1)).unwrap(), 0, 0);
                    self.seen = Some((old_c, new_c));
                }
            }
            fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
            fn node_removed(&mut self, _: &NodeRef<'_>) {}
        }
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut table = Node::new(Role::Table);
        table.set_children(vec![NodeId(10)]);
        let mut row = Node::new(Role::Row);
        row.set_selected(false);
        row.set_children(vec![NodeId(11)]);
        let mut cell = Node::new(Role::Cell);
        cell.set_selected(false);
        let mut tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(10), row),
            (NodeId(11), cell),
        ]);
        let t = tree.node_by_id(NodeId(1)).unwrap();
        assert!(!table_is_selected(t, &tree, 0, 0));
        assert!(table_selected_rows(t, &tree).is_empty());

        let mut row_sel = Node::new(Role::Row);
        row_sel.set_selected(true);
        row_sel.set_children(vec![NodeId(11)]);
        let mut cell_sel = Node::new(Role::Cell);
        cell_sel.set_selected(true);
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Auto,
            NodeId(0),
            |tx| {
                tx.upsert(NodeId(10), row_sel, 0, 0, false);
                tx.upsert(NodeId(11), cell_sel, 0, 0, false);
            },
            &mut NoopChangeHandler,
        );
        let t = tree.node_by_id(NodeId(1)).unwrap();
        assert!(table_is_selected(t, &tree, 0, 0));
        assert_eq!(table_selected_rows(t, &tree), vec![0]);

        let mut row_hidden = Node::new(Role::Row);
        row_hidden.set_hidden();
        row_hidden.set_children(vec![NodeId(11)]);
        let mut spy = Spy { seen: None };
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Auto,
            NodeId(0),
            |tx| {
                tx.upsert(NodeId(10), row_hidden, 0, 0, false);
            },
            &mut spy,
        );
        assert_eq!(spy.seen, Some((Some(NodeId(11)), None)));
    }

    #[test]
    fn non_monotonic_explicit_row_indices_keep_active_row_spans() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut table = Node::new(Role::Table);
        table.set_children(vec![NodeId(10), NodeId(20), NodeId(30)]);
        let mut r0 = Node::new(Role::Row);
        r0.set_row_index(0);
        r0.set_children(vec![NodeId(11)]);
        let mut span = Node::new(Role::Cell);
        span.set_row_span(2);
        let mut r2 = Node::new(Role::Row);
        r2.set_row_index(2);
        r2.set_children(vec![NodeId(21)]);
        let mut r1 = Node::new(Role::Row);
        r1.set_row_index(1);
        r1.set_children(vec![NodeId(31)]);
        let tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(10), r0),
            (NodeId(11), span),
            (NodeId(20), r2),
            (NodeId(21), Node::new(Role::Cell)),
            (NodeId(30), r1),
            (NodeId(31), Node::new(Role::Cell)),
        ]);
        let t = tree.node_by_id(NodeId(1)).unwrap();
        assert_eq!(table_accessible_at(t, 0, 0), Some(NodeId(11)));
        assert_eq!(table_accessible_at(t, 1, 0), Some(NodeId(11)));
        assert_eq!(table_accessible_at(t, 2, 0), Some(NodeId(21)));
        assert_eq!(table_accessible_at(t, 1, 1), Some(NodeId(31)));
    }
}
