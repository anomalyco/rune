//! Reusing a [`memo`](crate::memo)'s flattened `Node` slice and Taffy `NodeId` subtree across
//! commits when neither the memo's inputs, its root modifiers nor its inherited flatten state
//! changed, rebasing node paths and ids only when its parent path moved.
use super::*;

mod same;
mod siblings;
pub(in crate::runtime) use same::same_root_el;
pub(crate) use same::same_visual;
pub(crate) use siblings::{FlatTarget, SiblingSpanKey};
pub(in crate::runtime) use siblings::{attach_retained_sibling_plan, take_retained_sibling_candidate, try_reuse_sibling_range};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct InheritedFlatten {
    pub(in crate::runtime) motion: Spring,
    pub(in crate::runtime) in_row: RowLayout,
    pub(in crate::runtime) parent_is_stack: bool,
    pub(in crate::runtime) instant_changes: bool,
    pub(in crate::runtime) instant_entrances: bool,
    pub(in crate::runtime) hidden: bool,
    pub(in crate::runtime) inert: bool,
    /// The parent's `El::selection_enabled(false)` subtree.
    pub(in crate::runtime) selection_off: bool,
    pub(in crate::runtime) freeze_while_selected: bool,
    pub(in crate::runtime) in_secure: bool,
    /// The parent's flow (`El::dir`).
    pub(in crate::runtime) flow: crate::el::Flow,
    pub(in crate::runtime) directed: bool,
    pub(in crate::runtime) trace_namespace: Option<(&'static str, &'static str)>,
    pub(in crate::runtime) scale_bits: u32,
    /// The window's foreground (`Cx::foreground`), which a memo's uncoloured text took.
    pub(in crate::runtime) foreground: Option<Color>,
}

pub(crate) struct FlattenedMemo {
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) root_id: NodeId,
    pub(in crate::runtime) last_id: NodeId,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<Rc<(Anim, Anim)>>,
}

pub(crate) struct PendingFlat {
    pub(in crate::runtime) target: FlatTarget,
    pub(in crate::runtime) start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) inherited: InheritedFlatten,
    pub(in crate::runtime) hover_within: Option<Rc<(Anim, Anim)>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ReusedSpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
    pub(in crate::runtime) same_path: bool,
    /// `true` only when every slot in `old_start..old_start + len` holds a `Node::moved_stub`,
    /// allowing `clear_old_nodes` to skip `drop_in_place` across the entire span.
    /// A `same_path` committing span with `input` nodes sets `moved: false` because input slots
    /// stay cloned in `old_nodes` while non-input siblings move as stubs; `restore_moved_nodes`
    /// checks `is_moved_stub()` per slot on all `same_path` spans.
    pub(in crate::runtime) moved: bool,
}

/// A contiguous sub-range of `nodes` (`new_start .. new_start + len`, from `old_start`) whose
/// per-node `apply` diff is a guaranteed no-op.
#[derive(Clone, Copy)]
pub(crate) struct CleanApplySpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
}

pub(in crate::runtime) fn is_in_clean_spans(spans: &[CleanApplySpan], i: usize) -> bool {
    let idx = spans.partition_point(|s| s.new_start <= i);
    idx > 0 && {
        let s = &spans[idx - 1];
        i < s.new_start + s.len
    }
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s, stopping early if `f`
/// returns `true`. When `only_moved` is true, skips only spans where every old slot is a
/// `Node::moved_stub`; otherwise skips every `same_path` span. Fast-paths ordered spans with
/// zero allocation; falls back to sorting into `spans_scratch` only when spans arrive out of
/// `old_start` order.
pub(in crate::runtime) fn any_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    mut f: impl FnMut(usize) -> bool,
) -> bool {
    if old_len == 0 {
        return false;
    }
    let active = |s: &ReusedSpan| -> bool {
        let ok = if only_moved { s.moved } else { s.same_path };
        ok && s.len > 0
            && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
            && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
    };
    let mut prev_end = 0usize;
    let mut ordered = true;
    let mut any_span = false;
    for s in reused {
        if !active(s) {
            continue;
        }
        any_span = true;
        if s.old_start < prev_end {
            ordered = false;
            break;
        }
        prev_end = s.old_start + s.len;
    }
    if !any_span {
        for oi in 0..old_len {
            if f(oi) {
                return true;
            }
        }
        return false;
    }
    if ordered {
        let mut cur = 0usize;
        for s in reused {
            if !active(s) {
                continue;
            }
            for oi in cur..s.old_start {
                if f(oi) {
                    return true;
                }
            }
            cur = s.old_start + s.len;
        }
        for oi in cur..old_len {
            if f(oi) {
                return true;
            }
        }
        return false;
    }
    spans_scratch.clear();
    spans_scratch.extend(
        reused
            .iter()
            .filter(|s| active(s))
            .map(|s| (s.old_start, s.old_start + s.len)),
    );
    spans_scratch.sort_unstable_by_key(|&(start, _)| start);
    let mut cur = 0usize;
    for &(start, end) in spans_scratch.iter() {
        for oi in cur..start {
            if f(oi) {
                return true;
            }
        }
        if end > cur {
            cur = end;
        }
    }
    for oi in cur..old_len {
        if f(oi) {
            return true;
        }
    }
    false
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s.
#[inline]
pub(in crate::runtime) fn for_each_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    mut f: impl FnMut(usize),
) {
    any_outside_old_spans(old_len, new_len, reused, only_moved, spans_scratch, |oi| {
        f(oi);
        false
    });
}

fn push_clean_span(out: &mut Vec<CleanApplySpan>, new_start: usize, old_start: usize, len: usize) {
    if let Some(last) = out.last_mut()
        && last.new_start + last.len == new_start
        && last.old_start + last.len == old_start
    {
        last.len += len;
    } else {
        out.push(CleanApplySpan { new_start, old_start, len });
    }
}

impl CommitState {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn node_clean_for_apply(
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        entering_ids: &HashSet<NodeId>,
        new_n: &Node,
        old_n: &Node,
        any_animating: bool,
        assume_present: bool,
        has_entering: bool,
        has_live_rows: bool,
        has_flights: bool,
        has_aspect_snap: bool,
        span_has_matched_or_loop: bool,
        span_has_reveal_text: bool,
    ) -> bool {
        if new_n.id != old_n.id || new_n.local != old_n.local || new_n.hidden != old_n.hidden || old_n.group_fade() || new_n.vis_flags.ride_trailing() {
            return false;
        }
        let is_present = if assume_present {
            let ok = !has_entering || !entering_ids.contains(&new_n.id);
            debug_assert_eq!(scene.phase(new_n.id) == Some(PresencePhase::Present), ok);
            ok
        } else {
            scene.phase(new_n.id) == Some(PresencePhase::Present)
        };
        is_present
            && (!any_animating || !scene.store().is_node_animating(new_n.id))
            && (!span_has_matched_or_loop || new_n.cold.get().is_none_or(|c| c.matched.is_none() && c.looping.is_none()))
            && (!has_live_rows || !live_rows.contains_key(&new_n.id))
            && (!has_flights || !motion.flying.iter().any(|f| f.0 == new_n.id))
            && (!has_aspect_snap || !tree.aspect_snap.contains(&new_n.id))
            && (!span_has_reveal_text || new_n.text().is_none_or(|t| t.reveal < 0.0 || motion.reveal_caught_up(new_n.id, t.display_str(new_n.input.as_deref()).len())))
    }

    fn first_child_snaps_moved(&self, scene: &Scene, nodes: &[Node], i: usize) -> bool {
        let n = &nodes[i];
        if n.in_row() != RowLayout::Snaps || i == 0 || n.parent() != Some(i - 1) || n.has_live_rect() {
            return false;
        }
        let mut sr = n.local;
        if !self.virtuals.is_empty()
            && let Some(v) = self.virtuals.get(nodes[i - 1].path.as_str())
            && v.uses_growth_rows()
        {
            sr.y = v.scene_y(sr.y);
        }
        scene.get(n.id, prop::FRAME) != Some(sr)
    }

    /// Fills `out` with maximal contiguous clean sub-runs inside reused memo slices that can
    /// skip `apply`'s per-node diff loop.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn clean_apply_spans(
        &self,
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        nodes: &[Node],
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        let empty_entering = HashSet::default();
        self.clean_apply_spans_with_summary(
            tree, scene, motion, live_rows, None, &empty_entering, false, 0,
            nodes, reused, can_skip, reorder_jump, out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn clean_apply_spans_with_summary(
        &self,
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        summary: Option<&super::apply::scan::TreeScanSummary>,
        entering_ids: &HashSet<NodeId>,
        assume_old_present: bool,
        prev_present_len: usize,
        nodes: &[Node],
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        out.clear();
        if !can_skip || reused.is_empty() { return; }
        out.reserve(reused.len());
        let any_animating = scene.store().active_len() > 0;
        let has_entering = !entering_ids.is_empty();
        let has_live_rows = !live_rows.is_empty();
        let has_flights = !motion.flying.is_empty();
        let has_aspect_snap = !tree.aspect_snap.is_empty();
        for span in reused {
            if !span.same_path || span.len == 0 || span.old_start + span.len > tree.nodes.len() || span.new_start + span.len > nodes.len() { continue; }
            let (r_new, r_old) = (&nodes[span.new_start], &tree.nodes[span.old_start]);
            if !scene.contains(r_new.id) || matches!(scene.phase(r_new.id), Some(PresencePhase::Exiting { .. })) { continue; }
            let span_assume_present = assume_old_present && span.old_start + span.len <= prev_present_len;
            let span_end = span.new_start + span.len;
            let span_has_matched_or_loop = summary.is_none_or(|s| s.has_any_in_matched_or_loop(span.new_start, span_end));
            let span_has_reveal_text = summary.is_none_or(|s| s.has_any_in_reveal_text(span.new_start, span_end));
            let mut scene_rect = r_new.local;
            if !self.virtuals.is_empty() && let Some(v) = r_new.parent().and_then(|p| self.virtuals.get(nodes[p].path.as_str())) && v.uses_growth_rows() { scene_rect.y = v.scene_y(scene_rect.y); }
            let parent_top_clean = r_new.in_row() != RowLayout::Snaps
                || r_new.parent().is_none_or(|p| {
                    nodes.get(p + 1).is_none_or(|first_sib| {
                        first_sib.has_live_rect() || {
                            let mut sr = first_sib.local;
                            if !self.virtuals.is_empty() && let Some(v) = self.virtuals.get(nodes[p].path.as_str()) && v.uses_growth_rows() { sr.y = v.scene_y(sr.y); }
                            scene.get(first_sib.id, prop::FRAME) == Some(sr)
                        }
                    })
                });
            let root_clean = Self::node_clean_for_apply(
                tree, scene, motion, live_rows, entering_ids, r_new, r_old,
                any_animating, span_assume_present, has_entering, has_live_rows, has_flights,
                has_aspect_snap, span_has_matched_or_loop, span_has_reveal_text,
            )
                && parent_top_clean
                && r_new.parent().map(|p| nodes[p].id) == r_old.parent().map(|p| tree.nodes[p].id)
                && (self.virtuals.is_empty() || !self.virtuals.contains_key(r_new.path.as_str()))
                && scene.is_resting_at(r_new.id, scene_rect)
                && (motion.stacks.is_empty() || reorder_jump(span.new_start) == 0.0)
                && (self.virtuals.is_empty()
                    || !r_new.parent().and_then(|p| self.virtuals.get(nodes[p].path.as_str())).is_some_and(crate::el::virtual_list::VirtualList::replaced_view));
            // While any matched flight is active, avoid skipping ancestors of a flying node so
            // `slid[parent] -> slid[child]` propagation in `apply` stays intact.
            if has_flights {
                if !root_clean { continue; }
                let span_has_flying = (1..span.len).any(|k| {
                    let id = nodes[span.new_start + k].id;
                    motion.flying.iter().any(|f| f.0 == id)
                });
                if span_has_flying { continue; }
            }
            if !root_clean && span.len <= 1 { continue; }
            let mut run_start = root_clean.then_some(0usize);
            for k in 1..span.len {
                let ni = span.new_start + k;
                let oi = span.old_start + k;
                if Self::node_clean_for_apply(
                    tree, scene, motion, live_rows, entering_ids, &nodes[ni], &tree.nodes[oi],
                    any_animating, span_assume_present, has_entering, has_live_rows, has_flights,
                    has_aspect_snap, span_has_matched_or_loop, span_has_reveal_text,
                ) {
                    run_start.get_or_insert(k);
                } else {
                    if let Some(start) = run_start.take() {
                        push_clean_span(out, span.new_start + start, span.old_start + start, k - start);
                    }
                    // An un-resting first `RowLayout::Snaps` child writes `top_moved[parent]` for
                    // its later siblings; stop skipping the rest of this span so those siblings
                    // run `slide_with_row`.
                    if self.first_child_snaps_moved(scene, nodes, ni) {
                        break;
                    }
                }
            }
            if let Some(start) = run_start {
                push_clean_span(out, span.new_start + start, span.old_start + start, span.len - start);
            }
        }
    }
}

pub(in crate::runtime) struct MemoFlattenCtx<'a> {
    pub(in crate::runtime) old_nodes: &'a mut [Node],
    pub(in crate::runtime) old_present_len: usize,
    pub(in crate::runtime) old_node_index: &'a NodeIndex,
    pub(in crate::runtime) old_cursor: usize,
    pub(in crate::runtime) committing: bool,
    pub(in crate::runtime) committed: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) committed_lists: &'a HashMap<u64, FlattenedMemo>,
    pub(in crate::runtime) committed_siblings: Option<&'a HashMap<SiblingSpanKey, FlattenedMemo>>,
    pub(in crate::runtime) retained: Option<&'a crate::memo::retained::RetainedRegistry>,
    pub(in crate::runtime) pending: Vec<PendingFlat>,
    pub(in crate::runtime) reused: Vec<ReusedSpan>,
    pub(in crate::runtime) path_ids: &'a mut HashMap<types::NodePath, NodeId>,
    pub(in crate::runtime) next_id: &'a mut u64,
    /// What text, icons and text fields without their own colour draw in (`Cx::foreground`).
    pub(in crate::runtime) foreground: Option<Color>,
    /// Runtime live clock and frame time for sampling `&Tween<f32>` live size bindings during flatten.
    pub(in crate::runtime) live_clock: Option<(&'a Arc<()>, f64)>,
    /// True when the commit lands running motion (`tx.commit.lands()`), so smoothed live sizes snap to target.
    pub(in crate::runtime) lands: bool,
    /// Set when flattening falls through on an unexpanded `HAS_VIRTUAL` memo placeholder whose
    /// virtual lists `keeps_windows` skipped populating.
    pub(in crate::runtime) missed_virtual_memo: bool,
    pub(in crate::runtime) frozen_texts: Option<&'a crate::runtime::selectable::freeze::FrozenMap>,
    pub(in crate::runtime) frozen_applied: usize,
}

pub(in crate::runtime) fn inherited_for(
    parent: Option<usize>,
    nodes: &[Node],
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    foreground: Option<Color>,
) -> (InheritedFlatten, Option<Rc<(Anim, Anim)>>) {
    let parent_is_stack = parent.is_some_and(|p| nodes[p].growth.is_some());
    let instant_changes = parent.is_some_and(|p| nodes[p].instant_changes());
    let instant_entrances = parent.is_some_and(|p| nodes[p].instant_entrances());
    let hidden = parent.is_some_and(|p| nodes[p].hidden);
    let inert = parent.is_some_and(|p| nodes[p].inert);
    let trace_namespace = parent.and_then(|p| nodes[p].trace_namespace);
    let hover_within = parent.and_then(|p| nodes[p].hover_within.clone());
    (
        InheritedFlatten {
            motion,
            in_row,
            parent_is_stack,
            instant_changes,
            instant_entrances,
            hidden,
            inert,
            selection_off: parent.is_some_and(|p| nodes[p].selection_off),
            freeze_while_selected: !parent.is_some_and(|p| nodes[p].in_secure())
                && parent.is_some_and(|p| nodes[p].freeze_while_selected()),
            in_secure: parent.is_some_and(|p| nodes[p].in_secure()),
            flow: parent.map_or(crate::el::Flow::Ltr, |p| nodes[p].flow),
            directed: parent.is_some_and(|p| nodes[p].directed()),
            trace_namespace,
            scale_bits: scale.to_bits(),
            foreground,
        },
        hover_within,
    )
}

pub(super) fn path_matches(old_path: &str, parent_path: &str, key: Option<&str>, index: usize) -> bool {
    let tail = if parent_path.is_empty() {
        old_path
    } else {
        let Some(rest) = old_path.strip_prefix(parent_path).and_then(|r| r.strip_prefix('/')) else {
            return false;
        };
        rest
    };
    match key {
        Some(k) => !tail.contains('/') && super::path::segment_matches_key(tail, k),
        None => tail.strip_prefix('#').is_some_and(|n| !n.contains('/') && n.parse::<usize>().ok() == Some(index)),
    }
}

/// Whether freshly flattened virtual-row nodes can be reused across commits without breaking
/// secure-text, modal, anchor, aspect-fit, or non-virtual growth invariants.
pub(in crate::runtime) fn nodes_reusable(slice: &[Node]) -> bool {
    slice.iter().all(|n| {
        !n.is_secure()
            && !n.virtual_items()
            && n.handlers.get().is_none_or(|h| h.modal.is_none())
            && n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| {
                r.aspect_fit.is_none()
                    && r.above.is_none()
                    && r.portal.is_none()
                    && (r.growth.is_none() || n.virtual_list())
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn reuse_flattened_slice(
    flat: &FlattenedMemo,
    allow_rebase: bool,
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    inherited: InheritedFlatten,
    hover_within: Option<Rc<(Anim, Anim)>>,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let end = flat.start.checked_add(flat.len)?;
    if flat.len == 0 || end > ctx.old_present_len || end > ctx.old_nodes.len() {
        return None;
    }
    let old_slice = &ctx.old_nodes[flat.start..end];
    if old_slice[0].is_moved_stub() || old_slice[0].path.is_empty() || old_slice[0].id != flat.root_id || old_slice[flat.len - 1].id != flat.last_id {
        return None;
    }
    // By value: a view that sets `hover_motion_within` above the memo builds a new pair each time.
    if flat.inherited != inherited || flat.hover_within.as_deref() != hover_within.as_deref() {
        return None;
    }
    if el.key.as_deref() != old_slice[0].key.as_deref() {
        return None;
    }
    if !old_slice.iter().all(|old| !old.is_moved_stub() && !old.path.is_empty() && taffy.can_reuse(old.id.0, old.taffy)) {
        return None;
    }
    // A picture that takes a side from its image's ratio keeps its layout only while the image
    // keeps that ratio: one still loading when it was flattened gets its size later.
    if !old_slice.iter().all(|old| old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| old.vis.pixels.as_ref().is_some_and(|p| super::flatten::pixel_ratio(p) == r))) {
        return None;
    }

    let old_root_path = old_slice[0].path.as_str();
    let same_path = path_matches(old_root_path, parent_path, el.key.as_deref(), index);
    let has_input = old_slice.iter().any(|old| old.input.is_some());
    if !same_path && (!allow_rebase || has_input) {
        return None;
    }
    if has_input && old_slice.iter().any(Node::is_secure) {
        return None;
    }
    let new_start = nodes.len();
    let can_move = same_path && ctx.committing;
    // Clone only `old.input.is_some()` slots in a `same_path` committing slice so
    // `sync_requested_focus` and `apply` still see the prior commit's `old.input`, while moving
    // all non-input siblings via `Node::take_moved`. Keep `moved: false` when `has_input` so
    // `clear_old_nodes` still drops the cloned input slot(s) in `old_nodes`.
    let moved = can_move && !has_input;
    let root_taffy = old_slice[0].taffy;

    if can_move {
        for k in 0..flat.len {
            let new_idx = new_start + k;
            let slot = &mut ctx.old_nodes[flat.start + k];
            taffy.reuse_slot(slot.taffy, new_idx as u32);
            let n = if has_input && slot.input.is_some() {
                clone_reused_node(slot, k, new_start, flat.start, parent, el, slot.id, None)
            } else {
                let mut n = Node::take_moved(slot);
                n.set_scale_track(false);
                n.set_group_fade(false);
                n.set_virtual_mount(if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false });
                n.set_parent(if k == 0 { parent } else { n.parent().map(|p| new_start + (p - flat.start)) });
                n.target = [0.0; 4];
                n.local = MRect::ZERO;
                n.inset = [0.0; 4];
                n
            };
            nodes.push(n);
        }
    } else if same_path {
        for (k, old) in old_slice.iter().enumerate() {
            let new_idx = new_start + k;
            taffy.reuse_slot(old.taffy, new_idx as u32);
            nodes.push(clone_reused_node(old, k, new_start, flat.start, parent, el, old.id, None));
        }
    } else {
        let new_root_path = node_path(parent_path, el.key.as_deref(), index);
        let mut rebased = Vec::with_capacity(flat.len);
        for (k, old) in old_slice.iter().enumerate() {
            let path = if k == 0 {
                new_root_path.clone()
            } else {
                let tail = &old.path[old_root_path.len()..];
                let mut s = String::with_capacity(new_root_path.len() + tail.len());
                s.push_str(&new_root_path);
                s.push_str(tail);
                s
            };
            if ctx.path_ids.get(path.as_str()).is_some_and(|id| taffy.is_used_this_commit(id.0)) {
                return None;
            }
            rebased.push(path);
        }
        let mut new_paths = Vec::with_capacity(flat.len);
        let mut new_ids = Vec::with_capacity(flat.len);
        for path in rebased {
            let (shared, id) = match ctx.path_ids.get_key_value(path.as_str()) {
                Some((existing, &id)) => (existing.clone(), id),
                None => {
                    let shared = types::NodePath::from(path);
                    let id = NodeId(*ctx.next_id);
                    *ctx.next_id += 1;
                    ctx.path_ids.insert(shared.clone(), id);
                    (shared, id)
                }
            };
            new_paths.push(shared);
            new_ids.push(id);
        }
        taffy.rekey_and_reuse_batch(
            old_slice
                .iter()
                .zip(new_ids.iter())
                .enumerate()
                .map(|(k, (old, new_id))| (old.id.0, new_id.0, old.taffy, (new_start + k) as u32)),
        );
        for (k, ((old, path), id)) in old_slice.iter().zip(new_paths).zip(new_ids).enumerate() {
            nodes.push(clone_reused_node(old, k, new_start, flat.start, parent, el, id, Some(path)));
        }
    }

    if same_path {
        ctx.old_cursor = end;
    }
    // `flat` already lives in `committed` / `committed_lists`; `commit_flattened` rebases it
    // (and any nested memos inside it) in place from this `ReusedSpan` without re-inserting it.
    ctx.reused.push(ReusedSpan {
        new_start,
        old_start: flat.start,
        len: flat.len,
        same_path,
        moved,
    });
    Some(root_taffy)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn clone_reused_node(
    old: &Node,
    k: usize,
    new_start: usize,
    flat_start: usize,
    parent: Option<usize>,
    el: &El,
    id: NodeId,
    path: Option<types::NodePath>,
) -> Node {
    let keep_live = old.text().is_some_and(|t| t.cold.live.is_some());
    let keep_paragraphs = path.is_none() && matches!(old.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)));
    let mut n = old.clone();
    n.id = id;
    if let Some(path) = path {
        n.path = path;
    }
    if !keep_live {
        if !keep_paragraphs {
            n.set_text_layout(None);
        }
        n.set_elided(None);
        n.clear_tabular_layout();
    }
    if old.input.is_some() {
        n.epoch = crate::runtime::paint_keep::next_epoch();
    }
    n.clear_commit_marks();
    n.set_scale_track(false);
    n.set_group_fade(false);
    n.set_virtual_mount(if k == 0 { el.flags.has(crate::el::ElFlags::VIRTUAL_MOUNT) } else { false });
    n.set_parent(if k == 0 { parent } else { old.parent().map(|p| new_start + (p - flat_start)) });
    n.target = [0.0; 4];
    n.local = MRect::ZERO;
    n.inset = [0.0; 4];
    n.clear_run_layout();
    n
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_memo(
    el: &El,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let built = el.memo_built()?;
    if !built.reusable || !same_root_el(el, built, false) {
        return None;
    }
    let flat = ctx.committed.get(&built.id)?;
    let (inherited, hover_within) = inherited_for(parent, nodes, motion, in_row, scale, ctx.foreground);
    reuse_flattened_slice(flat, !built.has_path_bind, el, parent, parent_path, index, inherited, hover_within, taffy, nodes, ctx)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn try_reuse_virtual_list(
    el: &El,
    list_id: u64,
    parent: Option<usize>,
    parent_path: &str,
    index: usize,
    motion: Spring,
    in_row: RowLayout,
    scale: f32,
    taffy: &mut LayoutEngine,
    nodes: &mut Vec<Node>,
    ctx: &mut MemoFlattenCtx<'_>,
) -> Option<SlotId> {
    let flat = ctx.committed_lists.get(&list_id)?;
    let (inherited, hover_within) = inherited_for(parent, nodes, motion, in_row, scale, ctx.foreground);
    reuse_flattened_slice(flat, false, el, parent, parent_path, index, inherited, hover_within, taffy, nodes, ctx)
}

/// Puts `moved` slices back into `old_nodes` with their pre-pass geometry and flags before a
/// virtual-window retry or a layout-read, focus or caret re-measure.
pub(in crate::runtime) fn restore_moved_nodes(
    old_nodes: &mut [Node],
    nodes: &mut [Node],
    reused: &[ReusedSpan],
) {
    for span in reused.iter().filter(|s| s.moved || s.same_path) {
        for k in 0..span.len {
            let stub = &old_nodes[span.old_start + k];
            if !stub.is_moved_stub() {
                continue;
            }
            let n = &mut nodes[span.new_start + k];
            let same_box = (n.local == MRect::ZERO && n.inset == [0.0; 4])
                || (n.local.w == stub.local.w && n.local.h == stub.local.h && n.inset == stub.inset);
            (n.parent_idx, n.target, n.local, n.inset) = (stub.parent_idx, stub.target, stub.local, stub.inset);
            n.set_scale_track(stub.scale_track());
            n.set_group_fade(stub.group_fade());
            if n.is_secure() || !same_box { n.set_text_layout(None); n.set_elided(None); }
            n.clear_run_layout();
            if !n.text().is_some_and(|t| t.cold.live.is_some()) { n.clear_tabular_layout(); }
            std::mem::swap(&mut old_nodes[span.old_start + k], n);
        }
    }
}

impl crate::memo::MemoCache {
    /// Updates flattened subtree spans once `apply` installs `nodes` (`0..present_len`).
    /// `None` when `relayout` reused the previous commit's node array in place.
    pub(crate) fn commit_flattened(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        pending: Option<Vec<PendingFlat>>,
        mut reused: Vec<ReusedSpan>,
    ) {
        self.present_len = present_len;
        let Some(mut pending) = pending else {
            reused.clear();
            self.reused_scratch = reused;
            return;
        };
        // Reused memos, virtual lists, and nested memos inside them stay live at their rebased
        // index. `reused` spans are pairwise disjoint in `old_start..old_start + len` (each old
        // slot is claimed at most once per commit), so sorting by `old_start` (skipped when
        // already ordered) turns lookup into O(log R) binary search instead of an O(N * R) scan.
        #[cfg(test)]
        {
            self.last_reused_nodes = reused.iter().map(|s| s.len).sum();
        }
        if !self.flattened.is_empty()
            || !self.flattened_lists.is_empty()
            || !self.flattened_siblings.is_empty()
        {
            if reused.iter().any(|s| s.len == 0) {
                reused.retain(|s| s.len > 0);
            }
            if reused.is_empty() {
                self.flattened.clear();
                self.flattened_lists.clear();
                self.flattened_siblings.clear();
            } else {
                if !reused.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start) {
                    reused.sort_unstable_by_key(|s| s.old_start);
                }
                debug_assert!(reused.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start));
                let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>| {
                    if map.is_empty() {
                        return;
                    }
                    map.retain(|_, flat| {
                        let idx = reused.partition_point(|s| s.old_start <= flat.start);
                        if idx == 0 {
                            return false;
                        }
                        let span = &reused[idx - 1];
                        if flat.start + flat.len > span.old_start + span.len {
                            return false;
                        }
                        if span.new_start != span.old_start {
                            flat.start = span.new_start + (flat.start - span.old_start);
                        }
                        if !span.same_path {
                            flat.root_id = nodes[flat.start].id;
                            flat.last_id = nodes[flat.start + flat.len - 1].id;
                        }
                        true
                    });
                };
                rebase(&mut self.flattened);
                rebase(&mut self.flattened_lists);
                siblings::rebase_flattened_siblings(&mut self.flattened_siblings, &reused);
            }
        }
        for p in pending.drain(..) {
            if p.len == 0 || p.start + p.len > present_len {
                continue;
            }
            let flat = FlattenedMemo {
                start: p.start,
                len: p.len,
                root_id: nodes[p.start].id,
                last_id: nodes[p.start + p.len - 1].id,
                inherited: p.inherited,
                hover_within: p.hover_within,
            };
            match p.target {
                FlatTarget::Memo(id) => {
                    self.flattened.insert(id, flat);
                }
                FlatTarget::List(id) => {
                    self.flattened_lists.insert(id, flat);
                }
                FlatTarget::Sibling(key) => {
                    self.flattened_siblings.insert(key, flat);
                }
            }
        }
        reused.clear();
        self.pending_scratch = pending;
        self.reused_scratch = reused;
    }

    /// Rebases flattened subtree indices after `prune_exited` compacts `self.nodes`.
    pub(crate) fn on_prune(&mut self, remap: &[Option<usize>]) {
        self.present_len = remap
            .get(..self.present_len.min(remap.len()))
            .map_or(0, |s| s.iter().filter(|r| r.is_some()).count());
        let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>| {
            map.retain(|_, flat| {
                let Some(new_start) = remap.get(flat.start).copied().flatten() else {
                    return false;
                };
                let Some(new_last) = remap.get(flat.start + flat.len - 1).copied().flatten() else {
                    return false;
                };
                if new_last + 1 != new_start + flat.len {
                    return false;
                }
                flat.start = new_start;
                true
            });
        };
        rebase(&mut self.flattened);
        rebase(&mut self.flattened_lists);
        siblings::on_prune_siblings(&mut self.flattened_siblings, remap);
    }
}

#[cfg(test)]
#[path = "../memo_reuse_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "../memo_reuse_live_text_tests.rs"]
mod live_text_tests;
#[cfg(test)]
#[path = "../memo_reuse_scaling_tests.rs"]
mod scaling_tests;
