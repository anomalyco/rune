//! Provably sound narrow `LayoutBoundary` admission and interior/exterior invariants for
//! single-list vertical `CommitKind::Remount` passes.
//!
//! Admits at most one vertical-only clipped `virtual_rows` remount inside an interior scroll
//! viewport whose border-box dimensions, insets, baselines, and scrollable-overflow contribution
//! to its parent and ancestors are invariant by construction. Any unknown or cross-boundary
//! dependency fails closed to a full-root solve with ancestor layout caches dirtied before publish.

use taffy::style::{CoreStyle, FlexboxContainerStyle, GridItemStyle, OofItemStyle, Overflow};

use crate::el::Pin;

use super::emit::{ListPlan, Plan};
use super::*;

mod overlay;
mod solve;
pub(super) use solve::dirty_boundary_ancestors_to_root;

/// Runtime-level cross-boundary state captured before `Measurement` borrows `RuntimeCore`.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::runtime) struct RemountBoundaryEnv {
    pub(in crate::runtime) has_active_selection: bool,
    pub(in crate::runtime) has_focus_or_ime_pending: bool,
    pub(in crate::runtime) has_active_flights: bool,
    pub(in crate::runtime) has_above_fit_styles: bool,
    pub(in crate::runtime) has_spine_motion: bool,
    #[cfg(test)]
    pub(in crate::runtime) force_full_solve: bool,
    #[cfg(test)]
    pub(in crate::runtime) inject_mid_pass_epoch_bump: bool,
}

/// Concrete reason a `CommitKind::Remount` pass fell back from `LayoutBoundary` to full-root `solve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemountBoundaryBlocker {
    MultiOrItems,
    SizingOrEpoch,
    Scrollport,
    BoundaryStyle,
    InteriorHazard,
    CrossBoundary,
    PostCheck,
}

impl RemountBoundaryBlocker {
    #[inline]
    pub(super) fn record(self, stats: &mut FrameStats) {
        match self {
            Self::MultiOrItems => stats.remount_blocked_multi_or_items += 1,
            Self::SizingOrEpoch => stats.remount_blocked_sizing_or_epoch += 1,
            Self::Scrollport => stats.remount_blocked_scrollport += 1,
            Self::BoundaryStyle => stats.remount_blocked_boundary_style += 1,
            Self::InteriorHazard => stats.remount_blocked_interior_hazard += 1,
            Self::CrossBoundary => stats.remount_blocked_cross_boundary += 1,
            Self::PostCheck => stats.remount_blocked_post_check += 1,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct BoundaryCandidate {
    pub(super) old_scroll_idx: usize,
    pub(super) old_scroll_end: usize,
    pub(super) old_list_idx: usize,
    pub(super) start_text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) exterior_overlay_targets: Vec<overlay::ExteriorOverlayTarget>,
}

/// Linear exterior scanner and ancestor-dirtying stopper active during `EmitCtx::emit_range`.
pub(super) struct EmitBoundary {
    pub(super) old_scroll_idx: usize,
    pub(super) old_scroll_end: usize,
    pub(super) old_list_idx: usize,
    pub(super) new_scroll_idx: Option<usize>,
    pub(super) new_list_idx: Option<usize>,
    pub(super) start_text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) blocker: Option<RemountBoundaryBlocker>,
    pub(super) any_kept_exterior_text: bool,
    pub(super) exterior_relayout_text: Vec<usize>,
    pub(super) exterior_overlay_targets: Vec<overlay::ExteriorOverlayTarget>,
}

impl EmitBoundary {
    pub(super) fn new(c: BoundaryCandidate) -> Self {
        Self {
            old_scroll_idx: c.old_scroll_idx,
            old_scroll_end: c.old_scroll_end,
            old_list_idx: c.old_list_idx,
            new_scroll_idx: None,
            new_list_idx: None,
            start_text_epoch: c.start_text_epoch,
            scale_bits: c.scale_bits,
            blocker: None,
            any_kept_exterior_text: false,
            exterior_relayout_text: Vec::new(),
            exterior_overlay_targets: c.exterior_overlay_targets,
        }
    }

    #[inline]
    fn set_blocker(&mut self, b: RemountBoundaryBlocker) {
        if self.blocker.is_none() {
            self.blocker = Some(b);
        }
    }

    #[inline]
    pub(super) fn on_moved_container(&mut self, old_idx: usize, new_idx: usize) {
        if old_idx == self.old_list_idx {
            self.new_list_idx = Some(new_idx);
        }
    }

    #[inline]
    pub(super) fn on_moved_node(&mut self, old_idx: usize, new_idx: usize, n: &Node) {
        if old_idx == self.old_scroll_idx {
            self.new_scroll_idx = Some(new_idx);
            return;
        }
        if old_idx > self.old_scroll_idx && old_idx < self.old_scroll_end {
            return;
        }
        if self.blocker.is_some() {
            return;
        }
        self.record_exterior_node(old_idx, new_idx, n);
    }

    fn record_exterior_node(&mut self, old_idx: usize, new_idx: usize, n: &Node) {
        if n.has_portal_state()
            && !overlay::match_moved_exterior_overlay_target(
                &mut self.exterior_overlay_targets,
                old_idx,
                new_idx,
                n,
            )
        {
            self.set_blocker(RemountBoundaryBlocker::CrossBoundary);
            return;
        }
        if n.ime_cursor() || n.is_secure() || node_has_boundary_hazard(n) {
            self.set_blocker(RemountBoundaryBlocker::CrossBoundary);
            return;
        }
        if n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
            self.set_blocker(RemountBoundaryBlocker::SizingOrEpoch);
            return;
        }
        if let Some(spec) = n.text_spec() {
            if text_layout::needs_inline_placement(spec) {
                self.set_blocker(RemountBoundaryBlocker::CrossBoundary);
                return;
            }
            if n.text_epoch() != self.start_text_epoch {
                self.set_blocker(RemountBoundaryBlocker::SizingOrEpoch);
                return;
            }
            if n.input.is_some() {
                if spec.redacted {
                    self.set_blocker(RemountBoundaryBlocker::CrossBoundary);
                } else {
                    self.exterior_relayout_text.push(new_idx);
                }
                return;
            }
            let can_keep = if spec.cold.live.is_some() {
                n.text_layout().is_some()
            } else {
                n.text_layout().is_some()
                    && !spec.redacted
                    && spec.cold.advance_in.is_none()
                    && spec.shape().is_some_and(|(sb, _)| sb == self.scale_bits)
            };
            if can_keep {
                self.any_kept_exterior_text = true;
            } else {
                self.set_blocker(RemountBoundaryBlocker::SizingOrEpoch);
            }
        }
    }
}

#[inline]
fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[inline]
fn node_has_boundary_hazard(n: &Node) -> bool {
    if n.vis.cold.get().is_some_and(|vc| vc.hold_landing) {
        return true;
    }
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
        r.above.is_some()
            || r.span_y_of.is_some()
            || r.aspect_fit.is_some()
            || r.sticky.is_some()
            || r.matched.is_some()
            || r.glide.is_some()
            || !r.live.is_empty()
    })
}

#[inline]
fn is_fixed_lp(d: LengthPercentage) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
fn is_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite()
}

#[inline]
fn is_auto_or_fixed_lpa(d: LengthPercentageAuto) -> bool {
    let raw = d.into_raw();
    raw.tag() == CompactLength::AUTO_TAG
        || (raw.tag() == CompactLength::LENGTH_TAG && raw.value().is_finite())
}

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

fn fixed_box_edges_ok(st: &CompactStyle) -> Option<(f32, f32)> {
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

fn validate_boundary_style_and_spine(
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

pub(super) fn validate_interior_subtree(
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

impl Measurement<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn admit_pre_emit(
        &self,
        plans: &[Plan],
        skipped_virtuals: &[String],
        skipped_items: &[String],
        skipped_indices: &[usize],
        on_spine: &[bool],
        start_text_epoch: u64,
        env: RemountBoundaryEnv,
    ) -> Result<BoundaryCandidate, Option<RemountBoundaryBlocker>> {
        #[cfg(test)]
        if env.force_full_solve {
            return Err(None);
        }
        if plans.len() != 1
            || self.virtuals.len() != 1
            || !self.virtual_items.is_empty()
            || !skipped_virtuals.is_empty()
            || !skipped_items.is_empty()
            || !skipped_indices.is_empty()
        {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
        }
        let Plan::List(ListPlan {
            path,
            old_list_idx,
            list_subtree_end,
            pinned_header,
            horizontal,
            focused,
            pinned,
            ..
        }) = &plans[0]
        else {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
        };
        let Some(v) = self.virtuals.get(path) else {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
        };
        if v.is_grid() || v.nested {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
        }
        if !self.layout.supports_subtree_layout()
            || self.content_sizing.fits_any()
            || !self.viewport.0.is_finite()
            || self.viewport.0 <= 0.0
            || !self.viewport.1.is_finite()
            || self.viewport.1 <= 0.0
            || !self.env.scale.is_finite()
            || self.env.scale <= 0.0
            || start_text_epoch != self.text_epoch
        {
            return Err(Some(RemountBoundaryBlocker::SizingOrEpoch));
        }
        if *horizontal || v.horizontal {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        let Some(&scroll_id) = self.path_ids.get(v.scroll_path.as_str()) else {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        };
        let Some(&old_scroll_idx) = self.node_index.get(&scroll_id) else {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        };
        let old_len = self.nodes.len();
        if old_scroll_idx == 0 || old_scroll_idx >= old_len {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        let mut old_scroll_end = old_scroll_idx + 1;
        while old_scroll_end < old_len
            && self.nodes[old_scroll_end]
                .parent()
                .is_some_and(|p| p >= old_scroll_idx)
        {
            old_scroll_end += 1;
        }
        if *old_list_idx <= old_scroll_idx || *list_subtree_end > old_scroll_end {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        let mut cur_anc = self.nodes[*old_list_idx].parent();
        let mut reached_scroll = false;
        while let Some(p) = cur_anc {
            if p == old_scroll_idx {
                reached_scroll = true;
                break;
            }
            if p < old_scroll_idx {
                break;
            }
            let inter = &self.nodes[p];
            if inter.hidden()
                || inter.inert()
                || inter.collapsing()
                || inter.scroll.is_some()
                || inter.growth.is_some()
                || inter.virtual_list()
                || inter.virtual_items()
            {
                return Err(Some(RemountBoundaryBlocker::Scrollport));
            }
            cur_anc = inter.parent();
        }
        if !reached_scroll {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        let scroll_node = &self.nodes[old_scroll_idx];
        if scroll_node.id != scroll_id
            || scroll_node.path != v.scroll_path
            || scroll_node.is_moved_stub()
            || scroll_node.hidden()
            || scroll_node.inert()
            || scroll_node.collapsing()
            || scroll_node.scroll.is_none()
            || scroll_node.scroll_axes != crate::el::ScrollAxes::Y
            || !scroll_node.clips_both_axes()
            || scroll_node.growth.is_some()
            || scroll_node.text().is_some()
            || scroll_node.input.is_some()
            || scroll_node.is_secure()
        {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        if pinned_header.is_some() || v.sticky_headers.is_some() || scroll_node.has_portal_state() {
            return Err(Some(RemountBoundaryBlocker::InteriorHazard));
        }
        if !self.layout_reads.is_empty()
            || self.caret_read
            || focused.is_some()
            || !pinned.is_empty()
            || !v.selection.pins.rows().is_empty()
            || self.frozen_texts.is_some_and(|fm| !fm.is_empty())
            || !self.resize_proportions.is_empty()
            || env.has_active_selection
            || env.has_focus_or_ime_pending
            || env.has_active_flights
            || env.has_above_fit_styles
            || env.has_spine_motion
            || self
                .focused
                .is_some_and(|f| path_eq_or_under(f, &v.scroll_path))
            || node_has_boundary_hazard(scroll_node)
        {
            return Err(Some(RemountBoundaryBlocker::CrossBoundary));
        }
        validate_boundary_style_and_spine(self.layout, self.nodes, old_scroll_idx).map_err(Some)?;
        let has_portal_warnings = self
            .portal_warnings
            .as_deref()
            .is_some_and(|w| !w.warnings().is_empty());
        let exterior_overlay_targets = overlay::validate_exterior_overlay_targets(
            self.layout,
            self.nodes,
            self.tables,
            on_spine,
            old_scroll_idx,
            old_scroll_end,
            has_portal_warnings,
        )
        .map_err(Some)?;

        Ok(BoundaryCandidate {
            old_scroll_idx,
            old_scroll_end,
            old_list_idx: *old_list_idx,
            start_text_epoch,
            scale_bits: self.env.scale.to_bits(),
            exterior_overlay_targets,
        })
    }
}
