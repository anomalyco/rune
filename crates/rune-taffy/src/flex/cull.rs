//! Sound, fail-closed offscreen child culling for definite-height vertical column flex containers
//! inside scroll viewports.
//!
//! When a column flex container has a definite cross width, `NoWrap`, `Ltr`, `BorderBox`, no
//! `aspect_ratio`, start/stretch main alignment, a fixed length row gap, and `>= MIN_CULL_ROWS`
//! in-flow children whose main heights are explicit definite `Length(h)` (`flex_grow == 0.0`,
//! `flex_shrink == 0.0`, `flex_basis` `Auto` or `Length(h)`, fixed length padding/border,
//! non-auto margins, non-conflicting `min_h`/`max_h`, and deterministic cross widths):
//! - `RunMode::ComputeSize` computes the exact container size arithmetically in `O(N)` with zero
//!   child recursion.
//! - `RunMode::PerformLayout` resolves every direct child's outer `(x, y, w, h)` arithmetically
//!   and recurses into `compute_child_layout` ONLY for children intersecting `[mat_y0, mat_y1]`
//!   (plus child `0` for column baseline parity and any explicitly pinned child indices).
//!   Offscreen unpinned children receive their exact outer `Layout` and have their own layout
//!   cache cleared so entering the active window later always solves their interior cleanly.

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, BoxSizing, CompactLength,
    CoreStyle, Direction, Display, ExpandedDimension, FlexDirection, FlexWrap,
    FlexboxContainerStyle, LengthPercentage, LengthPercentageAuto, Overflow, Position,
};
use taffy::tree::{
    Baselines, Layout, LayoutInput, LayoutOutput, LayoutPartialTree, NodeId, OofCandidates,
    OofPositioningArea, RequestedAxis, RunMode, SizingMode, TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use super::resolve_normal_alignment;
use crate::scratch::{compute_scrollable_overflow_contribution, no_calc, sum_axis_gaps};
use crate::store::{RetainedSlot, SlotId};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

/// Minimum direct child count before offscreen column culling engages.
pub const MIN_SCROLL_CULL_ROWS: usize = 64;

/// Armed offscreen culling request for one eligible definite-height vertical scroll list.
#[derive(Debug, Clone)]
pub struct ScrollCullTarget {
    /// Slot of the column flex container whose direct children are definite-height rows.
    pub list_slot: SlotId,
    /// Slot of the enclosing vertical scroll viewport (`== list_slot` when direct).
    pub vp_slot: SlotId,
    /// Current vertical scroll offset of `vp_slot` in logical points (`>= 0.0`).
    pub scroll_y: f32,
    /// Overscan multiplier on `vp_h` (e.g. `1.0` keeps `[scroll_y - vp_h, scroll_y + 2 * vp_h]`).
    pub overscan_viewports: f32,
    /// Whether `vp_slot` is pinned to the bottom (`stick_bottom` pinned).
    pub pinned_bottom: bool,
    /// Sorted direct child ordinals (`0..child_count`) that must never be culled even offscreen.
    pub pinned_children: Vec<u32>,
    /// Resolved outer height of `vp_slot` captured during `vp_slot`'s `PerformLayout`.
    pub(crate) resolved_vp_h: Option<f32>,
    /// Resolved `padding.top + border.top` of `vp_slot` captured during `vp_slot`'s `PerformLayout`.
    pub(crate) vp_top_inset: f32,
    /// Outcome recorded when the culled `PerformLayout` fast path executed on `list_slot`.
    pub result: Option<ScrollCullResult>,
}

impl ScrollCullTarget {
    #[must_use]
    pub fn new(
        list_slot: SlotId,
        vp_slot: SlotId,
        scroll_y: f32,
        overscan_viewports: f32,
        pinned_bottom: bool,
        pinned_children: Vec<u32>,
    ) -> Self {
        Self {
            list_slot,
            vp_slot,
            scroll_y,
            overscan_viewports,
            pinned_bottom,
            pinned_children,
            resolved_vp_h: None,
            vp_top_inset: 0.0,
            result: None,
        }
    }
}

/// Summary recorded by [`try_compute_culled_column_layout`] when `PerformLayout` ran.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollCullResult {
    /// Resolved viewport height of `vp_slot` used to build the active window.
    pub viewport_h: f32,
    /// Top offset of `list_slot` inside `vp_slot` (`0.0` when `list_slot == vp_slot`).
    pub list_top: f32,
    /// Total resolved content height of `list_slot`.
    pub content_h: f32,
    /// Effective `scroll_y` used.
    pub scroll_y: f32,
    /// Materialized vertical range `[mat_y0, mat_y1]` in `list_slot` local coordinates.
    pub mat_y0: f32,
    pub mat_y1: f32,
    /// Inclusive start and exclusive end child ordinals intersecting `[mat_y0, mat_y1]`.
    pub active_start: u32,
    pub active_end: u32,
    /// Number of direct children whose interior layout was deferred.
    pub culled_count: u32,
}

#[inline(always)]
fn fixed_lp(d: LengthPercentage) -> Option<f32> {
    let raw = d.into_raw();
    (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()).then(|| raw.value())
}

#[inline(always)]
fn resolve_fixed_rect_lp(r: Rect<LengthPercentage>) -> Option<Rect<f32>> {
    Some(Rect {
        left: fixed_lp(r.left)?,
        right: fixed_lp(r.right)?,
        top: fixed_lp(r.top)?,
        bottom: fixed_lp(r.bottom)?,
    })
}

#[inline(always)]
fn resolve_margin_edge(v: LengthPercentageAuto, basis_w: f32) -> Option<f32> {
    let raw = v.into_raw();
    let resolved = match raw.tag() {
        CompactLength::LENGTH_TAG if raw.value().is_finite() => raw.value(),
        CompactLength::PERCENT_TAG if raw.value().is_finite() => raw.value() * basis_w,
        _ => return None,
    };
    (resolved >= 0.0).then_some(resolved)
}

#[inline(always)]
fn resolve_non_auto_margin(m: Rect<LengthPercentageAuto>, basis_w: f32) -> Option<Rect<f32>> {
    Some(Rect {
        left: resolve_margin_edge(m.left, basis_w)?,
        right: resolve_margin_edge(m.right, basis_w)?,
        top: resolve_margin_edge(m.top, basis_w)?,
        bottom: resolve_margin_edge(m.bottom, basis_w)?,
    })
}

#[inline(always)]
fn resolve_lpa_against_w(v: LengthPercentageAuto, basis_w: f32) -> Option<Option<f32>> {
    let raw = v.into_raw();
    match raw.tag() {
        CompactLength::AUTO_TAG => Some(None),
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(Some(raw.value())),
        CompactLength::PERCENT_TAG if raw.value().is_finite() => Some(Some(raw.value() * basis_w)),
        _ => None,
    }
}

#[inline(always)]
fn fixed_or_auto_lpa(v: LengthPercentageAuto) -> Option<Option<f32>> {
    let raw = v.into_raw();
    match raw.tag() {
        CompactLength::AUTO_TAG => Some(None),
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(Some(raw.value())),
        _ => None,
    }
}

#[inline(always)]
fn inset_all_auto(r: Rect<LengthPercentageAuto>) -> bool {
    r.left.is_auto() && r.right.is_auto() && r.top.is_auto() && r.bottom.is_auto()
}

struct ResolvedChild {
    w: f32,
    h: f32,
    h_definite: bool,
    margin: Rect<f32>,
    padding: Rect<f32>,
    border: Rect<f32>,
    overflow: Point<Overflow>,
    contain: taffy::style::Contain,
    align_self: AlignSelf,
}

/// Derives the exact CSS Flexbox outer border-box height of an `Auto`-height `NoWrap` horizontal
/// `FlexDirection::Row` child whose in-flow children all have deterministic fixed heights.
/// Fails closed on baseline alignment, `FlexWrap::Wrap`, `Position::Absolute`/`Fixed` children,
/// percent/auto/intrinsic child heights, `aspect_ratio`, or zero in-flow children.
#[inline]
fn derive_nowrap_row_height(
    slots: &[RetainedSlot],
    curr_children: &[u32],
    child_idx: usize,
    cs: &CompactStyle,
    pb_y: f32,
    row_inner_w: f32,
) -> Option<f32> {
    if cs.display() != Display::Flex
        || cs.flex_direction() != FlexDirection::Row
        || cs.flex_wrap() != FlexWrap::NoWrap
        || cs.flex_basis().expand() != ExpandedDimension::Auto
        || resolve_normal_alignment(cs.align_items()).keyword == AlignItemsKeyword::Baseline
    {
        return None;
    }
    let min_h = fixed_or_auto_lpa(cs.min_size().height)?;
    let max_h = fixed_or_auto_lpa(cs.max_size().height)?;
    if min_h.is_some_and(|v| v < 0.0) || max_h.is_some_and(|v| v < 0.0) {
        return None;
    }

    let slot = &slots[child_idx];
    let gc_len = slot.child_len() as usize;
    if gc_len == 0 {
        return None;
    }
    let gc_start = slot.child_start as usize;
    let grandchildren = curr_children.get(gc_start..gc_start + gc_len)?;

    let mut max_child_outer_h = 0.0f32;
    let mut in_flow_count = 0usize;
    for &gc_idx in grandchildren {
        let gs = &slots[gc_idx as usize].style;
        if gs.display() == Display::None {
            continue;
        }
        if !matches!(gs.position(), Position::Static | Position::Relative)
            || (gs.position() == Position::Relative && !inset_all_auto(gs.inset()))
            || gs.box_sizing() != BoxSizing::BorderBox
            || gs.aspect_ratio().is_some()
            || gs
                .align_self()
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        {
            return None;
        }
        let gh = match gs.size().height.expand() {
            ExpandedDimension::Length(v) if v.is_finite() && v >= 0.0 => v,
            _ => return None,
        };
        let gc_min_h = fixed_or_auto_lpa(gs.min_size().height)?;
        let gc_max_h = fixed_or_auto_lpa(gs.max_size().height)?;
        let gc_pad = gs.padding();
        let gc_bdr = gs.border();
        // Match `sizing.rs:733-735, 794` exact addition grouping (`(pad + bdr).cross_axis_sum`
        // and `child_inner_cross + (margin.top + margin.bottom)`) for 0-ULP parity.
        let gc_pb_y = (fixed_lp(gc_pad.top)? + fixed_lp(gc_bdr.top)?)
            + (fixed_lp(gc_pad.bottom)? + fixed_lp(gc_bdr.bottom)?);
        let gc_m = gs.margin();
        let margin_y = resolve_margin_edge(gc_m.top, row_inner_w)?
            + resolve_margin_edge(gc_m.bottom, row_inner_w)?;
        let gc_h = gh.maybe_clamp(gc_min_h, gc_max_h).max(gc_pb_y);
        let gc_outer_h = gc_h + margin_y;
        if !gc_outer_h.is_finite() {
            return None;
        }
        max_child_outer_h = max_child_outer_h.max(gc_outer_h);
        in_flow_count += 1;
    }
    if in_flow_count == 0 {
        return None;
    }

    // Match `align.rs::calculate_cross_size` + `determine_container_cross_size` for `!is_wrap`.
    let line_cross = max_child_outer_h.maybe_clamp(min_h.maybe_sub(pb_y), max_h.maybe_sub(pb_y));
    let h = (line_cross + pb_y).maybe_clamp(min_h, max_h).max(pb_y);
    if !h.is_finite() {
        return None;
    }
    // Fail closed when `max_height` clamps below the unclamped child cross-axis height on an
    // `Overflow::Visible` row, because overflowing children extend the column's scrollable overflow.
    if max_h.is_some() && cs.overflow().y == Overflow::Visible && (max_child_outer_h + pb_y) > h {
        return None;
    }
    Some(h)
}

#[inline(always)]
fn resolve_definite_child(
    slots: &[RetainedSlot],
    curr_children: &[u32],
    child_idx: usize,
    inner_w: f32,
    align_items: AlignItems,
) -> Option<ResolvedChild> {
    let cs = &slots[child_idx].style;
    if cs.display() == Display::None
        || !matches!(cs.position(), Position::Static | Position::Relative)
        || (cs.position() == Position::Relative && !inset_all_auto(cs.inset()))
        || cs.box_sizing() != BoxSizing::BorderBox
        || cs.direction() != Direction::Ltr
        || cs.aspect_ratio().is_some()
        || cs.flex_grow() != 0.0
        || cs.flex_shrink() != 0.0
        || cs.scrollbar_width() != 0.0
    {
        return None;
    }

    let margin = resolve_non_auto_margin(cs.margin(), inner_w)?;
    let padding = resolve_fixed_rect_lp(cs.padding())?;
    let border = resolve_fixed_rect_lp(cs.border())?;
    let pb_x = (padding.left + border.left) + (padding.right + border.right);
    let pb_y = (padding.top + border.top) + (padding.bottom + border.bottom);

    let align_self = resolve_normal_alignment(cs.align_self().unwrap_or(align_items))
        .resolve_self_relative(Direction::Ltr, Direction::Ltr, true);
    let min_w = resolve_lpa_against_w(cs.min_size().width, inner_w)?;
    let max_w = resolve_lpa_against_w(cs.max_size().width, inner_w)?;
    let margin_x = margin.left + margin.right;
    let w = match cs.size().width.expand() {
        ExpandedDimension::Length(v) if v.is_finite() => v.maybe_clamp(min_w, max_w).max(pb_x),
        ExpandedDimension::Percent(p) if p.is_finite() => {
            (inner_w * p).maybe_clamp(min_w, max_w).max(pb_x)
        }
        ExpandedDimension::Auto if align_self == AlignSelf::STRETCH => (inner_w - margin_x)
            .max(0.0)
            .maybe_clamp(min_w, max_w)
            .max(pb_x),
        ExpandedDimension::Stretch => (inner_w - margin_x)
            .max(0.0)
            .maybe_clamp(min_w, max_w)
            .max(pb_x),
        _ => return None,
    };
    if !w.is_finite() {
        return None;
    }

    let (h, h_definite) = match cs.size().height.expand() {
        ExpandedDimension::Length(v) if v.is_finite() && v >= 0.0 => {
            match cs.flex_basis().expand() {
                ExpandedDimension::Auto => {}
                ExpandedDimension::Length(fb) if fb == v => {}
                _ => return None,
            }
            if v < pb_y
                || fixed_or_auto_lpa(cs.min_size().height)?.is_some_and(|mn| mn > v)
                || fixed_or_auto_lpa(cs.max_size().height)?.is_some_and(|mx| mx < v)
            {
                return None;
            }
            (v, true)
        }
        ExpandedDimension::Auto => (
            derive_nowrap_row_height(
                slots,
                curr_children,
                child_idx,
                cs,
                pb_y,
                (w - pb_x).max(0.0),
            )?,
            false,
        ),
        _ => return None,
    };

    Some(ResolvedChild {
        w,
        h,
        h_definite,
        margin,
        padding,
        border,
        overflow: cs.overflow(),
        contain: cs.contain(),
        align_self,
    })
}

/// Records `vp_slot`'s resolved outer height and top inset on any armed [`ScrollCullTarget`]
/// targeting `node` during `PerformLayout`.
#[inline]
pub(super) fn note_viewport_height(
    targets: &mut [ScrollCullTarget],
    node: NodeId,
    vp_h: f32,
    vp_top_inset: f32,
) {
    if !vp_h.is_finite() || vp_h <= 0.0 {
        return;
    }
    let slot = SlotId::from_taffy(node);
    for t in targets {
        if t.vp_slot == slot {
            t.resolved_vp_h = Some(vp_h);
            t.vp_top_inset = vp_top_inset;
        }
    }
}

/// Attempts the fail-closed offscreen definite-height column flex fast path for `node` matching
/// `view.store.scroll_cull_targets[target_idx]`. Returns `None` on any unsupported CSS property
/// so [`super::compute_flexbox_layout`] falls back transparently to full Flexbox layout.
pub(super) fn try_compute_culled_column_layout<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
    target_idx: usize,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let child_count = view.child_count(node);
    if child_count < MIN_SCROLL_CULL_ROWS {
        return None;
    }

    let (
        padding,
        border,
        min_size,
        max_size,
        gap_y,
        align_items,
        is_scroll_container,
        list_margin_top,
    ) = {
        let style = &view.store.slots[u64::from(node) as usize].style;
        if style.display() != Display::Flex
            || style.flex_direction() != FlexDirection::Column
            || style.flex_wrap() != FlexWrap::NoWrap
            || style.direction() != Direction::Ltr
            || style.box_sizing() != BoxSizing::BorderBox
            || style.aspect_ratio().is_some()
            || style.whole_rows_column()
            || style.scrollbar_width() != 0.0
            || !matches!(
                style.justify_content().keyword,
                AlignContentKeyword::Normal
                    | AlignContentKeyword::Stretch
                    | AlignContentKeyword::Start
                    | AlignContentKeyword::FlexStart
            )
            || !matches!(
                style.align_content().keyword,
                AlignContentKeyword::Normal
                    | AlignContentKeyword::Stretch
                    | AlignContentKeyword::Start
                    | AlignContentKeyword::FlexStart
            )
        {
            return None;
        }
        let gap_y = fixed_lp(style.gap().height).filter(|&g| g >= 0.0)?;
        let padding = style
            .padding()
            .resolve_or_zero(inputs.parent_size.width, no_calc);
        let border = style
            .border()
            .resolve_or_zero(inputs.parent_size.width, no_calc);
        let min_size = style.min_size().maybe_resolve(inputs.parent_size, no_calc);
        let max_size = style.max_size().maybe_resolve(inputs.parent_size, no_calc);
        let align_items = resolve_normal_alignment(style.align_items());
        let ov = style.overflow();
        let is_scroll_container = ov.x.is_scroll_container() || ov.y.is_scroll_container();
        let list_margin_top = style
            .margin()
            .resolve_or_zero(inputs.parent_size.width, no_calc)
            .top;
        (
            padding,
            border,
            min_size,
            max_size,
            gap_y,
            align_items,
            is_scroll_container,
            list_margin_top,
        )
    };

    let content_box_inset = padding + border;
    let pb_x = content_box_inset.left + content_box_inset.right;
    let pb_y = content_box_inset.top + content_box_inset.bottom;

    let raw_w = inputs.known_dimensions.width?;
    if !raw_w.is_finite() {
        return None;
    }
    let container_w = raw_w.maybe_clamp(min_size.width, max_size.width).max(pb_x);
    let inner_w = (container_w - pb_x).max(0.0);

    // Pass 1: fail-closed validation of all direct children, exact main-axis height sum
    // (matching `sizing.rs`), and exact row-by-row accumulated end y (matching `align.rs`).
    let mut item_sum = 0.0f32;
    let mut accum_y = content_box_inset.top;
    {
        let start = view.store.slots[u64::from(node) as usize].child_start as usize;
        let children = &view.store.curr_children[start..start + child_count];
        let slots = &view.store.slots;
        let curr_children = &view.store.curr_children;
        for (order, &child_idx) in children.iter().enumerate() {
            let rc = resolve_definite_child(
                slots,
                curr_children,
                child_idx as usize,
                inner_w,
                align_items,
            )?;
            let margin_y = rc.margin.top + rc.margin.bottom;
            item_sum += rc.h + margin_y;
            let gap_before = if order == 0 { 0.0 } else { gap_y };
            accum_y += gap_before + margin_y + rc.h;
        }
    }

    let total_gap = sum_axis_gaps(gap_y, child_count);
    let content_outer_h = (item_sum + total_gap + pb_y)
        .maybe_clamp(min_size.height, max_size.height)
        .max(pb_y);
    let container_h = inputs.known_dimensions.height.unwrap_or(content_outer_h);
    let inner_h = (container_h - pb_y).max(0.0);
    let container_size = Size {
        width: container_w,
        height: container_h,
    };

    if inputs.run_mode == RunMode::ComputeSize {
        let size = match inputs.axis {
            RequestedAxis::Vertical => Size {
                width: 0.0,
                height: container_h,
            },
            RequestedAxis::Horizontal => Size {
                width: container_w,
                height: 0.0,
            },
            RequestedAxis::Both => container_size,
        };
        return Some(LayoutOutput::from_outer_size(size));
    }

    let (vp_h, list_top, scroll_y, overscan_vp, pinned_bottom) = {
        let t = &view.store.scroll_cull_targets[target_idx];
        let is_direct = t.vp_slot == t.list_slot;
        let vp_h = if is_direct {
            container_h
        } else {
            t.resolved_vp_h?
        };
        if !vp_h.is_finite() || vp_h <= 0.0 {
            return None;
        }
        let list_top = if is_direct {
            0.0
        } else {
            t.vp_top_inset + list_margin_top
        };
        (
            vp_h,
            list_top,
            t.scroll_y,
            t.overscan_viewports,
            t.pinned_bottom,
        )
    };

    let total_content_h = (accum_y + content_box_inset.bottom).max(content_outer_h);
    let eff_scroll_y = if pinned_bottom {
        (list_top + total_content_h - vp_h).max(0.0)
    } else {
        scroll_y.max(0.0)
    };
    let overscan = (vp_h * overscan_vp).max(vp_h);
    let mat_y0 = (eff_scroll_y - overscan - list_top).max(0.0);
    let mat_y1 = (eff_scroll_y + vp_h + overscan - list_top).max(0.0);
    let node_inner_size = Size {
        width: Some(inner_w),
        height: Some(inner_h),
    };

    let mut y_cursor = content_box_inset.top;
    let mut overflow_rect = Rect::ZERO;
    let mut oof_candidates = OofCandidates::new();
    let mut first_baseline = None;
    let mut active_start = child_count as u32;
    let mut active_end = 0u32;
    let mut culled_count = 0u32;
    let mut pin_cursor = 0usize;

    let has_definite_main_size =
        inputs.known_dimensions_are_definite.height && inputs.known_dimensions.height.is_some();

    for order in 0..child_count {
        let child = view.get_child_id(node, order);
        let rc = resolve_definite_child(
            &view.store.slots,
            &view.store.curr_children,
            u64::from(child) as usize,
            inner_w,
            align_items,
        )?;
        let gap_before = if order == 0 { 0.0 } else { gap_y };
        let offset_main = y_cursor + gap_before + rc.margin.top;
        let free_cross = inner_w - (rc.w + (rc.margin.left + rc.margin.right));
        let keyword = if rc.align_self.is_safe() && free_cross < 0.0 {
            AlignItemsKeyword::Start
        } else {
            rc.align_self.keyword
        };
        let cross_align_off = match keyword {
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_cross,
            AlignItemsKeyword::Center => free_cross / 2.0,
            _ => 0.0,
        };
        let offset_cross = content_box_inset.left + cross_align_off + rc.margin.left;
        y_cursor += gap_before + (rc.margin.top + rc.margin.bottom) + rc.h;

        let pinned_match = {
            let pins = &view.store.scroll_cull_targets[target_idx].pinned_children;
            while pin_cursor < pins.len() && (pins[pin_cursor] as usize) < order {
                pin_cursor += 1;
            }
            pin_cursor < pins.len() && (pins[pin_cursor] as usize) == order
        };
        let in_window = (offset_main + rc.h) >= mat_y0 && offset_main <= mat_y1;
        if in_window {
            active_start = active_start.min(order as u32);
            active_end = active_end.max((order + 1) as u32);
        }
        let location = Point {
            x: offset_cross,
            y: offset_main,
        };

        let (size, child_overflow_rect) = if in_window || order == 0 || pinned_match {
            let mut layout_output = view.compute_child_layout(
                child,
                LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    known_dimensions: Size {
                        width: Some(rc.w),
                        height: Some(rc.h),
                    },
                    known_dimensions_are_definite: Size {
                        width: true,
                        height: rc.h_definite || has_definite_main_size,
                    },
                    parent_size: node_inner_size,
                    available_space: (container_size - rc.margin.sum_axes())
                        .map(|s| s.max(0.0).into()),
                    vertical_margins_are_collapsible: Line::FALSE,
                },
            );
            let sz = layout_output.size;
            let ov = layout_output.scrollable_overflow_rect;
            if order == 0 {
                first_baseline =
                    Some(offset_main + layout_output.baselines.first.unwrap_or(sz.height));
            }
            let mut oof = layout_output.oof_candidates.take();
            if !oof.is_empty() {
                oof.translate(location);
                oof_candidates.append(&mut oof);
            }
            (sz, ov)
        } else {
            view.store.clear_slot_cache(SlotId::from_taffy(child));
            culled_count += 1;
            (
                Size {
                    width: rc.w,
                    height: rc.h,
                },
                Rect::ZERO,
            )
        };

        view.set_unrounded_layout(
            child,
            &Layout {
                order: order as u32,
                size,
                scrollable_overflow_rect: child_overflow_rect,
                scrollbar_size: Size::ZERO,
                location,
                padding: rc.padding,
                border: rc.border,
                margin: rc.margin,
            },
        );

        let contrib_loc = Point {
            x: location.x - border.left,
            y: location.y - border.top,
        };
        overflow_rect = overflow_rect.union(compute_scrollable_overflow_contribution(
            contrib_loc,
            size,
            child_overflow_rect,
            rc.overflow,
            rc.contain,
            is_scroll_container,
        ));
    }

    if is_scroll_container {
        overflow_rect.right += content_box_inset.right - border.right;
        overflow_rect.bottom += content_box_inset.bottom - border.bottom;
    }

    view.store.scroll_cull_targets[target_idx].result = Some(ScrollCullResult {
        viewport_h: vp_h,
        list_top,
        content_h: total_content_h,
        scroll_y: eff_scroll_y,
        mat_y0,
        mat_y1,
        active_start,
        active_end,
        culled_count,
    });

    let abs_area = container_size - border.sum_axes();
    let abs_offset = Point {
        x: border.left,
        y: border.top,
    };
    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_size,
        overflow_rect,
        Baselines::from_first(first_baseline),
    );
    output.oof_candidates = oof_candidates;
    output.oof_positioning_area = Some(OofPositioningArea {
        size: abs_area,
        offset: abs_offset,
    });
    Some(output)
}

#[cfg(test)]
#[path = "cull_tests.rs"]
mod cull_tests;
