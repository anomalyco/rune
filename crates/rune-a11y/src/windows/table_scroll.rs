//! UIA `IGridProvider`, `IGridItemProvider`, `ITableProvider`, `ITableItemProvider`, and
//! `IScrollProvider` helpers and math.

#![allow(non_upper_case_globals)]

use std::sync::Arc;

use windows::{
    Win32::{System::Com::SAFEARRAY, UI::Accessibility::*},
    core::{IUnknown, Interface, Result},
};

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

pub(crate) fn providers_safe_array(
    context: &Arc<Context>,
    ids: impl IntoIterator<Item = NodeId>,
) -> Result<*mut SAFEARRAY> {
    let mut items = Vec::new();
    for id in ids {
        let provider: IRawElementProviderSimple =
            context.get_or_create_platform_node(id)?.into_interface();
        if let Ok(unk) = provider.cast::<IUnknown>() {
            items.push(unk);
        }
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
) -> Result<Option<(Action, ScrollUnit)>> {
    match amount {
        ScrollAmount_NoAmount => Ok(None),
        ScrollAmount_SmallDecrement => Ok(Some((dec, ScrollUnit::Item))),
        ScrollAmount_LargeDecrement => Ok(Some((dec, ScrollUnit::Page))),
        ScrollAmount_SmallIncrement => Ok(Some((inc, ScrollUnit::Item))),
        ScrollAmount_LargeIncrement => Ok(Some((inc, ScrollUnit::Page))),
        _ => Err(invalid_arg()),
    }
}

pub(crate) fn validate_scroll_percent(percent: f64) -> Result<Option<f64>> {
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
    ) -> Result<()> {
        let horiz =
            scroll_amount_action(horizontal_amount, Action::ScrollLeft, Action::ScrollRight)?;
        let vert = scroll_amount_action(vertical_amount, Action::ScrollUp, Action::ScrollDown)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            context.mark_tree_traversed();
            if context.is_placeholder.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(super::util::element_not_enabled());
            }
            let requests = {
                let tree = context.read_tree();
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
            context.do_actions(requests);
            Ok(())
        }))
        .unwrap_or_else(|_| Err(super::util::element_not_available()))
    }

    pub(crate) fn set_scroll_percent(
        &self,
        horizontal_percent: f64,
        vertical_percent: f64,
    ) -> Result<()> {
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
            let dispatch = {
                let tree = context.read_tree();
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
                Dispatch::Action(request) => context.do_action(request),
                Dispatch::Partial(offset) => {
                    if let Some(handler) = &context.scroll_offset_handler {
                        handler.call(offset);
                    }
                }
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(super::util::element_not_available()))
    }
}
