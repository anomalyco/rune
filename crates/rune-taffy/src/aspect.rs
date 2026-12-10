//! CSS Sizing 4 / Flexbox aspect-ratio transfer after min/max clamping.
//!
//! Upstream Taffy 0.15 applies `aspect_ratio` to resolved `size()` before clamping by
//! `min_size`/`max_size` (both in `generate_anonymous_flex_items` and in `compute_leaf_layout`),
//! and transfers `min_size`/`max_size` even when both axes (or `flex_basis` and the cross axis)
//! are definite. These wrappers pre-clamp the ratio-determining axis and resolve the transferred
//! dimension before Taffy sees `size()`, with zero extra work for elements without `aspect_ratio`.

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Size};
use taffy::style::{
    AlignContent, AlignItems, AlignSelf, AvailableSpace, BlockContainerStyle, BoxGenerationMode,
    BoxSizing, CoreStyle, Dimension, Direction, ExpandedDimension, ExpandedLengthPercentageAuto,
    FlexDirection, FlexWrap, FlexboxContainerStyle, GridAutoFlow, GridContainerStyle,
    GridItemStyle, GridPlacement, JustifyContent, LengthPercentage, LengthPercentageAuto, Overflow,
    TextAlign,
};
use taffy::tree::{LayoutInput, LayoutOutput, NodeId, SizingMode};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::style::CompactStyle;

/// Active container context saved on `LayoutStoreView` while Taffy solves a container node.
#[derive(Clone, Copy)]
pub(crate) struct ContainerCtx {
    pub(crate) node_id: NodeId,
    pub(crate) known_dimensions: Size<Option<f32>>,
    pub(crate) known_dimensions_are_definite: Size<bool>,
    pub(crate) parent_size: Size<Option<f32>>,
    pub(crate) sizing_mode: SizingMode,
}

impl ContainerCtx {
    #[inline(always)]
    pub(crate) fn new(node_id: NodeId, inputs: &LayoutInput) -> Self {
        Self {
            node_id,
            known_dimensions: inputs.known_dimensions,
            known_dimensions_are_definite: inputs.known_dimensions_are_definite,
            parent_size: inputs.parent_size,
            sizing_mode: inputs.sizing_mode,
        }
    }
}

/// Overridden `size` and `aspect_ratio` for a leaf or container under `SizingMode::InherentSize`.
#[derive(Clone, Copy)]
pub(crate) struct AspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Overridden flex-item fields for a flex child with `aspect_ratio`.
#[derive(Clone, Copy)]
pub(crate) struct FlexAspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) flex_basis: Dimension,
    pub(crate) aspect_ratio: Option<f32>,
}

#[inline(always)]
fn no_calc(_val: *const (), _basis: f32) -> f32 {
    0.0
}

#[inline(always)]
fn is_row(dir: FlexDirection) -> bool {
    matches!(dir, FlexDirection::Row | FlexDirection::RowReverse)
}

#[inline(always)]
fn main_of<T>(s: Size<T>, dir: FlexDirection) -> T {
    if is_row(dir) { s.width } else { s.height }
}

#[inline(always)]
fn cross_of<T>(s: Size<T>, dir: FlexDirection) -> T {
    if is_row(dir) { s.height } else { s.width }
}

#[inline(always)]
fn set_main<T>(s: &mut Size<T>, dir: FlexDirection, val: T) {
    if is_row(dir) {
        s.width = val;
    } else {
        s.height = val;
    }
}

#[inline(always)]
fn with_main<T>(mut s: Size<T>, dir: FlexDirection, val: T) -> Size<T> {
    set_main(&mut s, dir, val);
    s
}

#[inline(always)]
fn apply_aspect(s: Size<Option<f32>>, ratio: Option<f32>) -> Size<Option<f32>> {
    match ratio {
        Some(r) => match (s.width, s.height) {
            (Some(w), None) => Size {
                width: Some(w),
                height: Some(w / r),
            },
            (None, Some(h)) => Size {
                width: Some(h * r),
                height: Some(h),
            },
            _ => s,
        },
        None => s,
    }
}

#[inline(always)]
pub(crate) fn round_dim(d: Dimension) -> Dimension {
    match d.expand() {
        ExpandedDimension::Length(h) => Dimension::length((h + 0.5).floor()),
        _ => d,
    }
}

#[inline(always)]
pub(crate) fn round_lpa(d: LengthPercentageAuto) -> LengthPercentageAuto {
    match d.expand() {
        ExpandedLengthPercentageAuto::Length(h) => LengthPercentageAuto::length((h + 0.5).floor()),
        _ => d,
    }
}

#[inline]
fn padding_border_sum(style: &CompactStyle, parent_width: Option<f32>) -> Size<f32> {
    let padding = style.padding().resolve_or_zero(parent_width, no_calc);
    let border = style.border().resolve_or_zero(parent_width, no_calc);
    (padding + border).sum_axes()
}

#[inline]
fn border_box_floor(style: &CompactStyle, parent_width: Option<f32>, is_width: bool) -> f32 {
    if style.box_sizing() == BoxSizing::BorderBox {
        let pb = padding_border_sum(style, parent_width);
        if is_width { pb.width } else { pb.height }
    } else {
        0.0
    }
}

/// Resolves `aspect_ratio` for a standalone leaf or container under `SizingMode::InherentSize`.
/// Returns `None` when the raw style needs no adjustment.
#[inline]
pub(crate) fn container_aspect_override(
    style: &CompactStyle,
    parent_size: Size<Option<f32>>,
    known_dimensions: Size<Option<f32>>,
    sizing_mode: SizingMode,
) -> Option<AspectOverride> {
    if sizing_mode != SizingMode::InherentSize {
        return None;
    }
    let ratio = style.aspect_ratio()?;
    let raw_size = style.size();
    let res_w = raw_size.width.maybe_resolve(parent_size.width, no_calc);
    let res_h = raw_size.height.maybe_resolve(parent_size.height, no_calc);
    let eff_w = known_dimensions.width.or(res_w);
    let eff_h = known_dimensions.height.or(res_h);

    let w_def = match (eff_w, eff_h) {
        (Some(_), Some(_)) => {
            return Some(AspectOverride {
                size: raw_size,
                aspect_ratio: None,
            });
        }
        (None, None) => return None,
        (Some(_), None) => true,
        (None, Some(_)) => false,
    };
    let (val, min_v, max_v, parent_axis) = if w_def {
        (
            res_w?,
            style.min_size().width,
            style.max_size().width,
            parent_size.width,
        )
    } else {
        (
            res_h?,
            style.min_size().height,
            style.max_size().height,
            parent_size.height,
        )
    };
    let floor = border_box_floor(style, parent_size.width, w_def);
    let clamped = val
        .maybe_clamp(
            min_v.maybe_resolve(parent_axis, no_calc),
            max_v.maybe_resolve(parent_axis, no_calc),
        )
        .max(floor);
    let size = if w_def {
        Size {
            width: raw_size.width,
            height: Dimension::length(clamped / ratio),
        }
    } else {
        Size {
            width: Dimension::length(clamped * ratio),
            height: raw_size.height,
        }
    };
    Some(AspectOverride {
        size,
        aspect_ratio: None,
    })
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

    let min_size = apply_aspect(
        style.min_size().maybe_resolve(parent_size, no_calc),
        eff_ratio,
    )
    .maybe_add(box_sizing_adjustment);
    let max_size = apply_aspect(
        style.max_size().maybe_resolve(parent_size, no_calc),
        eff_ratio,
    )
    .maybe_add(box_sizing_adjustment);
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

    let res_main =
        main_of(raw_size, dir).maybe_resolve(main_of(percent_resolution_size, dir), no_calc);
    let res_cross =
        cross_of(raw_size, dir).maybe_resolve(cross_of(percent_resolution_size, dir), no_calc);

    match (res_main, res_cross) {
        (Some(_), Some(_)) => Some(FlexAspectOverride {
            size: raw_size,
            min_size: raw_min,
            flex_basis: raw_fb,
            aspect_ratio: None,
        }),
        (None, None) => None,
        (None, Some(cross_val)) => {
            let min_cross = cross_of(raw_min, dir)
                .maybe_resolve(cross_of(percent_resolution_size, dir), no_calc);
            let max_cross = cross_of(raw_max, dir)
                .maybe_resolve(cross_of(percent_resolution_size, dir), no_calc);
            let floor_cross = border_box_floor(child_style, node_inner_size.width, !row);
            let clamped_cross = cross_val.maybe_clamp(min_cross, max_cross).max(floor_cross);
            let mut transferred_main = if row {
                clamped_cross * ratio
            } else {
                clamped_cross / ratio
            };

            let fb_resolved = raw_fb.maybe_resolve(main_of(percent_resolution_size, dir), no_calc);
            let fb_exp = raw_fb.expand();
            let fb_is_definite =
                fb_resolved.is_some() || matches!(fb_exp, ExpandedDimension::Stretch);
            let max_main =
                main_of(raw_max, dir).maybe_resolve(main_of(percent_resolution_size, dir), no_calc);

            if fb_is_definite {
                let mut min_size = raw_min;
                let overflow_main = if row {
                    child_style.overflow().x
                } else {
                    child_style.overflow().y
                };
                if main_of(raw_min, dir).is_auto()
                    && matches!(overflow_main, Overflow::Visible | Overflow::Clip)
                {
                    let auto_min = transferred_main.maybe_min(max_main);
                    let d = LengthPercentageAuto::length(auto_min);
                    let d = if round_height && !row {
                        round_lpa(d)
                    } else {
                        d
                    };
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
                let min_main = main_of(raw_min, dir)
                    .maybe_resolve(main_of(percent_resolution_size, dir), no_calc);
                transferred_main = transferred_main.maybe_clamp(min_main, max_main);
            }
            let mut size = raw_size;
            let main_dim = Dimension::length(transferred_main);
            let main_dim = if round_height && !row {
                round_dim(main_dim)
            } else {
                main_dim
            };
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
            let min_main =
                main_of(raw_min, dir).maybe_resolve(main_of(percent_resolution_size, dir), no_calc);
            let max_main =
                main_of(raw_max, dir).maybe_resolve(main_of(percent_resolution_size, dir), no_calc);
            let floor_main = border_box_floor(child_style, node_inner_size.width, row);
            let clamped_main = main_val.maybe_clamp(min_main, max_main).max(floor_main);
            if (clamped_main - main_val).abs() == 0.0 {
                return None;
            }
            // Keep the cross dimension `Auto` so `determine_used_cross_size` still stretches
            // `align-self: stretch` items across their flex line.
            let mut size = raw_size;
            let main_dim = Dimension::length(clamped_main);
            let main_dim = if round_height && !row {
                round_dim(main_dim)
            } else {
                main_dim
            };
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

macro_rules! forward_style_methods {
    ($trait:path => $( $name:ident -> $ret:ty; )*) => {
        $(
            #[inline(always)]
            fn $name(&self) -> $ret {
                <crate::style::CompactStyle as $trait>::$name(self.style)
            }
        )*
    };
}
pub(crate) use forward_style_methods;

macro_rules! forward_grid_gats {
    ($target:ty => $( $gat:ident ),* $(,)?) => {
        $(
            type $gat<'a>
                = <$target as ::taffy::style::GridContainerStyle>::$gat<'a>
            where
                Self: 'a;
        )*
    };
}
pub(crate) use forward_grid_gats;

macro_rules! impl_core_style_passthrough {
    (
        $ty:ty,
        $this:ident => {
            size: $size:expr,
            min_size: $min_size:expr,
            max_size: $max_size:expr $(,)?
        }
    ) => {
        impl ::taffy::style::CoreStyle for $ty {
            type CustomIdent =
                <crate::style::CompactStyle as ::taffy::style::CoreStyle>::CustomIdent;
            crate::aspect::forward_style_methods!(::taffy::style::CoreStyle =>
                box_generation_mode -> ::taffy::style::BoxGenerationMode;
                is_block -> bool;
                is_compressible_replaced -> bool;
                is_replaced -> bool;
                box_sizing -> ::taffy::style::BoxSizing;
                direction -> ::taffy::style::Direction;
                overflow -> ::taffy::geometry::Point<::taffy::style::Overflow>;
                scrollbar_width -> f32;
                position -> ::taffy::style::Position;
                inset -> ::taffy::geometry::Rect<::taffy::style::LengthPercentageAuto>;
                margin -> ::taffy::geometry::Rect<::taffy::style::LengthPercentageAuto>;
                padding -> ::taffy::geometry::Rect<::taffy::style::LengthPercentage>;
                border -> ::taffy::geometry::Rect<::taffy::style::LengthPercentage>;
                contain -> ::taffy::style::Contain;
            );
            #[inline(always)]
            fn size(&$this) -> ::taffy::geometry::Size<::taffy::style::Dimension> {
                $size
            }
            #[inline(always)]
            fn min_size(&$this) -> ::taffy::geometry::Size<::taffy::style::LengthPercentageAuto> {
                $min_size
            }
            #[inline(always)]
            fn max_size(&$this) -> ::taffy::geometry::Size<::taffy::style::LengthPercentageAuto> {
                $max_size
            }
            #[inline(always)]
            fn aspect_ratio(&self) -> Option<f32> {
                match self.aspect {
                    Some(a) => a.aspect_ratio,
                    None => self.style.aspect_ratio(),
                }
            }
        }
    };
}
pub(crate) use impl_core_style_passthrough;

/// Thin style wrapper overriding `size` and `aspect_ratio` for leaves and containers.
#[derive(Clone, Copy)]
pub(crate) struct AspectStyle<'a> {
    pub(crate) style: &'a CompactStyle,
    pub(crate) aspect: Option<AspectOverride>,
}

impl_core_style_passthrough!(AspectStyle<'_>, self => {
    size: match self.aspect { Some(a) => a.size, None => self.style.size() },
    min_size: self.style.min_size(),
    max_size: self.style.max_size(),
});

impl FlexboxContainerStyle for AspectStyle<'_> {
    forward_style_methods!(FlexboxContainerStyle =>
        flex_direction -> FlexDirection;
        flex_wrap -> FlexWrap;
        gap -> Size<LengthPercentage>;
        align_content -> AlignContent;
        align_items -> AlignItems;
        justify_content -> JustifyContent;
    );
}

impl BlockContainerStyle for AspectStyle<'_> {
    forward_style_methods!(BlockContainerStyle =>
        text_align -> TextAlign;
        align_content -> AlignContent;
        justify_items -> AlignItems;
    );
}

impl GridContainerStyle for AspectStyle<'_> {
    forward_grid_gats!(
        CompactStyle => Repetition, TemplateTrackList, AutoTrackList, TemplateLineNames, GridTemplateAreas
    );
    forward_style_methods!(GridContainerStyle =>
        grid_template_rows -> Option<Self::TemplateTrackList<'_>>;
        grid_template_columns -> Option<Self::TemplateTrackList<'_>>;
        grid_auto_rows -> Self::AutoTrackList<'_>;
        grid_auto_columns -> Self::AutoTrackList<'_>;
        grid_auto_flow -> GridAutoFlow;
        gap -> Size<LengthPercentage>;
        align_content -> AlignContent;
        justify_content -> JustifyContent;
        align_items -> AlignItems;
        justify_items -> AlignItems;
        grid_template_areas -> Option<Self::GridTemplateAreas<'_>>;
        grid_template_area_row_count -> u16;
        grid_template_area_column_count -> u16;
        grid_template_column_names -> Option<Self::TemplateLineNames<'_>>;
        grid_template_row_names -> Option<Self::TemplateLineNames<'_>>;
    );
}

/// Overridden grid-item fields for a grid child with `aspect_ratio`.
#[derive(Clone, Copy)]
pub(crate) struct GridAspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Computes the CSS-compliant aspect-ratio override for a grid item.
/// Returns `None` immediately when `child_style.aspect_ratio()` is `None`.
#[inline]
pub(crate) fn grid_child_aspect_override(child_style: &CompactStyle) -> Option<GridAspectOverride> {
    let ratio = child_style.aspect_ratio()?;
    if child_style.position().is_out_of_flow()
        || child_style.box_generation_mode() == BoxGenerationMode::None
    {
        return None;
    }
    let raw_size = child_style.size();
    let raw_min = child_style.min_size();
    let raw_max = child_style.max_size();
    let w_exp = raw_size.width.expand();
    let h_exp = raw_size.height.expand();
    let w_def = matches!(
        w_exp,
        ExpandedDimension::Length(_) | ExpandedDimension::Percent(_)
    );
    let h_def = matches!(
        h_exp,
        ExpandedDimension::Length(_) | ExpandedDimension::Percent(_)
    );

    let def_is_width = match (w_def, h_def) {
        (true, true) => {
            return Some(GridAspectOverride {
                size: raw_size,
                min_size: raw_min,
                max_size: raw_max,
                aspect_ratio: None,
            });
        }
        (false, false) => return None,
        (true, false) => true,
        (false, true) => false,
    };
    let pb = border_box_floor(child_style, None, def_is_width);
    let (def_exp, def_min, def_max) = if def_is_width {
        (w_exp, raw_min.width, raw_max.width)
    } else {
        (h_exp, raw_min.height, raw_max.height)
    };
    let transfer = |v: f32| if def_is_width { v / ratio } else { v * ratio };
    let min_v = def_min.maybe_resolve(None, no_calc);
    let max_v = def_max.maybe_resolve(None, no_calc);
    if let ExpandedDimension::Length(len) = def_exp
        && (def_min.is_auto() || min_v.is_some())
        && (def_max.is_auto() || max_v.is_some())
    {
        let clamped = len.maybe_clamp(min_v, max_v).max(pb);
        let mut size = raw_size;
        let other = Dimension::length(transfer(clamped));
        if def_is_width {
            size.height = other;
        } else {
            size.width = other;
        }
        return Some(GridAspectOverride {
            size,
            min_size: raw_min,
            max_size: raw_max,
            aspect_ratio: None,
        });
    }
    // Percentage axis with length limits: transfer the clamped cross limit into the auto axis so
    // Taffy's `GridItem::minimum_contribution` and `known_dimensions` clamp the auto axis even
    // when its explicit max is auto or larger than the transferred bound.
    let mut min_size = raw_min;
    let mut max_size = raw_max;
    let mut changed = false;
    if let Some(m) = max_v {
        let target = if def_is_width {
            &mut max_size.height
        } else {
            &mut max_size.width
        };
        changed |= tighten_lpa(target, transfer(m.maybe_max(min_v).max(pb)), true);
    }
    if let Some(m) = min_v {
        let target = if def_is_width {
            &mut min_size.height
        } else {
            &mut min_size.width
        };
        changed |= tighten_lpa(target, transfer(m.max(pb)), false);
    }
    changed.then_some(GridAspectOverride {
        size: raw_size,
        min_size,
        max_size,
        aspect_ratio: Some(ratio),
    })
}

#[inline]
fn tighten_lpa(target: &mut LengthPercentageAuto, transferred: f32, is_max: bool) -> bool {
    let replace = match target.expand() {
        ExpandedLengthPercentageAuto::Auto => true,
        ExpandedLengthPercentageAuto::Length(existing) => {
            if is_max {
                transferred < existing
            } else {
                transferred > existing
            }
        }
        _ => false,
    };
    if replace {
        *target = LengthPercentageAuto::length(transferred);
    }
    replace
}

/// Thin style wrapper overriding grid-item sizing fields for grid children with `aspect_ratio`.
#[derive(Clone, Copy)]
pub(crate) struct GridChildStyle<'a> {
    pub(crate) style: &'a CompactStyle,
    pub(crate) aspect: Option<GridAspectOverride>,
}

impl_core_style_passthrough!(GridChildStyle<'_>, self => {
    size: match self.aspect { Some(a) => a.size, None => self.style.size() },
    min_size: match self.aspect { Some(a) => a.min_size, None => self.style.min_size() },
    max_size: match self.aspect { Some(a) => a.max_size, None => self.style.max_size() },
});

impl GridItemStyle for GridChildStyle<'_> {
    forward_style_methods!(GridItemStyle =>
        grid_row -> Line<GridPlacement<Self::CustomIdent>>;
        grid_column -> Line<GridPlacement<Self::CustomIdent>>;
        align_self -> Option<AlignSelf>;
        justify_self -> Option<AlignSelf>;
    );
}

/// Runs `taffy::compute_leaf_layout`, clamping a single definite axis against `min_size`/`max_size`
/// before transferring through `aspect_ratio` (and ignoring `aspect_ratio` when both axes are
/// definite) under `SizingMode::InherentSize`. Leaves without `aspect_ratio` forward straight to
/// `taffy::compute_leaf_layout` with no extra work.
#[inline]
pub fn compute_leaf_layout<M>(
    inputs: LayoutInput,
    style: &CompactStyle,
    measure_function: M,
) -> LayoutOutput
where
    M: FnOnce(Size<Option<f32>>, Size<AvailableSpace>) -> Size<f32>,
{
    let Some(aspect) = container_aspect_override(
        style,
        inputs.parent_size,
        inputs.known_dimensions,
        inputs.sizing_mode,
    ) else {
        return taffy::compute_leaf_layout(inputs, style, no_calc, measure_function);
    };
    let wrapped = AspectStyle {
        style,
        aspect: Some(aspect),
    };
    taffy::compute_leaf_layout(inputs, &wrapped, no_calc, measure_function)
}
