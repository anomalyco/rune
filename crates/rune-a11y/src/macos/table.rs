//! macOS table, grid, and outline row helpers (`AXRowIndexRange`, `AXColumnIndexRange`,
//! `AXIndex`, `AXDisclosureLevel`, `AXDisclosing`, `AXDisclosedRows`, `AXDisclosedByRow`,
//! `AXVisibleRows`, and header relations).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::fx::FxHashMap;
use rune_objc::{NSInteger, NSRange};

use crate::{Action, NodeId, NodeRef, Rect, Role, common_filter as filter};

use super::roles::NodeWrapper;

const MAX_CACHED_ITEMS: usize = 1 << 18;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    rev: u64,
    focus: NodeId,
    host_focused: bool,
    container: NodeId,
}

struct RowIndex {
    rows: Vec<NodeId>,
    row_pos: FxHashMap<NodeId, u32>,
}

#[derive(Clone, Copy)]
struct CachedCell {
    id: NodeId,
    role: Role,
    row: (usize, usize),
    col: (usize, usize),
}

struct CellIndex {
    cells: Vec<CachedCell>,
    by_id: FxHashMap<NodeId, u32>,
    col_headers: Vec<u32>,
    row_headers: Vec<u32>,
}

struct ContainerEntry {
    key: CacheKey,
    rows: RowIndex,
    cells: Option<CellIndex>,
}

struct TableCache {
    slots: [Option<ContainerEntry>; 2],
    next_victim: usize,
}

impl TableCache {
    const fn new() -> Self {
        Self {
            slots: [None, None],
            next_victim: 0,
        }
    }

    fn slot_of(&self, key: CacheKey) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|e| e.key == key))
    }

    fn clear(&mut self) {
        self.slots = [None, None];
        self.next_victim = 0;
    }
}

rune_core::tls::thread_local! {
    static TABLE_CACHE: RefCell<TableCache> = const { RefCell::new(TableCache::new()) };
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
rune_core::tls::thread_local! {
    static ROW_BUILDS: Cell<usize> = const { Cell::new(0) };
    static CELL_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn cache_key(node: &NodeRef<'_>) -> Option<CacheKey> {
    let (rev, focus, host_focused) = node.table_cache_key()?;
    Some(CacheKey {
        rev,
        focus,
        host_focused,
        container: node.id(),
    })
}

fn clear_table_cache() {
    TABLE_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.clear();
            }
        })
        .ok();
}

fn register_rest_hook_once() {
    let should_register = REST_REGISTERED
        .try_with(|flag| {
            if flag.get() {
                false
            } else {
                flag.set(true);
                true
            }
        })
        .unwrap_or(false);
    if should_register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_table_cache);
    }
}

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

fn collect_tree_rows(node: &NodeRef<'_>, out: &mut Vec<NodeId>) {
    let mut stack: Vec<NodeRef<'_>> = node.filtered_children(&filter).rev().collect();
    while let Some(child) = stack.pop() {
        match child.role() {
            Role::Tree => {}
            Role::TreeItem => {
                out.push(child.id());
                stack.extend(child.filtered_children(&filter).rev());
            }
            _ => stack.extend(child.filtered_children(&filter).rev()),
        }
    }
}

fn collect_table_rows(node: &NodeRef<'_>, out: &mut Vec<NodeId>) {
    let mut stack: Vec<NodeRef<'_>> = node.filtered_children(&filter).rev().collect();
    while let Some(child) = stack.pop() {
        match child.role() {
            Role::Row => out.push(child.id()),
            Role::Table | Role::Grid | Role::TreeGrid | Role::Tree => {}
            _ => stack.extend(child.filtered_children(&filter).rev()),
        }
    }
}

fn build_row_index(node: &NodeRef<'_>) -> RowIndex {
    #[cfg(test)]
    ROW_BUILDS.with(|c| c.set(c.get() + 1));
    let mut rows = Vec::new();
    match node.role() {
        Role::Tree => collect_tree_rows(node, &mut rows),
        Role::Table | Role::Grid | Role::TreeGrid => collect_table_rows(node, &mut rows),
        _ => rows.extend(node.items(filter).map(|item| item.id())),
    }
    let mut row_pos = FxHashMap::default();
    for (idx, &id) in rows.iter().enumerate() {
        let pos = u32::try_from(idx).expect("container row count exceeds u32::MAX");
        row_pos.entry(id).or_insert(pos);
    }
    RowIndex { rows, row_pos }
}

fn with_rows<R>(node: &NodeRef<'_>, f: impl FnOnce(&RowIndex) -> R) -> R {
    let Some(key) = cache_key(node) else {
        return f(&build_row_index(node));
    };
    let mut cb = Some(f);
    let hit = TABLE_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            let idx = cache.slot_of(key)?;
            cache.next_victim = 1 - idx;
            let entry = cache.slots[idx].as_ref()?;
            cb.take().map(|run| run(&entry.rows))
        })
        .ok()
        .flatten();
    if let Some(res) = hit {
        return res;
    }
    let built = build_row_index(node);
    let res = cb.expect("callback unused on cache miss")(&built);
    if built.rows.len() <= MAX_CACHED_ITEMS {
        register_rest_hook_once();
        TABLE_CACHE
            .try_with(|cell| {
                if let Ok(mut cache) = cell.try_borrow_mut() {
                    let victim = cache.slot_of(key).unwrap_or(cache.next_victim);
                    let prev_cells = cache.slots[victim]
                        .as_mut()
                        .filter(|e| e.key == key)
                        .and_then(|e| e.cells.take());
                    cache.slots[victim] = Some(ContainerEntry {
                        key,
                        rows: built,
                        cells: prev_cells,
                    });
                    cache.next_victim = 1 - victim;
                }
            })
            .ok();
    }
    res
}

pub(crate) fn container_rows<'a>(node: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    with_rows(node, |idx| {
        idx.rows
            .iter()
            .filter_map(|&id| node.tree.node_by_id(id))
            .collect()
    })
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
    let pos = with_rows(&container, |idx| idx.row_pos.get(&node.id()).copied())?;
    NSInteger::try_from(pos as usize).ok()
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
    Some(with_rows(&container, |idx| {
        let Some(&pos) = idx.row_pos.get(&node.id()) else {
            return Vec::new();
        };
        let mut disclosed = Vec::new();
        let mut min_child_level: Option<NSInteger> = None;
        for &row_id in &idx.rows[pos as usize + 1..] {
            let Some(row) = container.tree.node_by_id(row_id) else {
                continue;
            };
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
        disclosed
    }))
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
    with_rows(&container, |idx| {
        let &pos = idx.row_pos.get(&node.id())?;
        for &prev_id in idx.rows[..pos as usize].iter().rev() {
            let Some(prev) = container.tree.node_by_id(prev_id) else {
                continue;
            };
            let p_lvl = disclosure_level(&prev)?;
            if p_lvl < lvl {
                if is_disclosing_row(&prev) && prev.data().is_expanded() == Some(true) {
                    return Some(prev);
                }
                return None;
            }
        }
        None
    })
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

#[cfg(test)]
pub(crate) struct ResolvedTableCell<'a> {
    pub(crate) node: NodeRef<'a>,
    pub(crate) row: (usize, usize),
    pub(crate) col: (usize, usize),
}

fn row_has_explicit_index(node: &NodeRef<'_>) -> bool {
    if node.data().row_index().is_some() {
        return true;
    }
    node.filtered_children(&filter).any(|child| {
        if is_cell_role(child.role()) {
            child.data().row_index().is_some()
        } else {
            !is_table_role(child.role())
                && !is_row_role(child.role())
                && child.role() != Role::Tree
                && row_has_explicit_index(&child)
        }
    })
}

fn build_cell_index(table: &NodeRef<'_>, row_ids: &[NodeId]) -> CellIndex {
    #[cfg(test)]
    CELL_BUILDS.with(|c| c.set(c.get() + 1));
    let mut cells = Vec::new();
    let mut by_id = FxHashMap::default();
    let mut col_headers = Vec::new();
    let mut row_headers = Vec::new();
    let mut occupied: Vec<((usize, usize), (usize, usize))> = Vec::new();
    let mut allow_prune: Option<bool> = None;
    let mut row_cells = Vec::new();
    for (row_pos, &row_id) in row_ids.iter().enumerate() {
        let Some(row_node) = table.tree.node_by_id(row_id) else {
            continue;
        };
        let row_base = row_node.data().row_index().unwrap_or(row_pos);
        if !occupied.is_empty()
            && *allow_prune.get_or_insert_with(|| {
                !row_ids[row_pos..].iter().any(|&id| {
                    table
                        .tree
                        .node_by_id(id)
                        .is_some_and(|r| row_has_explicit_index(&r))
                })
            })
        {
            occupied.retain(|&(occ_r, _)| occ_r.0.saturating_add(occ_r.1 - 1) >= row_base);
        }
        row_cells.clear();
        collect_row_cells(&row_node, &mut row_cells);
        let mut next_col = 0usize;
        for cell in &row_cells {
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
            let idx = u32::try_from(cells.len()).expect("table cell count exceeds u32::MAX");
            let id = cell.id();
            let role = cell.role();
            by_id.entry(id).or_insert(idx);
            match role {
                Role::ColumnHeader => col_headers.push(idx),
                Role::RowHeader => row_headers.push(idx),
                _ => {}
            }
            cells.push(CachedCell { id, role, row, col });
        }
    }
    CellIndex {
        cells,
        by_id,
        col_headers,
        row_headers,
    }
}

fn with_cells<R>(table: &NodeRef<'_>, f: impl FnOnce(&CellIndex) -> R) -> R {
    let Some(key) = cache_key(table) else {
        let rows = build_row_index(table);
        return f(&build_cell_index(table, &rows.rows));
    };
    let mut cb = Some(f);
    let hit = TABLE_CACHE
        .try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            let idx = cache.slot_of(key)?;
            cache.next_victim = 1 - idx;
            let cells = cache.slots[idx].as_ref()?.cells.as_ref()?;
            cb.take().map(|run| run(cells))
        })
        .ok()
        .flatten();
    if let Some(res) = hit {
        return res;
    }
    let cached_rows = TABLE_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            let idx = cache.slot_of(key)?;
            Some(cache.slots[idx].as_ref()?.rows.rows.clone())
        })
        .ok()
        .flatten();
    let (fresh_rows, cells) = match cached_rows {
        Some(row_ids) => (None, build_cell_index(table, &row_ids)),
        None => {
            let rows = build_row_index(table);
            let cells = build_cell_index(table, &rows.rows);
            (Some(rows), cells)
        }
    };
    let res = cb.expect("callback unused on cache miss")(&cells);
    let rows_ok = fresh_rows
        .as_ref()
        .is_none_or(|r| r.rows.len() <= MAX_CACHED_ITEMS);
    if rows_ok && cells.cells.len() <= MAX_CACHED_ITEMS {
        register_rest_hook_once();
        TABLE_CACHE
            .try_with(|cell| {
                if let Ok(mut cache) = cell.try_borrow_mut() {
                    if let Some(idx) = cache.slot_of(key) {
                        if let Some(entry) = cache.slots[idx].as_mut() {
                            entry.cells = Some(cells);
                        }
                        cache.next_victim = 1 - idx;
                    } else if let Some(rows) = fresh_rows {
                        let victim = cache.next_victim;
                        cache.slots[victim] = Some(ContainerEntry {
                            key,
                            rows,
                            cells: Some(cells),
                        });
                        cache.next_victim = 1 - victim;
                    }
                }
            })
            .ok();
    }
    res
}

#[cfg(test)]
pub(crate) fn resolve_table_cells<'a>(table: &NodeRef<'a>) -> Vec<ResolvedTableCell<'a>> {
    with_cells(table, |idx| {
        idx.cells
            .iter()
            .filter_map(|c| {
                table.tree.node_by_id(c.id).map(|node| ResolvedTableCell {
                    node,
                    row: c.row,
                    col: c.col,
                })
            })
            .collect()
    })
}

pub(crate) fn supports_table_headers(node: &NodeRef<'_>) -> bool {
    is_table_role(node.role()) || (is_cell_role(node.role()) && enclosing_table(node).is_some())
}

pub(crate) fn table_headers_for_node<'a>(
    node: &NodeRef<'a>,
    header_role: Role,
) -> Option<Vec<NodeRef<'a>>> {
    if is_table_role(node.role()) {
        return Some(with_cells(node, |idx| match header_role {
            Role::ColumnHeader => idx
                .col_headers
                .iter()
                .filter_map(|&i| node.tree.node_by_id(idx.cells[i as usize].id))
                .collect(),
            Role::RowHeader => idx
                .row_headers
                .iter()
                .filter_map(|&i| node.tree.node_by_id(idx.cells[i as usize].id))
                .collect(),
            _ => idx
                .cells
                .iter()
                .filter(|c| c.role == header_role)
                .filter_map(|c| node.tree.node_by_id(c.id))
                .collect(),
        }));
    }
    if !is_cell_role(node.role()) {
        return None;
    }
    let table = enclosing_table(node)?;
    let target_role = node.role();
    let target_id = node.id();
    Some(with_cells(&table, |idx| {
        let Some(&target_idx) = idx.by_id.get(&target_id) else {
            return Vec::new();
        };
        let target = idx.cells[target_idx as usize];
        let headers = match header_role {
            Role::ColumnHeader => idx.col_headers.as_slice(),
            Role::RowHeader => idx.row_headers.as_slice(),
            _ => return Vec::new(),
        };
        headers
            .iter()
            .filter_map(|&i| {
                let c = idx.cells[i as usize];
                if c.id == target_id {
                    return None;
                }
                let matches = match header_role {
                    Role::ColumnHeader => {
                        ranges_overlap(c.col, target.col)
                            && (target_role != Role::ColumnHeader || c.row.0 < target.row.0)
                    }
                    Role::RowHeader => {
                        ranges_overlap(c.row, target.row)
                            && (target_role != Role::RowHeader || c.col.0 < target.col.0)
                    }
                    _ => false,
                };
                if matches {
                    table.tree.node_by_id(c.id)
                } else {
                    None
                }
            })
            .collect()
    }))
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
                if !rows.is_empty()
                    && rows
                        .iter()
                        .all(|&id| child.tree.node_by_id(id).is_some_and(|r| row_has_column_header(&r)))
                {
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
    find_header_row_group(node).or_else(|| {
        with_rows(node, |idx| {
            idx.rows
                .iter()
                .filter_map(|&id| node.tree.node_by_id(id))
                .find(row_has_column_header)
        })
    })
}

#[cfg(test)]
mod tests {
    use crate::{
        A11yTree, BridgeChangeHandler, ChangeFlags, DetachMode, Node, NoopChangeHandler, TreeId,
        TreeInfo, TreeUpdate, UpdateKind,
    };

    use super::*;

    fn row_builds() -> usize {
        ROW_BUILDS.with(Cell::get)
    }

    fn cell_builds() -> usize {
        CELL_BUILDS.with(Cell::get)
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
        let mut t1 = Node::new(Role::Table);
        t1.set_children(vec![NodeId(10), NodeId(20)]);
        let mut r0 = Node::new(Role::Row);
        r0.set_children(vec![NodeId(11)]);
        let mut r1 = Node::new(Role::Row);
        r1.set_children(vec![NodeId(21)]);
        let mut t2 = Node::new(Role::Table);
        t2.set_children(vec![NodeId(40)]);
        let mut t3 = Node::new(Role::Table);
        t3.set_children(vec![NodeId(50)]);
        let mut tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), t1),
            (NodeId(10), r0),
            (NodeId(11), Node::new(Role::ColumnHeader)),
            (NodeId(20), r1),
            (NodeId(21), Node::new(Role::Cell)),
            (NodeId(2), t2),
            (NodeId(40), Node::new(Role::Row)),
            (NodeId(3), t3),
            (NodeId(50), Node::new(Role::Row)),
        ]);

        let rb = row_builds();
        let cb = cell_builds();
        assert_eq!(row_index(&tree.node_by_id(NodeId(10)).unwrap()), Some(0));
        assert_eq!(row_index(&tree.node_by_id(NodeId(20)).unwrap()), Some(1));
        assert_eq!(row_builds(), rb + 1);

        let hdrs = table_headers_for_node(&tree.node_by_id(NodeId(21)).unwrap(), Role::ColumnHeader)
            .unwrap();
        assert_eq!(hdrs.iter().map(NodeRef::id).collect::<Vec<_>>(), vec![NodeId(11)]);
        assert_eq!(row_builds(), rb + 1);
        assert_eq!(cell_builds(), cb + 1);
        assert_eq!(resolve_table_cells(&tree.node_by_id(NodeId(1)).unwrap()).len(), 2);
        assert_eq!(cell_builds(), cb + 1);

        // 2-slot LRU: access T2, touch T1 (MRU), access T3 (evicts T2).
        assert_eq!(container_rows(&tree.node_by_id(NodeId(2)).unwrap()).len(), 1);
        assert_eq!(row_index(&tree.node_by_id(NodeId(10)).unwrap()), Some(0));
        assert_eq!(container_rows(&tree.node_by_id(NodeId(3)).unwrap()).len(), 1);
        assert_eq!(row_builds(), rb + 3);
        assert_eq!(row_index(&tree.node_by_id(NodeId(10)).unwrap()), Some(0));
        assert_eq!(row_builds(), rb + 3);
        assert_eq!(container_rows(&tree.node_by_id(NodeId(2)).unwrap()).len(), 1);
        assert_eq!(row_builds(), rb + 4);

        // Transaction bumps structural_rev; set_host_focused changes cache key.
        let mut t1_new = Node::new(Role::Table);
        t1_new.set_children(vec![NodeId(10), NodeId(20), NodeId(30)]);
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Auto,
            NodeId(0),
            |tx| {
                tx.upsert(NodeId(1), t1_new, 0, 0, false);
                tx.upsert(NodeId(30), Node::new(Role::Row), 0, 0, false);
            },
            &mut NoopChangeHandler,
        );
        assert_eq!(row_index(&tree.node_by_id(NodeId(30)).unwrap()), Some(2));
        assert_eq!(row_builds(), rb + 5);

        tree.set_host_focused(false);
        assert_eq!(row_index(&tree.node_by_id(NodeId(10)).unwrap()), Some(0));
        assert_eq!(row_builds(), rb + 6);

        clear_table_cache();
        assert_eq!(row_index(&tree.node_by_id(NodeId(10)).unwrap()), Some(0));
        assert_eq!(row_builds(), rb + 7);
    }

    #[test]
    fn occupied_pruning_matches_multi_row_and_col_spans() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut table = Node::new(Role::Table);
        table.set_children(vec![NodeId(10), NodeId(20), NodeId(30), NodeId(40)]);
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
        let tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), table),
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
        ]);
        let got: Vec<(u64, (usize, usize), (usize, usize))> =
            resolve_table_cells(&tree.node_by_id(NodeId(1)).unwrap())
                .into_iter()
                .map(|c| (c.node.id().0, c.row, c.col))
                .collect();
        assert_eq!(
            got,
            vec![
                (11, (0, 2), (0, 2)),
                (12, (0, 1), (2, 1)),
                (13, (0, 3), (3, 1)),
                (21, (1, 1), (2, 1)),
                (31, (2, 1), (0, 1)),
                (32, (2, 1), (1, 1)),
                (33, (2, 1), (2, 1)),
                (41, (3, 1), (0, 1)),
                (42, (3, 1), (1, 1)),
                (43, (3, 1), (2, 1)),
                (44, (3, 1), (3, 1)),
            ]
        );
    }

    #[test]
    fn delta_view_bypasses_cache_and_visibility_stays_live() {
        struct Spy {
            seen: Option<(usize, usize)>,
        }
        impl BridgeChangeHandler for Spy {
            fn node_added(&mut self, _: &NodeRef<'_>) {}
            fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>, _: ChangeFlags) {
                if old.id() == NodeId(20) {
                    let old_n = container_rows(&old.tree.node_by_id(NodeId(1)).unwrap()).len();
                    let new_n = container_rows(&new.tree.node_by_id(NodeId(1)).unwrap()).len();
                    self.seen = Some((old_n, new_n));
                }
            }
            fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
            fn node_removed(&mut self, _: &NodeRef<'_>) {}
        }
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut table = Node::new(Role::Table);
        table.set_children(vec![NodeId(10), NodeId(20)]);
        let mut r0 = Node::new(Role::Row);
        r0.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
        r0.set_selected(false);
        let mut tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(10), r0),
            (NodeId(20), Node::new(Role::Row)),
        ]);
        assert_eq!(container_rows(&tree.node_by_id(NodeId(1)).unwrap()).len(), 2);

        let mut r0_sel = Node::new(Role::Row);
        r0_sel.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
        r0_sel.set_selected(true);
        let mut r1_hidden = Node::new(Role::Row);
        r1_hidden.set_hidden();
        let mut spy = Spy { seen: None };
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Auto,
            NodeId(0),
            |tx| {
                tx.upsert(NodeId(10), r0_sel, 0, 0, false);
                tx.upsert(NodeId(20), r1_hidden, 0, 0, false);
            },
            &mut spy,
        );
        assert_eq!(spy.seen, Some((2, 1)));
        let rows = container_rows(&tree.node_by_id(NodeId(1)).unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].is_selected(), Some(true));
        assert!(is_row_visible(&rows[0], Some(Rect::new(0.0, 0.0, 50.0, 50.0))));
        assert!(!is_row_visible(&rows[0], Some(Rect::new(0.0, 50.0, 50.0, 100.0))));
        assert!(!is_row_visible(&tree.node_by_id(NodeId(20)).unwrap(), None));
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
        let got: Vec<(u64, (usize, usize), (usize, usize))> =
            resolve_table_cells(&tree.node_by_id(NodeId(1)).unwrap())
                .into_iter()
                .map(|c| (c.node.id().0, c.row, c.col))
                .collect();
        assert_eq!(
            got,
            vec![
                (11, (0, 2), (0, 1)),
                (21, (2, 1), (0, 1)),
                (31, (1, 1), (1, 1)),
            ]
        );
    }
}