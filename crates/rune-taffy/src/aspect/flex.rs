//! Flex-item `aspect_ratio` transfer.

use taffy::geometry::Size;
use taffy::style::{
    BoxGenerationMode, BoxSizing, CoreStyle, Dimension, Direction, ExpandedDimension, FlexDirection,
    LengthPercentageAuto, Overflow,
};
use taffy::tree::SizingMode;
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use super::{
    ContainerCtx, axis, axis_mut, border_box_floor, container_aspect_override, no_calc, round_dim,
    round_lpa,
};
use crate::style::CompactStyle;

/// Overridden flex-item fields for a flex child with `aspect_ratio`.
#[derive(Clone, Copy)]
pub(crate) struct FlexAspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) flex_basis: Dimension,
    pub(crate) aspect_ratio: Option<f32>,
}

#[inline(always)]
fn is_row(dir: FlexDirection) -> bool {
    matches!(dir, FlexDirection::Row | FlexDirection::RowReverse)
}

#[inline(always)]
fn main_of<T>(s: Size<T>, dir: FlexDirection) -> T {
    axis(s, is_row(dir))
}

#[inline(always)]
fn cross_of<T>(s: Size<T>, dir: FlexDirection) -> T {
    axis(s, !is_row(dir))
}

#[inline(always)]
fn set_main<T>(s: &mut Size<T>, dir: FlexDirection, val: T) {
    *axis_mut(s, is_row(dir)) = val;
}

#[inline(always)]
fn with_main<T>(mut s: Size<T>, dir: FlexDirection, val: T) -> Size<T> {
    set_main(&mut s, dir, val);
    s
}

#[inline(always)]
fn apply_aspect(s: Size<Option<f32>>, ratio: Option<f32>) -> Size<Option<f32>> {
    let Some(r) = ratio else { return s };
    match (s.width, s.height) {
        (Some(w), None) => Size {
            width: Some(w),
            height: Some(w / r),
        },
        (None, Some(h)) => Size {
            width: Some(h * r),
            height: Some(h),
        },
        _ => s,
    }
}

/// Rounds `v` to the nearest whole length (as [`round_dim`] does) when `round` is set.
#[inline(always)]
fn round_if(v: f32, round: bool) -> f32 {
    if round { (v + 0.5).floor() } else { v }
}

/// Computes a flex container's `(dir, node_inner_size, percent_resolution_size)`, mirroring
/// Taffy 0.15's `compute_flexbox_layout` + `compute_constants`. Called only when a flex item
/// actually has `aspect_ratio: Some(_)`.
#[inline]
fn flex_parent_resolution(
    style: &CompactStyle,
    ctx: ContainerCtx,
) -> (FlexDirection, Size<Option<f32>>, Size<Option<f32>>) {
    let dir = style.flex_direction();
    let parent_size = ctx.parent_size;
    let padding = style.padding().resolve_or_zero(parent_size.width, no_calc);
    let border = style.border().resolve_or_zero(parent_size.width, no_calc);
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment = if style.box_sizing() == BoxSizing::ContentBox {
        padding_border_sum
    } else {
        Size::ZERO
    };

    let ov = container_aspect_override(style, parent_size, ctx.known_dimensions, ctx.sizing_mode);
    let eff_size = ov.map_or_else(|| style.size(), |o| o.size);
    let eff_ratio = ov.map_or_else(|| style.aspect_ratio(), |o| o.aspect_ratio);

    let resolve_bound = |bound: Size<LengthPercentageAuto>| {
        apply_aspect(bound.maybe_resolve(parent_size, no_calc), eff_ratio)
            .maybe_add(box_sizing_adjustment)
    };
    let min_size = resolve_bound(style.min_size());
    let max_size = resolve_bound(style.max_size());
    let clamped_style_size = if ctx.sizing_mode == SizingMode::InherentSize {
        apply_aspect(eff_size.maybe_resolve(parent_size, no_calc), eff_ratio)
            .maybe_add(box_sizing_adjustment)
            .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let min_max_definite_size = min_size.zip_map(max_size, |min, max| match (min, max) {
        (Some(min), Some(max)) if max <= min => Some(min),
        _ => None,
    });
    let node_outer_size = ctx.known_dimensions.or(min_max_definite_size
        .or(clamped_style_size)
        .maybe_max(padding_border_sum));

    let scrollbar_gutter = style.overflow().transpose().map(|overflow| match overflow {
        Overflow::Scroll => style.scrollbar_width(),
        _ => 0.0,
    });
    let mut content_box_inset = padding + border;
    content_box_inset.bottom += scrollbar_gutter.y;
    match style.direction() {
        Direction::Ltr => content_box_inset.right += scrollbar_gutter.x,
        Direction::Rtl => content_box_inset.left += scrollbar_gutter.x,
    }
    let node_inner_size = node_outer_size.maybe_sub(content_box_inset.sum_axes());

    let known_dimensions_are_definite = ctx
        .known_dimensions_are_definite
        .zip_map(ctx.known_dimensions, |is_def, kd| is_def || kd.is_none());
    let known_main_size_is_definite = main_of(known_dimensions_are_definite, dir);
    let percent_resolution_size = if known_main_size_is_definite {
        node_inner_size
    } else {
        with_main(node_inner_size, dir, None)
    };
    (dir, node_inner_size, percent_resolution_size)
}

/// Computes the CSS-compliant aspect-ratio override for a flex child.
/// Returns `None` immediately when `child_style.aspect_ratio()` is `None`.
#[inline]
pub(crate) fn flex_child_aspect_override(
    parent_style: &CompactStyle,
    parent_ctx: ContainerCtx,
    child_style: &CompactStyle,
    round_height: bool,
) -> Option<FlexAspectOverride> {
    let ratio = child_style.aspect_ratio()?;
    if child_style.position().is_out_of_flow()
        || child_style.box_generation_mode() == BoxGenerationMode::None
    {
        return None;
    }
    let (dir, node_inner_size, percent_resolution_size) =
        flex_parent_resolution(parent_style, parent_ctx);
    let row = is_row(dir);
    let round_main = round_height && !row;
    let main_basis = main_of(percent_resolution_size, dir);
    let cross_basis = cross_of(percent_resolution_size, dir);

    let mut raw_size = child_style.size();
    let mut raw_min = child_style.min_size();
    let mut raw_max = child_style.max_size();
    let mut raw_fb = child_style.flex_basis();
    if round_height {
        raw_size.height = round_dim(raw_size.height);
        raw_min.height = round_lpa(raw_min.height);
        raw_max.height = round_lpa(raw_max.height);
        raw_fb = round_dim(raw_fb);
    }

    let res_main = main_of(raw_size, dir).maybe_resolve(main_basis, no_calc);
    let res_cross = cross_of(raw_size, dir).maybe_resolve(cross_basis, no_calc);

    match (res_main, res_cross) {
        (Some(_), Some(_)) => Some(FlexAspectOverride {
            size: raw_size,
            min_size: raw_min,
            flex_basis: raw_fb,
            aspect_ratio: None,
        }),
        (None, None) => None,
        (None, Some(cross_val)) => {
            let min_cross = cross_of(raw_min, dir).maybe_resolve(cross_basis, no_calc);
            let max_cross = cross_of(raw_max, dir).maybe_resolve(cross_basis, no_calc);
            let floor_cross = border_box_floor(child_style, node_inner_size.width, !row);
            let clamped_cross = cross_val.maybe_clamp(min_cross, max_cross).max(floor_cross);
            let mut transferred_main = if row {
                clamped_cross * ratio
            } else {
                clamped_cross / ratio
            };

            let fb_resolved = raw_fb.maybe_resolve(main_basis, no_calc);
            let fb_exp = raw_fb.expand();
            let fb_is_definite =
                fb_resolved.is_some() || matches!(fb_exp, ExpandedDimension::Stretch);
            let max_main = main_of(raw_max, dir).maybe_resolve(main_basis, no_calc);

            if fb_is_definite {
                let mut min_size = raw_min;
                let overflow = child_style.overflow();
                let overflow_main = if row { overflow.x } else { overflow.y };
                if main_of(raw_min, dir).is_auto()
                    && matches!(overflow_main, Overflow::Visible | Overflow::Clip)
                {
                    let auto_min = transferred_main.maybe_min(max_main);
                    let d = LengthPercentageAuto::length(round_if(auto_min, round_main));
                    set_main(&mut min_size, dir, d);
                }
                return Some(FlexAspectOverride {
                    size: raw_size,
                    min_size,
                    flex_basis: raw_fb,
                    aspect_ratio: None,
                });
            }

            if child_style.flex_grow() == 0.0 && child_style.flex_shrink() == 0.0 {
                let min_main = main_of(raw_min, dir).maybe_resolve(main_basis, no_calc);
                transferred_main = transferred_main.maybe_clamp(min_main, max_main);
            }
            let mut size = raw_size;
            let main_dim = Dimension::length(round_if(transferred_main, round_main));
            set_main(&mut size, dir, main_dim);

            // An unresolvable percentage flex-basis (or `content`) behaves as `content` per
            // CSS Flexbox §9.2.3.B, so Taffy should use the transferred main size as flex base size.
            let flex_basis = match fb_exp {
                ExpandedDimension::Percent(_) | ExpandedDimension::Content => Dimension::auto(),
                _ => raw_fb,
            };

            Some(FlexAspectOverride {
                size,
                min_size: raw_min,
                flex_basis,
                aspect_ratio: None,
            })
        }
        (Some(main_val), None) => {
            if child_style.flex_grow() != 0.0 || child_style.flex_shrink() != 0.0 {
                return None;
            }
            let min_main = main_of(raw_min, dir).maybe_resolve(main_basis, no_calc);
            let max_main = main_of(raw_max, dir).maybe_resolve(main_basis, no_calc);
            let floor_main = border_box_floor(child_style, node_inner_size.width, row);
            let clamped_main = main_val.maybe_clamp(min_main, max_main).max(floor_main);
            if (clamped_main - main_val).abs() == 0.0 {
                return None;
            }
            // Keep the cross dimension `Auto` so `determine_used_cross_size` still stretches
            // `align-self: stretch` items across their flex line.
            let mut size = raw_size;
            let main_dim = Dimension::length(round_if(clamped_main, round_main));
            set_main(&mut size, dir, main_dim);
            Some(FlexAspectOverride {
                size,
                min_size: raw_min,
                flex_basis: raw_fb,
                aspect_ratio: Some(ratio),
            })
        }
    }
}
