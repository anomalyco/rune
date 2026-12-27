//! UIA `IGridProvider`, `IGridItemProvider`, `ITableProvider`, `ITableItemProvider`, and
//! `IScrollProvider` helpers and math.

#![allow(non_upper_case_globals)]

use std::sync::Arc;

use rune_core::com::{ComPtr, ComResult, IUnknown};
use rune_core::fx::FxHashMap;
use rune_win32::Win32::{System::Com::SAFEARRAY, UI::Accessibility::*};

use crate::{Action, NodeId, NodeRef, Role, ScrollUnit, common_filter as filter};

use super::context::Context;
use super::util::{invalid_arg, safe_array_from_com_slice};
use super::wrapper::NodeWrapper;

fn is_table_role(role: Role) -> bool {
    matches!(role, Role::Table | Role::Grid | Role::TreeGrid)
}

fn is_cell_role(role: Role) -> bool {
    matches!(
        role,
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

fn is_table_cell(node: &NodeRef<'_>) -> bool {
    is_cell_role(node.role()) && cell_row(node).is_some() && node.data().column_index().is_some()
}

/// A cell's row index, else its row's: ARIA's `aria-rowindex` on a row applies to its cells.
fn cell_row(node: &NodeRef<'_>) -> Option<usize> {
    node.data().row_index().or_else(|| {
        node.filtered_parent(&filter)
            .filter(|p| p.role() == Role::Row)
            .and_then(|p| p.data().row_index())
    })
}

fn is_table(node: &NodeRef<'_>) -> bool {
    is_table_role(node.role())
        && node.data().row_count().is_some()
        && node.data().column_count().is_some()
}

/// The table a cell belongs to: its nearest table, grid, or tree grid when that table carries
/// row and column counts (UIA Grid). A cell of a table without counts has no GridItem.
pub(crate) fn containing_grid<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut up = node.filtered_parent(&filter);
    while let Some(p) = up {
        if is_table_role(p.role()) {
            return is_table(&p).then_some(p);
        }
        up = p.filtered_parent(&filter);
    }
    None
}

/// The cell of `node`'s table covering `(row, column)` (0-based), not descending into nested
/// tables.
pub(crate) fn grid_item<'a>(node: &NodeRef<'a>, row: usize, column: usize) -> Option<NodeRef<'a>> {
    for child in node.filtered_children(&filter) {
        if is_table_cell(&child) {
            let d = child.data();
            let (r, c) = (cell_row(&child).unwrap_or(0), d.column_index().unwrap_or(0));
            let (h, w) = (
                d.row_span().unwrap_or(1).max(1),
                d.column_span().unwrap_or(1).max(1),
            );
            if (r..r.saturating_add(h)).contains(&row)
                && (c..c.saturating_add(w)).contains(&column)
            {
                return Some(child);
            }
        } else if !is_table_role(child.role())
            && let Some(found) = grid_item(&child, row, column)
        {
            return Some(found);
        }
    }
    None
}

pub(crate) fn ranges_overlap(
    a_start: usize,
    a_span: usize,
    b_start: usize,
    b_span: usize,
) -> bool {
    let a0 = a_start as u128;
    let a1 = a0 + a_span.max(1) as u128;
    let b0 = b_start as u128;
    let b1 = b0 + b_span.max(1) as u128;
    a0 < b1 && b0 < a1
}

/// Collects all headers of `header_role` belonging to `node`'s table in tree order, without
/// descending into nested tables or inside cells.
fn collect_table_headers<'a>(node: &NodeRef<'a>, header_role: Role, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        let role = child.role();
        if role == header_role {
            out.push(child);
        } else if !is_cell_role(role) && !is_table_role(role) {
            collect_table_headers(&child, header_role, out);
        }
    }
}

pub(crate) fn table_headers<'a>(node: &NodeRef<'a>, header_role: Role) -> Vec<NodeRef<'a>> {
    if !is_table(node) {
        return Vec::new();
    }
    let mut headers = Vec::new();
    collect_table_headers(node, header_role, &mut headers);
    headers
}

pub(crate) fn cell_column_headers<'a>(cell: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    if !is_table_cell(cell) {
        return Vec::new();
    }
    let Some(grid) = containing_grid(cell) else {
        return Vec::new();
    };
    let cell_data = cell.data();
    let Some(cell_col) = cell_data.column_index() else {
        return Vec::new();
    };
    let cell_col_span = cell_data.column_span().unwrap_or(1).max(1);
    let cell_r = cell_row(cell);
    let cell_id = cell.id();
    let is_col_header = cell.role() == Role::ColumnHeader;

    let mut headers = Vec::new();
    collect_table_headers(&grid, Role::ColumnHeader, &mut headers);
    headers.retain(|header| {
        if header.id() == cell_id {
            return false;
        }
        if is_col_header
            && cell_row(header)
                .zip(cell_r)
                .is_some_and(|(hr, cr)| hr >= cr)
        {
            return false;
        }
        let Some(hdr_col) = header.data().column_index() else {
            return false;
        };
        let hdr_col_span = header.data().column_span().unwrap_or(1).max(1);
        ranges_overlap(cell_col, cell_col_span, hdr_col, hdr_col_span)
    });
    headers
}

pub(crate) fn cell_row_headers<'a>(cell: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    if !is_table_cell(cell) {
        return Vec::new();
    }
    let Some(grid) = containing_grid(cell) else {
        return Vec::new();
    };
    let Some(cell_r) = cell_row(cell) else {
        return Vec::new();
    };
    let cell_row_span = cell.data().row_span().unwrap_or(1).max(1);
    let cell_col = cell.data().column_index();
    let cell_id = cell.id();
    let is_row_header = cell.role() == Role::RowHeader;

    let mut headers = Vec::new();
    collect_table_headers(&grid, Role::RowHeader, &mut headers);
    headers.retain(|header| {
        if header.id() == cell_id {
            return false;
        }
        if is_row_header
            && header
                .data()
                .column_index()
                .zip(cell_col)
                .is_some_and(|(hc, cc)| hc >= cc)
        {
            return false;
        }
        let Some(hdr_row) = cell_row(header) else {
            return false;
        };
        let hdr_row_span = header.data().row_span().unwrap_or(1).max(1);
        ranges_overlap(cell_r, cell_row_span, hdr_row, hdr_row_span)
    });
    headers
}

const MAX_EXPANDED_SPAN_AREA: usize = 64;
const MAX_CACHED_COORDS: usize = 1 << 18;

#[cfg(test)]
std::thread_local! {
    static INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TableCacheKey { rev: u64, focus: NodeId, host_focused: bool, table: NodeId }
#[derive(Clone, Copy)]
struct CellEntry { id: NodeId, ord: usize, row: (usize, usize), col: (usize, usize) }
#[derive(Clone, Copy)]
struct HeaderEntry { id: NodeId, primary: Option<usize>, span: usize, secondary: Option<usize> }

struct WindowsTableIndex {
    cell_count: usize, coords_capped: bool,
    by_coord: FxHashMap<(u32, u32), (usize, NodeId)>, wide_cells: Vec<CellEntry>,
    col_headers: Vec<HeaderEntry>, row_headers: Vec<HeaderEntry>,
}

/// Bounded 2-slot LRU cache of per-table grid and header indices owned by [`Context`].
pub(crate) struct WindowsTableCache {
    slots: [Option<(TableCacheKey, Arc<WindowsTableIndex>)>; 2],
    next_victim: usize,
}

impl WindowsTableCache {
    pub(crate) const fn new() -> Self { Self { slots: [None, None], next_victim: 0 } }
    fn slot_of(&self, key: TableCacheKey) -> Option<usize> {
        self.slots.iter().position(|slot| slot.as_ref().is_some_and(|(k, _)| *k == key))
    }
    fn get(&mut self, key: TableCacheKey) -> Option<Arc<WindowsTableIndex>> {
        let slot = self.slot_of(key)?;
        self.next_victim = 1 - slot;
        self.slots[slot].as_ref().map(|(_, index)| Arc::clone(index))
    }
    fn insert(&mut self, key: TableCacheKey, index: Arc<WindowsTableIndex>) -> Option<(TableCacheKey, Arc<WindowsTableIndex>)> {
        let victim = self.slot_of(key).unwrap_or(self.next_victim);
        self.next_victim = 1 - victim;
        self.slots[victim].replace((key, index))
    }
}

impl WindowsTableIndex {
    fn is_cacheable(&self, cap: usize) -> bool {
        !self.coords_capped && self.cell_count <= cap && self.col_headers.len().saturating_add(self.row_headers.len()) <= cap
    }
    fn grid_item(&self, row: usize, column: usize) -> Option<NodeId> {
        let mut best = u32::try_from(row).ok().zip(u32::try_from(column).ok()).and_then(|k| self.by_coord.get(&k).copied());
        for cell in &self.wide_cells {
            if best.is_some_and(|(ord, _)| cell.ord >= ord) { break; }
            if (cell.row.0..cell.row.1).contains(&row) && (cell.col.0..cell.col.1).contains(&column) {
                best = Some((cell.ord, cell.id));
                break;
            }
        }
        best.map(|(_, id)| id)
    }
    fn headers(&self, is_col: bool) -> &[HeaderEntry] { if is_col { &self.col_headers } else { &self.row_headers } }
}

fn matching_headers(headers: &[HeaderEntry], cell_id: NodeId, same_role: bool, range: (usize, usize), sec: usize) -> Vec<NodeId> {
    headers.iter().filter(|h| {
        h.id != cell_id
            && !(same_role && h.secondary.is_some_and(|hs| hs >= sec))
            && h.primary.is_some_and(|hp| ranges_overlap(range.0, range.1, hp, h.span))
    }).map(|h| h.id).collect()
}

fn record_cell_coords(index: &mut WindowsTableIndex, id: NodeId, rows: (usize, usize), cols: (usize, usize), max_coords: usize) {
    let ord = index.cell_count;
    index.cell_count = index.cell_count.saturating_add(1);
    let (r_len, c_len) = (rows.1.saturating_sub(rows.0), cols.1.saturating_sub(cols.0));
    if r_len == 0 || c_len == 0 { return; }
    let fits_u32 = u32::try_from(rows.1 - 1).is_ok() && u32::try_from(cols.1 - 1).is_ok();
    if fits_u32 && let Some(area) = r_len.checked_mul(c_len).filter(|&a| a <= MAX_EXPANDED_SPAN_AREA) {
        if !index.coords_capped && index.by_coord.len().saturating_add(area) <= max_coords {
            for r in rows.0..rows.1 {
                for c in cols.0..cols.1 { index.by_coord.entry((r as u32, c as u32)).or_insert((ord, id)); }
            }
            return;
        }
        index.coords_capped = true;
    }
    index.wide_cells.push(CellEntry { id, ord, row: rows, col: cols });
}

fn collect_index_nodes(node: &NodeRef<'_>, in_cell: bool, max_coords: usize, index: &mut WindowsTableIndex) {
    let mut stack: Vec<(NodeRef<'_>, bool)> = node.filtered_children(&filter).rev().map(|c| (c, in_cell)).collect();
    while let Some((child, in_cell)) = stack.pop() {
        let role = child.role();
        if !is_cell_role(role) {
            if !is_table_role(role) { stack.extend(child.filtered_children(&filter).rev().map(|c| (c, in_cell))); }
            continue;
        }
        let (d, row) = (child.data(), cell_row(&child));
        let (col, h, w) = (d.column_index(), d.row_span().unwrap_or(1).max(1), d.column_span().unwrap_or(1).max(1));
        if !in_cell && role == Role::ColumnHeader {
            index.col_headers.push(HeaderEntry { id: child.id(), primary: col, span: w, secondary: row });
        } else if !in_cell && role == Role::RowHeader {
            index.row_headers.push(HeaderEntry { id: child.id(), primary: row, span: h, secondary: col });
        }
        if let (Some(r), Some(c)) = (row, col) {
            record_cell_coords(index, child.id(), (r, r.saturating_add(h)), (c, c.saturating_add(w)), max_coords);
        } else {
            // `grid_item` descends through un-indexed cell roles; `collect_table_headers` stops (`in_cell`).
            stack.extend(child.filtered_children(&filter).rev().map(|c| (c, true)));
        }
    }
}

fn build_table_index(table: &NodeRef<'_>, max_coords: usize) -> WindowsTableIndex {
    #[cfg(test)]
    INDEX_BUILDS.with(|c| c.set(c.get() + 1));
    let mut index = WindowsTableIndex {
        cell_count: 0, coords_capped: false, by_coord: FxHashMap::default(),
        wide_cells: Vec::new(), col_headers: Vec::new(), row_headers: Vec::new(),
    };
    collect_index_nodes(table, false, max_coords, &mut index);
    index
}

fn cache_key(context: &Context, table: &NodeRef<'_>) -> Option<TableCacheKey> {
    if context.is_dormant() || context.is_awaiting_snapshot() { return None; }
    let (rev, focus, host_focused) = table.table_cache_key()?;
    Some(TableCacheKey { rev, focus, host_focused, table: table.id() })
}

fn with_table_index_capped<R>(
    context: &Context, table: &NodeRef<'_>, max_coords: usize,
    uncached: impl FnOnce() -> R, query: impl FnOnce(&WindowsTableIndex) -> R,
) -> R {
    let Some(key) = cache_key(context, table) else { return uncached(); };
    let hit = context.table_cache.lock().unwrap_or_else(|e| e.into_inner()).get(key);
    if let Some(index) = hit { return query(&index); }
    let built = build_table_index(table, max_coords);
    if !built.is_cacheable(max_coords) { return query(&built); }
    let index = Arc::new(built);
    if !context.is_dormant() && !context.is_awaiting_snapshot() {
        let evicted = context.table_cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, Arc::clone(&index));
        drop(evicted);
    }
    query(&index)
}

pub(crate) fn grid_item_cached(context: &Context, node: &NodeRef<'_>, row: usize, column: usize) -> Option<NodeId> {
    with_table_index_capped(
        context, node, MAX_CACHED_COORDS,
        || grid_item(node, row, column).map(|n| n.id()), |idx| idx.grid_item(row, column),
    )
}

pub(crate) fn table_headers_cached(context: &Context, node: &NodeRef<'_>, header_role: Role) -> Vec<NodeId> {
    if !is_table(node) { return Vec::new(); }
    if header_role != Role::ColumnHeader && header_role != Role::RowHeader {
        return table_headers(node, header_role).into_iter().map(|n| n.id()).collect();
    }
    let is_col = header_role == Role::ColumnHeader;
    with_table_index_capped(
        context, node, MAX_CACHED_COORDS,
        || table_headers(node, header_role).into_iter().map(|n| n.id()).collect(),
        |idx| idx.headers(is_col).iter().map(|h| h.id).collect(),
    )
}

pub(crate) fn table_row_headers_cached(ctx: &Context, node: &NodeRef<'_>) -> Vec<NodeId> { table_headers_cached(ctx, node, Role::RowHeader) }
pub(crate) fn table_column_headers_cached(ctx: &Context, node: &NodeRef<'_>) -> Vec<NodeId> { table_headers_cached(ctx, node, Role::ColumnHeader) }
pub(crate) fn cell_column_headers_cached(ctx: &Context, cell: &NodeRef<'_>) -> Vec<NodeId> { cell_headers_cached(ctx, cell, Role::ColumnHeader) }
pub(crate) fn cell_row_headers_cached(ctx: &Context, cell: &NodeRef<'_>) -> Vec<NodeId> { cell_headers_cached(ctx, cell, Role::RowHeader) }

fn cell_headers_cached(context: &Context, cell: &NodeRef<'_>, header_role: Role) -> Vec<NodeId> {
    if !is_cell_role(cell.role()) { return Vec::new(); }
    let data = cell.data();
    let (Some(cell_r), Some(cell_c)) = (cell_row(cell), data.column_index()) else { return Vec::new(); };
    let Some(grid) = containing_grid(cell) else { return Vec::new(); };
    let is_col = header_role == Role::ColumnHeader;
    let (range, sec) = if is_col { ((cell_c, data.column_span().unwrap_or(1).max(1)), cell_r) }
    else { ((cell_r, data.row_span().unwrap_or(1).max(1)), cell_c) };
    let (same_role, cell_id) = (cell.role() == header_role, cell.id());
    with_table_index_capped(
        context, &grid, MAX_CACHED_COORDS,
        || (if is_col { cell_column_headers(cell) } else { cell_row_headers(cell) }).into_iter().map(|n| n.id()).collect(),
        |idx| matching_headers(idx.headers(is_col), cell_id, same_role, range, sec),
    )
}

pub(crate) fn providers_safe_array(
    context: &Arc<Context>,
    ids: impl IntoIterator<Item = NodeId>,
) -> ComResult<*mut SAFEARRAY> {
    let mut items: Vec<ComPtr<IUnknown>> = Vec::new();
    for id in ids {
        items.push(context.get_or_create_platform_node(id)?.into_unknown());
    }
    safe_array_from_com_slice(&items)
}

fn as_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

impl NodeWrapper<'_> {
    pub(crate) fn is_grid_item_pattern_supported(&self) -> bool {
        is_table_cell(self.node) && containing_grid(self.node).is_some()
    }

    pub(crate) fn grid_row(&self) -> i32 {
        as_i32(cell_row(self.node).unwrap_or(0))
    }

    pub(crate) fn grid_column(&self) -> i32 {
        as_i32(self.node.data().column_index().unwrap_or(0))
    }

    pub(crate) fn grid_row_span(&self) -> i32 {
        as_i32(self.node.data().row_span().unwrap_or(1).max(1))
    }

    pub(crate) fn grid_column_span(&self) -> i32 {
        as_i32(self.node.data().column_span().unwrap_or(1).max(1))
    }

    pub(crate) fn is_grid_pattern_supported(&self) -> bool {
        is_table(self.node)
    }

    pub(crate) fn grid_row_count(&self) -> i32 {
        as_i32(self.node.data().row_count().unwrap_or(0))
    }

    pub(crate) fn grid_column_count(&self) -> i32 {
        as_i32(self.node.data().column_count().unwrap_or(0))
    }

    pub(crate) fn is_table_item_pattern_supported(&self) -> bool {
        self.is_grid_item_pattern_supported()
    }

    pub(crate) fn is_table_pattern_supported(&self) -> bool {
        self.is_grid_pattern_supported()
    }

    pub(crate) fn table_row_or_column_major(&self) -> RowOrColumnMajor {
        RowOrColumnMajor_RowMajor
    }

    fn supports_horizontal_scroll_action(&self) -> bool {
        self.node.supports_action(Action::ScrollLeft, &filter)
            || self.node.supports_action(Action::ScrollRight, &filter)
            || self.node.supports_action(Action::SetScrollOffset, &filter)
    }

    fn supports_vertical_scroll_action(&self) -> bool {
        self.node.supports_action(Action::ScrollUp, &filter)
            || self.node.supports_action(Action::ScrollDown, &filter)
            || self.node.supports_action(Action::SetScrollOffset, &filter)
    }

    pub(crate) fn scroll_range_x(&self) -> Option<(f64, f64, f64)> {
        if !self.supports_horizontal_scroll_action() {
            return None;
        }
        axis_scroll_range(
            self.node.scroll_x(),
            self.node.scroll_x_min(),
            self.node.scroll_x_max(),
        )
    }

    pub(crate) fn scroll_range_y(&self) -> Option<(f64, f64, f64)> {
        if !self.supports_vertical_scroll_action() {
            return None;
        }
        axis_scroll_range(
            self.node.scroll_y(),
            self.node.scroll_y_min(),
            self.node.scroll_y_max(),
        )
    }

    pub(crate) fn is_horizontally_scrollable(&self) -> bool {
        self.scroll_range_x().is_some()
    }

    pub(crate) fn is_vertically_scrollable(&self) -> bool {
        self.scroll_range_y().is_some()
    }

    pub(crate) fn is_scroll_pattern_supported(&self) -> bool {
        self.is_horizontally_scrollable() || self.is_vertically_scrollable()
    }

    pub(crate) fn horizontal_scroll_percent(&self) -> f64 {
        match self.scroll_range_x() {
            Some((pos, min, max)) => scroll_percent(pos, min, max),
            None => UIA_ScrollPatternNoScroll,
        }
    }

    pub(crate) fn vertical_scroll_percent(&self) -> f64 {
        match self.scroll_range_y() {
            Some((pos, min, max)) => scroll_percent(pos, min, max),
            None => UIA_ScrollPatternNoScroll,
        }
    }

    pub(crate) fn horizontal_view_size(&self) -> f64 {
        match self.scroll_range_x() {
            Some((_, min, max)) => {
                scroll_view_size(self.node.raw_bounds().map(|r| r.width()), min, max)
            }
            None => 100.0,
        }
    }

    pub(crate) fn vertical_view_size(&self) -> f64 {
        match self.scroll_range_y() {
            Some((_, min, max)) => {
                scroll_view_size(self.node.raw_bounds().map(|r| r.height()), min, max)
            }
            None => 100.0,
        }
    }
}

fn axis_scroll_range(
    pos: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
) -> Option<(f64, f64, f64)> {
    let min = min?;
    let max = max?;
    if !min.is_finite() || !max.is_finite() || max <= min {
        return None;
    }
    let pos = pos.filter(|v| v.is_finite()).unwrap_or(min).clamp(min, max);
    Some((pos, min, max))
}

pub(crate) fn scroll_percent(pos: f64, min: f64, max: f64) -> f64 {
    if pos <= min {
        return 0.0;
    }
    if pos >= max {
        return 100.0;
    }
    let span = max - min;
    let frac = if span.is_finite() {
        (pos - min) / span
    } else {
        (pos * 0.5 - min * 0.5) / (max * 0.5 - min * 0.5)
    };
    let pct = (frac * 100.0).clamp(0.0, 100.0);
    if pct == 0.0 { 0.0 } else { pct }
}

pub(crate) fn scroll_view_size(viewport: Option<f64>, min: f64, max: f64) -> f64 {
    let Some(view) = viewport.filter(|v| v.is_finite() && *v > 0.0) else {
        return 0.0;
    };
    if !min.is_finite() || !max.is_finite() || max <= min {
        return 100.0;
    }
    let span = max - min;
    let (scaled_view, scaled_span) = if span.is_finite() {
        let scale = view.max(span);
        (view / scale, span / scale)
    } else {
        let half_span = max * 0.5 - min * 0.5;
        let half_view = view * 0.5;
        let scale = half_view.max(half_span);
        (half_view / scale, half_span / scale)
    };
    let denom = scaled_view + scaled_span;
    if !denom.is_finite() || denom <= 0.0 {
        return 0.0;
    }
    let pct = (scaled_view / denom * 100.0).clamp(0.0, 100.0);
    if pct == 0.0 { 0.0 } else { pct }
}

pub(crate) fn offset_for_percent(percent: f64, min: f64, max: f64) -> f64 {
    if percent <= 0.0 {
        return min;
    }
    if percent >= 100.0 {
        return max;
    }
    let t = percent / 100.0;
    let span = max - min;
    let raw = if span.is_finite() {
        min + span * t
    } else {
        min * (1.0 - t) + max * t
    };
    let clamped = raw.clamp(min, max);
    if clamped == 0.0 { 0.0 } else { clamped }
}

pub(crate) fn scroll_amount_action(
    amount: ScrollAmount,
    dec: Action,
    inc: Action,
) -> ComResult<Option<(Action, ScrollUnit)>> {
    match amount {
        ScrollAmount_NoAmount => Ok(None),
        ScrollAmount_SmallDecrement => Ok(Some((dec, ScrollUnit::Item))),
        ScrollAmount_LargeDecrement => Ok(Some((dec, ScrollUnit::Page))),
        ScrollAmount_SmallIncrement => Ok(Some((inc, ScrollUnit::Item))),
        ScrollAmount_LargeIncrement => Ok(Some((inc, ScrollUnit::Page))),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn validate_scroll_percent(percent: f64) -> ComResult<Option<f64>> {
    if percent == UIA_ScrollPatternNoScroll {
        return Ok(None);
    }
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err(invalid_arg());
    }
    Ok(Some(percent))
}

impl super::node::PlatformNode {
    pub(crate) fn scroll(
        &self,
        horizontal_amount: ScrollAmount,
        vertical_amount: ScrollAmount,
    ) -> ComResult<()> {
        let horiz =
            scroll_amount_action(horizontal_amount, Action::ScrollLeft, Action::ScrollRight)?;
        let vert = scroll_amount_action(vertical_amount, Action::ScrollUp, Action::ScrollDown)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            context.mark_tree_traversed();
            if context.is_placeholder.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(super::util::element_not_enabled());
            }
            let tree = context.read_tree();
            let requests = {
                let (node, target_node, target_tree) = self.node_with_location(&tree)?;
                if node.is_disabled() {
                    return Err(super::util::element_not_enabled());
                }
                let mut buffer = super::util::StringBuffer::acquire();
                let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                let mut requests = Vec::new();
                if let Some((action, unit)) = horiz {
                    if !wrapper.is_horizontally_scrollable()
                        || !node.supports_action(action, &filter)
                    {
                        return Err(super::util::invalid_operation());
                    }
                    requests.push(crate::ActionRequest {
                        action,
                        target_tree,
                        target_node,
                        data: Some(crate::ActionData::ScrollUnit(unit)),
                    });
                }
                if let Some((action, unit)) = vert {
                    if !wrapper.is_vertically_scrollable()
                        || !node.supports_action(action, &filter)
                    {
                        return Err(super::util::invalid_operation());
                    }
                    requests.push(crate::ActionRequest {
                        action,
                        target_tree,
                        target_node,
                        data: Some(crate::ActionData::ScrollUnit(unit)),
                    });
                }
                requests
            };
            context.submit_actions(tree, requests);
            Ok(())
        }))
        .unwrap_or_else(|_| Err(super::util::element_not_available()))
    }

    pub(crate) fn set_scroll_percent(
        &self,
        horizontal_percent: f64,
        vertical_percent: f64,
    ) -> ComResult<()> {
        let horiz = validate_scroll_percent(horizontal_percent)?;
        let vert = validate_scroll_percent(vertical_percent)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            context.mark_tree_traversed();
            if context.is_placeholder.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(super::util::element_not_enabled());
            }
            enum Dispatch {
                None,
                Action(crate::ActionRequest),
                Partial(super::context::PartialScrollOffset),
            }
            let tree = context.read_tree();
            let dispatch = {
                let (node, target_node, target_tree) = self.node_with_location(&tree)?;
                if node.is_disabled() {
                    return Err(super::util::element_not_enabled());
                }
                if horiz.is_none() && vert.is_none() {
                    Dispatch::None
                } else if !node.supports_action(Action::SetScrollOffset, &filter) {
                    return Err(super::util::invalid_operation());
                } else {
                    let mut buffer = super::util::StringBuffer::acquire();
                    let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                    let x = match horiz {
                        Some(pct) => {
                            let Some((_, min, max)) = wrapper.scroll_range_x() else {
                                return Err(super::util::invalid_operation());
                            };
                            Some(offset_for_percent(pct, min, max))
                        }
                        None => None,
                    };
                    let y = match vert {
                        Some(pct) => {
                            let Some((_, min, max)) = wrapper.scroll_range_y() else {
                                return Err(super::util::invalid_operation());
                            };
                            Some(offset_for_percent(pct, min, max))
                        }
                        None => None,
                    };
                    if let (Some(x), Some(y)) = (x, y) {
                        let _ = context.resolve_pending_scroll_offset(node.id(), Some(x), Some(y), x, y);
                        Dispatch::Action(crate::ActionRequest {
                            action: Action::SetScrollOffset,
                            target_tree,
                            target_node,
                            data: Some(crate::ActionData::SetScrollOffset(crate::Point::new(x, y))),
                        })
                    } else if context.scroll_offset_handler.is_some() {
                        Dispatch::Partial(super::context::PartialScrollOffset {
                            target_tree,
                            target_node,
                            x,
                            y,
                        })
                    } else {
                        let snap_x = node.scroll_x().filter(|v| v.is_finite()).unwrap_or(0.0);
                        let snap_y = node.scroll_y().filter(|v| v.is_finite()).unwrap_or(0.0);
                        let point =
                            context.resolve_pending_scroll_offset(node.id(), x, y, snap_x, snap_y);
                        Dispatch::Action(crate::ActionRequest {
                            action: Action::SetScrollOffset,
                            target_tree,
                            target_node,
                            data: Some(crate::ActionData::SetScrollOffset(point)),
                        })
                    }
                }
            };
            match dispatch {
                Dispatch::None => {}
                Dispatch::Action(request) => context.submit_action(tree, request),
                Dispatch::Partial(offset) => context.submit_partial_scroll_offset(tree, offset),
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(super::util::element_not_available()))
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use crate::{A11yTree, ActionRequest, Node, NoopChangeHandler, TreeId, TreeInfo, TreeUpdate, UpdateKind};

    use super::super::context::{ActionHandlerNoMut, WindowHandle};
    use super::*;

    struct NoopAction;
    impl ActionHandlerNoMut for NoopAction {
        fn do_action(&self, _: ActionRequest) {}
    }

    fn index_builds() -> usize {
        INDEX_BUILDS.with(std::cell::Cell::get)
    }

    fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        };
        Context::new(WindowHandle(ptr::null_mut()), A11yTree::new(update, true), Arc::new(NoopAction), false)
    }

    fn make_table(rows: usize, cols: usize, children: Vec<NodeId>) -> Node {
        let mut n = Node::new(Role::Grid);
        n.set_row_count(rows);
        n.set_column_count(cols);
        n.set_children(children);
        n
    }

    fn make_cell(role: Role, r: usize, c: usize, rs: usize, cs: usize) -> Node {
        let mut n = Node::new(role);
        n.set_row_index(r);
        n.set_column_index(c);
        if rs != 1 { n.set_row_span(rs); }
        if cs != 1 { n.set_column_span(cs); }
        n
    }

    #[test]
    fn cache_hits_lru_eviction_and_rev_focus_invalidation() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
        let mut hidden_cell = make_cell(Role::Cell, 1, 1, 1, 1);
        hidden_cell.set_hidden();
        let ctx = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), make_table(2, 2, vec![NodeId(10), NodeId(11), NodeId(12), NodeId(13)])),
            (NodeId(10), make_cell(Role::ColumnHeader, 0, 1, 1, 1)),
            (NodeId(11), make_cell(Role::RowHeader, 1, 0, 1, 1)),
            (NodeId(12), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(13), hidden_cell),
            (NodeId(2), make_table(1, 1, vec![NodeId(20)])),
            (NodeId(20), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(3), make_table(1, 1, vec![NodeId(30)])),
            (NodeId(30), make_cell(Role::Cell, 0, 0, 1, 1)),
        ]);

        let base = index_builds();
        {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            let t2 = tree.node_by_id(NodeId(2)).unwrap();
            let t3 = tree.node_by_id(NodeId(3)).unwrap();
            assert_eq!(grid_item_cached(&ctx, &t1, 0, 0), Some(NodeId(12)));
            assert_eq!(grid_item_cached(&ctx, &t1, 1, 1), None);
            assert_eq!(table_column_headers_cached(&ctx, &t1), vec![NodeId(10)]);
            assert_eq!(table_row_headers_cached(&ctx, &t1), vec![NodeId(11)]);
            let c10 = tree.node_by_id(NodeId(10)).unwrap();
            assert!(cell_column_headers_cached(&ctx, &c10).is_empty());
            assert_eq!(index_builds(), base + 1);

            // 2-slot LRU: load T2, touch T1 (MRU), load T3 (evicts T2).
            assert_eq!(grid_item_cached(&ctx, &t2, 0, 0), Some(NodeId(20)));
            assert_eq!(grid_item_cached(&ctx, &t1, 0, 0), Some(NodeId(12)));
            assert_eq!(grid_item_cached(&ctx, &t3, 0, 0), Some(NodeId(30)));
            assert_eq!(index_builds(), base + 3);
            assert_eq!(grid_item_cached(&ctx, &t1, 0, 0), Some(NodeId(12)));
            assert_eq!(index_builds(), base + 3);
            assert_eq!(grid_item_cached(&ctx, &t2, 0, 0), Some(NodeId(20)));
            assert_eq!(index_builds(), base + 4);
        }

        // `focus_id` change exposes hidden focused cell and invalidates cached entry.
        ctx.tree.write().apply_focus_only(NodeId(13), &mut NoopChangeHandler);
        let rev_after_focus = {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            let (rev, focus, host) = t1.table_cache_key().unwrap();
            assert_eq!((focus, host), (NodeId(13), true));
            let c13 = tree.node_by_id(NodeId(13)).unwrap();
            assert_eq!(grid_item_cached(&ctx, &t1, 1, 1), Some(NodeId(13)));
            assert_eq!(cell_column_headers_cached(&ctx, &c13), vec![NodeId(10)]);
            assert_eq!(cell_row_headers_cached(&ctx, &c13), vec![NodeId(11)]);
            assert_eq!(index_builds(), base + 5);
            rev
        };

        // `is_host_focused` independently invalidates without bumping `StructuralRev`.
        ctx.tree.write().set_host_focused(false);
        {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            assert_eq!(t1.table_cache_key(), Some((rev_after_focus, NodeId(13), false)));
            assert_eq!(grid_item_cached(&ctx, &t1, 1, 1), None);
            assert_eq!(index_builds(), base + 6);
        }

        // Structural update keeps `focus_id` and `is_host_focused` unchanged to isolate revision invalidation.
        ctx.write_tree().apply_update(
            TreeUpdate {
                nodes: vec![(NodeId(1), make_table(2, 2, vec![NodeId(11), NodeId(12), NodeId(13)]))],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(13),
                kind: UpdateKind::Incremental,
            },
            &mut NoopChangeHandler,
        );
        let tree = ctx.read_tree();
        let t1 = tree.node_by_id(NodeId(1)).unwrap();
        let (rev_after_mut, focus, host) = t1.table_cache_key().unwrap();
        assert_ne!(rev_after_mut, rev_after_focus);
        assert_eq!((focus, host), (NodeId(13), false));
        assert!(table_column_headers_cached(&ctx, &t1).is_empty());
        assert_eq!(index_builds(), base + 7);
    }

    #[test]
    fn aliased_shared_tree_write_invalidates_without_write_tree() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let ctx = make_context(vec![
            (NodeId(0), root.clone()),
            (NodeId(1), make_table(1, 2, vec![NodeId(10), NodeId(12)])),
            (NodeId(10), make_cell(Role::ColumnHeader, 0, 0, 1, 1)),
            (NodeId(12), make_cell(Role::Cell, 0, 1, 1, 1)),
        ]);
        let aliased = ctx.tree.clone();

        let (rev0, base) = {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            let (rev, focus, host) = t1.table_cache_key().unwrap();
            assert_eq!((focus, host), (NodeId(0), true));
            assert_eq!(table_column_headers_cached(&ctx, &t1), vec![NodeId(10)]);
            assert_eq!(grid_item_cached(&ctx, &t1, 0, 1), Some(NodeId(12)));
            (rev, index_builds())
        };

        // Mutate through aliased `SharedA11yTree::write()` with identical focus and host focus.
        aliased.write().apply_update(
            TreeUpdate {
                nodes: vec![
                    (NodeId(1), make_table(1, 2, vec![NodeId(14)])),
                    (NodeId(14), make_cell(Role::Cell, 0, 1, 1, 1)),
                ],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Incremental,
            },
            &mut NoopChangeHandler,
        );
        let rev1 = {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            let (rev, focus, host) = t1.table_cache_key().unwrap();
            assert_ne!(rev, rev0);
            assert_eq!((focus, host), (NodeId(0), true));
            assert!(table_column_headers_cached(&ctx, &t1).is_empty());
            assert_eq!(grid_item_cached(&ctx, &t1, 0, 1), Some(NodeId(14)));
            assert_eq!(index_builds(), base + 1);
            rev
        };

        // Full replacement through the alias also yields a distinct `StructuralRev`.
        *aliased.write() = A11yTree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), make_table(1, 2, vec![NodeId(15)])),
                    (NodeId(15), make_cell(Role::Cell, 0, 0, 1, 1)),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Full,
            },
            true,
        );
        let tree = ctx.read_tree();
        let t1 = tree.node_by_id(NodeId(1)).unwrap();
        let (rev2, focus, host) = t1.table_cache_key().unwrap();
        assert!(rev2 != rev0 && rev2 != rev1);
        assert_eq!((focus, host), (NodeId(0), true));
        assert_eq!(grid_item_cached(&ctx, &t1, 0, 0), Some(NodeId(15)));
        assert_eq!(grid_item_cached(&ctx, &t1, 0, 1), None);
        assert_eq!(index_builds(), base + 2);
    }

    #[test]
    fn overlap_precedence_wide_cells_and_nested_boundaries() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut nested = Node::new(Role::Table);
        nested.set_children(vec![NodeId(40), NodeId(41)]);
        let mut unindexed_cell = Node::new(Role::Cell);
        unindexed_cell.set_children(vec![NodeId(50), NodeId(51)]);

        let mut children = vec![
            NodeId(10), NodeId(11), NodeId(12), NodeId(20),
            NodeId(21), NodeId(30), NodeId(35), NodeId(45),
        ];
        let mut nodes = vec![
            (NodeId(0), root),
            (NodeId(1), make_table(4, 100, Vec::new())),
            (NodeId(10), make_cell(Role::Cell, 0, 0, 1, 1)),   // small ord 0
            (NodeId(11), make_cell(Role::Cell, 0, 0, 1, 100)), // wide ord 1 (area 100 > 64)
            (NodeId(12), make_cell(Role::Cell, 0, 1, 1, 1)),   // small ord 2
            (NodeId(20), make_cell(Role::ColumnHeader, 0, 1, 1, 2)),
            (NodeId(21), make_cell(Role::ColumnHeader, 1, 1, 1, 1)),
            (NodeId(30), Node::new(Role::ColumnHeader)),
            (NodeId(35), nested),
            (NodeId(40), make_cell(Role::Cell, 2, 2, 1, 1)),
            (NodeId(41), make_cell(Role::RowHeader, 2, 0, 1, 1)),
            (NodeId(45), unindexed_cell),
            (NodeId(50), make_cell(Role::Cell, 3, 3, 1, 1)),
            (NodeId(51), make_cell(Role::RowHeader, 3, 0, 1, 1)),
        ];
        if let Ok(big) = usize::try_from(u64::from(u32::MAX) + 5) {
            children.push(NodeId(60));
            nodes.push((NodeId(60), make_cell(Role::Cell, big, 0, 1, 1)));
        }
        nodes[1].1.set_children(children);

        let ctx = make_context(nodes);
        let tree = ctx.read_tree();
        let t = tree.node_by_id(NodeId(1)).unwrap();
        for (r, c, want) in [
            (0, 0, Some(NodeId(10))), // small ord 0 beats wide ord 1
            (0, 1, Some(NodeId(11))), // wide ord 1 beats small ord 2
            (0, 50, Some(NodeId(11))),
            (2, 2, None),             // nested table blocked
            (3, 3, Some(NodeId(50))), // un-indexed cell wrapper descended for grid_item
            (3, 0, Some(NodeId(51))), // un-indexed cell wrapper descended for grid_item
        ] {
            assert_eq!(grid_item_cached(&ctx, &t, r, c), want);
            assert_eq!(grid_item(&t, r, c).map(|n| n.id()), want);
        }
        if let Ok(big) = usize::try_from(u64::from(u32::MAX) + 5) {
            assert_eq!(grid_item_cached(&ctx, &t, big, 0), Some(NodeId(60)));
            assert_eq!(grid_item(&t, big, 0).map(|n| n.id()), Some(NodeId(60)));
        }
        // Headers exclude nested table and headers inside un-indexed cell wrapper.
        assert_eq!(table_column_headers_cached(&ctx, &t), vec![NodeId(20), NodeId(21), NodeId(30)]);
        assert_eq!(
            table_headers(&t, Role::ColumnHeader).into_iter().map(|n| n.id()).collect::<Vec<_>>(),
            vec![NodeId(20), NodeId(21), NodeId(30)]
        );
        assert!(table_row_headers_cached(&ctx, &t).is_empty());
        assert!(table_headers(&t, Role::RowHeader).is_empty());

        let h21 = tree.node_by_id(NodeId(21)).unwrap();
        assert_eq!(cell_column_headers_cached(&ctx, &h21), vec![NodeId(20)]);
        assert_eq!(
            cell_column_headers(&h21).into_iter().map(|n| n.id()).collect::<Vec<_>>(),
            vec![NodeId(20)]
        );
    }

    #[test]
    fn eager_coord_cap_and_dormant_bypass_cache() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
        let ctx = make_context(vec![
            (NodeId(0), root),
            // 2x4 cell has area 8 <= 64, exceeding cap 4 before any insertion.
            (NodeId(1), make_table(2, 4, vec![NodeId(10)])),
            (NodeId(10), make_cell(Role::Cell, 0, 0, 2, 4)),
            // 5 overlapping 1x1 cells: by_coord len stays 1, cell_count 5 > cap 4.
            (NodeId(2), make_table(1, 1, vec![NodeId(20), NodeId(21), NodeId(22), NodeId(23), NodeId(24)])),
            (NodeId(20), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(21), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(22), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(23), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(24), make_cell(Role::Cell, 0, 0, 1, 1)),
            // 5 distinct 1x1 cells: 4 inserted into by_coord, 5th routed to wide_cells.
            (NodeId(3), make_table(1, 5, vec![NodeId(30), NodeId(31), NodeId(32), NodeId(33), NodeId(34)])),
            (NodeId(30), make_cell(Role::Cell, 0, 0, 1, 1)),
            (NodeId(31), make_cell(Role::Cell, 0, 1, 1, 1)),
            (NodeId(32), make_cell(Role::Cell, 0, 2, 1, 1)),
            (NodeId(33), make_cell(Role::Cell, 0, 3, 1, 1)),
            (NodeId(34), make_cell(Role::Cell, 0, 4, 1, 1)),
        ]);

        let base = index_builds();
        {
            let tree = ctx.read_tree();
            let t1 = tree.node_by_id(NodeId(1)).unwrap();
            let built = build_table_index(&t1, 4);
            assert!(built.coords_capped && built.by_coord.is_empty() && built.wide_cells.len() == 1);
            assert!(!built.is_cacheable(4));
            assert_eq!(built.grid_item(1, 3), Some(NodeId(10)));

            let q = || with_table_index_capped(&ctx, &t1, 4, || None, |idx| idx.grid_item(1, 3));
            assert_eq!(q(), Some(NodeId(10)));
            assert_eq!(q(), Some(NodeId(10)));
            assert_eq!(index_builds(), base + 3);

            let t2 = tree.node_by_id(NodeId(2)).unwrap();
            let built2 = build_table_index(&t2, 4);
            assert!(!built2.coords_capped && built2.by_coord.len() == 1 && !built2.is_cacheable(4));
            assert_eq!(built2.grid_item(0, 0), Some(NodeId(20)));

            let t3 = tree.node_by_id(NodeId(3)).unwrap();
            let built3 = build_table_index(&t3, 4);
            assert!(built3.coords_capped && built3.by_coord.len() == 4 && built3.wide_cells.len() == 1);
            assert_eq!(built3.grid_item(0, 4), Some(NodeId(34)));
        }

        // Dormancy bypasses cache until a full post-wake snapshot commits via `write_tree`.
        assert_eq!(grid_item_cached(&ctx, &ctx.read_tree().node_by_id(NodeId(2)).unwrap(), 0, 0), Some(NodeId(20)));
        assert!(ctx.try_enter_dormant(0));
        ctx.tree.write().apply_update(
            TreeUpdate {
                nodes: vec![(NodeId(2), make_table(1, 1, vec![NodeId(24)]))],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Incremental,
            },
            &mut NoopChangeHandler,
        );
        let builds_before = index_builds();
        assert_eq!(grid_item_cached(&ctx, &ctx.read_tree().node_by_id(NodeId(2)).unwrap(), 0, 0), Some(NodeId(24)));
        assert_eq!(index_builds(), builds_before);
        assert!(ctx.wake_from_dormant());
        assert_eq!(grid_item_cached(&ctx, &ctx.read_tree().node_by_id(NodeId(2)).unwrap(), 0, 0), Some(NodeId(24)));
        assert_eq!(index_builds(), builds_before);
        ctx.with_write_tree_full(true, |_| {});
        assert_eq!(grid_item_cached(&ctx, &ctx.read_tree().node_by_id(NodeId(2)).unwrap(), 0, 0), Some(NodeId(24)));
        assert_eq!(grid_item_cached(&ctx, &ctx.read_tree().node_by_id(NodeId(2)).unwrap(), 0, 0), Some(NodeId(24)));
        assert_eq!(index_builds(), builds_before + 1);
    }
}
