//! Validate that the scrollport, its ancestor spine, and the remounted subtree can be solved in isolation.

use taffy::style::{CoreStyle, FlexboxContainerStyle, GridItemStyle, OofItemStyle, Overflow};

use crate::el::Pin;

use super::*;

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
pub(super) fn is_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
pub(super) fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

pub(super) fn fixed_box_edges_ok(st: &CompactStyle) -> Option<(f32, f32)> {
    let pad = st.padding();
    let bdr = CoreStyle::border(st);
    let mrg = CoreStyle::margin(st);
    let ins = st.inset();
    let all_ok = [pad.left, pad.right, pad.top, pad.bottom]
        .into_iter()
        .all(is_fixed_lp)
        && [bdr.left, bdr.right, bdr.top, bdr.bottom]
            .into_iter()
            .all(is_fixed_lp)
        && [mrg.left, mrg.right, mrg.top, mrg.bottom]
            .into_iter()
            .all(is_fixed_lpa)
        && [ins.left, ins.right, ins.top, ins.bottom]
            .into_iter()
            .all(is_auto_or_fixed_lpa);
    if !all_ok {
        return None;
    }
    let hx = pad.left.into_raw().value()
        + pad.right.into_raw().value()
        + bdr.left.into_raw().value()
        + bdr.right.into_raw().value();
    let hy = pad.top.into_raw().value()
        + pad.bottom.into_raw().value()
        + bdr.top.into_raw().value()
        + bdr.bottom.into_raw().value();
    Some((hx, hy))
}

#[inline]
fn inner_content_size(bl: BoxLayout) -> Option<(f32, f32)> {
    if !bl.w.is_finite()
        || bl.w < 0.0
        || !bl.h.is_finite()
        || bl.h < 0.0
        || !bl.inset.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let inner_w = (bl.w - bl.inset[0] - bl.inset[2]).max(0.0);
    let inner_h = (bl.h - bl.inset[1] - bl.inset[3]).max(0.0);
    (inner_w.is_finite() && inner_h.is_finite()).then_some((inner_w, inner_h))
}

#[inline]
fn resolve_bound_with_parent(raw: CompactLength, parent_inner: Option<f32>) -> Option<f32> {
    match raw.tag() {
        CompactLength::LENGTH_TAG if raw.value().is_finite() => Some(raw.value()),
        CompactLength::PERCENT_TAG if raw.value().is_finite() && raw.value() >= 0.0 => {
            let resolved = raw.value() * parent_inner?;
            resolved.is_finite().then_some(resolved)
        }
        _ => None,
    }
}

#[inline]
fn min_bound_preserves(d: LengthPercentageAuto, actual: f32, parent_inner: Option<f32>) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || resolve_bound_with_parent(raw, parent_inner)
            .is_some_and(|resolved| resolved <= actual + 1e-3)
}

#[inline]
fn max_bound_preserves(d: LengthPercentageAuto, actual: f32, parent_inner: Option<f32>) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || resolve_bound_with_parent(raw, parent_inner)
            .is_some_and(|resolved| resolved >= actual - 1e-3)
}

#[inline]
fn is_auto_or_definite_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || ((raw.tag() == CompactLength::LENGTH_TAG
            || (raw.tag() == CompactLength::PERCENT_TAG && raw.value() >= 0.0))
            && raw.value().is_finite())
}

#[inline]
fn is_definite_dim(d: Dimension) -> bool {
    let raw = d.into_raw();
    (raw.tag() == CompactLength::LENGTH_TAG || raw.tag() == CompactLength::PERCENT_TAG)
        && raw.value().is_finite()
}

#[inline]
fn is_auto_dim(d: Dimension) -> bool {
    d.into_raw().tag() == CompactLength::AUTO_TAG
}

#[inline]
fn is_close_positive_length(d: Dimension, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && actual.is_finite()
        && actual > 0.0
        && raw.value().is_finite()
        && (raw.value() - actual).abs() <= 1e-3
}

/// Returns `true` if `parent_idx` has any visible in-flow direct child strictly before `child_idx`.
pub(super) fn has_preceding_in_flow_sibling(
    taffy: &LayoutEngine,
    nodes: &[Node],
    parent_idx: usize,
    child_idx: usize,
) -> bool {
    let mut c = parent_idx + 1;
    while c < child_idx {
        if nodes[c].parent() == Some(parent_idx) {
            let st = taffy.style(nodes[c].taffy);
            if !nodes[c].hidden()
                && !st.position().is_out_of_flow()
                && st.display() != Display::None
            {
                return true;
            }
            let mut next = c + 1;
            while next < child_idx && nodes[next].parent().is_some_and(|p| p >= c) {
                next += 1;
            }
            c = next;
        } else {
            c += 1;
        }
    }
    false
}

/// Returns `Ok(true)` if any direct child of `parent_idx` opts into `Baseline` self-alignment,
/// or `Err(BoundaryStyle)` if a direct child's mounted style is unavailable.
fn has_baseline_child(
    taffy: &LayoutEngine,
    nodes: &[Node],
    parent_idx: usize,
) -> Result<bool, RemountBoundaryBlocker> {
    let mut c = parent_idx + 1;
    while c < nodes.len() && nodes[c].parent().is_some_and(|p| p >= parent_idx) {
        if nodes[c].parent() == Some(parent_idx) {
            let Some(cst) = taffy.mounted_style(nodes[c].id.0, nodes[c].taffy) else {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            };
            if cst
                .align_self()
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
                || GridItemStyle::justify_self(cst)
                    .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            {
                return Ok(true);
            }
            let mut next = c + 1;
            while next < nodes.len() && nodes[next].parent().is_some_and(|p| p >= c) {
                next += 1;
            }
            c = next;
        } else {
            c += 1;
        }
    }
    Ok(false)
}

/// Whether `st`'s border-box dimensions inside flex parent `parent_st` (whose proven definite
/// border-box layout is `parent_bl`) are fully determined by `parent_st` (via definite
/// length/percent, definite `flex-basis` such as `grow(..)`, or single-line cross-axis stretch)
/// without measuring `st`'s own interior content.
fn child_definite_in_flex_parent(
    st: &CompactStyle,
    bl: BoxLayout,
    parent_st: &CompactStyle,
    parent_bl: BoxLayout,
) -> bool {
    if !st.flex_grow().is_finite()
        || !st.flex_shrink().is_finite()
        || !bl.w.is_finite()
        || bl.w <= 0.0
        || !bl.h.is_finite()
        || bl.h <= 0.0
    {
        return false;
    }
    match st.position() {
        Position::Absolute => {
            let ins = st.inset();
            if !parent_st.position().is_positioned() {
                return false;
            }
            let x_ok = (is_fixed_lpa(ins.left) && is_fixed_lpa(ins.right))
                || ((is_fixed_lpa(ins.left) || is_fixed_lpa(ins.right))
                    && is_definite_dim(st.size().width));
            let y_ok = (is_fixed_lpa(ins.top) && is_fixed_lpa(ins.bottom))
                || ((is_fixed_lpa(ins.top) || is_fixed_lpa(ins.bottom))
                    && is_definite_dim(st.size().height));
            x_ok && y_ok
        }
        Position::Relative | Position::Static => {
            let Some((parent_inner_w, parent_inner_h)) = inner_content_size(parent_bl) else {
                return false;
            };
            let row_parent = matches!(
                parent_st.flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let ov = CoreStyle::overflow(st);
            let (
                main_sz,
                cross_sz,
                main_min,
                cross_min,
                main_max,
                main_ov,
                main_actual,
                cross_actual,
                parent_inner_main,
                parent_inner_cross,
            ) = if row_parent {
                (
                    st.size().width,
                    st.size().height,
                    st.min_size().width,
                    st.min_size().height,
                    st.max_size().width,
                    ov.x,
                    bl.w,
                    bl.h,
                    parent_inner_w,
                    parent_inner_h,
                )
            } else {
                (
                    st.size().height,
                    st.size().width,
                    st.min_size().height,
                    st.min_size().width,
                    st.max_size().height,
                    ov.y,
                    bl.h,
                    bl.w,
                    parent_inner_h,
                    parent_inner_w,
                )
            };
            let flex_basis = st.flex_basis();
            let main_def = is_definite_dim(flex_basis)
                || (is_auto_dim(flex_basis) && is_definite_dim(main_sz));
            let resolved_basis = if is_auto_dim(flex_basis) {
                resolve_bound_with_parent(main_sz.into_raw(), Some(parent_inner_main))
            } else {
                resolve_bound_with_parent(flex_basis.into_raw(), Some(parent_inner_main))
            };
            let main_min_ok = if main_min.into_raw().tag() == CompactLength::AUTO_TAG {
                // Flexbox §4.5 automatic minimum size (`min-size: auto`): Taffy queries child
                // MIN_CONTENT unless overflow on the parent's main axis is `Hidden | Scroll`
                // (`Overflow::Clip` is not a scroll container in Taffy 0.15) or `size`/`max-size`
                // caps the main axis AND `min-size: auto` cannot bind when interior MIN_CONTENT
                // shrinks (`flex_shrink == 0.0` and definite `flex-basis` already `>= cap`).
                let definite_cap = |raw: CompactLength| {
                    resolve_bound_with_parent(raw, Some(parent_inner_main)).is_some_and(|cap| {
                        cap <= main_actual + 1e-3
                            && st.flex_shrink() == 0.0
                            && resolved_basis.is_some_and(|basis| basis >= cap - 1e-3)
                    })
                };
                matches!(main_ov, Overflow::Hidden | Overflow::Scroll)
                    || definite_cap(main_sz.into_raw())
                    || definite_cap(main_max.into_raw())
            } else {
                min_bound_preserves(main_min, main_actual, Some(parent_inner_main))
            };
            let cross_stretched = is_auto_dim(cross_sz)
                && parent_st.flex_wrap() == FlexWrap::NoWrap
                && match st.align_self() {
                    Some(a) => a.keyword == AlignItemsKeyword::Stretch,
                    None => matches!(
                        FlexboxContainerStyle::align_items(parent_st).keyword,
                        AlignItemsKeyword::Normal | AlignItemsKeyword::Stretch
                    ),
                };
            let cross_def = is_definite_dim(cross_sz) || cross_stretched;
            main_def
                && main_min_ok
                && cross_def
                && min_bound_preserves(cross_min, cross_actual, Some(parent_inner_cross))
        }
        Position::Fixed | Position::Sticky => false,
    }
}

pub(super) fn validate_boundary_style_and_spine(
    taffy: &LayoutEngine,
    nodes: &[Node],
    old_scroll_idx: usize,
) -> Result<(), RemountBoundaryBlocker> {
    let scroll_node = &nodes[old_scroll_idx];
    let Some(st) = taffy.mounted_style(scroll_node.id.0, scroll_node.taffy) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    let ov = CoreStyle::overflow(st);
    if !matches!(ov.x, Overflow::Hidden | Overflow::Clip)
        || ov.y != Overflow::Scroll
        || CoreStyle::scrollbar_width(st) != 0.0
    {
        return Err(RemountBoundaryBlocker::Scrollport);
    }
    let self_baseline = st
        .align_self()
        .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        || GridItemStyle::justify_self(st)
            .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline);
    if st.display() != Display::Flex
        || st.flex_direction() != FlexDirection::Column
        || CoreStyle::box_sizing(st) != BoxSizing::BorderBox
        || CoreStyle::is_replaced(st)
        || CoreStyle::is_compressible_replaced(st)
        || OofItemStyle::is_table(st)
        || st.aspect_ratio().is_some()
        || !st.flex_grow().is_finite()
        || !st.flex_shrink().is_finite()
        || self_baseline
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    #[cfg(not(feature = "baseline-taffy"))]
    if !taffy.has_cached_layout(scroll_node.taffy) {
        return Err(RemountBoundaryBlocker::SizingOrEpoch);
    }
    let old_bl = taffy.box_layout(scroll_node.taffy);
    if !old_bl.x.is_finite()
        || !old_bl.y.is_finite()
        || !old_bl.w.is_finite()
        || old_bl.w <= 0.0
        || !old_bl.h.is_finite()
        || old_bl.h <= 0.0
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    let Some((edge_w, edge_h)) = fixed_box_edges_ok(st) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    if old_bl.w < edge_w || old_bl.h < edge_h {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    let Some(parent_idx) = scroll_node.parent().filter(|&p| p < old_scroll_idx) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    let propagates_baseline = matches!(st.position(), Position::Relative | Position::Static)
        && !st.contain().contains(Contain::LAYOUT);
    let mut baseline_live = propagates_baseline;

    let mut prev = old_scroll_idx;
    let mut cur = Some(parent_idx);
    while let Some(p) = cur {
        if p >= prev {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        let pn = &nodes[p];
        if pn.is_moved_stub()
            || pn.hidden()
            || pn.inert()
            || pn.collapsing()
            || pn.virtual_list()
            || pn.virtual_items()
        {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        if pn.scroll.is_some()
            || pn.growth.is_some()
            || pn.has_portal_state()
            || node_has_boundary_hazard(pn)
        {
            return Err(RemountBoundaryBlocker::CrossBoundary(
                CrossBoundarySubreason::AncestorHazard,
            ));
        }
        #[cfg(not(feature = "baseline-taffy"))]
        if !taffy.has_cached_layout(pn.taffy) {
            return Err(RemountBoundaryBlocker::SizingOrEpoch);
        }
        let Some(pst) = taffy.mounted_style(pn.id.0, pn.taffy) else {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        };
        let anc_baseline = FlexboxContainerStyle::align_items(pst).keyword
            == AlignItemsKeyword::Baseline
            || pst.justify_items().keyword == AlignItemsKeyword::Baseline
            || pst
                .align_self()
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            || GridItemStyle::justify_self(pst)
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline);
        let bounds = [
            pst.min_size().width,
            pst.min_size().height,
            pst.max_size().width,
            pst.max_size().height,
        ];
        let bounds_ok = if p == 0 {
            bounds.into_iter().all(is_auto_or_fixed_lpa)
        } else {
            bounds.into_iter().all(is_auto_or_definite_lpa)
        };
        if pst.display() != Display::Flex
            || CoreStyle::box_sizing(pst) != BoxSizing::BorderBox
            || CoreStyle::is_replaced(pst)
            || CoreStyle::is_compressible_replaced(pst)
            || OofItemStyle::is_table(pst)
            || pst.aspect_ratio().is_some()
            || CoreStyle::scrollbar_width(pst) != 0.0
            || anc_baseline
            || fixed_box_edges_ok(pst).is_none()
            || !bounds_ok
        {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        if propagates_baseline
            && matches!(
                pst.flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            )
            && has_baseline_child(taffy, nodes, p)?
        {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        if baseline_live {
            if pst.contain().contains(Contain::LAYOUT)
                || has_preceding_in_flow_sibling(taffy, nodes, p, prev)
            {
                baseline_live = false;
            } else if pst.flex_wrap() != FlexWrap::NoWrap
                || !matches!(
                    pst.flex_direction(),
                    FlexDirection::Column | FlexDirection::Row | FlexDirection::RowReverse
                )
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        let pbl = taffy.box_layout(pn.taffy);
        if p == 0 {
            if !is_close_positive_length(pst.size().width, pbl.w)
                || !is_close_positive_length(pst.size().height, pbl.h)
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        } else {
            let Some(gp_idx) = pn.parent().filter(|&gp| gp < p) else {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            };
            let Some(gp_st) = taffy.mounted_style(nodes[gp_idx].id.0, nodes[gp_idx].taffy) else {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            };
            let gp_bl = taffy.box_layout(nodes[gp_idx].taffy);
            if !child_definite_in_flex_parent(pst, pbl, gp_st, gp_bl) {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        prev = p;
        cur = pn.parent();
    }
    if prev != 0 {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    let parent_st = taffy
        .mounted_style(nodes[parent_idx].id.0, nodes[parent_idx].taffy)
        .ok_or(RemountBoundaryBlocker::BoundaryStyle)?;
    let parent_bl = taffy.box_layout(nodes[parent_idx].taffy);
    let scroll_pct_basis = match st.position() {
        Position::Relative | Position::Static => inner_content_size(parent_bl),
        Position::Absolute => {
            let bdr = CoreStyle::border(parent_st);
            let bw = bdr.left.into_raw().value() + bdr.right.into_raw().value();
            let bh = bdr.top.into_raw().value() + bdr.bottom.into_raw().value();
            let pw = (parent_bl.w - bw).max(0.0);
            let ph = (parent_bl.h - bh).max(0.0);
            (pw.is_finite() && ph.is_finite()).then_some((pw, ph))
        }
        Position::Fixed | Position::Sticky => None,
    };
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    if !min_bound_preserves(min_sz.width, old_bl.w, scroll_pct_basis.map(|b| b.0))
        || !min_bound_preserves(min_sz.height, old_bl.h, scroll_pct_basis.map(|b| b.1))
        || !max_bound_preserves(max_sz.width, old_bl.w, scroll_pct_basis.map(|b| b.0))
        || !max_bound_preserves(max_sz.height, old_bl.h, scroll_pct_basis.map(|b| b.1))
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    if !child_definite_in_flex_parent(st, old_bl, parent_st, parent_bl) {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    match st.position() {
        Position::Absolute => {}
        Position::Relative | Position::Static if !st.contain().contains(Contain::LAYOUT) => {
            if parent_st.flex_wrap() != FlexWrap::NoWrap
                || !matches!(
                    parent_st.flex_direction(),
                    FlexDirection::Column | FlexDirection::Row
                )
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
            if parent_st.flex_direction() == FlexDirection::Column
                && has_baseline_child(taffy, nodes, parent_idx)?
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        Position::Relative | Position::Static => {}
        Position::Fixed | Position::Sticky => return Err(RemountBoundaryBlocker::BoundaryStyle),
    }
    Ok(())
}

/// Returns `true` when a node carrying `pixel_aspect` actually depends on intrinsic image
/// aspect ratio for layout sizing. Definite-sized boxes (both width and height explicitly
/// constrained) and `pixels_fit` boxes keep their layout geometry invariant of decoded image
/// aspect ratio and therefore do not block `LayoutBoundary`.
#[inline]
pub(in crate::runtime::commit::remount) fn node_has_blocking_pixel_aspect(
    n: &Node,
    st: Option<&CompactStyle>,
) -> bool {
    if !n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
        return false;
    }
    if n.vis.cold.get().is_some_and(|vc| vc.pixels_fit.is_some()) {
        return false;
    }
    if let Some(st) = st {
        let sz = st.size();
        if is_definite_dim(sz.width) && is_definite_dim(sz.height) {
            return false;
        }
    }
    true
}

/// Returns `true` when a vertical `virtual_grid`'s column layout is width-invariant under its
/// owning scrollport (which `validate_boundary_style_and_spine` proves keeps a fixed inner
/// border-box width across the remount).
#[inline]
pub(super) fn grid_width_invariant_for_boundary(
    nodes: &[Node],
    v: &crate::el::virtual_list::VirtualList,
    old_list_idx: usize,
) -> bool {
    let Some(list_node) = nodes.get(old_list_idx) else {
        return false;
    };
    !list_node.hidden()
        && list_node.local.w.is_finite()
        && list_node.local.w > 0.0
        && v.grid_cols > 0
        && (!v.has_grid_full_rows()
            || (v.grid_avail_w.is_finite() && (list_node.local.w - v.grid_avail_w).abs() <= 0.5))
}

#[inline]
fn validate_interior_node(
    taffy: &LayoutEngine,
    nodes: &[Node],
    new_scroll_idx: usize,
    n: &Node,
) -> Result<(), RemountBoundaryBlocker> {
    if n.scroll.is_some()
        || n.input.is_some()
        || n.ime_cursor()
        || n.is_secure()
        || (!n.virtual_list() && n.growth.is_some())
    {
        return Err(RemountBoundaryBlocker::CrossBoundary(
            CrossBoundarySubreason::InteriorHazard,
        ));
    }
    if n.has_portal_state() {
        return Err(RemountBoundaryBlocker::InteriorHazard);
    }
    if let Some(c) = n.cold.get() {
        if node_has_blocking_pixel_aspect(n, Some(taffy.style(n.taffy))) {
            return Err(RemountBoundaryBlocker::SizingOrEpoch);
        }
        if let Some(r) = c.rare.get() {
            if r.above.is_some() || r.span_y_of.is_some() || r.aspect_fit.is_some() {
                return Err(RemountBoundaryBlocker::InteriorHazard);
            }
            if has_live_size(&r.live) {
                return Err(RemountBoundaryBlocker::CrossBoundary(
                    CrossBoundarySubreason::InteriorHazard,
                ));
            }
        }
    }
    if n.text_spec().is_some_and(|spec| {
        spec.cold.trailing_last_line.is_some() || inline::has_auto_line_widgets(spec)
    }) {
        return Err(RemountBoundaryBlocker::InteriorHazard);
    }
    match taffy.style(n.taffy).position() {
        Position::Fixed => {
            return Err(RemountBoundaryBlocker::InteriorHazard);
        }
        Position::Absolute => {
            // `admit_pre_emit` already proves `nodes[new_scroll_idx].clips_both_axes()` and
            // `try_solve_remount_boundary` solves the full subtree under `scroll_taffy`, so any
            // positioned containing block `p >= new_scroll_idx` stays contained inside the
            // remounted boundary without requiring an inner wrapper to also clip both axes.
            let mut cur = n.parent();
            let mut contained = false;
            while let Some(p) = cur {
                if p < new_scroll_idx {
                    break;
                }
                if taffy.style(nodes[p].taffy).position().is_positioned() {
                    contained = true;
                    break;
                }
                if p == new_scroll_idx {
                    break;
                }
                cur = nodes[p].parent();
            }
            if !contained {
                return Err(RemountBoundaryBlocker::InteriorHazard);
            }
        }
        Position::Relative | Position::Static | Position::Sticky if n.pin() != Pin::Flowing => {
            return Err(RemountBoundaryBlocker::InteriorHazard);
        }
        Position::Relative | Position::Static | Position::Sticky => {}
    }
    Ok(())
}

pub(in crate::runtime::commit::remount) fn validate_interior_subtree(
    taffy: &LayoutEngine,
    nodes: &[Node],
    new_scroll_idx: usize,
    new_scroll_end: usize,
    new_plan_indices: &[usize],
    reused: &[memo_reuse::ReusedSpan],
    clean_prev_range: Option<(usize, usize)>,
) -> Result<usize, RemountBoundaryBlocker> {
    if new_plan_indices.is_empty() {
        return Err(RemountBoundaryBlocker::MultiOrItems);
    }
    for &idx in new_plan_indices {
        if idx <= new_scroll_idx || idx >= new_scroll_end {
            return Err(RemountBoundaryBlocker::Scrollport);
        }
    }
    let mut visited = 0usize;
    let mut span_idx = 0usize;
    let mut idx = new_scroll_idx + 1;
    while idx < new_scroll_end {
        if let Some((prev_scroll_idx, prev_scroll_end)) = clean_prev_range {
            while span_idx < reused.len()
                && reused[span_idx].new_start + reused[span_idx].len <= idx
            {
                span_idx += 1;
            }
            if let Some(span) = reused.get(span_idx)
                && span.new_start == idx
                && span.same_path
                && span.len > 0
                && span.new_start + span.len <= new_scroll_end
                && span.old_start > prev_scroll_idx
                && span.old_start + span.len <= prev_scroll_end
            {
                idx = span.new_start + span.len;
                span_idx += 1;
                continue;
            }
        }
        visited += 1;
        validate_interior_node(taffy, nodes, new_scroll_idx, &nodes[idx])?;
        idx += 1;
    }
    Ok(visited)
}

#[cfg(test)]
#[path = "validation_tests.rs"]
mod tests;
