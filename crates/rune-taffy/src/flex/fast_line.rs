//! Zero-scratch, stack-inline single-line `NoWrap` CSS Flexbox fast path for
//! [`super::compute_flexbox_layout`].
//!
//! Handles the dominant UI container shape (`PerformLayout`, `FlexWrap::NoWrap`, `Direction::Ltr`,
//! `BoxSizing::BorderBox`, definite outer width and height, fixed-length padding/border/gap,
//! `1..=16` in-flow `BorderBox` children with fixed margins/padding/border and no sizing keywords
//! or baseline alignment) entirely on the stack in `[FastFlexChild; 16]`, touching zero
//! [`crate::scratch::SolverScratch`] vectors and consulting [`CacheTree::cache_get`] directly
//! before recursing into child layout.
//!
//! Fails closed (`None`) on any ineligible container or child, or whenever flexible-length
//! resolution needs a lazy `MinContent` clamp or multi-iteration freeze loop, delegating cleanly
//! to [`super::compute_preliminary`].

#![forbid(unsafe_code)]

use taffy::CacheTree;
use taffy::geometry::{AbsoluteAxis, Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace,
    BoxGenerationMode, BoxSizing, CompactLength, Contain, CoreStyle, Direction, FlexDirection,
    FlexWrap, FlexboxContainerStyle, FlexboxItemStyle, JustifyContent, LengthPercentageAuto,
    Overflow, Position,
};
use taffy::style_helpers::TaffyMaxContent;
use taffy::tree::{
    Baselines, Layout, LayoutFlexboxContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    NodeId, OofCandidates, OofPositioningArea, RequestedAxis, RunMode, SizingMode,
    TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve};

use super::resolve_normal_alignment;
use crate::scratch::{
    PointAxisExt, RectAxisExt, RectAxisSumExt, SizeAxisExt, apply_alignment_fallback,
    compute_alignment_offset, compute_scrollable_overflow_contribution, dir_cross_axis,
    dir_main_axis, no_calc, overflow_auto_min, sum_axis_gaps,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

/// Maximum direct children handled inline on the stack without touching `SolverScratch`.
pub(super) const MAX_FAST_CHILDREN: usize = 16;
const BOTH_DEFINITE: Size<bool> = Size {
    width: true,
    height: true,
};

#[inline(always)]
fn fixed_len(raw: CompactLength) -> Option<f32> {
    (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()).then(|| raw.value())
}

#[inline(always)]
fn fixed_rect(r: Rect<CompactLength>) -> Option<Rect<f32>> {
    Some(Rect {
        left: fixed_len(r.left)?,
        right: fixed_len(r.right)?,
        top: fixed_len(r.top)?,
        bottom: fixed_len(r.bottom)?,
    })
}

#[inline(always)]
fn is_simple_raw(raw: CompactLength) -> bool {
    match raw.tag() {
        CompactLength::AUTO_TAG => true,
        CompactLength::LENGTH_TAG | CompactLength::PERCENT_TAG => raw.value().is_finite(),
        _ => false,
    }
}

#[inline(always)]
fn inset_all_auto(r: Rect<LengthPercentageAuto>) -> bool {
    r.left.is_auto() && r.right.is_auto() && r.top.is_auto() && r.bottom.is_auto()
}

#[inline(always)]
fn measure_cached_child_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    child: NodeId,
    input: LayoutInput,
    axis: AbsoluteAxis,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    if let Some(mut cached) = view.cache_get(child, &input) {
        if view.in_whole_rows_col {
            cached.size.height = (cached.size.height + 0.5).floor();
        }
        return cached.size.get_abs(axis);
    }
    view.compute_child_layout(child, input).size.get_abs(axis)
}

struct FastContainer {
    dir: FlexDirection,
    is_row: bool,
    border: Rect<f32>,
    content_box_inset: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    is_scroll_container: bool,
    main_gap: f32,
    cross_gap: f32,
    min_cross: Option<f32>,
    max_cross: Option<f32>,
    align_items: AlignItems,
    align_content: AlignContent,
    justify_content: JustifyContent,
    node_inner_size: Size<Option<f32>>,
    inner_main_raw: f32,
    inner_cross_raw: f32,
    outer_main_size: f32,
    outer_cross_in: f32,
    cross_pb: f32,
}

impl FastContainer {
    #[inline]
    fn extract(
        style: impl FlexboxContainerStyle,
        outer_w: f32,
        outer_h: f32,
        parent_size: Size<Option<f32>>,
    ) -> Option<Self> {
        let dir = style.flex_direction();
        let is_row = match dir {
            FlexDirection::Row => true,
            FlexDirection::Column => false,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse => return None,
        };
        if style.flex_wrap() != FlexWrap::NoWrap
            || style.direction() != Direction::Ltr
            || style.box_sizing() != BoxSizing::BorderBox
            || style.aspect_ratio().is_some()
        {
            return None;
        }
        let padding = fixed_rect(
            style
                .padding()
                .map(taffy::style::LengthPercentage::into_raw),
        )?;
        let border = fixed_rect(style.border().map(taffy::style::LengthPercentage::into_raw))?;
        let raw_gap = style.gap();
        let gap = Size {
            width: fixed_len(raw_gap.width.into_raw())?,
            height: fixed_len(raw_gap.height.into_raw())?,
        };
        let c_min = style.min_size().maybe_resolve(parent_size, no_calc);
        let c_max = style.max_size().maybe_resolve(parent_size, no_calc);
        let align_items = resolve_normal_alignment(style.align_items());
        let align_content = match style.align_content() {
            AlignContent {
                keyword: AlignContentKeyword::Normal,
                ..
            } => AlignContent::STRETCH,
            ac => ac,
        };
        let justify_content = match style.justify_content() {
            JustifyContent {
                keyword: AlignContentKeyword::Normal,
                ..
            } => JustifyContent::FLEX_START,
            jc => jc,
        };
        let overflow = style.overflow();
        let scrollbar_gutter = overflow.transpose().map(|o| match o {
            Overflow::Scroll => style.scrollbar_width(),
            _ => 0.0,
        });
        let is_scroll_container =
            overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
        let mut content_box_inset = padding + border;
        content_box_inset.bottom += scrollbar_gutter.y;
        content_box_inset.right += scrollbar_gutter.x;

        let inner_w = outer_w - content_box_inset.horizontal_axis_sum();
        let inner_h = outer_h - content_box_inset.vertical_axis_sum();
        let inner_main_raw = if is_row { inner_w } else { inner_h };
        let inner_cross_raw = if is_row { inner_h } else { inner_w };
        let outer_cross_in = if is_row { outer_h } else { outer_w };
        let main_pb = content_box_inset.main_axis_sum(dir);
        let cross_pb = content_box_inset.cross_axis_sum(dir);

        Some(Self {
            dir,
            is_row,
            border,
            content_box_inset,
            scrollbar_gutter,
            is_scroll_container,
            main_gap: gap.main_axis(dir),
            cross_gap: gap.cross_axis(dir),
            min_cross: c_min.cross_axis(dir),
            max_cross: c_max.cross_axis(dir),
            align_items,
            align_content,
            justify_content,
            node_inner_size: Size {
                width: Some(inner_w),
                height: Some(inner_h),
            },
            inner_main_raw,
            inner_cross_raw,
            outer_main_size: inner_main_raw + main_pb,
            outer_cross_in,
            cross_pb,
        })
    }
}

#[derive(Clone, Copy)]
struct FastFlexChild {
    node: NodeId,
    definite_flex_basis: Option<f32>,
    size_cross: Option<f32>,
    min_main: Option<f32>,
    min_cross: Option<f32>,
    max_main: Option<f32>,
    max_cross: Option<f32>,
    margin: Rect<f32>,
    padding: Rect<f32>,
    border: Rect<f32>,
    align_self: AlignSelf,
    overflow: Point<Overflow>,
    contain: Contain,
    scrollbar_width: f32,
    flex_grow: f32,
    flex_shrink: f32,
    flex_basis: f32,
    inner_flex_basis: f32,
    resolved_min_main: f32,
    hyp_inner_main: f32,
    target_main: f32,
    outer_target_main: f32,
    target_cross: f32,
}

impl FastFlexChild {
    const EMPTY: Self = Self {
        node: NodeId::new(0),
        definite_flex_basis: None,
        size_cross: None,
        min_main: None,
        min_cross: None,
        max_main: None,
        max_cross: None,
        margin: Rect::ZERO,
        padding: Rect::ZERO,
        border: Rect::ZERO,
        align_self: AlignSelf::STRETCH,
        overflow: Point {
            x: Overflow::Visible,
            y: Overflow::Visible,
        },
        contain: Contain::NONE,
        scrollbar_width: 0.0,
        flex_grow: 0.0,
        flex_shrink: 0.0,
        flex_basis: 0.0,
        inner_flex_basis: 0.0,
        resolved_min_main: 0.0,
        hyp_inner_main: 0.0,
        target_main: 0.0,
        outer_target_main: 0.0,
        target_cross: 0.0,
    };

    #[inline(always)]
    fn is_stretched(&self) -> bool {
        // Because `size` only contains `AUTO | LENGTH | PERCENT` and container inner size is
        // definite, `size_cross.is_none()` is equivalent to `raw_size.cross.is_auto()`.
        self.align_self == AlignSelf::STRETCH && self.size_cross.is_none()
    }

    #[inline(always)]
    fn known_dim_definiteness(&self, dir: FlexDirection, is_row: bool) -> Size<bool> {
        BOTH_DEFINITE.with_cross_axis(
            dir,
            self.is_stretched() || self.size_cross.is_some() || !is_row,
        )
    }
}

#[inline]
fn solve_single_pass_main(
    children: &mut [FastFlexChild],
    dir: FlexDirection,
    total_hyp_outer: f32,
    total_main_gap: f32,
    inner_main_raw: f32,
) -> bool {
    let used_flex_factor = total_main_gap + total_hyp_outer;
    let growing = used_flex_factor < inner_main_raw;
    let shrinking = used_flex_factor > inner_main_raw;
    if !growing && !shrinking {
        for c in children.iter_mut() {
            c.target_main = c.hyp_inner_main;
            c.outer_target_main = c.hyp_inner_main + c.margin.main_axis_sum(dir);
        }
        return true;
    }

    let mut items_used_space = 0.0f32;
    let mut sum_flex_grow = 0.0f32;
    let mut sum_flex_shrink = 0.0f32;
    let mut sum_scaled = 0.0f32;
    let mut unfrozen_mask = 0u16;
    for (idx, c) in children.iter_mut().enumerate() {
        let inner_target = c.hyp_inner_main;
        let margin_main = c.margin.main_axis_sum(dir);
        c.target_main = inner_target;
        let freeze = (c.flex_grow == 0.0 && c.flex_shrink == 0.0)
            || (growing && c.flex_basis > inner_target)
            || (shrinking && c.flex_basis < inner_target);
        if freeze {
            c.outer_target_main = inner_target + margin_main;
            items_used_space += c.outer_target_main;
        } else {
            items_used_space += c.flex_basis + margin_main;
            sum_flex_grow += c.flex_grow;
            sum_flex_shrink += c.flex_shrink;
            sum_scaled += c.inner_flex_basis * c.flex_shrink;
            unfrozen_mask |= 1u16 << idx;
        }
    }
    if unfrozen_mask == 0 {
        return true;
    }

    let used_space = total_main_gap + items_used_space;
    let initial_free_space = inner_main_raw - used_space;
    let free_space = if growing && sum_flex_grow < 1.0 {
        (initial_free_space * sum_flex_grow - total_main_gap).min(inner_main_raw - used_space)
    } else if shrinking && sum_flex_shrink < 1.0 {
        (initial_free_space * sum_flex_shrink - total_main_gap).max(inner_main_raw - used_space)
    } else {
        inner_main_raw - used_space
    };

    if free_space.is_normal() {
        if growing && sum_flex_grow > 0.0 {
            for (idx, c) in children.iter_mut().enumerate() {
                if (unfrozen_mask & (1u16 << idx)) != 0 {
                    c.target_main = c.flex_basis + free_space * (c.flex_grow / sum_flex_grow);
                }
            }
        } else if shrinking && sum_flex_shrink > 0.0 && sum_scaled > 0.0 {
            for (idx, c) in children.iter_mut().enumerate() {
                if (unfrozen_mask & (1u16 << idx)) != 0 {
                    let ssf = c.inner_flex_basis * c.flex_shrink;
                    c.target_main = c.flex_basis + free_space * (ssf / sum_scaled);
                }
            }
        }
    }

    for (idx, c) in children.iter_mut().enumerate() {
        if (unfrozen_mask & (1u16 << idx)) == 0 {
            continue;
        }
        let min_main = if c.resolved_min_main.is_nan() {
            if c.target_main.maybe_min(c.max_main) < c.flex_basis {
                return false;
            }
            (c.padding + c.border).sum_axes().main_axis(dir)
        } else {
            c.resolved_min_main
        };
        let clamped = c
            .target_main
            .maybe_clamp(Some(min_main), c.max_main)
            .max(0.0);
        if clamped != c.target_main {
            return false;
        }
        c.target_main = clamped;
        c.outer_target_main = clamped + c.margin.main_axis_sum(dir);
    }
    true
}

/// Attempts the zero-scratch stack-inline single-line `NoWrap` Flexbox fast path.
///
/// Returns `None` on any ineligible container/child or when flexible-length resolution requires
/// lazy `MinContent` clamping or multi-iteration freezing, allowing [`super::compute_flexbox_layout`]
/// to fall back transparently to [`super::compute_preliminary`].
pub(super) fn try_compute_fast_single_line_layout<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    if inputs.run_mode != RunMode::PerformLayout {
        return None;
    }
    let Size {
        width: Some(outer_w),
        height: Some(outer_h),
    } = inputs.known_dimensions
    else {
        return None;
    };
    if !inputs.known_dimensions_are_definite.width || !inputs.known_dimensions_are_definite.height {
        return None;
    }
    let child_count = view.child_count(node);
    if child_count == 0 || child_count > MAX_FAST_CHILDREN {
        return None;
    }

    let ctr = FastContainer::extract(
        view.get_flexbox_container_style(node),
        outer_w,
        outer_h,
        inputs.parent_size,
    )?;
    let (dir, is_row) = (ctr.dir, ctr.is_row);

    // Stage all children on the stack and fail closed before any child recursion or layout write.
    let mut children = [FastFlexChild::EMPTY; MAX_FAST_CHILDREN];
    for (idx, slot) in children.iter_mut().take(child_count).enumerate() {
        let child = view.get_child_id(node, idx);
        let cs = view.get_flexbox_child_style(child);
        let pos = cs.position();
        if cs.box_generation_mode() != BoxGenerationMode::Normal
            || !matches!(pos, Position::Static | Position::Relative)
            || (pos == Position::Relative && !inset_all_auto(cs.inset()))
            || cs.box_sizing() != BoxSizing::BorderBox
            || cs.aspect_ratio().is_some()
        {
            return None;
        }
        let align_self = resolve_normal_alignment(cs.align_self().unwrap_or(ctr.align_items))
            .resolve_self_relative(cs.direction(), Direction::Ltr, !is_row);
        if align_self.keyword == AlignItemsKeyword::Baseline {
            return None;
        }
        let (raw_size, raw_min, raw_max, fb_style) =
            (cs.size(), cs.min_size(), cs.max_size(), cs.flex_basis());
        if !(is_simple_raw(raw_size.width.into_raw())
            && is_simple_raw(raw_size.height.into_raw())
            && is_simple_raw(raw_min.width.into_raw())
            && is_simple_raw(raw_min.height.into_raw())
            && is_simple_raw(raw_max.width.into_raw())
            && is_simple_raw(raw_max.height.into_raw())
            && is_simple_raw(fb_style.into_raw()))
        {
            return None;
        }
        let margin = fixed_rect(cs.margin().map(LengthPercentageAuto::into_raw))?;
        let c_padding = fixed_rect(cs.padding().map(taffy::style::LengthPercentage::into_raw))?;
        let c_border = fixed_rect(cs.border().map(taffy::style::LengthPercentage::into_raw))?;
        let (flex_grow, flex_shrink) = (cs.flex_grow(), cs.flex_shrink());
        if !flex_grow.is_finite() || !flex_shrink.is_finite() {
            return None;
        }

        let size = raw_size.maybe_resolve(ctr.node_inner_size, no_calc);
        let min_size = raw_min.maybe_resolve(ctr.node_inner_size, no_calc);
        let max_size = raw_max.maybe_resolve(ctr.node_inner_size, no_calc);
        let fb_resolved = fb_style.maybe_resolve(Some(ctr.inner_main_raw), no_calc);
        let overflow = cs.overflow();
        let style_min_main = min_size
            .or(overflow.map(overflow_auto_min).into())
            .main_axis(dir);
        let pb_main = c_padding.main_axis_sum(dir) + c_border.main_axis_sum(dir);

        // Defer `MinContent` only when `size.main` bounds it (§4.5) or the child is a leaf
        // (`child_count == 0`); container children with auto main size need eager `MinContent`.
        let size_main = size.main_axis(dir);
        if style_min_main.is_none() {
            let bounded = match fb_resolved {
                Some(fb) => size_main.is_some_and(|sz| sz <= fb.max(pb_main)),
                None => size_main.is_some() || view.child_count(child) == 0,
            };
            if !bounded {
                return None;
            }
        }

        *slot = FastFlexChild {
            node: child,
            definite_flex_basis: fb_resolved.or(size.main_axis(dir).filter(|_| fb_style.is_auto())),
            size_cross: size.cross_axis(dir),
            min_main: min_size.main_axis(dir),
            min_cross: min_size.cross_axis(dir),
            max_main: max_size.main_axis(dir),
            max_cross: max_size.cross_axis(dir),
            margin,
            padding: c_padding,
            border: c_border,
            align_self,
            overflow,
            contain: cs.contain(),
            scrollbar_width: cs.scrollbar_width(),
            flex_grow,
            flex_shrink,
            resolved_min_main: style_min_main.unwrap_or(f32::NAN),
            ..FastFlexChild::EMPTY
        };
    }

    // Pass 1: resolve flex base size and hypothetical main size (zero `MinContent` probes).
    let child_parent_cross = Size::from_cross(dir, Some(ctr.inner_cross_raw));
    let main_axis = dir_main_axis(dir);
    let mut total_hyp_outer = 0.0f32;
    for c in &mut children[..child_count] {
        let raw_fb = if let Some(fb) = c.definite_flex_basis {
            fb
        } else {
            let cross_avail = AvailableSpace::Definite(
                (ctr.inner_cross_raw - c.margin.cross_axis_sum(dir))
                    .max(0.0)
                    .maybe_clamp(c.min_cross, c.max_cross),
            );
            let known_cross = if let Some(sc) = c.size_cross {
                Some(sc.maybe_clamp(c.min_cross, c.max_cross))
            } else if c.align_self == AlignSelf::STRETCH {
                cross_avail.into_option()
            } else {
                None
            };
            let measure_input = LayoutInput {
                known_dimensions: Size::NONE.with_cross_axis(dir, known_cross),
                known_dimensions_are_definite: BOTH_DEFINITE,
                parent_size: child_parent_cross,
                available_space: Size::MAX_CONTENT.with_cross_axis(dir, cross_avail),
                sizing_mode: SizingMode::ContentSize,
                axis: main_axis.into(),
                run_mode: RunMode::ComputeSize,
                vertical_margins_are_collapsible: Line::FALSE,
            };
            measure_cached_child_size(view, c.node, measure_input, main_axis)
        };

        let pb_main = c.padding.main_axis_sum(dir) + c.border.main_axis_sum(dir);
        let pb_axes_sum_main = (c.padding + c.border).sum_axes().main_axis(dir);
        let flex_basis = raw_fb.max(pb_main);
        let inner_flex_basis =
            flex_basis - c.padding.main_axis_sum(dir) - c.border.main_axis_sum(dir);
        let hyp_inner_min = if c.resolved_min_main.is_nan() {
            pb_axes_sum_main
        } else {
            c.resolved_min_main
                .maybe_max(c.min_main)
                .max(pb_axes_sum_main)
        };
        let hyp_inner = flex_basis.maybe_clamp(Some(hyp_inner_min), c.max_main);

        c.flex_basis = flex_basis;
        c.inner_flex_basis = inner_flex_basis;
        c.hyp_inner_main = hyp_inner;
        total_hyp_outer += hyp_inner + c.margin.main_axis_sum(dir);
    }

    // Pass 2: single-pass flexible-length resolution.
    let total_main_gap = sum_axis_gaps(ctr.main_gap, child_count);
    if !solve_single_pass_main(
        &mut children[..child_count],
        dir,
        total_hyp_outer,
        total_main_gap,
        ctr.inner_main_raw,
    ) {
        return None;
    }

    // Pass 3: cross-axis sizing (stretched and definite children require zero child probes).
    let line_cross_size = Some(ctr.outer_cross_in)
        .maybe_clamp(ctr.min_cross, ctr.max_cross)
        .maybe_sub(ctr.cross_pb)
        .maybe_max(0.0)
        .unwrap_or(0.0);
    let inner_cross_avail = (ctr.outer_cross_in - ctr.cross_pb).max(0.0);
    let cross_axis = dir_cross_axis(dir);

    for c in &mut children[..child_count] {
        let margin_cross = c.margin.cross_axis_sum(dir);
        let pb_cross = (c.padding + c.border).cross_axis_sum(dir);
        c.target_cross = if c.is_stretched() {
            (line_cross_size - margin_cross)
                .max(0.0)
                .maybe_clamp(c.min_cross, c.max_cross)
        } else if let Some(sc) = c.size_cross {
            sc.maybe_clamp(c.min_cross, c.max_cross).max(pb_cross)
        } else {
            let child_avail_main = (ctr.outer_main_size - c.margin.main_axis_sum(dir))
                .max(0.0)
                .into();
            let child_avail_cross =
                AvailableSpace::Definite((inner_cross_avail - margin_cross).max(0.0))
                    .maybe_clamp(c.min_cross, c.max_cross)
                    .maybe_max(pb_cross);
            let cross_input = LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: cross_axis.into(),
                known_dimensions: Size::NONE.with_main_axis(dir, Some(c.target_main)),
                known_dimensions_are_definite: c.known_dim_definiteness(dir, is_row),
                parent_size: ctr.node_inner_size,
                available_space: Size::MAX_CONTENT
                    .with_main_axis(dir, child_avail_main)
                    .with_cross_axis(dir, child_avail_cross),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            measure_cached_child_size(view, c.node, cross_input, cross_axis)
                .maybe_clamp(c.min_cross, c.max_cross)
                .max(pb_cross)
        };
    }

    // Pass 4: alignment, final PerformLayout, overflow, OOF forwarding, and baseline synthesis.
    let sum_outer_main: f32 = children[..child_count]
        .iter()
        .map(|c| c.outer_target_main)
        .sum();
    let free_main = ctr.inner_main_raw - (total_main_gap + sum_outer_main);
    let jc_mode = apply_alignment_fallback(free_main, child_count, ctr.justify_content);
    let first_offset_main =
        compute_alignment_offset(free_main, child_count, ctr.main_gap, jc_mode, false, true);
    let rest_offset_main = if child_count > 1 {
        compute_alignment_offset(free_main, child_count, ctr.main_gap, jc_mode, false, false)
    } else {
        0.0
    };

    let container_outer_cross = ctr
        .outer_cross_in
        .maybe_clamp(ctr.min_cross, ctr.max_cross)
        .max(ctr.cross_pb - ctr.scrollbar_gutter.cross_axis(dir));
    let container_inner_cross = (container_outer_cross - ctr.cross_pb).max(0.0);
    let container_size = Size::ZERO
        .with_main_axis(dir, ctr.outer_main_size)
        .with_cross_axis(dir, container_outer_cross);
    let free_lines_cross = container_inner_cross - line_cross_size;
    let ac_mode = apply_alignment_fallback(free_lines_cross, 1, ctr.align_content);
    let line_offset_cross =
        compute_alignment_offset(free_lines_cross, 1, ctr.cross_gap, ac_mode, false, true);

    let mut total_offset_main = ctr.content_box_inset.main_start(dir);
    let total_offset_cross = ctr.content_box_inset.cross_start(dir);
    let mut overflow_rect = Rect::ZERO;
    let mut candidates = OofCandidates::new();
    let mut first_vertical_baseline = None;

    for (idx, c) in children[..child_count].iter().enumerate() {
        let offset_main_item = if idx == 0 {
            first_offset_main
        } else {
            rest_offset_main
        };
        let free_cross = line_cross_size - (c.target_cross + c.margin.cross_axis_sum(dir));
        let cross_kw = if c.align_self.is_safe() && free_cross < 0.0 {
            AlignItemsKeyword::Start
        } else {
            c.align_self.keyword
        };
        let offset_cross_item = match cross_kw {
            AlignItemsKeyword::Start
            | AlignItemsKeyword::FlexStart
            | AlignItemsKeyword::Stretch => 0.0,
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_cross,
            AlignItemsKeyword::Center => free_cross / 2.0,
            AlignItemsKeyword::Baseline
            | AlignItemsKeyword::Normal
            | AlignItemsKeyword::SelfStart
            | AlignItemsKeyword::SelfEnd => unreachable!(),
        };

        let target_size = Size::ZERO
            .with_main_axis(dir, c.target_main)
            .with_cross_axis(dir, c.target_cross);
        let perform_input = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: target_size.map(Some),
            known_dimensions_are_definite: c.known_dim_definiteness(dir, is_row),
            parent_size: ctr.node_inner_size,
            available_space: (container_size - c.margin.sum_axes()).map(|s| s.max(0.0).into()),
            vertical_margins_are_collapsible: Line::FALSE,
        };
        let mut layout_output = if !view.in_whole_rows_col
            && let Some(cached) = view.cache_get(c.node, &perform_input)
        {
            cached
        } else {
            view.compute_child_layout(c.node, perform_input)
        };

        let (size, scrollable_overflow_rect) =
            (layout_output.size, layout_output.scrollable_overflow_rect);
        let offset_main = total_offset_main + offset_main_item + c.margin.main_start(dir);
        let offset_cross =
            total_offset_cross + offset_cross_item + line_offset_cross + c.margin.cross_start(dir);
        let (x, y) = if is_row {
            (offset_main, offset_cross)
        } else {
            (offset_cross, offset_main)
        };
        let location = Point { x, y };
        let sb_w = if c.overflow.y == Overflow::Scroll {
            c.scrollbar_width
        } else {
            0.0
        };
        let sb_h = if c.overflow.x == Overflow::Scroll {
            c.scrollbar_width
        } else {
            0.0
        };
        let scrollbar_size = Size {
            width: sb_w,
            height: sb_h,
        };

        view.set_unrounded_layout(
            c.node,
            &Layout {
                order: idx as u32,
                size,
                scrollable_overflow_rect,
                scrollbar_size,
                location,
                padding: c.padding,
                border: c.border,
                margin: c.margin,
            },
        );

        if idx == 0 {
            let b = layout_output.baselines.first.unwrap_or(size.height);
            let bl = if is_row {
                let inner = if c.overflow.y.is_scroll_container() {
                    b.min(size.height).max(0.0)
                } else {
                    b
                };
                offset_cross + inner
            } else {
                offset_main + b
            };
            first_vertical_baseline = Some(bl);
        }

        let mut oof = layout_output.oof_candidates.take();
        if !oof.is_empty() {
            oof.translate(location);
            candidates.append(&mut oof);
        }

        total_offset_main += offset_main_item + c.margin.main_axis_sum(dir) + size.main_axis(dir);
        let contrib_loc = Point {
            x: location.x - ctr.border.left,
            y: location.y - ctr.border.top,
        };
        overflow_rect = overflow_rect.union(compute_scrollable_overflow_contribution(
            contrib_loc,
            size,
            scrollable_overflow_rect,
            c.overflow,
            c.contain,
            ctr.is_scroll_container,
        ));
    }

    if ctr.is_scroll_container {
        overflow_rect.right +=
            ctr.content_box_inset.right - ctr.border.right - ctr.scrollbar_gutter.x;
        overflow_rect.bottom +=
            ctr.content_box_inset.bottom - ctr.border.bottom - ctr.scrollbar_gutter.y;
    }

    let abs_inset = ctr.border
        + Rect {
            left: 0.0,
            right: ctr.scrollbar_gutter.x,
            top: 0.0,
            bottom: ctr.scrollbar_gutter.y,
        };
    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_size,
        overflow_rect,
        Baselines::from_first(first_vertical_baseline),
    );
    output.oof_candidates = candidates;
    output.oof_positioning_area = Some(OofPositioningArea {
        size: container_size - abs_inset.sum_axes(),
        offset: Point {
            x: abs_inset.left,
            y: abs_inset.top,
        },
    });
    Some(output)
}
