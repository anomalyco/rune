//! Provably sound narrow `LayoutBoundary` admission and interior/exterior invariants for
//! single-list vertical `CommitKind::Remount` passes.
//!
//! Admits at most one vertical-only clipped `virtual_rows` remount inside an interior scroll
//! viewport whose border-box dimensions, insets, baselines, and scrollable-overflow contribution
//! to its parent and ancestors are invariant by construction. Any unknown or cross-boundary
//! dependency fails closed to a full-root solve with ancestor layout caches dirtied before publish.

use taffy::style::CoreStyle;

use super::emit::{ListPlan, Plan};
use super::*;

mod overlay;
mod solve;
mod validation;
pub(super) use solve::{dirty_boundary_ancestors_to_root, restore_pinned_scrolls_by_id};
pub(super) use validation::validate_interior_subtree;

/// Runtime-level cross-boundary state captured before `Measurement` borrows `RuntimeCore`.
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct RemountBoundaryEnv {
    pub(in crate::runtime) has_active_selection: bool,
    pub(in crate::runtime) has_focus_or_ime_pending: bool,
    pub(in crate::runtime) has_active_flights: bool,
    pub(in crate::runtime) has_above_fit_styles: bool,
    pub(in crate::runtime) spine_motion_scrolls: Vec<NodeId>,
    pub(in crate::runtime) pinned_scroll_styles: Vec<(NodeId, CompactStyle)>,
    #[cfg(test)]
    pub(in crate::runtime) force_full_solve: bool,
    #[cfg(test)]
    pub(in crate::runtime) inject_mid_pass_epoch_bump: bool,
}

impl RemountBoundaryEnv {
    #[inline]
    pub(super) fn has_spine_motion_for(&self, scroll_id: NodeId) -> bool {
        self.spine_motion_scrolls.contains(&scroll_id)
    }

    #[inline]
    pub(super) fn orig_style_for(&self, scroll_id: NodeId) -> Option<&CompactStyle> {
        self.pinned_scroll_styles
            .iter()
            .find_map(|(id, st)| (*id == scroll_id).then_some(st))
    }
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

/// Exterior `layout_read` whose pre-emit target was either absent (`None`) or strictly after
/// `old_scroll_end`, so post-emit verification ensures no entering interior node shadows it.
#[derive(Clone, Debug)]
pub(super) struct DeferredExteriorRead {
    pub(super) scope: Option<String>,
    pub(super) selector: String,
    pub(super) check_highlights: bool,
}

#[derive(Clone, Debug)]
pub(super) struct BoundaryCandidate {
    pub(super) old_scroll_idx: usize,
    pub(super) old_scroll_end: usize,
    pub(super) old_list_idx: usize,
    pub(super) start_text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) exterior_overlay_targets: Vec<overlay::ExteriorOverlayTarget>,
    pub(super) deferred_layout_reads: Vec<DeferredExteriorRead>,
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
    pub(super) deferred_layout_reads: Vec<DeferredExteriorRead>,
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
            deferred_layout_reads: c.deferred_layout_reads,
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
        if n.is_secure() || node_has_boundary_hazard(n) {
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
            if n.input.is_some() || spec.cold.advance_in.is_some() {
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
pub(super) fn has_live_size(live: &[crate::live::Bound]) -> bool {
    live.iter().any(|b| b.property.is_layout_size())
}

#[inline]
fn node_has_boundary_hazard(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
        r.above.is_some()
            || r.span_y_of.is_some()
            || r.aspect_fit.is_some()
            || has_live_size(&r.live)
    })
}

fn node_matches_highlight(n: &Node, scope: Option<&str>, selector: &str) -> bool {
    if n.is_secure() || !path::in_scope(&n.path, scope) {
        return false;
    }
    n.text().is_some_and(|t| {
        !t.cold.highlights.is_empty()
            && t.cold.highlights.iter().any(|h| {
                h.key
                    .as_deref()
                    .is_some_and(|hkey| crate::flight::selects_under(selector, &n.path, hkey))
            })
    })
}

fn validate_exterior_layout_reads(
    nodes: &[Node],
    reads: &layout_read::LayoutReads,
    seen: &layout_read::LayoutRects,
    old_scroll_idx: usize,
    old_scroll_end: usize,
) -> Result<Vec<DeferredExteriorRead>, RemountBoundaryBlocker> {
    if reads.is_empty() {
        return Ok(Vec::new());
    }
    let window_prefix = layout_read::window_key("");
    let anchor_prefix = layout_read::anchor_key("");
    let mut deferred = Vec::new();
    for r in reads {
        let key = r.key.as_str();
        if key == layout_read::SELECTION
            || key.starts_with(anchor_prefix.as_str())
            || layout_read::field_selection_read_key(key).is_some()
            || !seen.contains_key(key)
        {
            return Err(RemountBoundaryBlocker::CrossBoundary);
        }
        let raw = key.strip_prefix(window_prefix.as_str()).unwrap_or(key);
        let (scope, selector) = layout_read::split_scoped_key(raw);
        if selector.starts_with('\u{1}') {
            return Err(RemountBoundaryBlocker::CrossBoundary);
        }
        if let Some(target_idx) = key_index::scan_first_in(nodes, scope, selector) {
            if (old_scroll_idx..old_scroll_end).contains(&target_idx) {
                return Err(RemountBoundaryBlocker::CrossBoundary);
            }
            if target_idx >= old_scroll_end {
                deferred.push(DeferredExteriorRead {
                    scope: scope.map(str::to_owned),
                    selector: selector.to_owned(),
                    check_highlights: false,
                });
            }
        } else {
            if nodes[old_scroll_idx..old_scroll_end]
                .iter()
                .any(|n| node_matches_highlight(n, scope, selector))
            {
                return Err(RemountBoundaryBlocker::CrossBoundary);
            }
            deferred.push(DeferredExteriorRead {
                scope: scope.map(str::to_owned),
                selector: selector.to_owned(),
                check_highlights: true,
            });
        }
    }
    Ok(deferred)
}

pub(super) fn interior_shadows_deferred_reads(
    nodes: &[Node],
    new_scroll_idx: usize,
    new_scroll_end: usize,
    deferred: &[DeferredExteriorRead],
) -> bool {
    if deferred.is_empty() {
        return false;
    }
    for (offset, n) in nodes[(new_scroll_idx + 1)..new_scroll_end]
        .iter()
        .enumerate()
    {
        let i = new_scroll_idx + 1 + offset;
        let has_key = n.key.is_some();
        for read in deferred {
            let scope = read.scope.as_deref();
            if has_key
                && crate::flight::selects(&read.selector, &n.path, n.key.as_deref())
                && key_index::node_in_scope(nodes, i, scope)
            {
                return true;
            }
            if read.check_highlights && node_matches_highlight(n, scope, &read.selector) {
                return true;
            }
        }
    }
    false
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

impl Measurement<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn admit_pre_emit(
        &self,
        plans: &[Plan],
        skipped_indices: &[usize],
        on_spine: &[bool],
        start_text_epoch: u64,
        env: &RemountBoundaryEnv,
    ) -> Result<BoundaryCandidate, Option<RemountBoundaryBlocker>> {
        #[cfg(test)]
        if env.force_full_solve {
            return Err(None);
        }
        if plans.len() != 1 {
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
        if skipped_indices
            .iter()
            .any(|&idx| (old_scroll_idx..old_scroll_end).contains(&idx))
        {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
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
        if self.caret_read
            || focused.is_some()
            || !pinned.is_empty()
            || !v.selection.pins.rows().is_empty()
            || self.frozen_texts.is_some_and(|fm| !fm.is_empty())
            || !self.resize_proportions.is_empty()
            || env.has_active_selection
            || env.has_focus_or_ime_pending
            || env.has_active_flights
            || env.has_above_fit_styles
            || env.has_spine_motion_for(scroll_id)
            || self
                .focused
                .is_some_and(|f| path_eq_or_under(f, &v.scroll_path))
            || node_has_boundary_hazard(scroll_node)
        {
            return Err(Some(RemountBoundaryBlocker::CrossBoundary));
        }
        let deferred_layout_reads = validate_exterior_layout_reads(
            self.nodes,
            &self.layout_reads,
            &self.layout_seen,
            old_scroll_idx,
            old_scroll_end,
        )
        .map_err(Some)?;
        validation::validate_boundary_style_and_spine(
            self.layout,
            self.nodes,
            old_scroll_idx,
            env.orig_style_for(scroll_id),
        )
        .map_err(Some)?;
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
            deferred_layout_reads,
        })
    }
}
