//! Grid-item `aspect_ratio` transfer.

use taffy::geometry::{Line, Size};
use taffy::style::{
    AlignSelf, BoxGenerationMode, CoreStyle, Dimension, ExpandedDimension,
    ExpandedLengthPercentageAuto, GridItemStyle, GridPlacement, LengthPercentageAuto,
};
use taffy::util::{MaybeMath, MaybeResolve};

use super::{
    axis, axis_mut, border_box_floor, forward_style_methods, impl_core_style_passthrough, no_calc,
};
use crate::style::CompactStyle;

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
    let def_exp = if def_is_width { w_exp } else { h_exp };
    let (def_min, def_max) = (axis(raw_min, def_is_width), axis(raw_max, def_is_width));
    let transfer = |v: f32| if def_is_width { v / ratio } else { v * ratio };
    let min_v = def_min.maybe_resolve(None, no_calc);
    let max_v = def_max.maybe_resolve(None, no_calc);
    if let ExpandedDimension::Length(len) = def_exp
        && (def_min.is_auto() || min_v.is_some())
        && (def_max.is_auto() || max_v.is_some())
    {
        let clamped = len.maybe_clamp(min_v, max_v).max(pb);
        let mut size = raw_size;
        *axis_mut(&mut size, !def_is_width) = Dimension::length(transfer(clamped));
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
        let target = axis_mut(&mut max_size, !def_is_width);
        changed |= tighten_lpa(target, transfer(m.maybe_max(min_v).max(pb)), true);
    }
    if let Some(m) = min_v {
        let target = axis_mut(&mut min_size, !def_is_width);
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
