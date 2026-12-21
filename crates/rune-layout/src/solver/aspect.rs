//! CSS Sizing 4 post-clamp `aspect_ratio` transfer helpers for containers, leaves, flex items,
//! and grid items.

use crate::geom::{AvailableSpace, Rect, Size};
use crate::length::{
    Dimension, ExpandedDimension, ExpandedLengthPercentageAuto, LengthPercentageAuto,
};
use crate::style::LayoutStyle;
use crate::types::{
    BoxGenerationMode, BoxSizing, Direction, FlexDirection, LayoutInput, Overflow, SizingMode,
};
use crate::geom::{MaybeMath, MaybeResolve, ResolveOrZero};

/// Active container context captured when entering a container node.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ContainerCtx {
    pub(crate) known_dimensions: Size<Option<f32>>,
    pub(crate) known_dimensions_are_definite: Size<bool>,
    pub(crate) parent_size: Size<Option<f32>>,
    pub(crate) sizing_mode: SizingMode,
}

impl ContainerCtx {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn new(inputs: &LayoutInput) -> Self {
        Self {
            known_dimensions: inputs.known_dimensions,
            known_dimensions_are_definite: inputs.known_dimensions_are_definite,
            parent_size: inputs.parent_size,
            sizing_mode: inputs.sizing_mode,
        }
    }
}

/// Overridden `size` and `aspect_ratio` for a leaf or container under `SizingMode::InherentSize`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Overridden flex-item fields for a flex child with `aspect_ratio`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FlexAspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) flex_basis: Dimension,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Overridden grid-item fields for a grid child with `aspect_ratio`.
#[cfg(any(feature = "css-grid", test))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GridAspectOverride {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Resolved effective sizing fields for a flex child (applying `whole_rows` height rounding and
/// CSS Sizing 4 `aspect_ratio` transfer).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FlexChildSizing {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) flex_basis: Dimension,
    pub(crate) aspect_ratio: Option<f32>,
}

/// Resolved effective sizing fields for a grid child.
#[cfg(any(feature = "css-grid", test))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GridChildSizing {
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) aspect_ratio: Option<f32>,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn axis<T>(s: Size<T>, width: bool) -> T {
    if width { s.width } else { s.height }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn axis_mut<T>(s: &mut Size<T>, width: bool) -> &mut T {
    if width { &mut s.width } else { &mut s.height }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn round_dim(d: Dimension) -> Dimension {
    match d.expand() {
        ExpandedDimension::Length(h) => Dimension::length((h + 0.5).floor()),
        _ => d,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn round_lpa(d: LengthPercentageAuto) -> LengthPercentageAuto {
    match d.expand() {
        ExpandedLengthPercentageAuto::Length(h) => LengthPercentageAuto::length((h + 0.5).floor()),
        _ => d,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn round_if(v: f32, round: bool) -> f32 {
    if round { (v + 0.5).floor() } else { v }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_opt(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite())
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_rect(r: Rect<f32>) -> Rect<f32> {
    r.map(finite_or_zero)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_rect_non_neg(r: Rect<f32>) -> Rect<f32> {
    r.map(finite_non_neg)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_sum_axes(r: Rect<f32>) -> Size<f32> {
    Size {
        width: finite_non_neg(r.left + r.right),
        height: finite_non_neg(r.top + r.bottom),
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_size_non_neg(s: Size<f32>) -> Size<f32> {
    s.map(finite_non_neg)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finite_size_opt(s: Size<Option<f32>>) -> Size<Option<f32>> {
    s.map(finite_opt)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn sanitize_min_max(
    min: Size<Option<f32>>,
    max: Size<Option<f32>>,
) -> (Size<Option<f32>>, Size<Option<f32>>) {
    let min = finite_size_opt(min);
    let max = min.zip_map(finite_size_opt(max), |lo, hi| match (lo, hi) {
        (Some(lo), Some(hi)) => Some(hi.max(lo)),
        (_, hi) => hi,
    });
    (min, max)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn sanitize_available_space(space: AvailableSpace) -> AvailableSpace {
    match space {
        AvailableSpace::Definite(v) if v.is_finite() => AvailableSpace::Definite(v),
        AvailableSpace::Definite(_) => AvailableSpace::MaxContent,
        other => other,
    }
}

#[inline]
fn pb_axis(style: &LayoutStyle, parent_width: Option<f32>, is_width: bool) -> f32 {
    let parent_width = finite_opt(parent_width);
    let padding = finite_rect_non_neg(style.padding().resolve_or_zero(parent_width));
    let border = finite_rect_non_neg(style.border().resolve_or_zero(parent_width));
    axis(finite_sum_axes(finite_rect_non_neg(padding + border)), is_width)
}

#[inline]
fn border_box_floor(style: &LayoutStyle, parent_width: Option<f32>, is_width: bool) -> f32 {
    if style.box_sizing() == BoxSizing::BorderBox {
        pb_axis(style, parent_width, is_width)
    } else {
        0.0
    }
}

#[inline]
pub(crate) fn container_aspect_override(
    style: &LayoutStyle,
    parent_size: Size<Option<f32>>,
    known_dimensions: Size<Option<f32>>,
    sizing_mode: SizingMode,
) -> Option<AspectOverride> {
    if sizing_mode != SizingMode::InherentSize {
        return None;
    }
    let ratio = style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0)?;
    let parent_size = finite_size_opt(parent_size);
    let known_dimensions = finite_size_opt(known_dimensions);
    let raw_size = style.size();
    let res_w = finite_opt(raw_size.width.maybe_resolve(parent_size.width));
    let res_h = finite_opt(raw_size.height.maybe_resolve(parent_size.height));
    let eff_w = known_dimensions.width.or(res_w);
    let eff_h = known_dimensions.height.or(res_h);
    let w_def = match (eff_w, eff_h) {
        (Some(_), Some(_)) => return Some(AspectOverride { size: raw_size, aspect_ratio: None }),
        (None, None) => return None,
        (Some(_), None) => true,
        (None, Some(_)) => false,
    };
    let is_content_box = style.box_sizing() == BoxSizing::ContentBox;
    let pb_def = pb_axis(style, parent_size.width, w_def);
    let val = if let Some(k) = axis(known_dimensions, w_def) {
        if is_content_box { (k - pb_def).max(0.0) } else { k }
    } else if w_def {
        res_w?
    } else {
        res_h?
    };
    let (min_v, max_v) = (axis(style.min_size(), w_def), axis(style.max_size(), w_def));
    let parent_axis = axis(parent_size, w_def);
    let min_r = finite_opt(min_v.maybe_resolve(parent_axis));
    let max_r = finite_opt(max_v.maybe_resolve(parent_axis))
        .map(|hi| min_r.map_or(hi, |lo| hi.max(lo)));
    let floor = if is_content_box { 0.0 } else { pb_def };
    let clamped = val.maybe_clamp(min_r, max_r).max(floor);
    let transferred = if w_def { clamped / ratio } else { clamped * ratio };
    if !transferred.is_finite() {
        return Some(AspectOverride { size: raw_size, aspect_ratio: None });
    }
    let mut size = raw_size;
    *axis_mut(&mut size, !w_def) = Dimension::length(transferred);
    Some(AspectOverride { size, aspect_ratio: None })
}

#[inline]
pub(crate) fn resolve_container_size_and_ratio(
    style: &LayoutStyle,
    ctx: ContainerCtx,
) -> (Size<Dimension>, Option<f32>) {
    match container_aspect_override(style, ctx.parent_size, ctx.known_dimensions, ctx.sizing_mode) {
        Some(ov) => (ov.size, ov.aspect_ratio),
        None => (style.size(), style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0)),
    }
}

#[inline]
fn flex_parent_resolution(
    style: &LayoutStyle,
    ctx: ContainerCtx,
) -> (FlexDirection, Size<Option<f32>>, Size<Option<f32>>) {
    let dir = style.flex_direction();
    let parent_size = finite_size_opt(ctx.parent_size);
    let known_dimensions = finite_size_opt(ctx.known_dimensions);
    let padding = finite_rect_non_neg(style.padding().resolve_or_zero(parent_size.width));
    let border = finite_rect_non_neg(style.border().resolve_or_zero(parent_size.width));
    let pb_rect = finite_rect_non_neg(padding + border);
    let pb_sum = finite_sum_axes(pb_rect);
    let adj = if style.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let (eff_size, eff_ratio) = resolve_container_size_and_ratio(style, ctx);
    let (min_size, max_size) = sanitize_min_max(
        style.min_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(eff_ratio).maybe_add(adj),
        style.max_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(eff_ratio).maybe_add(adj),
    );
    let clamped_style = if ctx.sizing_mode == SizingMode::InherentSize {
        finite_size_opt(
            eff_size
                .maybe_resolve(parent_size)
                .map(finite_opt)
                .maybe_apply_aspect_ratio(eff_ratio)
                .maybe_add(adj),
        )
        .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let mm_def = min_size.zip_map(max_size, |a, b| match (a, b) {
        (Some(a), Some(b)) if b <= a => Some(a),
        _ => None,
    });
    let node_outer = known_dimensions.or(mm_def.or(clamped_style).maybe_max(pb_sum));
    let sw = finite_non_neg(style.scrollbar_width());
    let gutter = style.overflow().transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let mut inset = pb_rect;
    inset.bottom = finite_non_neg(inset.bottom + gutter.y);
    match style.direction() {
        Direction::Ltr => inset.right = finite_non_neg(inset.right + gutter.x),
        Direction::Rtl => inset.left = finite_non_neg(inset.left + gutter.x),
    }
    let node_inner = finite_size_opt(node_outer.maybe_sub(finite_sum_axes(inset)));
    let kd_def = ctx.known_dimensions_are_definite.zip_map(known_dimensions, |d, k| d || k.is_none());
    let main_def = axis(kd_def, dir.is_row());
    let mut pct_res = node_inner;
    if !main_def {
        *axis_mut(&mut pct_res, dir.is_row()) = None;
    }
    (dir, node_inner, pct_res)
}

pub(crate) fn resolve_flex_child_sizing(
    parent_style: &LayoutStyle,
    parent_ctx: ContainerCtx,
    child_style: &LayoutStyle,
    round_height: bool,
) -> FlexChildSizing {
    let mut size = child_style.size();
    let mut min_size = child_style.min_size();
    let mut max_size = child_style.max_size();
    let mut flex_basis = child_style.flex_basis();
    let aspect_ratio = child_style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0);
    if round_height {
        size.height = round_dim(size.height);
        min_size.height = round_lpa(min_size.height);
        max_size.height = round_lpa(max_size.height);
        flex_basis = round_dim(flex_basis);
    }
    if aspect_ratio.is_some()
        && let Some(ov) = flex_child_aspect_override(parent_style, parent_ctx, child_style, round_height)
    {
        FlexChildSizing {
            size: ov.size,
            min_size: ov.min_size,
            max_size,
            flex_basis: ov.flex_basis,
            aspect_ratio: ov.aspect_ratio,
        }
    } else {
        FlexChildSizing { size, min_size, max_size, flex_basis, aspect_ratio }
    }
}

pub(crate) fn flex_child_aspect_override(
    parent_style: &LayoutStyle,
    parent_ctx: ContainerCtx,
    child_style: &LayoutStyle,
    round_height: bool,
) -> Option<FlexAspectOverride> {
    let ratio = child_style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0)?;
    if child_style.position().is_out_of_flow()
        || child_style.box_generation_mode() == BoxGenerationMode::None
    {
        return None;
    }
    let (dir, node_inner, pct_res) = flex_parent_resolution(parent_style, parent_ctx);
    let row = dir.is_row();
    let round_main = round_height && !row;
    let main_basis = axis(pct_res, row);
    let cross_basis = axis(pct_res, !row);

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
    let res_main = finite_opt(axis(raw_size, row).maybe_resolve(main_basis));
    let res_cross = finite_opt(axis(raw_size, !row).maybe_resolve(cross_basis));
    match (res_main, res_cross) {
        (Some(_), Some(_)) => Some(FlexAspectOverride {
            size: raw_size,
            min_size: raw_min,
            flex_basis: raw_fb,
            aspect_ratio: None,
        }),
        (None, None) => None,
        (None, Some(cross_val)) => {
            let min_c = finite_opt(axis(raw_min, !row).maybe_resolve(cross_basis));
            let max_c = finite_opt(axis(raw_max, !row).maybe_resolve(cross_basis))
                .map(|hi| min_c.map_or(hi, |lo| hi.max(lo)));
            let floor_c = border_box_floor(child_style, node_inner.width, !row);
            let clamped_c = cross_val.maybe_clamp(min_c, max_c).max(floor_c);
            let mut transferred = if row { clamped_c * ratio } else { clamped_c / ratio };
            if !transferred.is_finite() {
                return Some(FlexAspectOverride {
                    size: raw_size,
                    min_size: raw_min,
                    flex_basis: raw_fb,
                    aspect_ratio: None,
                });
            }
            let fb_res = finite_opt(raw_fb.maybe_resolve(main_basis));
            let fb_exp = raw_fb.expand();
            let min_m = finite_opt(axis(raw_min, row).maybe_resolve(main_basis));
            let max_m = finite_opt(axis(raw_max, row).maybe_resolve(main_basis))
                .map(|hi| min_m.map_or(hi, |lo| hi.max(lo)));
            if fb_res.is_some() || matches!(fb_exp, ExpandedDimension::Stretch) {
                let mut min_size = raw_min;
                let ov_m = if row { child_style.overflow().x } else { child_style.overflow().y };
                if axis(raw_min, row).is_auto() && matches!(ov_m, Overflow::Visible | Overflow::Clip)
                {
                    let auto_min = transferred.maybe_min(max_m);
                    *axis_mut(&mut min_size, row) =
                        LengthPercentageAuto::length(round_if(auto_min, round_main));
                }
                return Some(FlexAspectOverride {
                    size: raw_size,
                    min_size,
                    flex_basis: raw_fb,
                    aspect_ratio: None,
                });
            }
            if child_style.flex_grow() == 0.0 && child_style.flex_shrink() == 0.0 {
                transferred = transferred.maybe_clamp(min_m, max_m);
            }
            let mut size = raw_size;
            *axis_mut(&mut size, row) = Dimension::length(round_if(transferred, round_main));
            let flex_basis = match fb_exp {
                ExpandedDimension::Percent(_) | ExpandedDimension::Content => Dimension::AUTO,
                _ => raw_fb,
            };
            Some(FlexAspectOverride { size, min_size: raw_min, flex_basis, aspect_ratio: None })
        }
        (Some(main_val), None) => {
            if child_style.flex_grow() != 0.0 || child_style.flex_shrink() != 0.0 {
                return None;
            }
            let min_m = finite_opt(axis(raw_min, row).maybe_resolve(main_basis));
            let max_m = finite_opt(axis(raw_max, row).maybe_resolve(main_basis))
                .map(|hi| min_m.map_or(hi, |lo| hi.max(lo)));
            let floor_m = border_box_floor(child_style, node_inner.width, row);
            let clamped_m = main_val.maybe_clamp(min_m, max_m).max(floor_m);
            let transferred = if row { clamped_m / ratio } else { clamped_m * ratio };
            if !transferred.is_finite() {
                return Some(FlexAspectOverride {
                    size: raw_size,
                    min_size: raw_min,
                    flex_basis: raw_fb,
                    aspect_ratio: None,
                });
            }
            if (clamped_m - main_val).abs() == 0.0 {
                return None;
            }
            let mut size = raw_size;
            *axis_mut(&mut size, row) = Dimension::length(round_if(clamped_m, round_main));
            Some(FlexAspectOverride {
                size,
                min_size: raw_min,
                flex_basis: raw_fb,
                aspect_ratio: Some(ratio),
            })
        }
    }
}

#[cfg(any(feature = "css-grid", test))]
pub(crate) fn resolve_grid_child_sizing(child_style: &LayoutStyle) -> GridChildSizing {
    if let Some(ov) = grid_child_aspect_override(child_style) {
        GridChildSizing {
            size: ov.size,
            min_size: ov.min_size,
            max_size: ov.max_size,
            aspect_ratio: ov.aspect_ratio,
        }
    } else {
        GridChildSizing {
            size: child_style.size(),
            min_size: child_style.min_size(),
            max_size: child_style.max_size(),
            aspect_ratio: child_style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0),
        }
    }
}

#[cfg(any(feature = "css-grid", test))]
pub(crate) fn grid_child_aspect_override(child_style: &LayoutStyle) -> Option<GridAspectOverride> {
    let ratio = child_style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0)?;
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
    let w_def = matches!(w_exp, ExpandedDimension::Length(v) | ExpandedDimension::Percent(v) if v.is_finite());
    let h_def = matches!(h_exp, ExpandedDimension::Length(v) | ExpandedDimension::Percent(v) if v.is_finite());
    let def_w = match (w_def, h_def) {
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
    let pb = border_box_floor(child_style, None, def_w);
    let def_exp = if def_w { w_exp } else { h_exp };
    let (def_min, def_max) = (axis(raw_min, def_w), axis(raw_max, def_w));
    let transfer = |v: f32| if def_w { v / ratio } else { v * ratio };
    let min_v = finite_opt(def_min.maybe_resolve(None));
    let max_v = finite_opt(def_max.maybe_resolve(None))
        .map(|hi| min_v.map_or(hi, |lo| hi.max(lo)));
    if let ExpandedDimension::Length(len) = def_exp
        && len.is_finite()
        && (def_min.is_auto() || min_v.is_some())
        && (def_max.is_auto() || max_v.is_some())
    {
        let clamped = len.maybe_clamp(min_v, max_v).max(pb);
        let transferred = transfer(clamped);
        let mut size = raw_size;
        if transferred.is_finite() {
            *axis_mut(&mut size, !def_w) = Dimension::length(transferred);
        }
        return Some(GridAspectOverride {
            size,
            min_size: raw_min,
            max_size: raw_max,
            aspect_ratio: None,
        });
    }
    let mut min_size = raw_min;
    let mut max_size = raw_max;
    let mut changed = false;
    if let Some(m) = max_v {
        let transferred = transfer(m.maybe_max(min_v).max(pb));
        if transferred.is_finite() {
            changed |= tighten_lpa(axis_mut(&mut max_size, !def_w), transferred, true);
        }
    }
    if let Some(m) = min_v {
        let transferred = transfer(m.max(pb));
        if transferred.is_finite() {
            changed |= tighten_lpa(axis_mut(&mut min_size, !def_w), transferred, false);
        }
    }
    changed.then_some(GridAspectOverride {
        size: raw_size,
        min_size,
        max_size,
        aspect_ratio: Some(ratio),
    })
}

#[cfg(any(feature = "css-grid", test))]
#[inline]
fn tighten_lpa(target: &mut LengthPercentageAuto, transferred: f32, is_max: bool) -> bool {
    if !transferred.is_finite() {
        return false;
    }
    let replace = match target.expand() {
        ExpandedLengthPercentageAuto::Auto => true,
        ExpandedLengthPercentageAuto::Length(existing) => {
            !existing.is_finite() || if is_max { transferred < existing } else { transferred > existing }
        }
        _ => false,
    };
    if replace {
        *target = LengthPercentageAuto::length(transferred);
    }
    replace
}
