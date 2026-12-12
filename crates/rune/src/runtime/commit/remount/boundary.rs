//! Provably sound narrow `LayoutBoundary` admission and interior/exterior invariants for
//! scrollport-scoped vertical `CommitKind::Remount` passes.
//!
//! Admits `1..=K` vertical `virtual_rows` / `virtual_items` remount plans (including nested
//! virtual lists and untouched nested virtuals moving intact inside staying rows) that all lie
//! strictly inside one shared interior scroll viewport whose border-box dimensions, insets,
//! baselines, and scrollable-overflow contribution to its parent and ancestors are invariant by
//! construction. Any unknown or cross-boundary dependency fails closed to a full-root solve with
//! ancestor layout caches dirtied before publish.

use taffy::style::CoreStyle;

use super::emit::{ListPlan, Plan};
use super::*;

mod overlay;
mod reads;
mod solve;
mod validation;
pub(super) use solve::dirty_boundary_ancestors_to_root;
pub(super) use validation::{CleanScrollport, validate_interior_subtree};

/// Runtime-level cross-boundary state captured before `Measurement` borrows `RuntimeCore`.
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct RemountBoundaryEnv {
    pub(in crate::runtime) selection_paths: Vec<String>,
    pub(in crate::runtime) has_focus_or_ime_pending: bool,
    pub(in crate::runtime) has_active_flights: bool,
    pub(in crate::runtime) above_fit_styles: Vec<(usize, CompactStyle)>,
    pub(in crate::runtime) has_active_live_sizes: bool,
    pub(in crate::runtime) spine_motion_scrolls: Vec<NodeId>,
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
}

/// Concrete reason a `CommitKind::Remount` pass fell back from `LayoutBoundary` to full-root `solve`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemountBoundaryBlocker {
    MultiOrItems,
    SizingOrEpoch,
    Scrollport,
    BoundaryStyle,
    InteriorHazard,
    CrossBoundary(CrossBoundarySubreason),
    PostCheck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CrossBoundarySubreason {
    LayoutRead,
    ScrollportState,
    ExteriorHazard,
    InteriorHazard,
    AncestorHazard,
    OverlayPortal,
    ShadowCheck,
}

impl CrossBoundarySubreason {
    fn record(self, counts: &mut types::CrossBoundaryCounts) {
        let count = match self {
            Self::LayoutRead => &mut counts.layout_read,
            Self::ScrollportState => &mut counts.scrollport_state,
            Self::ExteriorHazard => &mut counts.exterior_hazard,
            Self::InteriorHazard => &mut counts.interior_hazard,
            Self::AncestorHazard => &mut counts.ancestor_hazard,
            Self::OverlayPortal => &mut counts.overlay_portal,
            Self::ShadowCheck => &mut counts.shadow_check,
        };
        *count += 1;
    }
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
            Self::CrossBoundary(reason) => {
                stats.remount_blocked_cross_boundary += 1;
                reason.record(&mut stats.remount_cross_boundary_reasons);
            }
            Self::PostCheck => stats.remount_blocked_post_check += 1,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct BoundaryCandidate {
    pub(super) old_scroll_idx: usize,
    pub(super) old_scroll_end: usize,
    pub(super) old_plan_indices: Vec<usize>,
    pub(super) projected_plan_positions: Vec<usize>,
    pub(super) start_text_epoch: u64,
    pub(super) scale_bits: u32,
    pub(super) has_active_live_sizes: bool,
    pub(super) clock: f64,
    pub(super) live_clock: Arc<()>,
    pub(super) exterior_overlay_targets: Vec<overlay::ExteriorOverlayTarget>,
    deferred_above_keys: Vec<String>,
    layout_reads: reads::BoundaryReads,
}

/// Linear exterior scanner and ancestor-dirtying stopper active during `EmitCtx::emit_range`.
pub(super) struct EmitBoundary {
    pub(super) old_scroll_idx: usize,
    pub(super) old_scroll_end: usize,
    pub(super) old_plan_indices: Vec<usize>,
    pub(super) new_scroll_idx: Option<usize>,
    pub(super) new_plan_indices: Vec<Option<usize>>,
    pub(super) projected_plan_positions: Vec<usize>,
    pub(super) start_text_epoch: u64,
    pub(super) scale_bits: u32,
    has_active_live_sizes: bool,
    clock: f64,
    live_clock: Arc<()>,
    pub(super) blocker: Option<RemountBoundaryBlocker>,
    pub(super) any_kept_exterior_text: bool,
    pub(super) exterior_relayout_text: Vec<usize>,
    pub(super) exterior_overlay_targets: Vec<overlay::ExteriorOverlayTarget>,
    deferred_above_keys: Vec<String>,
    layout_reads: reads::BoundaryReads,
}

impl EmitBoundary {
    pub(super) fn new(c: BoundaryCandidate) -> Self {
        let plan_count = c.old_plan_indices.len();
        Self {
            old_scroll_idx: c.old_scroll_idx,
            old_scroll_end: c.old_scroll_end,
            old_plan_indices: c.old_plan_indices,
            new_scroll_idx: None,
            new_plan_indices: vec![None; plan_count],
            projected_plan_positions: c.projected_plan_positions,
            start_text_epoch: c.start_text_epoch,
            scale_bits: c.scale_bits,
            has_active_live_sizes: c.has_active_live_sizes,
            clock: c.clock,
            live_clock: c.live_clock,
            blocker: None,
            any_kept_exterior_text: false,
            exterior_relayout_text: Vec::new(),
            exterior_overlay_targets: c.exterior_overlay_targets,
            deferred_above_keys: c.deferred_above_keys,
            layout_reads: c.layout_reads,
        }
    }

    pub(super) fn interior_shadows_exterior_above(
        &self,
        nodes: &[Node],
        new_scroll_idx: usize,
        new_scroll_end: usize,
    ) -> bool {
        if self.deferred_above_keys.is_empty() {
            return false;
        }
        nodes[(new_scroll_idx + 1)..new_scroll_end]
            .iter()
            .any(|n| {
                !n.hidden()
                    && n.key
                        .as_deref()
                        .is_some_and(|k| self.deferred_above_keys.iter().any(|dk| dk == k))
            })
    }

    #[inline]
    fn set_blocker(&mut self, b: RemountBoundaryBlocker) {
        if self.blocker.is_none() {
            self.blocker = Some(b);
        }
    }

    #[inline]
    pub(super) fn on_moved_container(&mut self, old_idx: usize, new_idx: usize) {
        if let Ok(pos) = self.old_plan_indices.binary_search(&old_idx) {
            self.new_plan_indices[pos] = Some(new_idx);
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
            self.set_blocker(RemountBoundaryBlocker::CrossBoundary(
                CrossBoundarySubreason::OverlayPortal,
            ));
            return;
        }
        if n.is_secure()
            || node_has_exterior_hazard(
                n,
                false,
                self.has_active_live_sizes,
                &self.live_clock,
                self.clock,
            )
        {
            self.set_blocker(RemountBoundaryBlocker::CrossBoundary(
                CrossBoundarySubreason::ExteriorHazard,
            ));
            return;
        }
        if n.cold.get().is_some_and(|c| c.pixel_aspect.is_some()) {
            self.set_blocker(RemountBoundaryBlocker::SizingOrEpoch);
            return;
        }
        if let Some(spec) = n.text_spec() {
            if text_layout::needs_inline_placement(spec) {
                self.set_blocker(RemountBoundaryBlocker::CrossBoundary(
                    CrossBoundarySubreason::ExteriorHazard,
                ));
                return;
            }
            if n.text_epoch() != self.start_text_epoch {
                self.set_blocker(RemountBoundaryBlocker::SizingOrEpoch);
                return;
            }
            if n.input.is_some() || spec.cold.advance_in.is_some() {
                if spec.redacted {
                    self.set_blocker(RemountBoundaryBlocker::CrossBoundary(
                        CrossBoundarySubreason::ExteriorHazard,
                    ));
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
fn path_strictly_under(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[inline]
fn path_eq_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor || path_strictly_under(path, ancestor)
}

#[inline]
pub(super) fn has_live_size(live: &[crate::live::Bound]) -> bool {
    live.iter().any(|b| b.property.is_layout_size())
}

#[inline]
fn has_active_or_dirty_live_size(
    live: &[crate::live::Bound],
    has_active_live_sizes: bool,
    live_clock: &Arc<()>,
    clock: f64,
) -> bool {
    if has_active_live_sizes {
        return has_live_size(live);
    }
    live.iter().any(|b| {
        b.property.is_layout_size() && {
            let (op, active) = b.peek_read(live_clock, clock);
            op.is_some() || active
        }
    })
}

#[inline]
pub(super) fn node_has_boundary_hazard(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
        r.above.is_some()
            || r.span_y_of.is_some()
            || r.aspect_fit.is_some()
            || has_live_size(&r.live)
    })
}

/// Exterior moved nodes tolerate resting `live_width` / `live_height` bindings because full-root
/// `Measurement::solve` never reads or mutates `r.live` and `move_slice` preserves every exterior
/// node's Taffy `SlotId`, `CompactStyle`, cached `BoxLayout`, and `Bound::seen` state verbatim.
/// `block_above` is `false` once `validate_exterior_above_nodes` has proven exterior `above`
/// overlays invariant, and `true` in `finish_empty_remount`.
#[inline]
pub(super) fn node_has_exterior_hazard(
    n: &Node,
    block_above: bool,
    has_active_live_sizes: bool,
    live_clock: &Arc<()>,
    clock: f64,
) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
        (block_above && r.above.is_some())
            || r.span_y_of.is_some()
            || r.aspect_fit.is_some()
            || has_active_or_dirty_live_size(&r.live, has_active_live_sizes, live_clock, clock)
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
    pub(super) fn admit_pre_emit(
        &self,
        plans: &[Plan],
        on_spine: &[bool],
        start_text_epoch: u64,
        env: &RemountBoundaryEnv,
    ) -> Result<BoundaryCandidate, Option<RemountBoundaryBlocker>> {
        #[cfg(test)]
        if env.force_full_solve {
            return Err(None);
        }
        if plans.is_empty() {
            return Err(None);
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

        let old_len = self.nodes.len();
        let mut shared_scroll: Option<(usize, usize)> = None;
        let mut old_plan_indices = Vec::with_capacity(plans.len());
        let mut projected_plan_positions = Vec::new();
        let mut projected_old_lists = Vec::new();

        for (plan_pos, plan) in plans.iter().enumerate() {
            let (plan_idx, plan_end, plan_scroll_idx, expected_scroll_path) = match plan {
                Plan::List(ListPlan {
                    path,
                    old_list_idx,
                    list_subtree_end,
                    pinned_header,
                    horizontal,
                    focused,
                    pinned,
                    ..
                }) => {
                    let Some(v) = self.virtuals.get(path) else {
                        return Err(Some(RemountBoundaryBlocker::MultiOrItems));
                    };
                    if v.is_grid() {
                        return Err(Some(RemountBoundaryBlocker::MultiOrItems));
                    }
                    if *horizontal || v.horizontal {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    }
                    if pinned_header.is_some() || v.sticky_headers.is_some() {
                        return Err(Some(RemountBoundaryBlocker::InteriorHazard));
                    }
                    if focused.is_some()
                        || !pinned.is_empty()
                        || !v.selection.pins.rows().is_empty()
                    {
                        return Err(Some(RemountBoundaryBlocker::CrossBoundary(
                            CrossBoundarySubreason::ScrollportState,
                        )));
                    }
                    let Some(&scroll_id) = self.path_ids.get(v.scroll_path.as_str()) else {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    };
                    let Some(&scroll_idx) = self.node_index.get(&scroll_id) else {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    };
                    if self.nodes.get(scroll_idx).is_none_or(|sn| {
                        sn.id != scroll_id || sn.path != v.scroll_path
                    }) {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    }
                    if !v.nested {
                        projected_plan_positions.push(plan_pos);
                        projected_old_lists.push(*old_list_idx);
                    }
                    (*old_list_idx, *list_subtree_end, scroll_idx, Some(v.scroll_path.as_str()))
                }
                Plan::Items(ip) => {
                    let Some(container) = self.nodes.get(ip.old_idx) else {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    };
                    if container.scroll.is_some() {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    }
                    let mut cur = container.parent();
                    let mut found_scroll = None;
                    while let Some(p) = cur {
                        let inter = &self.nodes[p];
                        if inter.scroll.is_some() {
                            found_scroll = Some(p);
                            break;
                        }
                        if inter.hidden()
                            || inter.inert()
                            || inter.collapsing()
                            || inter.virtual_items()
                            || (!inter.virtual_list() && inter.growth.is_some())
                        {
                            return Err(Some(RemountBoundaryBlocker::Scrollport));
                        }
                        cur = inter.parent();
                    }
                    let Some(scroll_idx) = found_scroll else {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    };
                    (ip.old_idx, ip.subtree_end, scroll_idx, None)
                }
            };

            let (old_scroll_idx, old_scroll_end) = match shared_scroll {
                Some((existing_idx, existing_end)) => {
                    if plan_scroll_idx != existing_idx {
                        return Err(Some(RemountBoundaryBlocker::MultiOrItems));
                    }
                    (existing_idx, existing_end)
                }
                None => {
                    if plan_scroll_idx == 0 || plan_scroll_idx >= old_len {
                        return Err(Some(RemountBoundaryBlocker::Scrollport));
                    }
                    let mut end = plan_scroll_idx + 1;
                    while end < old_len
                        && self.nodes[end]
                            .parent()
                            .is_some_and(|p| p >= plan_scroll_idx)
                    {
                        end += 1;
                    }
                    shared_scroll = Some((plan_scroll_idx, end));
                    (plan_scroll_idx, end)
                }
            };

            if plan_idx <= old_scroll_idx || plan_end > old_scroll_end {
                return Err(Some(RemountBoundaryBlocker::Scrollport));
            }
            if let Some(expected_path) = expected_scroll_path
                && self.nodes[old_scroll_idx].path != expected_path
            {
                return Err(Some(RemountBoundaryBlocker::Scrollport));
            }

            let mut cur_anc = self.nodes[plan_idx].parent();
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
                    || inter.virtual_items()
                    || (!inter.virtual_list() && inter.growth.is_some())
                {
                    return Err(Some(RemountBoundaryBlocker::Scrollport));
                }
                cur_anc = inter.parent();
            }
            if !reached_scroll {
                return Err(Some(RemountBoundaryBlocker::Scrollport));
            }
            old_plan_indices.push(plan_idx);
        }

        let Some((old_scroll_idx, old_scroll_end)) = shared_scroll else {
            return Err(Some(RemountBoundaryBlocker::MultiOrItems));
        };
        let scroll_node = &self.nodes[old_scroll_idx];
        let scroll_id = scroll_node.id;
        if scroll_id == NodeId(0)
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
            || scroll_node.virtual_list()
            || scroll_node.virtual_items()
        {
            return Err(Some(RemountBoundaryBlocker::Scrollport));
        }
        if scroll_node.has_portal_state() {
            return Err(Some(RemountBoundaryBlocker::InteriorHazard));
        }
        let scroll_path = scroll_node.path.as_str();
        let caret_touches_scroll = self.caret_read
            && self
                .caret
                .as_ref()
                .is_some_and(|(p, _)| path_eq_or_under(p, scroll_path));
        let frozen_touches_scroll =
            self.frozen_texts_touch_scroll(scroll_path, old_scroll_idx, old_scroll_end);
        let selection_touches_scroll = self.selection_touches_scroll(
            &env.selection_paths,
            scroll_path,
            old_scroll_idx,
            old_scroll_end,
        );
        if caret_touches_scroll
            || frozen_touches_scroll
            || !self.resize_proportions.is_empty()
            || selection_touches_scroll
            || env.has_focus_or_ime_pending
            || env.has_active_flights
            || env.has_spine_motion_for(scroll_id)
            || self
                .focused
                .is_some_and(|f| path_strictly_under(f, scroll_path))
            || node_has_boundary_hazard(scroll_node)
        {
            return Err(Some(RemountBoundaryBlocker::CrossBoundary(
                CrossBoundarySubreason::ScrollportState,
            )));
        }
        let deferred_above_keys = self
            .validate_exterior_above_nodes(
                on_spine,
                old_scroll_idx,
                old_scroll_end,
                &env.above_fit_styles,
            )
            .map_err(Some)?;
        let layout_reads = reads::validate_layout_reads(
            self.nodes,
            &self.layout_reads,
            &self.layout_seen,
            old_scroll_idx,
            old_scroll_end,
            &projected_old_lists,
        )
        .map_err(Some)?;
        validation::validate_boundary_style_and_spine(self.layout, self.nodes, old_scroll_idx)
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
            old_plan_indices,
            projected_plan_positions,
            start_text_epoch,
            scale_bits: self.env.scale.to_bits(),
            has_active_live_sizes: env.has_active_live_sizes,
            clock: self.clock,
            live_clock: Arc::clone(self.live_clock),
            exterior_overlay_targets,
            deferred_above_keys,
            layout_reads,
        })
    }

    /// Whether any active `frozen_texts` entry belongs to `old_scroll_idx..old_scroll_end`
    /// (matched by full canonical path prefix including unkeyed `#N` segments or by live node
    /// index inside `old_scroll_idx..old_scroll_end`).
    fn frozen_texts_touch_scroll(
        &self,
        scroll_path: &str,
        old_scroll_idx: usize,
        old_scroll_end: usize,
    ) -> bool {
        let Some(fm) = self.frozen_texts else {
            return false;
        };
        if fm.is_empty() {
            return false;
        }
        fm.keys().any(|key| {
            if path_eq_or_under(key, scroll_path) {
                return true;
            }
            self.path_ids
                .get(key.as_str())
                .and_then(|id| self.node_index.get(id))
                .copied()
                .filter(|&i| self.nodes.get(i).is_some_and(|n| n.path == key.as_str()))
                .is_some_and(|idx| (old_scroll_idx..old_scroll_end).contains(&idx))
        })
    }

    fn selection_touches_scroll(
        &self,
        selection_paths: &[String],
        scroll_path: &str,
        old_scroll_idx: usize,
        old_scroll_end: usize,
    ) -> bool {
        if selection_paths.is_empty() {
            return false;
        }
        let mut seen_before = false;
        let mut seen_after = false;
        for p in selection_paths {
            if path_eq_or_under(p, scroll_path) {
                return true;
            }
            if let Some(idx) = self
                .path_ids
                .get(p.as_str())
                .and_then(|id| self.node_index.get(id))
                .copied()
                .filter(|&i| self.nodes.get(i).is_some_and(|n| n.path == p.as_str()))
            {
                if (old_scroll_idx..old_scroll_end).contains(&idx) {
                    return true;
                }
                if idx < old_scroll_idx {
                    seen_before = true;
                } else {
                    seen_after = true;
                }
            }
        }
        seen_before && seen_after
    }

    /// Proves every exterior `El::above` / `El::anchored` / `El::anchored_fit` overlay stays
    /// independent of `old_scroll_idx..old_scroll_end` and keeps bit-exact placement without
    /// refitting, returning anchor/boundary keys whose target resolved at/after `old_scroll_end`
    /// (or was unresolved) so post-emit shadow checks verify no entering interior node steals them.
    fn validate_exterior_above_nodes(
        &self,
        on_spine: &[bool],
        old_scroll_idx: usize,
        old_scroll_end: usize,
        above_fit_styles: &[(usize, CompactStyle)],
    ) -> Result<Vec<String>, RemountBoundaryBlocker> {
        if above_fit_styles
            .iter()
            .any(|&(i, _)| (old_scroll_idx..old_scroll_end).contains(&i))
        {
            return Err(RemountBoundaryBlocker::CrossBoundary(
                CrossBoundarySubreason::ScrollportState,
            ));
        }
        let mut deferred_keys: Vec<String> = Vec::new();
        for (idx, n) in self.nodes.iter().enumerate() {
            if (old_scroll_idx..old_scroll_end).contains(&idx) {
                continue;
            }
            let Some(a) = n.above.as_ref() else {
                continue;
            };
            if idx == 0 || on_spine.get(idx).copied().unwrap_or(true) {
                return Err(RemountBoundaryBlocker::CrossBoundary(
                    CrossBoundarySubreason::AncestorHazard,
                ));
            }
            let subreason = if above_fit_styles.iter().any(|&(i, _)| i == idx) {
                CrossBoundarySubreason::ScrollportState
            } else {
                CrossBoundarySubreason::ExteriorHazard
            };
            let j = anchor::anchor_index(self.nodes, idx, a);
            let b = anchor::boundary_index(self.nodes, idx);
            if j.is_some_and(|j| (old_scroll_idx..old_scroll_end).contains(&j))
                || b.is_some_and(|b| (old_scroll_idx..old_scroll_end).contains(&b))
                || !self.above_placement_and_fit_unchanged(self.nodes, idx, a, j, b)
            {
                return Err(RemountBoundaryBlocker::CrossBoundary(subreason));
            }
            if (j.is_none() || j.is_some_and(|j| j >= old_scroll_end))
                && !deferred_keys.iter().any(|k| k == &a.key)
            {
                deferred_keys.push(a.key.clone());
            }
            if let Some(bkey) = n.above_boundary.as_deref()
                && (b.is_none() || b.is_some_and(|b| b >= old_scroll_end))
                && !deferred_keys.iter().any(|k| k == bkey)
            {
                deferred_keys.push(bkey.to_owned());
            }
        }
        Ok(deferred_keys)
    }
}
