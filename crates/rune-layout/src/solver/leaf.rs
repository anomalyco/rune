//! First-party CSS leaf layout with intrinsic padding/border clamping and post-clamp `aspect_ratio`.

use crate::geom::{AvailableSpace, MaybeMath, MaybeResolve, Rect, ResolveOrZero, Size};
use crate::style::LayoutStyle;
use crate::types::{
    Baselines, BoxSizing, CollapsibleMarginSet, Direction, LayoutInput, LayoutOutput, Overflow,
    RequestedAxis, RunMode, SizingMode,
};

use super::aspect::container_aspect_override;

/// Computes layout for a leaf node, applying CSS Sizing 4 post-clamp `aspect_ratio` transfer
/// before invoking `measure_function` (always under `RunMode::PerformLayout` so callers preserve
/// measured baselines and text-layout side effects, when margins can collapse through, or when a
/// requested axis remains unresolved under `RunMode::ComputeSize`).
#[inline]
pub fn compute_leaf_layout<M>(
    inputs: LayoutInput,
    style: &LayoutStyle,
    measure_function: M,
) -> LayoutOutput
where
    M: FnOnce(Size<Option<f32>>, Size<AvailableSpace>) -> Size<f32>,
{
    let mut measure_opt = Some(measure_function);
    let mut erased = |known: Size<Option<f32>>, avail: Size<AvailableSpace>| -> Size<f32> {
        measure_opt.take().expect("measure_function called once")(known, avail)
    };
    compute_leaf_layout_inner(inputs, style, &mut erased)
}

fn compute_leaf_layout_inner(
    inputs: LayoutInput,
    style: &LayoutStyle,
    measure: &mut dyn FnMut(Size<Option<f32>>, Size<AvailableSpace>) -> Size<f32>,
) -> LayoutOutput {
    let LayoutInput { known_dimensions, parent_size, available_space, sizing_mode, run_mode, .. } =
        inputs;
    let ov = container_aspect_override(style, parent_size, known_dimensions, sizing_mode);
    let raw_size = ov.map_or_else(|| style.size(), |o| o.size);
    let aspect_ratio =
        ov.map_or_else(|| style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0), |o| o.aspect_ratio);

    let padding = style.padding().resolve_or_zero(parent_size.width);
    let border = style.border().resolve_or_zero(parent_size.width);
    let pb_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adj =
        if style.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };

    let overflow = style.overflow();
    let is_scroll = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let gutter = overflow.transpose().map(|o| if o == Overflow::Scroll { style.scrollbar_width() } else { 0.0 });
    let mut content_inset = padding + border;
    content_inset.bottom += gutter.y;
    match style.direction() {
        Direction::Ltr => content_inset.right += gutter.x,
        Direction::Rtl => content_inset.left += gutter.x,
    }
    let inset_sum = content_inset.sum_axes();

    let min_size = style
        .min_size()
        .maybe_resolve(parent_size)
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adj);
    let max_size = style
        .max_size()
        .maybe_resolve(parent_size)
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adj);

    let style_size = if sizing_mode == SizingMode::InherentSize {
        raw_size
            .maybe_resolve(parent_size)
            .maybe_apply_aspect_ratio(aspect_ratio)
            .maybe_add(box_sizing_adj)
            .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let known = known_dimensions
        .or(style_size)
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_clamp(min_size, max_size)
        .maybe_max(pb_sum);

    let (top_margin, bottom_margin, collapse_through) = leaf_collapsible_margins(
        style,
        parent_size,
        inputs.vertical_margins_are_collapsible,
        pb_sum.height,
        known.height.unwrap_or(0.0),
    );

    if run_mode == RunMode::ComputeSize && !collapse_through {
        match (inputs.axis, known.width, known.height) {
            (_, Some(w), Some(h)) => {
                return LayoutOutput::from_outer_size(Size { width: w, height: h });
            }
            (RequestedAxis::Horizontal, Some(w), None) => {
                return LayoutOutput::from_outer_size(Size { width: w, height: 0.0 });
            }
            (RequestedAxis::Vertical, None, Some(h)) => {
                return LayoutOutput::from_outer_size(Size { width: 0.0, height: h });
            }
            _ => {}
        }
    }

    // Match CSS/Taffy leaf semantics: always invoke `measure` on `PerformLayout` (even when both
    // dimensions are known) so callers record `first` baselines and retain text-layout side
    // effects, and on `ComputeSize` when `collapse_through` requires verifying intrinsic height.
    let known_for_measure = match run_mode {
        RunMode::ComputeSize => known_dimensions,
        RunMode::PerformLayout => Size::NONE,
        RunMode::PerformHiddenLayout => return LayoutOutput::HIDDEN,
    };
    let avail = Size {
        width: known
            .width
            .map(AvailableSpace::Definite)
            .unwrap_or(available_space.width)
            .maybe_clamp(min_size.width, max_size.width)
            .maybe_sub(inset_sum.width)
            .maybe_max(0.0),
        height: known
            .height
            .map(AvailableSpace::Definite)
            .unwrap_or(available_space.height)
            .maybe_clamp(min_size.height, max_size.height)
            .maybe_sub(inset_sum.height)
            .maybe_max(0.0),
    };
    let measured = measure(known_for_measure, avail);
    let measured_outer = Size {
        width: known.width.unwrap_or(measured.width + inset_sum.width),
        height: known.height.unwrap_or(measured.height + inset_sum.height),
    };
    let resolved = Size {
        width: known.width.or_else(|| {
            if known.height.is_some() { aspect_ratio.map(|r| measured_outer.height * r) } else { None }
        }),
        height: known.height.or_else(|| {
            if known.width.is_some() { aspect_ratio.map(|r| measured_outer.width / r) } else { None }
        }),
    }
    .unwrap_or(measured_outer)
    .maybe_clamp(min_size, max_size)
    .zip_map(pb_sum, f32::max);

    let overflow_rect = if is_scroll {
        Rect {
            left: 0.0,
            top: 0.0,
            right: (measured.width + padding.left + padding.right).max(0.0),
            bottom: (measured.height + padding.top + padding.bottom).max(0.0),
        }
    } else {
        Rect {
            left: 0.0,
            top: 0.0,
            right: resolved.width.max(measured.width + padding.horizontal_axis_sum()),
            bottom: resolved.height.max(measured.height + padding.vertical_axis_sum()),
        }
    };
    let (_, _, can_collapse) = leaf_collapsible_margins(
        style,
        parent_size,
        inputs.vertical_margins_are_collapsible,
        pb_sum.height,
        resolved.height,
    );
    let mut out = LayoutOutput::from_sizes_and_baselines(resolved, overflow_rect, Baselines::NONE);
    out.top_margin = top_margin;
    out.bottom_margin = bottom_margin;
    out.margins_can_collapse_through = can_collapse && measured.height == 0.0;
    out
}

#[inline]
fn leaf_collapsible_margins(
    style: &LayoutStyle,
    parent_size: Size<Option<f32>>,
    collapsible: crate::geom::Line<bool>,
    pb_h: f32,
    height: f32,
) -> (CollapsibleMarginSet, CollapsibleMarginSet, bool) {
    if !collapsible.start && !collapsible.end {
        return (CollapsibleMarginSet::ZERO, CollapsibleMarginSet::ZERO, false);
    }
    let m = style.margin().resolve_or_zero(parent_size.width);
    let top = if collapsible.start {
        CollapsibleMarginSet::from_margin(m.top)
    } else {
        CollapsibleMarginSet::ZERO
    };
    let bottom = if collapsible.end {
        CollapsibleMarginSet::from_margin(m.bottom)
    } else {
        CollapsibleMarginSet::ZERO
    };
    let collapse_through = collapsible.start
        && collapsible.end
        && pb_h == 0.0
        && height == 0.0
        && style.display() != crate::types::Display::FlowRoot
        && !style.contain().establishes_containing_block()
        && !style.overflow().x.is_scroll_container()
        && !style.overflow().y.is_scroll_container();
    (top, bottom, collapse_through)
}