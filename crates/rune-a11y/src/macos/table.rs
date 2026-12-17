//! macOS table, grid, and outline row helpers (`AXRowIndexRange`, `AXColumnIndexRange`,
//! `AXIndex`, `AXDisclosureLevel`, `AXDisclosing`, `AXDisclosedRows`, `AXDisclosedByRow`,
//! `AXVisibleRows`, and header relations).

#![forbid(unsafe_code)]

use rune_objc::{NSInteger, NSRange};

use crate::{Action, NodeRef, Rect, Role, common_filter as filter};

use super::roles::NodeWrapper;

pub(crate) fn is_cell_role(role: Role) -> bool {
    matches!(
        role,
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

pub(crate) fn cell_range(node: &NodeRef<'_>, row: bool) -> Option<NSRange> {
    if !is_cell_role(node.role()) {
        return None;
    }
    let d = node.data();
    let (index, span) = if row {
        let index = d.row_index().or_else(|| {
            node.filtered_parent(&filter)
                .filter(|p| p.role() == Role::Row)
                .and_then(|p| p.data().row_index())
        });
        (index, d.row_span())
    } else {
        (d.column_index(), d.column_span())
    };
    index.map(|i| NSRange::new(i, span.unwrap_or(1).max(1)))
}

pub(crate) fn is_row_role(role: Role) -> bool {
    matches!(role, Role::Row | Role::TreeItem)
}

pub(crate) fn is_table_role(role: Role) -> bool {
    matches!(role, Role::Table | Role::Grid | Role::TreeGrid)
}

pub(crate) fn supports_rows(node: &NodeRef<'_>) -> bool {
    NodeWrapper(node).is_container_with_selectable_children() || is_table_role(node.role())
}

pub(crate) fn is_visible_rows_container(node: &NodeRef<'_>) -> bool {
    matches!(
        node.role(),
        Role::Tree | Role::Table | Role::Grid | Role::TreeGrid | Role::ListBox
    )
}

fn collect_tree_rows<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::Tree => {}
            Role::TreeItem => {
                out.push(child);
                collect_tree_rows(&child, out);
            }
            _ => collect_tree_rows(&child, out),
        }
    }
}

fn collect_table_rows<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::Row => out.push(child),
            Role::Table | Role::Grid | Role::TreeGrid | Role::Tree => {}
            _ => collect_table_rows(&child, out),
        }
    }
}

pub(crate) fn container_rows<'a>(node: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    let mut rows = Vec::new();
    match node.role() {
        Role::Tree => collect_tree_rows(node, &mut rows),
        Role::Table | Role::Grid | Role::TreeGrid => collect_table_rows(node, &mut rows),
        _ => rows.extend(node.items(filter)),
    }
    rows
}

fn row_container<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.filtered_parent(&filter);
    while let Some(parent) = cur {
        match (node.role(), parent.role()) {
            (Role::TreeItem, Role::Tree) => return Some(parent),
            (Role::TreeItem, Role::Table | Role::Grid | Role::TreeGrid) => return None,
            (Role::Row, Role::Table | Role::Grid | Role::TreeGrid) => return Some(parent),
            (Role::Row, Role::Tree) => return None,
            _ => cur = parent.filtered_parent(&filter),
        }
    }
    None
}

pub(crate) fn row_index(node: &NodeRef<'_>) -> Option<NSInteger> {
    if !is_row_role(node.role()) {
        return None;
    }
    if let Some(index) = node.data().row_index() {
        return NSInteger::try_from(index).ok();
    }
    let container = row_container(node)?;
    let pos = container_rows(&container)
        .into_iter()
        .position(|row| row.id() == node.id())?;
    NSInteger::try_from(pos).ok()
}

pub(crate) fn disclosure_level(node: &NodeRef<'_>) -> Option<NSInteger> {
    match node.role() {
        Role::TreeItem => {
            let level = node.level().unwrap_or_else(|| {
                let mut depth = 0usize;
                let mut cur = node.filtered_parent(&filter);
                while let Some(parent) = cur {
                    match parent.role() {
                        Role::TreeItem => depth += 1,
                        Role::Tree => break,
                        _ => {}
                    }
                    cur = parent.filtered_parent(&filter);
                }
                depth
            });
            NSInteger::try_from(level).ok()
        }
        Role::Row => node.level().and_then(|l| NSInteger::try_from(l).ok()),
        _ => None,
    }
}

pub(crate) fn is_disclosing_row(node: &NodeRef<'_>) -> bool {
    is_row_role(node.role()) && node.data().is_expanded().is_some()
}

pub(crate) fn supports_disclosing_action(node: &NodeRef<'_>) -> bool {
    is_disclosing_row(node)
        && (node.supports_action(Action::Expand, &filter)
            || node.supports_action(Action::Collapse, &filter))
}

pub(crate) fn is_expandable_control(node: &NodeRef<'_>) -> bool {
    !is_row_role(node.role()) && node.data().is_expanded().is_some()
}

pub(crate) fn disclosed_rows<'a>(node: &NodeRef<'a>) -> Option<Vec<NodeRef<'a>>> {
    if !is_disclosing_row(node) {
        return None;
    }
    if node.data().is_expanded() != Some(true) {
        return Some(Vec::new());
    }
    let (Some(container), Some(lvl)) = (row_container(node), disclosure_level(node)) else {
        return Some(Vec::new());
    };
    let rows = container_rows(&container);
    let Some(pos) = rows.iter().position(|row| row.id() == node.id()) else {
        return Some(Vec::new());
    };
    let mut disclosed = Vec::new();
    let mut min_child_level: Option<NSInteger> = None;
    for row in rows.into_iter().skip(pos + 1) {
        let Some(r_lvl) = disclosure_level(&row) else {
            break;
        };
        if r_lvl <= lvl {
            break;
        }
        if min_child_level.is_none_or(|min_lvl| r_lvl <= min_lvl) {
            min_child_level = Some(r_lvl);
            disclosed.push(row);
        }
    }
    Some(disclosed)
}

pub(crate) fn disclosed_by_row<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    if !is_row_role(node.role()) {
        return None;
    }
    let lvl = disclosure_level(node)?;
    if lvl <= 0 {
        return None;
    }
    let container = row_container(node)?;
    let mut rows = container_rows(&container);
    let pos = rows.iter().position(|row| row.id() == node.id())?;
    rows.truncate(pos);
    for prev in rows.into_iter().rev() {
        let p_lvl = disclosure_level(&prev)?;
        if p_lvl < lvl {
            let expanded = is_disclosing_row(&prev) && prev.data().is_expanded() == Some(true);
            return expanded.then_some(prev);
        }
    }
    None
}

pub(crate) fn effective_clip_rect(node: &NodeRef<'_>) -> Option<Rect> {
    let mut clip: Option<Rect> = None;
    let mut cur = Some(*node);
    while let Some(ancestor) = cur {
        if ancestor.clips_children()
            && let Some(bbox) = ancestor.bounding_box()
        {
            clip = Some(match clip {
                Some(existing) => existing.intersect(bbox),
                None => bbox,
            });
        }
        cur = ancestor.parent();
    }
    clip
}

pub(crate) fn is_row_visible(row: &NodeRef<'_>, clip: Option<Rect>) -> bool {
    if row.is_hidden() {
        return false;
    }
    match (clip, row.bounding_box()) {
        (Some(clip), Some(bbox)) => !bbox.intersect(clip).is_empty(),
        _ => true,
    }
}

fn ranges_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.1 > 0
        && b.1 > 0
        && a.0 <= b.0.saturating_add(b.1 - 1)
        && b.0 <= a.0.saturating_add(a.1 - 1)
}

fn enclosing_table<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.filtered_parent(&filter);
    while let Some(parent) = cur {
        if is_table_role(parent.role()) {
            return Some(parent);
        }
        if parent.role() == Role::Tree {
            return None;
        }
        cur = parent.filtered_parent(&filter);
    }
    None
}

fn collect_row_cells<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        if is_cell_role(child.role()) {
            out.push(child);
        } else if !is_table_role(child.role())
            && !is_row_role(child.role())
            && child.role() != Role::Tree
        {
            collect_row_cells(&child, out);
        }
    }
}

pub(crate) struct ResolvedTableCell<'a> {
    pub(crate) node: NodeRef<'a>,
    pub(crate) row: (usize, usize),
    pub(crate) col: (usize, usize),
}

pub(crate) fn resolve_table_cells<'a>(table: &NodeRef<'a>) -> Vec<ResolvedTableCell<'a>> {
    let mut resolved = Vec::new();
    let mut occupied: Vec<((usize, usize), (usize, usize))> = Vec::new();
    for (row_pos, row_node) in container_rows(table).into_iter().enumerate() {
        let row_base = row_node.data().row_index().unwrap_or(row_pos);
        let mut row_cells = Vec::new();
        collect_row_cells(&row_node, &mut row_cells);
        let mut next_col = 0usize;
        for cell in row_cells {
            let r_start = cell.data().row_index().unwrap_or(row_base);
            let r_span = cell.data().row_span().unwrap_or(1).max(1);
            let c_span = cell.data().column_span().unwrap_or(1).max(1);
            let c_start = match cell.data().column_index() {
                Some(c) => c,
                None => {
                    while occupied.iter().any(|&(occ_r, occ_c)| {
                        ranges_overlap((r_start, r_span), occ_r)
                            && ranges_overlap((next_col, c_span), occ_c)
                    }) {
                        let Some(next) = next_col.checked_add(1) else {
                            break;
                        };
                        next_col = next;
                    }
                    next_col
                }
            };
            next_col = c_start.saturating_add(c_span);
            let row = (r_start, r_span);
            let col = (c_start, c_span);
            if r_span > 1 {
                occupied.push((row, col));
            }
            resolved.push(ResolvedTableCell { node: cell, row, col });
        }
    }
    resolved
}

pub(crate) fn supports_table_headers(node: &NodeRef<'_>) -> bool {
    is_table_role(node.role()) || (is_cell_role(node.role()) && enclosing_table(node).is_some())
}

pub(crate) fn table_headers_for_node<'a>(
    node: &NodeRef<'a>,
    header_role: Role,
) -> Option<Vec<NodeRef<'a>>> {
    if is_table_role(node.role()) {
        return Some(
            resolve_table_cells(node)
                .into_iter()
                .filter(|c| c.node.role() == header_role)
                .map(|c| c.node)
                .collect(),
        );
    }
    if !is_cell_role(node.role()) {
        return None;
    }
    let table = enclosing_table(node)?;
    let cells = resolve_table_cells(&table);
    let Some(target) = cells.iter().find(|c| c.node.id() == node.id()) else {
        return Some(Vec::new());
    };
    let target_row = target.row;
    let target_col = target.col;
    let target_role = node.role();
    let target_id = node.id();
    Some(
        cells
            .into_iter()
            .filter(|c| {
                if c.node.role() != header_role || c.node.id() == target_id {
                    return false;
                }
                match header_role {
                    Role::ColumnHeader => {
                        ranges_overlap(c.col, target_col)
                            && (target_role != Role::ColumnHeader || c.row.0 < target_row.0)
                    }
                    Role::RowHeader => {
                        ranges_overlap(c.row, target_row)
                            && (target_role != Role::RowHeader || c.col.0 < target_col.0)
                    }
                    _ => false,
                }
            })
            .map(|c| c.node)
            .collect(),
    )
}

fn row_has_column_header(row: &NodeRef<'_>) -> bool {
    let mut cells = Vec::new();
    collect_row_cells(row, &mut cells);
    cells.iter().any(|cell| cell.role() == Role::ColumnHeader)
}

fn find_header_row_group<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::RowGroup => {
                let mut rows = Vec::new();
                collect_table_rows(&child, &mut rows);
                if !rows.is_empty() && rows.iter().all(row_has_column_header) {
                    return Some(child);
                }
            }
            Role::Row | Role::Table | Role::Grid | Role::TreeGrid | Role::Tree => {}
            _ => {
                if let Some(found) = find_header_row_group(&child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

pub(crate) fn table_header<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    if !is_table_role(node.role()) {
        return None;
    }
    find_header_row_group(node)
        .or_else(|| container_rows(node).into_iter().find(row_has_column_header))
}