//! CSS Sizing 4 / Flexbox aspect-ratio transfer after min/max clamping.
//!
//! Upstream Taffy 0.15 applies `aspect_ratio` to resolved `size()` before clamping by
//! `min_size`/`max_size` (both in `generate_anonymous_flex_items` and in `compute_leaf_layout`),
//! and transfers `min_size`/`max_size` even when both axes (or `flex_basis` and the cross axis)
//! are definite. These wrappers pre-clamp the ratio-determining axis and resolve the transferred
//! dimension before Taffy sees `size()`, with zero extra work for elements without `aspect_ratio`.

#![forbid(unsafe_code)]

use taffy::geometry::Size;
use taffy::style::{
    AlignContent, AlignItems, AvailableSpace, BlockContainerStyle, BoxSizing, CoreStyle,
    Dimension, ExpandedDimension, ExpandedLengthPercentageAuto, FlexDirection, FlexWrap,
    FlexboxContainerStyle, GridAutoFlow, GridContainerStyle, JustifyContent, LengthPercentage,
    LengthPercentageAuto, TextAlign,
};
use taffy::tree::{LayoutInput, LayoutOutput, NodeId, SizingMode};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::style::CompactStyle;

mod flex;
mod grid;

pub(crate) use flex::{FlexAspectOverride, flex_child_aspect_override};
pub(crate) use grid::{GridChildStyle, grid_child_aspect_override};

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

#[inline(always)]
fn no_calc(_val: *const (), _basis: f32) -> f32 {
    0.0
}

/// The `width` (when `width`) or `height` component of `s`.
#[inline(always)]
fn axis<T>(s: Size<T>, width: bool) -> T {
    if width { s.width } else { s.height }
}

#[inline(always)]
fn axis_mut<T>(s: &mut Size<T>, width: bool) -> &mut T {
    if width { &mut s.width } else { &mut s.height }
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
        axis(padding_border_sum(style, parent_width), is_width)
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
    let val = if w_def { res_w? } else { res_h? };
    let (min_v, max_v) = (axis(style.min_size(), w_def), axis(style.max_size(), w_def));
    let parent_axis = axis(parent_size, w_def);
    let floor = border_box_floor(style, parent_size.width, w_def);
    let clamped = val
        .maybe_clamp(
            min_v.maybe_resolve(parent_axis, no_calc),
            max_v.maybe_resolve(parent_axis, no_calc),
        )
        .max(floor);
    let transfer = |v: f32| if w_def { v / ratio } else { v * ratio };
    let mut size = raw_size;
    *axis_mut(&mut size, !w_def) = Dimension::length(transfer(clamped));
    Some(AspectOverride {
        size,
        aspect_ratio: None,
    })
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
