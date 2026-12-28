//! Validate that the scrollport, its ancestor spine, and the remounted subtree can be solved in isolation.

use crate::el::Pin;

use super::*;

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
#[doc(hidden)] pub fn is_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
#[doc(hidden)] pub fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

#[doc(hidden)] pub fn fixed_box_edges_ok(st: &CompactStyle) -> Option<(f32, f32)> {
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

/// Returns `true` if `parent_idx` has any visible in-flow direct present child strictly before
/// `child_idx` in `SlotTopo` sibling order.
#[doc(hidden)] pub fn has_preceding_in_flow_sibling(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    parent_idx: usize,
    child_idx: usize,
) -> bool {
    for c in tree.children(parent_idx) {
        if c == child_idx {
            break;
        }
        if !tree.is_present(c) {
            continue;
        }
        let n = tree.node(c);
        let st = taffy.style(n.taffy);
        if !n.hidden()
            && !st.position().is_out_of_flow()
            && st.display() != Display::None
        {
            return true;
        }
    }
    false
}

/// Returns `Ok(true)` if any direct present child of `parent_idx` opts into `Baseline`
/// self-alignment, or `Err(BoundaryStyle)` if a direct child's mounted style is unavailable.
fn has_baseline_child(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    parent_idx: usize,
) -> Result<bool, RemountBoundaryBlocker> {
    for c in tree.children(parent_idx).filter(|&c| tree.is_present(c)) {
        let n = tree.node(c);
        let Some(cst) = taffy.mounted_style(n.id.0, n.taffy) else {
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

#[doc(hidden)] pub fn validate_boundary_style_and_spine(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    scroll_idx: usize,
) -> Result<(), RemountBoundaryBlocker> {
    let Some(root_slot) = tree.root_slot().filter(|&r| tree.is_present(r)) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    if !tree.is_present(scroll_idx) {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    let scroll_node = tree.node(scroll_idx);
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

    let Some(parent_idx) = scroll_node.parent().filter(|&p| p != scroll_idx && tree.is_present(p)) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    let propagates_baseline = matches!(st.position(), Position::Relative | Position::Static)
        && !st.contain().contains(Contain::LAYOUT);
    let mut baseline_live = propagates_baseline;

    let limit = tree.slot_cap();
    let mut steps = 0usize;
    let mut prev = scroll_idx;
    let mut cur = Some(parent_idx);
    while let Some(p) = cur {
        steps += 1;
        if steps > limit || p == prev || !tree.is_present(p) {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        let pn = tree.node(p);
        if pn.hidden()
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
        let bounds_ok = if p == root_slot {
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
            && has_baseline_child(taffy, tree, p)?
        {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        if baseline_live {
            if pst.contain().contains(Contain::LAYOUT)
                || has_preceding_in_flow_sibling(taffy, tree, p, prev)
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
        if p == root_slot {
            if !is_close_positive_length(pst.size().width, pbl.w)
                || !is_close_positive_length(pst.size().height, pbl.h)
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        } else {
            let Some(gp_idx) = pn.parent().filter(|&gp| gp != p && tree.is_present(gp)) else {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            };
            let gp = tree.node(gp_idx);
            let Some(gp_st) = taffy.mounted_style(gp.id.0, gp.taffy) else {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            };
            let gp_bl = taffy.box_layout(gp.taffy);
            if !child_definite_in_flex_parent(pst, pbl, gp_st, gp_bl) {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        prev = p;
        cur = pn.parent();
    }
    if prev != root_slot {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    let parent_node = tree.node(parent_idx);
    let parent_st = taffy
        .mounted_style(parent_node.id.0, parent_node.taffy)
        .ok_or(RemountBoundaryBlocker::BoundaryStyle)?;
    let parent_bl = taffy.box_layout(parent_node.taffy);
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
                && has_baseline_child(taffy, tree, parent_idx)?
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        Position::Relative | Position::Static => {}
        Position::Fixed | Position::Sticky => return Err(RemountBoundaryBlocker::BoundaryStyle),
    }
    Ok(())
}

/// Returns `true` when a node carrying `pixel_aspect` depends on intrinsic image aspect ratio
/// for layout sizing. Only boxes where BOTH `width` and `height` are explicitly definite
/// (`Length` or `Percent`) keep layout geometry invariant of decoded image aspect ratio and do
/// not block `LayoutBoundary`.
#[inline]
#[doc(hidden)] pub fn node_has_blocking_pixel_aspect(
    n: &Node,
    st: Option<&CompactStyle>,
) -> bool {
    if !n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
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
#[doc(hidden)] pub fn grid_width_invariant_for_boundary(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    v: &crate::el::virtual_list::VirtualList,
    old_list_idx: usize,
) -> bool {
    if !tree.is_present(old_list_idx) {
        return false;
    }
    let list_node = tree.node(old_list_idx);
    let lw = geom.w(list_node);
    !list_node.hidden()
        && lw.is_finite()
        && lw > 0.0
        && v.grid_cols > 0
        && v.grid_scroll_x_path.is_none()
        && v.mounted.as_ref().map_or(!v.is_col_windowed(), |m| m.matches_col_window(v))
        && (!v.has_grid_full_rows()
            || (v.grid_avail_w.is_finite() && (lw - v.grid_avail_w).abs() <= 0.5))
}

#[inline]
#[doc(hidden)] pub fn validate_interior_node(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    scroll_idx: usize,
    n: &Node,
) -> Result<(), RemountBoundaryBlocker> {
    // A horizontal-only scroller (such as a chip row beside a virtual list or grid) keeps its own
    // height and scroll range and cannot become an eager-scroll-cull viewport; `admit_pre_emit`
    // still rejects any scroller on the ancestor chain between a remounted plan and `scroll_idx`.
    if (n.scroll.is_some() && n.scroll_axes != crate::el::ScrollAxes::X)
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
            if r.above.is_some() || r.span_y_of.is_some() || r.aspect_fit.is_some() || r.contents {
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
        spec.cold.trailing_last_line.is_some() || spec.cold.ellipsis_el.is_some() || inline::has_auto_line_widgets(spec)
    }) {
        return Err(RemountBoundaryBlocker::InteriorHazard);
    }
    match taffy.style(n.taffy).position() {
        Position::Fixed => {
            return Err(RemountBoundaryBlocker::InteriorHazard);
        }
        Position::Absolute => {
            // `admit_pre_emit` already proves `tree.node(scroll_idx).clips_both_axes()` and
            // `try_solve_remount_boundary` solves the full subtree under `scroll_taffy`, so any
            // positioned containing block on the ancestor chain up to and including `scroll_idx`
            // stays contained inside the remounted boundary.
            let mut cur = n.parent();
            let mut contained = false;
            let mut steps = 0usize;
            let limit = tree.slot_cap();
            while let Some(p) = cur {
                steps += 1;
                if steps > limit || !tree.is_present(p) {
                    break;
                }
                let pn = tree.node(p);
                if taffy.style(pn.taffy).position().is_positioned() {
                    contained = true;
                    break;
                }
                if p == scroll_idx {
                    break;
                }
                cur = pn.parent();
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

#[doc(hidden)] pub fn validate_interior_subtree(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    delta: &types::CommitDelta,
    scroll_idx: usize,
    plan_indices: &[usize],
    clean_prev_scroll: bool,
) -> Result<usize, RemountBoundaryBlocker> {
    if plan_indices.is_empty() {
        return Err(RemountBoundaryBlocker::MultiOrItems);
    }
    for &idx in plan_indices {
        if idx == scroll_idx || !tree.contains_descendant(scroll_idx, idx) {
            return Err(RemountBoundaryBlocker::Scrollport);
        }
    }
    let mut visited = 0usize;
    if clean_prev_scroll {
        for &idx in delta
            .inserted
            .iter()
            .chain(&delta.updated)
            .chain(&delta.unparked)
        {
            if idx != scroll_idx
                && tree.is_present(idx)
                && tree.contains_descendant(scroll_idx, idx)
            {
                visited += 1;
                validate_interior_node(taffy, tree, scroll_idx, tree.node(idx))?;
            }
        }
        return Ok(visited);
    }
    for idx in tree.walk_present_from(scroll_idx).skip(1) {
        visited += 1;
        validate_interior_node(taffy, tree, scroll_idx, tree.node(idx))?;
    }
    Ok(visited)
}
