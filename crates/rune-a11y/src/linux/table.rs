//! Scoped AT-SPI2 `TableCell` position, span, enclosing table, and column/row header resolution
//! (does not cross nested tables).

use core::ops::Range;

use crate::filter::common_filter as filter;
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::NodeRef;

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
    let mut scan = TableScan {
        next_row_index: 0,
        row_spans: Vec::new(),
        cells: Vec::new(),
    };
    scan_table_descendants(table, &mut scan);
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