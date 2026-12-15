//! Axis and 2D wrapped-grid helpers for [`VirtualList`](super::VirtualList).

use rune_taffy::CompactStyle;
use taffy::style::{Display, FlexDirection, FlexWrap, LengthPercentage, LengthPercentageAuto, Position};

use crate::El;

/// Main layout and scroll axis of a virtualized container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VirtualAxis {
    /// Vertical rows inside a `scroll(..)` or `scroll_xy()` viewport (`El::virtual_rows`).
    #[default]
    Vertical,
    /// Horizontal columns/items inside a `scroll_x()` or `scroll_xy()` viewport (`El::virtual_cols`).
    Horizontal,
}

/// Configuration for a 2D wrapped virtual grid (`El::virtual_grid` / `El::virtual_grid_cols`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VirtualGridSpec {
    /// Width of each grid column track in points (`0.0` when only `virtual_grid_cols` was set).
    pub(crate) cell_w: f32,
    /// Optional fixed column count (`El::virtual_grid_cols`); `None` derives columns from width.
    pub(crate) cols: Option<usize>,
}

impl VirtualGridSpec {
    #[inline]
    pub(crate) fn is_active(self) -> bool {
        self.cell_w > 0.0
    }

    /// Column count for an available outer container width `avail_w` (points).
    #[inline]
    pub(crate) fn cols_for_width(self, avail_w: f32, pad_left: f32, pad_right: f32, col_gap: f32) -> usize {
        if let Some(fixed) = self.cols {
            return fixed.max(1);
        }
        let cell_w = self.cell_w.max(1.0);
        let gap = col_gap.max(0.0);
        let inner = (avail_w - pad_left - pad_right).max(0.0);
        if !inner.is_finite() || inner <= cell_w {
            return 1;
        }
        (((inner + gap) / (cell_w + gap)).floor() as usize).max(1)
    }
}

/// Resolves whether a virtual container windows horizontally along X or vertically along Y.
#[inline]
pub(crate) fn resolve_horizontal(el: &El, scroll_axes: Option<crate::el::ScrollAxes>) -> bool {
    if el.cold.virtual_grid.is_some_and(VirtualGridSpec::is_active) {
        return false;
    }
    match el.cold.virtual_axis {
        Some(VirtualAxis::Horizontal) => true,
        Some(VirtualAxis::Vertical) => false,
        None => {
            let is_row = matches!(
                el.style.flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            );
            is_row && scroll_axes.is_some_and(crate::el::ScrollAxes::x)
        }
    }
}

/// The most an element can be wide before layout (mirror of `height_bound`).
pub(crate) fn width_bound(style: &CompactStyle, avail: f32) -> f32 {
    let w = style.size().width.into_option().unwrap_or(avail);
    let w = length_auto(style.max_size().width).map_or(w, |m| w.min(m));
    length_auto(style.min_size().width).map_or(w, |m| w.max(m))
}

/// A row flex container's horizontal gap in points; zero for non-row or wrapping containers.
pub(crate) fn gap_x(style: &CompactStyle) -> f32 {
    let row = style.display() == Display::Flex
        && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    if !row {
        return 0.0;
    }
    length_pct(style.gap().width)
}

/// Column and row gaps in points for a 2D wrapped virtual grid.
pub(crate) fn grid_gaps(style: &CompactStyle) -> (f32, f32) {
    let g = style.gap();
    (length_pct(g.width), length_pct(g.height))
}

/// The most each child of an element whose width bound is `bound` can be wide.
pub(crate) fn child_bounds_x(style: &CompactStyle, scrolls_x: bool, bound: f32, children: &[El]) -> ChildBoundsX {
    if scrolls_x {
        return ChildBoundsX { outer: f32::INFINITY, inner: f32::INFINITY, fixed: 0.0, row: false };
    }
    let pad = style.padding();
    let inner = bound - length_pct(pad.left) - length_pct(pad.right);
    let row = style.display() == Display::Flex
        && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    if !row || children.len() < 2 {
        return ChildBoundsX { outer: bound, inner, fixed: 0.0, row: false };
    }
    let gaps = length_pct(style.gap().width)
        * children.iter().filter(|c| in_flow(&c.style)).count().saturating_sub(1) as f32;
    ChildBoundsX {
        outer: bound,
        inner: inner - gaps,
        fixed: children.iter().map(|c| fixed_width(&c.style)).sum(),
        row,
    }
}

pub(crate) struct ChildBoundsX {
    outer: f32,
    inner: f32,
    fixed: f32,
    row: bool,
}

/// Style-only sibling of [`child_bounds_x`] for reconstructing pre-layout width bounds along a
/// committed `Node` spine without `El`s.
pub(crate) fn child_bounds_x_styles(
    style: &CompactStyle,
    scrolls_x: bool,
    bound: f32,
    children: &[&CompactStyle],
) -> ChildBoundsX {
    if scrolls_x {
        return ChildBoundsX { outer: f32::INFINITY, inner: f32::INFINITY, fixed: 0.0, row: false };
    }
    let pad = style.padding();
    let inner = bound - length_pct(pad.left) - length_pct(pad.right);
    let row = style.display() == Display::Flex
        && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    if !row || children.len() < 2 {
        return ChildBoundsX { outer: bound, inner, fixed: 0.0, row: false };
    }
    let gaps = length_pct(style.gap().width)
        * children.iter().filter(|c| in_flow(c)).count().saturating_sub(1) as f32;
    ChildBoundsX {
        outer: bound,
        inner: inner - gaps,
        fixed: children.iter().map(|c| fixed_width(c)).sum(),
        row,
    }
}

impl ChildBoundsX {
    pub fn of(&self, child: &El) -> f32 {
        self.of_style(&child.style)
    }

    pub(crate) fn of_style(&self, style: &CompactStyle) -> f32 {
        let bound = if style.position() == Position::Absolute {
            let inset = style.inset();
            match (length_auto(inset.left), length_auto(inset.right)) {
                (Some(left), Some(right)) => self.outer - left - right,
                _ => f32::INFINITY,
            }
        } else if self.row && in_flow(style) {
            self.inner - (self.fixed - fixed_width(style))
        } else {
            self.inner
        };
        bound.max(0.0)
    }
}

#[inline]
fn length_pct(p: LengthPercentage) -> f32 {
    match p.expand() {
        taffy::style::ExpandedLengthPercentage::Length(x) => x,
        _ => 0.0,
    }
}

#[inline]
fn length_auto(d: LengthPercentageAuto) -> Option<f32> {
    match d.expand() {
        taffy::style::ExpandedLengthPercentageAuto::Length(x) => Some(x),
        _ => None,
    }
}

#[inline]
fn in_flow(style: &CompactStyle) -> bool {
    style.display() != Display::None && style.position() != Position::Absolute
}

fn fixed_width(style: &CompactStyle) -> f32 {
    if !in_flow(style) {
        return 0.0;
    }
    let min = length_auto(style.min_size().width).unwrap_or(0.0);
    if style.flex_shrink() > 0.0 {
        return min;
    }
    let w = style.size().width.into_option().unwrap_or(0.0);
    length_auto(style.max_size().width).map_or(w, |m| w.min(m)).max(min)
}

/// The most an element can be tall before layout, so a list's first showing, which has no
/// measured viewport yet, mounts what its viewport can show rather than the window's height.
/// Its own height in points wins; otherwise `avail`, what its parent leaves it. An estimate
/// short of the laid-out height only costs a retry pass, which never presents a blank.
pub(crate) fn height_bound(style: &CompactStyle, avail: f32) -> f32 {
    let h = style.size().height.into_option().unwrap_or(avail);
    let h = length_auto(style.max_size().height).map_or(h, |m| h.min(m));
    length_auto(style.min_size().height).map_or(h, |m| h.max(m))
}

/// A column flex container's vertical gap in points; zero for non-column containers.
pub(crate) fn gap_y(style: &CompactStyle) -> f32 {
    let column = style.display() == Display::Flex && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse);
    if !column { return 0.0; }
    match style.gap().height.expand() {
        taffy::style::ExpandedLengthPercentage::Length(x) => x,
        _ => 0.0,
    }
}

/// The most each child of an element whose bound is `bound` can be tall: what padding leaves
/// and, in a column, what siblings of fixed height and gaps don't take. A scroll viewport's
/// content is unbounded, as is an out-of-flow child not pinned to both its parent's top and
/// bottom.
pub(crate) fn child_bounds(style: &CompactStyle, scrolls: bool, bound: f32, children: &[El]) -> ChildBounds {
    if scrolls { return ChildBounds { outer: f32::INFINITY, inner: f32::INFINITY, fixed: 0.0, column: false } }
    let points = |p: LengthPercentage| match p.expand() {
        taffy::style::ExpandedLengthPercentage::Length(x) => x,
        _ => 0.0,
    };
    let pad = style.padding();
    let inner = bound - points(pad.top) - points(pad.bottom);
    let column = style.display() == Display::Flex && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse);
    if !column || children.len() < 2 { return ChildBounds { outer: bound, inner, fixed: 0.0, column: false } }
    let gaps = points(style.gap().height) * children.iter().filter(|c| in_flow(&c.style)).count().saturating_sub(1) as f32;
    ChildBounds { outer: bound, inner: inner - gaps, fixed: children.iter().map(|c| fixed_height(&c.style)).sum(), column }
}

pub(crate) struct ChildBounds {
    /// The parent's bound: an absolute child's insets are from its padding box.
    outer: f32,
    inner: f32,
    fixed: f32,
    column: bool,
}

/// Style-only sibling of [`child_bounds`] for reconstructing pre-layout height bounds along a
/// committed `Node` spine without `El`s.
pub(crate) fn child_bounds_styles(
    style: &CompactStyle,
    scrolls: bool,
    bound: f32,
    children: &[&CompactStyle],
) -> ChildBounds {
    if scrolls {
        return ChildBounds { outer: f32::INFINITY, inner: f32::INFINITY, fixed: 0.0, column: false };
    }
    let pad = style.padding();
    let inner = bound - length_pct(pad.top) - length_pct(pad.bottom);
    let column = style.display() == Display::Flex
        && style.flex_wrap() == FlexWrap::NoWrap
        && matches!(style.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse);
    if !column || children.len() < 2 {
        return ChildBounds { outer: bound, inner, fixed: 0.0, column: false };
    }
    let gaps = length_pct(style.gap().height)
        * children.iter().filter(|c| in_flow(c)).count().saturating_sub(1) as f32;
    ChildBounds {
        outer: bound,
        inner: inner - gaps,
        fixed: children.iter().map(|c| fixed_height(c)).sum(),
        column,
    }
}

impl ChildBounds {
    pub fn of(&self, child: &El) -> f32 {
        self.of_style(&child.style)
    }

    pub(crate) fn of_style(&self, style: &CompactStyle) -> f32 {
        let bound = if style.position() == Position::Absolute {
            let inset = style.inset();
            match (length_auto(inset.top), length_auto(inset.bottom)) {
                (Some(top), Some(bottom)) => self.outer - top - bottom,
                _ => f32::INFINITY,
            }
        } else if self.column && in_flow(style) {
            self.inner - (self.fixed - fixed_height(style))
        } else {
            self.inner
        };
        bound.max(0.0)
    }
}


/// The height a column's child takes whatever the others need: its own height when it can't
/// shrink, and its minimum.
fn fixed_height(style: &CompactStyle) -> f32 {
    if !in_flow(style) { return 0.0 }
    let min = length_auto(style.min_size().height).unwrap_or(0.0);
    if style.flex_shrink() > 0.0 { return min }
    let h = style.size().height.into_option().unwrap_or(0.0);
    length_auto(style.max_size().height).map_or(h, |m| h.min(m)).max(min)
}


impl super::VirtualList {
    #[inline]
    pub(crate) fn is_grid(&self) -> bool {
        self.grid_cols > 0
    }

    /// Whether this list uses vertical growth-row `row_dy` presentation (`virtual_rows` /
    /// vertical `virtualize`), as opposed to horizontal lists or 2D wrapped grids whose
    /// children sit directly at their Taffy layout coordinates.
    #[inline]
    pub(crate) fn uses_growth_rows(&self) -> bool {
        !self.horizontal && !self.is_grid()
    }

    #[inline]
    pub(crate) fn pad_start(&self) -> f32 {
        if self.horizontal { self.pad_left } else { self.pad_top }
    }

    #[inline]
    pub(crate) fn pad_end(&self) -> f32 {
        if self.horizontal { self.pad_right } else { self.pad_bottom }
    }

    #[inline]
    pub(crate) fn has_grid_full_rows(&self) -> bool {
        self.grid_row_map.is_active()
    }

    #[inline]
    pub(crate) fn is_grid_full_row(&self, item: usize) -> bool {
        self.grid_row_map.is_full_row_item(item)
    }

    #[inline]
    pub(crate) fn grid_full_row_height(&self, row: usize) -> Option<f32> {
        self.grid_row_map.full_row_height(row)
    }

    /// Explicit inner width (points) applied to in-flow full-width grid rows when the container's
    /// inner width exceeds the fixed grid column tracks; `0.0` when the tracks already fill the
    /// container or this grid has no full-width rows.
    #[inline]
    pub(crate) fn grid_full_row_width(&self) -> f32 {
        if !self.has_grid_full_rows() || !self.grid_avail_w.is_finite() || self.grid_avail_w <= 0.0 {
            return 0.0;
        }
        let inner = (self.grid_avail_w - self.pad_left - self.pad_right).max(0.0);
        let cols = self.grid_cols.max(1);
        let tracks = cols as f32 * self.grid_cell_w
            + cols.saturating_sub(1) as f32 * self.grid_col_gap;
        if inner > tracks { inner } else { 0.0 }
    }

    #[inline]
    pub(crate) fn row_count(&self) -> usize {
        self.grid_row_map.row_count(self.keys.len(), self.grid_cols)
    }

    #[inline]
    pub(crate) fn row_of_item(&self, item: usize) -> usize {
        self.grid_row_map.row_of_item(item, self.grid_cols)
    }

    #[inline]
    pub(crate) fn row_item_range(&self, row: usize) -> std::ops::Range<usize> {
        self.grid_row_map.row_item_range(row, self.keys.len(), self.grid_cols)
    }

    #[inline]
    pub(crate) fn first_item_of_row(&self, row: usize) -> usize {
        self.row_item_range(row).start
    }

    #[inline]
    pub(crate) fn item_range_of_rows(&self, rows: std::ops::Range<usize>) -> std::ops::Range<usize> {
        if self.grid_cols == 0 {
            return rows;
        }
        let len = self.keys.len();
        if !self.grid_row_map.is_active() {
            return (rows.start.saturating_mul(self.grid_cols)).min(len)
                ..(rows.end.saturating_mul(self.grid_cols)).min(len);
        }
        let total = self.row_count();
        let start_row = rows.start.min(total);
        let end_row = rows.end.min(total);
        if start_row >= end_row {
            let i = self.first_item_of_row(start_row);
            return i..i;
        }
        self.row_item_range(start_row).start..self.row_item_range(end_row - 1).end
    }

    #[inline]
    pub(crate) fn mounted_row_range(&self) -> std::ops::Range<usize> {
        if self.grid_cols == 0 {
            return self.range.clone();
        }
        let rows = self.row_count();
        if self.range.is_empty() {
            let r = if self.range.start >= self.keys.len() {
                rows
            } else {
                self.row_of_item(self.range.start).min(rows)
            };
            r..r
        } else {
            let start = self.row_of_item(self.range.start).min(rows);
            let end = (self.row_of_item(self.range.end - 1) + 1).min(rows);
            start..end
        }
    }

    #[inline]
    pub(crate) fn item_offset(&self, item: usize) -> f64 {
        self.prefix(self.row_of_item(item))
    }

    #[inline]
    pub(crate) fn pad_start_f64(&self) -> f64 {
        f64::from(self.pad_start())
    }

    #[inline]
    pub(crate) fn item_extent(&self, item: usize) -> f32 {
        let r = self.row_of_item(item);
        self.extents.extent_of(r).map_or(self.estimate, |h| h as f32)
    }

    #[inline]
    pub(crate) fn item_extent_f64(&self, item: usize) -> f64 {
        let r = self.row_of_item(item);
        self.extents.extent_of(r).unwrap_or_else(|| f64::from(self.estimate))
    }

    #[cfg(test)]
    pub(crate) fn set_grid_cols(&mut self, cols: usize) -> bool {
        self.set_grid_layout(cols, self.grid_full_rows.clone())
    }

    pub(crate) fn set_grid_layout(
        &mut self,
        cols: usize,
        full_rows: Option<std::rc::Rc<[super::GridFullRow]>>,
    ) -> bool {
        let cols_changed = self.grid_cols != cols;
        let full_rows_changed = self.grid_full_rows != full_rows;
        if !cols_changed && !full_rows_changed {
            return false;
        }
        let was_grid = self.grid_cols > 0;
        self.grid_cols = cols;
        self.grid_full_rows = full_rows;
        self.grid_row_map =
            super::GridRowMap::build(self.keys.len(), self.grid_cols, self.grid_full_rows.as_deref());
        if self.sticky_headers.is_some() && (full_rows_changed || was_grid != (self.grid_cols > 0)) {
            self.rebuild_sticky_index();
        }
        let rows = self.row_count();
        self.measured = std::collections::VecDeque::from(vec![super::OptExtent::NONE; rows]);
        self.known.clear();
        self.estimates = Vec::new();
        self.heights_cache.clear_stamp();
        self.heights_cache.clear_reconcile();
        self.heights_cache.measured_count = 0;
        self.heights_cache.known_count = 0;
        self.heights_cache.estimates_count = 0;
        let prev_ext_gen = self.extents.extents_gen();
        let mut extents =
            super::RowExtentIndex::with_gap(rows, f64::from(self.estimate), f64::from(self.gap));
        self.grid_row_map.apply_heights(&mut extents);
        extents.advance_extents_gen_from(prev_ext_gen);
        self.extents = extents;
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.clear_reported_visible();
        true
    }

    pub(crate) fn set_row_height(&mut self, row: usize, height: f32) {
        if row >= self.measured.len() { return; }
        if height.is_finite()
            && !self.extents.has_stale()
            && !self.heights_cache.is_pending()
            && self.measured[row].to_option().is_some_and(|prev| prev.to_bits() == height.to_bits())
        {
            return;
        }
        self.set_measured_slot(row, Some(height));
        if height.is_finite() {
            self.extents.set_extent(row, f64::from(height));
        } else {
            self.sync_row_extent(row);
        }
        self.finish_reconcile_if_clean();
    }

    /// Highest `born` commit among currently mounted items, or `None` when no items are mounted.
    #[inline]
    pub(crate) fn max_mounted_born(&self) -> Option<u64> {
        self.mounted_indices()
            .filter_map(|i| self.born.get(i).copied())
            .max()
    }

    /// Whether every currently mounted item is guaranteed to mount quietly at `commit`
    /// (born strictly before `commit` and not in a view-replacing filter commit).
    #[inline]
    pub(crate) fn has_quiet_mounts_at(&self, commit: u64) -> bool {
        !self.replaced_view() && self.max_mounted_born().is_none_or(|b| b < commit)
    }

    /// Updates `self.anchor` to the first anchor-eligible visible row at `offset`, reusing any
    /// existing key `String` buffer so steady-state resize relayouts perform zero allocations.
    pub(crate) fn update_first_visible_anchor(&mut self, offset: f64) {
        if !self.anchors_at(offset) {
            self.anchor = None;
            return;
        }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        for r in first_row..rows {
            if let Some(i) = self.row_item_range(r).find(|&i| !self.is_row_no_anchor(i)) {
                let row_start = pad + self.prefix(r);
                let key = self.keys[i].as_str();
                match &mut self.anchor {
                    Some((buf, pos)) => {
                        if buf.as_str() != key {
                            buf.clear();
                            buf.push_str(key);
                        }
                        *pos = row_start;
                    }
                    slot => *slot = Some((key.to_owned(), row_start)),
                }
                return;
            }
        }
        self.anchor = None;
    }
}
