//! Subtree-bounded layout solving, placement, and text layout for isolated
//! [`RetainedRegion`](crate::RetainedRegion) splices.

use super::bounds::{SubtreeMode, subtree_solve_mode};
use super::eligibility::{arr_close, close};
use super::*;

mod cold;
use cold::place_inline_children_with_undo;

#[inline]
fn box_layout_close(a: BoxLayout, b: BoxLayout) -> bool {
    close(a.x, b.x)
        && close(a.y, b.y)
        && close(a.w, b.w)
        && close(a.h, b.h)
        && arr_close(a.inset, b.inset)
}

#[inline]
fn box_layout_bit_exact(a: BoxLayout, b: BoxLayout) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.inset.map(f32::to_bits) == b.inset.map(f32::to_bits)
}

fn pinned_both_style(orig: &CompactStyle, bl: BoxLayout) -> CompactStyle {
    let mut pinned = orig.clone();
    pinned.set_size(Size { width: Dimension::length(bl.w), height: Dimension::length(bl.h) });
    pinned.set_min_width(LengthPercentageAuto::AUTO);
    pinned.set_min_height(LengthPercentageAuto::AUTO);
    pinned.set_max_width(LengthPercentageAuto::AUTO);
    pinned.set_max_height(LengthPercentageAuto::AUTO);
    pinned.set_margin_x(0.0);
    pinned.set_margin_y(0.0);
    if pinned.position().is_out_of_flow() {
        pinned.set_position(Position::Relative);
    }
    pinned.set_inset(Rect::auto());
    pinned
}

fn pinned_width_auto_height_style(orig: &CompactStyle, bl: BoxLayout) -> CompactStyle {
    let mut probe = orig.clone();
    probe.set_width(Dimension::length(bl.w));
    probe.set_height(Dimension::AUTO);
    probe.set_min_width(LengthPercentageAuto::AUTO);
    probe.set_max_width(LengthPercentageAuto::AUTO);
    probe.set_margin_x(0.0);
    probe.set_margin_y(0.0);
    probe.set_inset(Rect::auto());
    probe
}

#[inline]
fn style_has_height_dep(st: &CompactStyle) -> bool {
    let (sz, mn, mx, ins, gap) = (st.size(), st.min_size(), st.max_size(), st.inset(), st.gap());
    let size_dep = |raw: CompactLength| {
        raw.uses_percentage()
            || raw.is_stretch()
            || raw.tag() == CompactLength::FIT_CONTENT_KEYWORD_TAG
    };
    size_dep(sz.height.into_raw())
        || size_dep(mn.height.into_raw())
        || size_dep(mx.height.into_raw())
        || size_dep(st.flex_basis().into_raw())
        || gap.height.into_raw().uses_percentage()
        || ins.top.into_raw().uses_percentage()
        || ins.bottom.into_raw().uses_percentage()
        || st.aspect_ratio().is_some()
}

/// Scans a spliced host's present interior descendants, returning
/// `(has_unsupported, has_height_dep)`.
fn interior_subtree_flags(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    container_slot: usize,
    host_cb: bool,
    check_auto_height: bool,
) -> (bool, bool) {
    let mut has_height_dep = false;
    for slot in tree.walk_present_from(container_slot).skip(1) {
        let st = taffy.style(tree.node(slot).taffy);
        if !host_cb && st.position() == Position::Fixed {
            return (true, true);
        }
        if !check_auto_height {
            continue;
        }
        if matches!(st.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse)
            && st.flex_wrap() != FlexWrap::NoWrap
        {
            return (true, true);
        }
        if !has_height_dep {
            has_height_dep = style_has_height_dep(st);
        }
    }
    (false, has_height_dep)
}

/// Solves a single spliced `RetainedRegion` host via `compute_subtree_layout`, returning the
/// number of solver-computed nodes or `None` on a mid-pass font-epoch bump or box change.
pub(super) fn solve_retained_plan_layout(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    tree: &types::TreeState,
    plan: &SplicePlan,
    text_epoch: u64,
    scale: f32,
) -> Option<usize> {
    let container_slot = plan.container_slot;
    let mode = subtree_solve_mode(taffy, tree, container_slot);
    let container_taffy = tree.node(container_slot).taffy;
    let old_bl = taffy.box_layout(container_taffy);
    let sub_room = Size {
        width: AvailableSpace::Definite(old_bl.w),
        height: AvailableSpace::Definite(old_bl.h),
    };
    let nodes = tree.slots_slice();
    let tables = &tree.tables;
    let run_sub = |taffy: &mut LayoutEngine, text: &mut TextSystem, room| {
        let _layout_time =
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
        text_layout::compute_subtree_layout_with_trailing(
            taffy,
            container_taffy,
            room,
            nodes,
            tables,
            text,
            scale,
            &[],
        );
    };
    let mut computed = 0usize;
    match mode {
        SubtreeMode::None => return None,
        SubtreeMode::ExactFixed => {
            run_sub(taffy, text, sub_room);
            computed += taffy.last_computed_nodes();
            if text.text_epoch() != text_epoch
                || !box_layout_close(old_bl, taffy.box_layout(container_taffy))
            {
                return None;
            }
        }
        SubtreeMode::PinBoth => {
            let host_cb = taffy.style(container_taffy).contain().establishes_containing_block();
            if interior_subtree_flags(taffy, tree, container_slot, host_cb, false).0 {
                return None;
            }
            let orig = taffy.style(container_taffy).clone();
            let pinned = pinned_both_style(&orig, old_bl);
            taffy.set_style_and_mark_ancestors(container_taffy, pinned, std::iter::empty());
            run_sub(taffy, text, sub_room);
            computed += taffy.last_computed_nodes();
            let new_bl = taffy.box_layout(container_taffy);
            taffy.restore_style_after_subtree(container_taffy, orig);
            if text.text_epoch() != text_epoch || !box_layout_bit_exact(old_bl, new_bl) {
                return None;
            }
        }
        SubtreeMode::PinWidthAutoHeight { parent_height_definite } => {
            let host_cb = taffy.style(container_taffy).contain().establishes_containing_block();
            let (has_unsupported, has_height_dep) =
                interior_subtree_flags(taffy, tree, container_slot, host_cb, true);
            if has_unsupported || (has_height_dep && !parent_height_definite) {
                return None;
            }
            let orig = taffy.style(container_taffy).clone();
            let mut probe = pinned_width_auto_height_style(&orig, old_bl);
            let first = if has_height_dep { probe.clone() } else { std::mem::take(&mut probe) };
            taffy.set_style_and_mark_ancestors(container_taffy, first, std::iter::empty());
            let auto_room = Size {
                width: AvailableSpace::Definite(old_bl.w),
                height: AvailableSpace::MaxContent,
            };
            run_sub(taffy, text, auto_room);
            computed += taffy.last_computed_nodes();
            let mut ok = text.text_epoch() == text_epoch
                && box_layout_bit_exact(old_bl, taffy.box_layout(container_taffy));
            if ok && has_height_dep {
                probe.set_height(Dimension::length(old_bl.h));
                probe.set_min_height(LengthPercentageAuto::AUTO);
                probe.set_max_height(LengthPercentageAuto::AUTO);
                taffy.set_style_and_mark_ancestors(container_taffy, probe, std::iter::empty());
                run_sub(taffy, text, sub_room);
                computed += taffy.last_computed_nodes();
                ok = text.text_epoch() == text_epoch
                    && box_layout_bit_exact(old_bl, taffy.box_layout(container_taffy));
            }
            taffy.restore_style_after_subtree(container_taffy, orig);
            if !ok {
                return None;
            }
        }
    }
    Some(computed)
}

#[doc(hidden)]
pub fn has_definite_size(style: &CompactStyle) -> bool {
    let sz = style.size();
    let is_len = |d: Dimension| !d.is_auto() && d.maybe_resolve(None).is_some();
    is_len(sz.width) && is_len(sz.height)
}

/// Returns whether spliced `RetainedRegion` container `idx` is an independent layout boundary
/// (strictly fixed-size, parent-determined definite on both axes, or parent-determined width with
/// `Auto` height verified optimistically) whose interior can be solved strictly via
/// [`LayoutEngine::compute_subtree_layout`] without dirtying ancestors up to the root.
#[doc(hidden)]
pub fn is_independent_subtree_container(
    taffy: &LayoutEngine,
    tree: &types::TreeState,
    idx: usize,
) -> bool {
    subtree_solve_mode(taffy, tree, idx) != SubtreeMode::None
}

/// Marks spliced `RetainedRegion` containers and their ancestors dirty up to the root, used when
/// falling back to full root-down `Measurement::solve`.
#[doc(hidden)]
pub fn mark_plans_dirty_to_root(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    plans: &[SplicePlan],
    all_plans: bool,
) {
    cold::mark_plans_dirty_to_root(taffy, tree, plans, all_plans);
}

#[inline]
pub(super) fn refresh_old_scratch(
    old_scratch: &mut types::OldTreeScratch,
    slot_cap: usize,
    undo: &types::CommitUndo,
    inserted: &[usize],
) {
    old_scratch.reset(undo);
    old_scratch.populate(slot_cap, undo, inserted);
}

impl Measurement<'_> {
    /// Attempts to solve and place only the spliced definite-size `RetainedRegion` containers via
    /// [`LayoutEngine::compute_subtree_layout`] without dirtying or traversing ancestors above
    /// them. Returns `false` on a mid-pass font-epoch bump or unexpected container box shift so
    /// the caller falls back cleanly to full root `self.solve`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_solve_retained_subtrees(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        plans: &[SplicePlan],
        scan: &UntouchedScan,
        old_scratch: &mut types::OldTreeScratch,
        interior_slots: &mut Vec<usize>,
        inline_undo_ids: &mut Vec<(usize, NodeId, Option<MRect>)>,
        text_epoch: u64,
    ) -> bool {
        let scale = self.env.scale;
        let any_dirty = plans.iter().any(|p| p.dirty);
        let mut total_computed = 0usize;
        for (idx, plan) in plans.iter().enumerate() {
            if !plan.dirty && (any_dirty || idx > 0) {
                continue;
            }
            let Some(computed) =
                solve_retained_plan_layout(taffy, text, &self.tree, plan, text_epoch, scale)
            else {
                return false;
            };
            total_computed += computed;
        }
        self.stats.layout_nodes = total_computed;

        #[cfg(debug_assertions)]
        {
            for plan in plans {
                for s in self.tree.walk_present_from(plan.container_slot) {
                    let n = self.tree.node(s);
                    debug_assert!(
                        n.id != NodeId(0) && self.tree.node_index.get(&n.id).copied() == Some(s),
                        "retained node_index mismatch at slot {s} (id={:?})",
                        n.id,
                    );
                }
            }
            self.assert_spliced_container_geom(taffy, plans);
        }

        for plan in plans {
            place_spliced_subtree(taffy, &mut self.tree, &mut self.undo, plan.container_slot);
        }

        old_scratch.populate(self.tree.slot_cap(), &self.undo, &self.delta.inserted);
        let mut bumped_reused_epoch = self.layout_in_place_interior_text(
            text,
            taffy,
            plans,
            old_scratch,
            interior_slots,
            inline_undo_ids,
            scale,
        );
        if !scan.relayout_text.is_empty() || self.reflow_widths.is_some_and(|m| !m.is_empty()) {
            bumped_reused_epoch |= self.relayout_exterior_text(
                text,
                taffy,
                cold::ExteriorTextCtx { plans, scan },
                old_scratch,
                inline_undo_ids,
            );
        }
        old_scratch.reset(&self.undo);

        if text.text_epoch() != text_epoch {
            return false;
        }
        self.tree
            .node_index
            .set_last_solve_meta(total_computed, bumped_reused_epoch);
        true
    }

    /// Lays out text and inline children for every spliced plan's present interior in place,
    /// consulting `old_scratch` (already populated from `self.undo` and `self.delta.inserted`) for
    /// pre-commit node comparison. Returns `true` if any reused node's paint epoch was bumped.
    #[allow(clippy::too_many_arguments)]
    fn layout_in_place_interior_text(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        plans: &[SplicePlan],
        old_scratch: &mut types::OldTreeScratch,
        interior_slots: &mut Vec<usize>,
        inline_undo_ids: &mut Vec<(usize, NodeId, Option<MRect>)>,
        scale: f32,
    ) -> bool {
        let mut bumped_reused_epoch = false;
        for plan in plans {
            interior_slots.clear();
            interior_slots.extend(self.tree.walk_present_from(plan.container_slot).skip(1));
            for &i in interior_slots.iter() {
                let n0 = self.tree.node(i);
                if n0.deferred_offscreen() || n0.text_spec().is_none() {
                    continue;
                }
                let cur_text_epoch = text.text_epoch();
                let (is_reused, keep, has_inline, reflow_relaid) = {
                    let tree: &types::TreeState = &self.tree;
                    let old_view = tree.old_tree_view(old_scratch, &self.undo);
                    let n = tree.node(i);
                    let spec = n.text_spec().expect("checked text_spec above");
                    if !n.repainted()
                        && let Some(old) = old_view.old_node(i)
                        && old.id == n.id
                        && old.path == n.path
                    {
                        let reflow = self
                            .reflow_widths
                            .filter(|m| !m.is_empty())
                            .and_then(|m| m.get(&old.id).copied());
                        let old_has_ov =
                            !self.undo.overrides.is_empty() && old.geom_flags.has_local_override();
                        let old_g = self.prev_geom(&*taffy);
                        let cur_g = self.curr_geom(&*taffy);
                        let ins = cur_g.inset(n);
                        let w = (taffy.box_layout(n.taffy).w - ins[0] - ins[2]).max(0.0);
                        let epoch_stale = n.text_epoch() != cur_text_epoch;
                        let keep = !old_has_ov
                            && if spec.cold.live.is_some() {
                                text_layout::can_keep_live_text_layout(
                                    n, spec, old, old_g, w, epoch_stale, reflow,
                                )
                            } else {
                                text_layout::can_keep_reused_text_layout(
                                    n, spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                                )
                            };
                        (true, keep, text_layout::needs_inline_placement(spec), reflow.is_some())
                    } else {
                        (false, false, false, false)
                    }
                };
                if keep {
                    if has_inline {
                        place_inline_children_with_undo(
                            taffy,
                            text,
                            &mut self.tree,
                            &mut self.undo,
                            self.departing_glides,
                            inline_undo_ids,
                            i,
                            false,
                            scale,
                        );
                        refresh_old_scratch(
                            old_scratch,
                            self.tree.slot_cap(),
                            &self.undo,
                            &self.delta.inserted,
                        );
                    }
                    continue;
                }
                let (bumped, placed_inline) = layout_spliced_node_text(
                    taffy,
                    text,
                    &mut self.tree,
                    &mut self.undo,
                    &mut self.delta,
                    self.departing_glides,
                    inline_undo_ids,
                    i,
                    is_reused,
                    reflow_relaid,
                    scale,
                );
                if placed_inline {
                    refresh_old_scratch(
                        old_scratch,
                        self.tree.slot_cap(),
                        &self.undo,
                        &self.delta.inserted,
                    );
                }
                bumped_reused_epoch |= is_reused && bumped;
            }
        }
        bumped_reused_epoch
    }
}

/// Updates `geom_flags`, `local_overrides`, and `root_origins` for present descendants of
/// `container_slot` by walking `SlotTopo` in place, recording pre-commit snapshots in `undo`.
pub(super) fn place_spliced_subtree(
    taffy: &LayoutEngine,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    container_slot: usize,
) {
    use crate::el::{Flow, Pin};
    use types::NodeGeomFlags as GF;

    tree.ensure_origins();
    let record = undo.saved_valid;
    let saved_len = undo.saved_slot_len;
    let types::TreeLayoutMut { nodes, topo, local_overrides, root_origins, .. } =
        tree.split_layout_mut();
    let mut cur =
        inline::next_present_in_subtree(nodes, topo, container_slot, container_slot, true);
    while let Some(i) = cur {
        let mut l = taffy.box_layout(nodes[i].taffy);
        let parent = nodes[i].parent();
        let rtl_parent =
            parent.is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing);
        if rtl_parent && let Some(p) = parent {
            l.x = types::NodeGeom::with_overrides(taffy, local_overrides).w(&nodes[p]) - l.x - l.w;
        }
        let target_flags = if rtl_parent { GF(GF::RTL_MIRRORED_PARENT) } else { GF::EMPTY };
        if nodes[i].geom_flags != target_flags {
            if record && i < saved_len {
                undo.record_updated_node(i, nodes[i].clone());
            }
            if nodes[i].geom_flags.has_local_override()
                && let Some(prev) = local_overrides.remove(&nodes[i].id)
                && record
            {
                undo.record_override(nodes[i].id, Some(prev));
            }
            nodes[i].geom_flags = target_flags;
        }
        let [px, py] = parent.map_or([0.0, 0.0], |p| root_origins[p]);
        let next_origin = [px + l.x, py + l.y];
        let prev_origin = root_origins[i];
        if prev_origin[0].to_bits() != next_origin[0].to_bits()
            || prev_origin[1].to_bits() != next_origin[1].to_bits()
        {
            if record && i < saved_len {
                undo.record_origin(i, prev_origin);
            }
            root_origins[i] = next_origin;
        }
        cur = inline::next_present_in_subtree(nodes, topo, container_slot, i, true);
    }
}

/// Lays out text and inline children for one node on the subtree-layout splice path, matching
/// `relayout::solve`. Returns `(epoch_bumped, placed_inline)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_spliced_node_text(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    inline_undo_ids: &mut Vec<(usize, NodeId, Option<MRect>)>,
    i: usize,
    is_reused: bool,
    reflow_relaid: bool,
    scale: f32,
) -> (bool, bool) {
    let (w, prev_text_epoch, had_waiting, prev_para_id, has_inline, is_live, has_live_seen) = {
        let n = tree.node(i);
        let Some(spec) = n.text_spec() else {
            return (false, false);
        };
        let ins = types::NodeGeom::with_overrides(&*taffy, &tree.local_overrides).inset(n);
        let w = (taffy.box_layout(n.taffy).w - ins[0] - ins[2]).max(0.0);
        let had_waiting = matches!(
            n.text_layout(),
            Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting()
        );
        let prev_para_id = match n.text_layout() {
            Some(crate::text::TextLayout::Paragraphs(p)) if !p.waiting() => Some(p.id()),
            _ => None,
        };
        (
            w,
            n.text_epoch(),
            had_waiting,
            prev_para_id,
            text_layout::needs_inline_placement(spec),
            spec.cold.live.is_some(),
            n.cold.get().is_some_and(|c| c.live_text_seen.is_some()),
        )
    };
    if undo.saved_valid && i < undo.saved_slot_len {
        undo.record_updated_node(i, tree.node(i).clone());
    }
    if is_reused {
        delta.updated.push(i);
    }
    let mut epoch_bumped = false;
    if is_live {
        if has_live_seen {
            {
                let types::TreeLayoutMut { nodes, tables, local_overrides, .. } =
                    tree.split_layout_mut();
                relayout::lay_out_live_text_in_place(
                    text,
                    &mut nodes[i],
                    tables,
                    types::NodeGeom::with_overrides(&*taffy, local_overrides),
                    scale,
                );
                nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            }
            if has_inline {
                place_inline_children_with_undo(
                    taffy,
                    text,
                    tree,
                    undo,
                    departing_glides,
                    inline_undo_ids,
                    i,
                    reflow_relaid,
                    scale,
                );
                return (true, true);
            }
            return (true, false);
        }
        if is_reused {
            tree.node_mut(i).epoch = crate::runtime::paint::state::next_epoch();
            epoch_bumped = true;
        }
    } else {
        crate::runtime::motion::tracks::record_departing_glide(departing_glides, tree.node(i));
        text_layout::release_non_paragraph_layout(tree.node_mut(i));
    }
    {
        let types::TreeLayoutMut { nodes, tables, local_overrides, .. } = tree.split_layout_mut();
        relayout::lay_out_text(
            text,
            &mut nodes[i],
            tables,
            types::NodeGeom::with_overrides(&*taffy, local_overrides),
            w,
            scale,
        );
        let para_id_changed = (is_reused || prev_para_id.is_some())
            && matches!(
                nodes[i].text_layout(),
                Some(crate::text::TextLayout::Paragraphs(p)) if Some(p.id()) != prev_para_id
            );
        if !epoch_bumped
            && (reflow_relaid
                || had_waiting
                || para_id_changed
                || nodes[i].text_epoch() != prev_text_epoch)
        {
            nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            epoch_bumped = true;
        }
    }
    let mut placed_inline = false;
    if has_inline {
        place_inline_children_with_undo(
            taffy,
            text,
            tree,
            undo,
            departing_glides,
            inline_undo_ids,
            i,
            reflow_relaid,
            scale,
        );
        placed_inline = true;
        if reflow_relaid {
            epoch_bumped = true;
        }
    }
    (epoch_bumped, placed_inline)
}

/// Returns whether any deferred strictly-exterior `above` (target or boundary) or `span_y_of`
/// node references a key present in any dirty plan's old or new interior, requiring full root
/// layout placement instead of subtree-only solving.
#[doc(hidden)]
pub fn external_deps_touch_plans(
    external_dep_nodes: &[usize],
    tree: &types::TreeState,
    old_view: types::OldTreeView<'_>,
    plans: &[SplicePlan],
) -> bool {
    if external_dep_nodes.is_empty() {
        return false;
    }
    cold::external_deps_touch_plans(external_dep_nodes, tree, old_view, plans)
}

/// Tracks tree-wide layout blockers and untouched text nodes discovered while scanning unchanged
/// exterior nodes during an isolated [`RetainedRegion`](crate::RetainedRegion) splice.
#[doc(hidden)]
pub struct UntouchedScan {
    text_epoch: u64,
    scale_bits: u32,
    #[doc(hidden)]
    pub has_external_dep: bool,
    /// Slots of strictly exterior nodes carrying `above` or `span_y_of`, checked against dirty
    /// plan interiors after flattening so unrelated exterior anchors keep subtree layout.
    #[doc(hidden)]
    pub external_dep_nodes: Vec<usize>,
    #[doc(hidden)]
    pub relayout_text: Vec<usize>,
}

impl UntouchedScan {
    #[doc(hidden)]
    pub fn new(text_epoch: u64, scale_bits: u32) -> Self {
        Self {
            text_epoch,
            scale_bits,
            has_external_dep: false,
            external_dep_nodes: Vec::new(),
            relayout_text: Vec::new(),
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn record(&mut self, n: &Node, slot: usize) {
        if self.has_external_dep {
            return;
        }
        let Some(extra) = n.cold.extra() else {
            return;
        };
        let cold = extra.cold.get();
        let rare = cold.and_then(|c| c.rare.get());
        if let Some(r) = rare {
            if r.aspect_fit.is_some() {
                self.has_external_dep = true;
                return;
            }
            if r.above.is_some() || r.span_y_of.is_some() {
                self.external_dep_nodes.push(slot);
            }
        }
        if n.deferred_offscreen() {
            return;
        }
        let Some(nt) = extra.text.as_ref() else {
            return;
        };
        if nt.epoch != self.text_epoch {
            self.has_external_dep = true;
            return;
        }
        if nt.layout.is_none() {
            self.relayout_text.push(slot);
            return;
        }
        let spec = &*nt.spec;
        let text_rare = spec.cold.get().and_then(|c| c.rare.get());
        if text_rare.is_some_and(|r| r.live.is_some()) {
            return;
        }
        // Inputs defer to `can_keep_reused_text_layout` in `relayout_exterior_text` once
        // `tables`, box width, and `reflow_widths` are available.
        let can_keep = rare.is_none_or(|r| r.input.is_none())
            && !spec.redacted
            && cold.is_none_or(|c| !c.a11y.secure)
            && text_rare.is_none_or(|r| r.advance_in.is_none())
            && spec.shape().is_some_and(|(sb, _)| sb == self.scale_bits);
        if !can_keep {
            self.relayout_text.push(slot);
        }
    }
}
