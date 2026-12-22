//! Axis and 2D wrapped-grid helpers for [`VirtualList`](super::VirtualList).

use rune_layout::CompactStyle;
use rune_layout::prelude::{AlignContentKeyword, Display, ExpandedLengthPercentageAuto, FlexDirection, FlexWrap, GridAutoFlow, LengthPercentage, LengthPercentageAuto, Position};

use crate::El;

/// Main layout and scroll axis of a virtualized container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum VirtualAxis {
    /// Vertical rows inside a `scroll(..)` or `scroll_xy()` viewport (`El::virtual_rows`).
    #[default]
    Vertical,
    /// Horizontal columns/items inside a `scroll_x()` or `scroll_xy()` viewport (`El::virtual_cols`).
    Horizontal,
}

/// Configuration for a 2D wrapped virtual grid (`El::virtual_grid` / `El::virtual_grid_cols`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct VirtualGridSpec {
    /// Width of each grid column track in points (`0.0` when only `virtual_grid_cols` was set).
    #[doc(hidden)] pub cell_w: f32,
    /// Optional fixed column count (`El::virtual_grid_cols`); `None` derives columns from width.
    #[doc(hidden)] pub cols: Option<usize>,
}

impl VirtualGridSpec {
    #[inline]
    #[doc(hidden)] pub fn is_active(self) -> bool {
        self.cell_w > 0.0
    }

    /// Column count for an available outer container width `avail_w` (points).
    #[inline]
    #[doc(hidden)] pub fn cols_for_width(self, avail_w: f32, pad_left: f32, pad_right: f32, col_gap: f32) -> usize {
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
#[doc(hidden)] pub fn resolve_horizontal(el: &El, scroll_axes: Option<crate::el::ScrollAxes>) -> bool {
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

#[inline]
fn length_pct(p: LengthPercentage) -> f32 {
    p.resolve_to_option(None).unwrap_or(0.0)
}

#[inline]
fn length_auto(d: LengthPercentageAuto) -> Option<f32> {
    match d.expand() {
        ExpandedLengthPercentageAuto::Length(x) => Some(x),
        _ => None,
    }
}

#[inline]
fn in_flow(style: &CompactStyle) -> bool {
    style.display() != Display::None && style.position() != Position::Absolute
}

impl VirtualAxis {
    #[inline]
    fn is_main_flex(self, style: &CompactStyle) -> bool {
        style.display() == Display::Flex
            && style.flex_wrap() == FlexWrap::NoWrap
            && match self {
                Self::Horizontal => matches!(
                    style.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                ),
                Self::Vertical => matches!(
                    style.flex_direction(),
                    FlexDirection::Column | FlexDirection::ColumnReverse
                ),
            }
    }

    #[inline]
    fn size_opt(self, style: &CompactStyle) -> Option<f32> {
        let s = style.size();
        match self {
            Self::Horizontal => s.width.into_raw().resolve_to_option(None),
            Self::Vertical => s.height.into_raw().resolve_to_option(None),
        }
    }

    #[inline]
    fn min_auto(self, style: &CompactStyle) -> Option<f32> {
        let s = style.min_size();
        length_auto(match self {
            Self::Horizontal => s.width,
            Self::Vertical => s.height,
        })
    }

    #[inline]
    fn max_auto(self, style: &CompactStyle) -> Option<f32> {
        let s = style.max_size();
        length_auto(match self {
            Self::Horizontal => s.width,
            Self::Vertical => s.height,
        })
    }

    #[inline]
    fn gap_len(self, style: &CompactStyle) -> f32 {
        let g = style.gap();
        length_pct(match self {
            Self::Horizontal => g.width,
            Self::Vertical => g.height,
        })
    }

    #[inline]
    fn padding_sum(self, style: &CompactStyle) -> f32 {
        let pad = style.padding();
        match self {
            Self::Horizontal => length_pct(pad.left) + length_pct(pad.right),
            Self::Vertical => length_pct(pad.top) + length_pct(pad.bottom),
        }
    }

    #[inline]
    fn inset_pair(self, style: &CompactStyle) -> (Option<f32>, Option<f32>) {
        let inset = style.inset();
        match self {
            Self::Horizontal => (length_auto(inset.left), length_auto(inset.right)),
            Self::Vertical => (length_auto(inset.top), length_auto(inset.bottom)),
        }
    }

    #[inline]
    fn extent_bound(self, style: &CompactStyle, avail: f32) -> f32 {
        let v = self.size_opt(style).unwrap_or(avail);
        let v = self.max_auto(style).map_or(v, |m| v.min(m));
        self.min_auto(style).map_or(v, |m| v.max(m))
    }

    #[inline]
    fn flex_gap(self, style: &CompactStyle) -> f32 {
        if self.is_main_flex(style) {
            self.gap_len(style)
        } else {
            0.0
        }
    }

    #[inline]
    fn fixed_extent(self, style: &CompactStyle) -> f32 {
        if !in_flow(style) {
            return 0.0;
        }
        let min = self.min_auto(style).unwrap_or(0.0);
        if style.flex_shrink() > 0.0 {
            return min;
        }
        let v = self.size_opt(style).unwrap_or(0.0);
        self.max_auto(style).map_or(v, |m| v.min(m)).max(min)
    }

    fn child_bounds<'a>(
        self,
        style: &CompactStyle,
        scrolls: bool,
        bound: f32,
        len: usize,
        styles: impl Iterator<Item = &'a CompactStyle>,
    ) -> ChildBounds {
        if scrolls {
            return ChildBounds {
                outer: f32::INFINITY,
                inner: f32::INFINITY,
                fixed: 0.0,
                along: false,
                axis: self,
            };
        }
        let inner = bound - self.padding_sum(style);
        let along = self.is_main_flex(style);
        if !along || len < 2 {
            return ChildBounds { outer: bound, inner, fixed: 0.0, along: false, axis: self };
        }
        let mut in_flow_count = 0usize;
        let mut fixed = 0.0f32;
        for s in styles {
            if in_flow(s) {
                in_flow_count += 1;
                fixed += self.fixed_extent(s);
            }
        }
        let gaps = self.gap_len(style) * in_flow_count.saturating_sub(1) as f32;
        ChildBounds { outer: bound, inner: inner - gaps, fixed, along, axis: self }
    }
}

/// The most an element can be wide before layout (mirror of `height_bound`).
#[inline]
#[doc(hidden)] pub fn width_bound(style: &CompactStyle, avail: f32) -> f32 {
    VirtualAxis::Horizontal.extent_bound(style, avail)
}

/// The most an element can be tall before layout, so a list's first showing, which has no
/// measured viewport yet, mounts what its viewport can show rather than the window's height.
#[inline]
#[doc(hidden)] pub fn height_bound(style: &CompactStyle, avail: f32) -> f32 {
    VirtualAxis::Vertical.extent_bound(style, avail)
}

/// A row flex container's horizontal gap in points; zero for non-row or wrapping containers.
#[inline]
#[doc(hidden)] pub fn gap_x(style: &CompactStyle) -> f32 {
    VirtualAxis::Horizontal.flex_gap(style)
}

/// A column flex container's vertical gap in points; zero for non-column containers.
#[inline]
#[doc(hidden)] pub fn gap_y(style: &CompactStyle) -> f32 {
    VirtualAxis::Vertical.flex_gap(style)
}

/// Column and row gaps in points for a 2D wrapped virtual grid.
#[inline]
#[doc(hidden)] pub fn grid_gaps(style: &CompactStyle) -> (f32, f32) {
    let g = style.gap();
    (length_pct(g.width), length_pct(g.height))
}

/// Whether a 2D virtual grid's authored container style permits horizontal column windowing
/// (start-aligned `justify-content`, `GridAutoFlow::Row`, and non-negative point-valued horizontal
/// padding and column gap so column offsets stay exact when slicing tracks).
#[inline]
#[doc(hidden)] pub fn grid_col_window_style_ok(style: &CompactStyle) -> bool {
    let pad = style.padding();
    let gap = style.gap();
    matches!(
        style.justify_content().keyword(),
        AlignContentKeyword::Normal
            | AlignContentKeyword::Start
            | AlignContentKeyword::FlexStart
            | AlignContentKeyword::Stretch
    ) && style.grid_auto_flow() == GridAutoFlow::Row
        && pad.left.resolve_to_option(None).is_some_and(|v| v.is_finite() && v >= 0.0)
        && pad.right.resolve_to_option(None).is_some_and(|v| v.is_finite() && v >= 0.0)
        && gap.width.resolve_to_option(None).is_some_and(|v| v.is_finite() && v >= 0.0)
}

/// Pre-layout child extent bounds along a single axis (shared by vertical and horizontal walks).
#[doc(hidden)] pub struct ChildBounds {
    /// The parent's bound: an absolute child's insets are from its padding box.
    outer: f32,
    inner: f32,
    fixed: f32,
    along: bool,
    axis: VirtualAxis,
}

#[doc(hidden)] pub type ChildBoundsX = ChildBounds;

/// The most each child of an element whose width bound is `bound` can be wide.
#[inline]
#[doc(hidden)] pub fn child_bounds_x(
    style: &CompactStyle,
    scrolls_x: bool,
    bound: f32,
    children: &[El],
) -> ChildBoundsX {
    VirtualAxis::Horizontal.child_bounds(
        style,
        scrolls_x,
        bound,
        children.len(),
        children.iter().map(|c| &c.style),
    )
}

/// Style-only sibling of [`child_bounds_x`] for reconstructing pre-layout width bounds along a
/// committed `Node` spine without `El`s.
#[inline]
#[doc(hidden)] pub fn child_bounds_x_styles(
    style: &CompactStyle,
    scrolls_x: bool,
    bound: f32,
    children: &[&CompactStyle],
) -> ChildBoundsX {
    VirtualAxis::Horizontal.child_bounds(
        style,
        scrolls_x,
        bound,
        children.len(),
        children.iter().copied(),
    )
}

/// The most each child of an element whose bound is `bound` can be tall: what padding leaves
/// and, in a column, what siblings of fixed height and gaps don't take.
#[inline]
#[doc(hidden)] pub fn child_bounds(
    style: &CompactStyle,
    scrolls: bool,
    bound: f32,
    children: &[El],
) -> ChildBounds {
    VirtualAxis::Vertical.child_bounds(
        style,
        scrolls,
        bound,
        children.len(),
        children.iter().map(|c| &c.style),
    )
}

/// Style-only sibling of [`child_bounds`] for reconstructing pre-layout height bounds along a
/// committed `Node` spine without `El`s.
#[inline]
#[doc(hidden)] pub fn child_bounds_styles(
    style: &CompactStyle,
    scrolls: bool,
    bound: f32,
    children: &[&CompactStyle],
) -> ChildBounds {
    VirtualAxis::Vertical.child_bounds(
        style,
        scrolls,
        bound,
        children.len(),
        children.iter().copied(),
    )
}

impl ChildBounds {
    #[inline]
    pub fn of(&self, child: &El) -> f32 {
        self.of_style(&child.style)
    }

    #[inline]
    #[doc(hidden)] pub fn of_style(&self, style: &CompactStyle) -> f32 {
        let bound = if style.position() == Position::Absolute {
            match self.axis.inset_pair(style) {
                (Some(start), Some(end)) => self.outer - start - end,
                _ => f32::INFINITY,
            }
        } else if self.along && in_flow(style) {
            self.inner - (self.fixed - self.axis.fixed_extent(style))
        } else {
            self.inner
        };
        bound.max(0.0)
    }
}


impl super::VirtualList {
    #[inline]
    #[doc(hidden)] pub fn is_grid(&self) -> bool {
        self.grid_cols > 0
    }

    /// Whether 2D column windowing currently mounts a strict non-empty subset of `0..grid_cols`.
    #[inline]
    #[doc(hidden)] pub fn is_col_windowed(&self) -> bool {
        self.grid_cols > 1
            && self.grid_full_rows.is_none()
            && self.sticky_headers.is_none()
            && self.pinned_headers.is_empty()
            && !self.col_range.is_empty()
            && self.col_range.end <= self.grid_cols
            && (self.col_range.start > 0 || self.col_range.end < self.grid_cols)
    }

    /// Number of CSS grid column tracks currently mounted (`>= 1`).
    #[inline]
    #[doc(hidden)] pub fn mounted_grid_cols(&self) -> usize {
        if self.is_col_windowed() { self.col_range.len() } else { self.grid_cols.max(1) }
    }

    /// Path of the horizontal scroll/clip viewport governing 2D grid column windowing.
    #[inline]
    #[doc(hidden)] pub fn grid_scroll_x_path(&self) -> &str {
        self.grid_scroll_x_path.as_deref().unwrap_or(self.scroll_path.as_str())
    }

    #[inline]
    #[doc(hidden)] pub fn set_grid_scroll_x_path(&mut self, ext: Option<&str>) -> bool {
        if self.grid_scroll_x_path.as_deref() != ext {
            self.grid_scroll_x_path = ext.map(Box::<str>::from);
            true
        } else {
            false
        }
    }

    /// First item index of logical row `r` that lies inside the active column window (or the row's
    /// first item when not column-windowed).
    #[inline]
    pub(super) fn first_windowed_item_of_row(&self, r: usize) -> usize {
        if self.is_col_windowed() {
            r.saturating_mul(self.grid_cols).saturating_add(self.col_range.start)
        } else {
            self.first_item_of_row(r)
        }
    }

    /// Tight O(1) upper bound on currently mounted in-window items (for `shown` capacity sizing).
    #[inline]
    pub(super) fn mounted_item_count(&self) -> usize {
        if self.is_col_windowed() {
            self.mounted_row_range().len().saturating_mul(self.col_range.len())
        } else {
            self.range.len()
        }
    }

    /// Whether this list uses vertical growth-row `row_dy` presentation (`virtual_rows` /
    /// vertical `virtualize`), as opposed to horizontal lists or 2D wrapped grids whose
    /// children sit directly at their Taffy layout coordinates.
    #[inline]
    #[doc(hidden)] pub fn uses_growth_rows(&self) -> bool {
        !self.horizontal && !self.is_grid()
    }

    #[inline]
    #[doc(hidden)] pub fn pad_start(&self) -> f32 {
        if self.horizontal { self.pad_left } else { self.pad_top }
    }

    #[inline]
    #[doc(hidden)] pub fn pad_end(&self) -> f32 {
        if self.horizontal { self.pad_right } else { self.pad_bottom }
    }

    #[inline]
    #[doc(hidden)] pub fn has_grid_full_rows(&self) -> bool {
        self.grid_row_map.is_active()
    }

    #[inline]
    #[doc(hidden)] pub fn is_grid_full_row(&self, item: usize) -> bool {
        self.grid_row_map.is_full_row_item(item)
    }

    #[inline]
    #[doc(hidden)] pub fn grid_full_row_height(&self, row: usize) -> Option<f32> {
        self.grid_row_map.full_row_height(row)
    }

    /// Explicit inner width (points) applied to in-flow full-width grid rows when the container's
    /// inner width exceeds the fixed grid column tracks; `0.0` when the tracks already fill the
    /// container or this grid has no full-width rows.
    #[inline]
    #[doc(hidden)] pub fn grid_full_row_width(&self) -> f32 {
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
    #[doc(hidden)] pub fn row_count(&self) -> usize {
        self.grid_row_map.row_count(self.keys.len(), self.grid_cols)
    }

    #[inline]
    #[doc(hidden)] pub fn row_of_item(&self, item: usize) -> usize {
        self.grid_row_map.row_of_item(item, self.grid_cols)
    }

    #[inline]
    #[doc(hidden)] pub fn row_item_range(&self, row: usize) -> std::ops::Range<usize> {
        self.grid_row_map.row_item_range(row, self.keys.len(), self.grid_cols)
    }

    #[inline]
    #[doc(hidden)] pub fn first_item_of_row(&self, row: usize) -> usize {
        self.row_item_range(row).start
    }

    #[inline]
    #[doc(hidden)] pub fn item_range_of_rows(&self, rows: std::ops::Range<usize>) -> std::ops::Range<usize> {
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
    #[doc(hidden)] pub fn mounted_row_range(&self) -> std::ops::Range<usize> {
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
    #[doc(hidden)] pub fn item_offset(&self, item: usize) -> f64 {
        self.prefix(self.row_of_item(item))
    }

    #[inline]
    #[doc(hidden)] pub fn pad_start_f64(&self) -> f64 {
        f64::from(self.pad_start())
    }

    #[inline]
    #[doc(hidden)] pub fn item_extent(&self, item: usize) -> f32 {
        let r = self.row_of_item(item);
        self.extents.extent_of(r).map_or(self.estimate, |h| h as f32)
    }

    #[inline]
    #[doc(hidden)] pub fn item_extent_f64(&self, item: usize) -> f64 {
        let r = self.row_of_item(item);
        self.extents.extent_of(r).unwrap_or_else(|| f64::from(self.estimate))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_grid_cols(&mut self, cols: usize) -> bool {
        self.set_grid_layout(cols, self.grid_full_rows.clone())
    }

    #[doc(hidden)] pub fn set_grid_layout(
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
        self.col_range = 0..cols;
        self.pad_left_grid = 0.0;
        self.pad_right_grid = 0.0;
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

    #[doc(hidden)] pub fn set_row_height(&mut self, row: usize, height: f32) {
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
    #[doc(hidden)] pub fn max_mounted_born(&self) -> Option<u64> {
        self.mounted_indices()
            .filter_map(|i| self.born.get(i).copied())
            .max()
    }

    /// Whether every currently mounted item is guaranteed to mount quietly at `commit`
    /// (born strictly before `commit` and not in a view-replacing filter commit).
    #[inline]
    #[doc(hidden)] pub fn has_quiet_mounts_at(&self, commit: u64) -> bool {
        if self.initial_quiet_commit == Some(commit) {
            let q = self.initial_quiet_prefix as usize;
            return self.mounted_indices().all(|i| i < q);
        }
        !self.replaced_view() && self.max_mounted_born().is_none_or(|b| b < commit)
    }

    /// Updates `self.anchor` to the first anchor-eligible visible row at `offset` using an O(1)
    /// `RowKey` clone (inline copy or `Rc<str>` bump) with zero heap allocations.
    #[doc(hidden)] pub fn update_first_visible_anchor(&mut self, offset: f64) {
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
                self.anchor = Some((self.keys[i].clone(), row_start));
                return;
            }
        }
        self.anchor = None;
    }
}
