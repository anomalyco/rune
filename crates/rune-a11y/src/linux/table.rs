//! Scoped AT-SPI2 `TableCell` position, span, enclosing table, and column/row header resolution
//! (does not cross nested tables).

use core::ops::Range;

use crate::filter::{FilterResult, common_filter as filter};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::{A11yTree, NodeRef};

use super::wrapper::NodeWrapper;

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
    is_selected: Option<bool>,
}

struct TableScan {
    next_row_index: usize,
    row_spans: Vec<(Range<usize>, Range<usize>)>,
    rows: Vec<(usize, NodeId)>,
    cells: Vec<TableCellInfo>,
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
    row_idx: usize,
    col_cursor: &mut usize,
    scan: &mut TableScan,
) {
    for child in node.filtered_children(&filter) {
        let role = child.role();
        if is_table_role(role) {
            continue;
        }
        if role == Role::Row {
            let nested_row = child.data().row_index().unwrap_or(scan.next_row_index);
            scan.next_row_index = nested_row.saturating_add(1);
            scan.rows.push((nested_row, child.id()));
            let mut nested_col = 0;
            scan_table_row(child, nested_row, &mut nested_col, scan);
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
                is_selected: child.is_selected(),
            });
        } else {
            scan_table_row(child, row_idx, col_cursor, scan);
        }
    }
}

fn scan_table_descendants(node: NodeRef<'_>, scan: &mut TableScan) {
    for child in node.filtered_children(&filter) {
        let role = child.role();
        if is_table_role(role) {
            continue;
        }
        if role == Role::Row {
            let row_idx = child.data().row_index().unwrap_or(scan.next_row_index);
            scan.next_row_index = row_idx.saturating_add(1);
            scan.rows.push((row_idx, child.id()));
            let mut col_cursor = 0;
            scan_table_row(child, row_idx, &mut col_cursor, scan);
        } else if is_table_cell_role(role) {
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
                is_selected: child.is_selected(),
            });
        } else {
            scan_table_descendants(child, scan);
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
    let scan = scan_table(table);
    let target_id = node.id();
    let Some(target) = scan.cells.iter().find(|cell| cell.id == target_id) else {
        return Vec::new();
    };
    let (header_role, target_primary, target_secondary) = match axis {
        TableHeaderAxis::Column => (Role::ColumnHeader, &target.col_range, &target.row_range),
        TableHeaderAxis::Row => (Role::RowHeader, &target.row_range, &target.col_range),
    };
    let Some(target_primary) = target_primary.as_ref() else {
        return Vec::new();
    };
    let target_is_same_header = target.role == header_role;
    scan.cells
        .iter()
        .filter(|cell| {
            if cell.id == target_id || cell.role != header_role {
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
}

fn to_i32_nonneg(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn to_i32_index(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(-1)
}

fn scan_table(table: NodeRef<'_>) -> TableScan {
    let mut scan = TableScan {
        next_row_index: 0,
        row_spans: Vec::new(),
        rows: Vec::new(),
        cells: Vec::new(),
    };
    scan_table_descendants(table, &mut scan);
    scan
}

fn cell_at(scan: &TableScan, row: usize, col: usize) -> Option<(usize, &TableCellInfo)> {
    scan.cells.iter().enumerate().find(|(_, cell)| {
        cell.row_range.as_ref().is_some_and(|r| r.contains(&row))
            && cell.col_range.as_ref().is_some_and(|c| c.contains(&col))
    })
}

fn range_extent(range: &Range<usize>) -> i32 {
    to_i32_nonneg(range.end.saturating_sub(range.start).max(1))
}

fn row_node_selected(tree: &A11yTree, scan: &TableScan, row: usize) -> bool {
    scan.rows
        .iter()
        .find(|&&(r, _)| r == row)
        .and_then(|&(_, id)| tree.node_by_id(id))
        .is_some_and(|n| n.is_selected() == Some(true))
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
    let scan = scan_table(table);
    let max_cell_row = scan
        .cells
        .iter()
        .filter_map(|c| c.row_range.as_ref().map(|r| r.end))
        .max()
        .unwrap_or(0);
    let max_row_node = scan
        .rows
        .iter()
        .map(|&(r, _)| r.saturating_add(1))
        .max()
        .unwrap_or(0);
    let max_col = scan
        .cells
        .iter()
        .filter_map(|c| c.col_range.as_ref().map(|r| r.end))
        .max()
        .unwrap_or(0);
    let rows = table.data().row_count().unwrap_or_else(|| max_cell_row.max(max_row_node));
    let cols = table.data().column_count().unwrap_or(max_col);
    (to_i32_nonneg(rows), to_i32_nonneg(cols))
}

pub(crate) fn table_caption(table: NodeRef<'_>, tree: &A11yTree) -> Option<NodeId> {
    table
        .data()
        .labelled_by()
        .iter()
        .copied()
        .find(|&id| tree.node_by_id(id).is_some_and(|n| filter(&n) == FilterResult::Include))
}

pub(crate) fn table_accessible_at(table: NodeRef<'_>, row: i32, col: i32) -> Option<NodeId> {
    let (r, c) = (usize::try_from(row).ok()?, usize::try_from(col).ok()?);
    let scan = scan_table(table);
    cell_at(&scan, r, c).map(|(_, cell)| cell.id)
}

pub(crate) fn table_index_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
        return -1;
    };
    let scan = scan_table(table);
    cell_at(&scan, r, c).map_or(-1, |(idx, _)| to_i32_index(idx))
}

pub(crate) fn table_row_at_index(table: NodeRef<'_>, index: i32) -> i32 {
    let Ok(idx) = usize::try_from(index) else {
        return -1;
    };
    let scan = scan_table(table);
    scan.cells
        .get(idx)
        .and_then(|c| c.row_range.as_ref())
        .map_or(-1, |r| to_i32_index(r.start))
}

pub(crate) fn table_column_at_index(table: NodeRef<'_>, index: i32) -> i32 {
    let Ok(idx) = usize::try_from(index) else {
        return -1;
    };
    let scan = scan_table(table);
    scan.cells
        .get(idx)
        .and_then(|c| c.col_range.as_ref())
        .map_or(-1, |c| to_i32_index(c.start))
}

pub(crate) fn table_row_extent_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
        return 0;
    };
    let scan = scan_table(table);
    cell_at(&scan, r, c)
        .and_then(|(_, cell)| cell.row_range.as_ref())
        .map_or(0, range_extent)
}

pub(crate) fn table_column_extent_at(table: NodeRef<'_>, row: i32, col: i32) -> i32 {
    let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
        return 0;
    };
    let scan = scan_table(table);
    cell_at(&scan, r, c)
        .and_then(|(_, cell)| cell.col_range.as_ref())
        .map_or(0, range_extent)
}

pub(crate) fn table_row_header(table: NodeRef<'_>, row: i32) -> Option<NodeId> {
    let r = usize::try_from(row).ok()?;
    let scan = scan_table(table);
    scan.cells
        .iter()
        .find(|c| c.role == Role::RowHeader && c.row_range.as_ref().is_some_and(|rr| rr.contains(&r)))
        .map(|c| c.id)
}

pub(crate) fn table_column_header(table: NodeRef<'_>, col: i32) -> Option<NodeId> {
    let c = usize::try_from(col).ok()?;
    let scan = scan_table(table);
    scan.cells
        .iter()
        .find(|cell| {
            cell.role == Role::ColumnHeader
                && cell.col_range.as_ref().is_some_and(|cr| cr.contains(&c))
        })
        .map(|cell| cell.id)
}

pub(crate) fn table_row_description(table: NodeRef<'_>, tree: &A11yTree, row: i32) -> String {
    let Ok(r) = usize::try_from(row) else {
        return String::new();
    };
    let scan = scan_table(table);
    if let Some(desc) = scan
        .rows
        .iter()
        .find(|&&(idx, _)| idx == r)
        .and_then(|&(_, id)| tree.node_by_id(id))
        .and_then(|n| n.description())
        .filter(|s| !s.is_empty())
    {
        return desc;
    }
    let hdr = scan
        .cells
        .iter()
        .find(|c| c.role == Role::RowHeader && c.row_range.as_ref().is_some_and(|rr| rr.contains(&r)))
        .map(|c| c.id);
    header_node_description(tree, hdr)
}

pub(crate) fn table_column_description(table: NodeRef<'_>, tree: &A11yTree, col: i32) -> String {
    header_node_description(tree, table_column_header(table, col))
}

pub(crate) fn table_row_node(table: NodeRef<'_>, row: i32) -> Option<NodeId> {
    let r = usize::try_from(row).ok()?;
    let scan = scan_table(table);
    scan.rows.iter().find(|&&(idx, _)| idx == r).map(|&(_, id)| id)
}

pub(crate) fn table_selected_rows(table: NodeRef<'_>, tree: &A11yTree) -> Vec<i32> {
    let scan = scan_table(table);
    let mut out: Vec<i32> = scan
        .rows
        .iter()
        .filter_map(|&(idx, id)| {
            let selected = tree.node_by_id(id).is_some_and(|n| n.is_selected() == Some(true));
            if selected { i32::try_from(idx).ok() } else { None }
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

pub(crate) fn table_is_row_selected(table: NodeRef<'_>, tree: &A11yTree, row: i32) -> bool {
    let Ok(r) = usize::try_from(row) else {
        return false;
    };
    let scan = scan_table(table);
    row_node_selected(tree, &scan, r)
}

pub(crate) fn table_is_selected(table: NodeRef<'_>, tree: &A11yTree, row: i32, col: i32) -> bool {
    let (Ok(r), Ok(c)) = (usize::try_from(row), usize::try_from(col)) else {
        return false;
    };
    let scan = scan_table(table);
    let Some((_, cell)) = cell_at(&scan, r, c) else {
        return false;
    };
    cell.is_selected.unwrap_or_else(|| row_node_selected(tree, &scan, r))
}

pub(crate) fn table_row_column_extents_at_index(
    table: NodeRef<'_>,
    tree: &A11yTree,
    index: i32,
) -> (bool, i32, i32, i32, i32, bool) {
    let Ok(idx) = usize::try_from(index) else {
        return (false, -1, -1, 0, 0, false);
    };
    let scan = scan_table(table);
    let Some(cell) = scan.cells.get(idx) else {
        return (false, -1, -1, 0, 0, false);
    };
    let (Some(rr), Some(cr)) = (&cell.row_range, &cell.col_range) else {
        return (false, -1, -1, 0, 0, false);
    };
    let selected = cell.is_selected.unwrap_or_else(|| row_node_selected(tree, &scan, rr.start));
    (
        true,
        to_i32_index(rr.start),
        to_i32_index(cr.start),
        range_extent(rr),
        range_extent(cr),
        selected,
    )
}