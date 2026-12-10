//! Validate that the scrollport, its ancestor spine, and the remounted subtree can be solved in isolation.

use taffy::style::{CoreStyle, FlexboxContainerStyle, GridItemStyle, OofItemStyle, Overflow};

use crate::el::Pin;

use super::*;

#[inline]
fn min_bound_preserves(d: LengthPercentageAuto, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG
            && raw.value().is_finite()
            && raw.value() <= actual)
}

#[inline]
fn max_bound_preserves(d: LengthPercentageAuto, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG
            && raw.value().is_finite()
            && raw.value() >= actual)
}

#[inline]
fn is_exact_positive_length(d: Dimension, actual: f32) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && actual.is_finite()
        && actual > 0.0
        && raw.value().to_bits() == actual.to_bits()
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
        || st.flex_grow() != 0.0
        || st.flex_shrink() != 0.0
        || self_baseline
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    let old_bl = taffy.box_layout(scroll_node.taffy);
    if !is_exact_positive_length(st.size().width, old_bl.w)
        || !is_exact_positive_length(st.size().height, old_bl.h)
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }
    let Some((edge_w, edge_h)) = fixed_box_edges_ok(st) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };
    let min_sz = st.min_size();
    let max_sz = st.max_size();
    if old_bl.w < edge_w
        || old_bl.h < edge_h
        || !min_bound_preserves(min_sz.width, old_bl.w)
        || !min_bound_preserves(min_sz.height, old_bl.h)
        || !max_bound_preserves(max_sz.width, old_bl.w)
        || !max_bound_preserves(max_sz.height, old_bl.h)
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    let Some(parent_idx) = scroll_node.parent().filter(|&p| p < old_scroll_idx) else {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    };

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
            return Err(RemountBoundaryBlocker::CrossBoundary);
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
        if pst.display() != Display::Flex
            || CoreStyle::box_sizing(pst) != BoxSizing::BorderBox
            || CoreStyle::is_replaced(pst)
            || CoreStyle::is_compressible_replaced(pst)
            || OofItemStyle::is_table(pst)
            || pst.aspect_ratio().is_some()
            || CoreStyle::scrollbar_width(pst) != 0.0
            || anc_baseline
            || fixed_box_edges_ok(pst).is_none()
            || ![
                pst.min_size().width,
                pst.min_size().height,
                pst.max_size().width,
                pst.max_size().height,
            ]
            .into_iter()
            .all(is_auto_or_fixed_lpa)
        {
            return Err(RemountBoundaryBlocker::BoundaryStyle);
        }
        let pbl = taffy.box_layout(pn.taffy);
        if p == 0 {
            if !is_close_positive_length(pst.size().width, pbl.w)
                || !is_close_positive_length(pst.size().height, pbl.h)
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        } else {
            let dim_def = |d: Dimension, actual: f32| {
                is_close_positive_length(d, actual)
                    || (d.into_raw().tag() == CompactLength::PERCENT_TAG
                        && d.into_raw().value().is_finite()
                        && actual.is_finite()
                        && actual > 0.0)
            };
            if pst.flex_grow() != 0.0
                || pst.flex_shrink() != 0.0
                || !dim_def(pst.size().width, pbl.w)
                || !dim_def(pst.size().height, pbl.h)
            {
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
    let main_actual = match parent_st.flex_direction() {
        FlexDirection::Row | FlexDirection::RowReverse => old_bl.w,
        FlexDirection::Column | FlexDirection::ColumnReverse => old_bl.h,
    };
    let basis_raw = st.flex_basis().into_raw();
    if !(basis_raw.tag() == CompactLength::AUTO_TAG
        || (basis_raw.tag() == CompactLength::LENGTH_TAG
            && basis_raw.value().to_bits() == main_actual.to_bits()))
    {
        return Err(RemountBoundaryBlocker::BoundaryStyle);
    }

    match st.position() {
        Position::Absolute => {
            let ins = st.inset();
            if !parent_st.position().is_positioned()
                || !(is_fixed_lpa(ins.left) || is_fixed_lpa(ins.right))
                || !(is_fixed_lpa(ins.top) || is_fixed_lpa(ins.bottom))
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        Position::Relative | Position::Static if !st.contain().contains(Contain::LAYOUT) => {
            if parent_st.flex_wrap() != FlexWrap::NoWrap
                || !matches!(
                    parent_st.flex_direction(),
                    FlexDirection::Column | FlexDirection::Row
                )
            {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
            let mut has_preceding_in_flow_sibling = false;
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
                        return Err(RemountBoundaryBlocker::BoundaryStyle);
                    }
                    if c < old_scroll_idx
                        && !nodes[c].hidden()
                        && !cst.position().is_out_of_flow()
                        && cst.display() != Display::None
                    {
                        has_preceding_in_flow_sibling = true;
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
            if !has_preceding_in_flow_sibling {
                return Err(RemountBoundaryBlocker::BoundaryStyle);
            }
        }
        Position::Relative | Position::Static => {}
        Position::Fixed | Position::Sticky => return Err(RemountBoundaryBlocker::BoundaryStyle),
    }
    Ok(())
}

pub(in crate::runtime::commit::remount) fn validate_interior_subtree(
    taffy: &LayoutEngine,
    nodes: &[Node],
    new_scroll_idx: usize,
    new_scroll_end: usize,
    new_list_idx: usize,
) -> Result<(), RemountBoundaryBlocker> {
    if new_list_idx <= new_scroll_idx || new_list_idx >= new_scroll_end {
        return Err(RemountBoundaryBlocker::Scrollport);
    }
    for (offset, n) in nodes[(new_scroll_idx + 1)..new_scroll_end]
        .iter()
        .enumerate()
    {
        let i = new_scroll_idx + 1 + offset;
        if i != new_list_idx && (n.virtual_list() || n.virtual_items()) {
            return Err(RemountBoundaryBlocker::MultiOrItems);
        }
        if n.scroll.is_some()
            || n.input.is_some()
            || n.ime_cursor()
            || n.is_secure()
            || (i != new_list_idx && n.growth.is_some())
            || n.vis.cold.get().is_some_and(|vc| vc.hold_landing)
        {
            return Err(RemountBoundaryBlocker::CrossBoundary);
        }
        if n.has_portal_state() {
            return Err(RemountBoundaryBlocker::InteriorHazard);
        }
        if let Some(c) = n.cold.get() {
            if c.pixel_aspect.is_some() {
                return Err(RemountBoundaryBlocker::SizingOrEpoch);
            }
            if let Some(r) = c.rare.get() {
                if r.sticky.is_some()
                    || r.above.is_some()
                    || r.span_y_of.is_some()
                    || r.aspect_fit.is_some()
                {
                    return Err(RemountBoundaryBlocker::InteriorHazard);
                }
                if r.matched.is_some() || r.glide.is_some() || !r.live.is_empty() {
                    return Err(RemountBoundaryBlocker::CrossBoundary);
                }
            }
        }
        if n.text_spec()
            .is_some_and(|spec| spec.cold.trailing_last_line.is_some())
        {
            return Err(RemountBoundaryBlocker::InteriorHazard);
        }
        match taffy.style(n.taffy).position() {
            Position::Fixed | Position::Sticky => {
                return Err(RemountBoundaryBlocker::InteriorHazard);
            }
            Position::Absolute => {
                let mut cur = n.parent();
                let mut contained = false;
                while let Some(p) = cur.filter(|&p| p > new_list_idx) {
                    if nodes[p].clips_both_axes()
                        && taffy.style(nodes[p].taffy).position().is_positioned()
                    {
                        contained = true;
                        break;
                    }
                    cur = nodes[p].parent();
                }
                if !contained {
                    return Err(RemountBoundaryBlocker::InteriorHazard);
                }
            }
            Position::Relative | Position::Static if n.pin() != Pin::Flowing => {
                return Err(RemountBoundaryBlocker::InteriorHazard);
            }
            Position::Relative | Position::Static => {}
        }
    }
    Ok(())
}
