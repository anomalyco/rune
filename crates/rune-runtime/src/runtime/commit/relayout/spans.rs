//! Decoded image-aspect verification, scan-flag helpers, and in-place text-layout helpers for
//! `CommitKind::Relayout` and `Measurement::solve`.

use super::*;

const LINEAR_UNDO_LIMIT: usize = 8;

/// Whether every picture sizing a side from its pixels still has the ratio its Taffy style or
/// measure key was built with, so a viewport resize can relayout without flattening again.
#[doc(hidden)] pub fn pixel_aspects_unchanged(tree: &types::TreeState) -> bool {
    if !tree.aspect_snap.is_empty() {
        return false;
    }
    if !tree.has_pixel_aspect {
        return true;
    }
    tree.iter_nodes().all(|n| {
        n.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
            n.vis
                .pixels
                .as_ref()
                .is_some_and(|p| flatten::pixel_ratio(p) == r)
        })
    })
}

/// Resolves cached layout-scan flags (seeding from `NodeIndex` on the first `Relayout` after a
/// rebuild or remount) plus fail-closed `has_inputs` and `no_above_or_span_y` guards from a
/// validated `prev_summary` covering the `node_count` live present slots.
pub(super) fn relayout_scan_and_flags(
    this: &mut RuntimeCore,
    commit: u64,
    nodes_gen: u64,
    node_count: usize,
) -> (Option<RelayoutScanCache>, bool, bool) {
    anchor::layout::incremental::validate_place_clean_gens(
        &this.tree,
        this.commit.eager_scroll_cull.release_gen,
        this.frame.live_layout_gen,
    );
    let present_count = this.tree.present_count();
    let live_len = this.tree.live_len();
    let slot_cap = this.tree.slot_cap();
    let storage_ptr = this.tree.storage_ptr();
    let summary = (present_count == node_count
        && live_len == node_count
        && this.commit.apply_scratch.prev_summary.matches(
            nodes_gen,
            present_count,
            live_len,
            slot_cap,
            storage_ptr,
        ))
        .then_some(&this.commit.apply_scratch.prev_summary);
    let has_inputs = summary.is_none_or(|s| !s.flags.inputs.is_empty());
    let no_above_or_span_y = summary.is_some_and(|s| {
        (s.flags.flag_bits & prune::flags::F_ABOVE) == 0 && s.flags.span_y_nodes.is_empty()
    });
    debug_assert!(
        !no_above_or_span_y
            || this.tree.iter_nodes().all(|n| {
                n.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none())
            }),
        "prev_summary missed an above or span_y_of node"
    );
    let prev_scan = match this.commit.reuse.layout_scan.filter(|c| {
        c.commit == commit && c.nodes_gen == nodes_gen && c.node_count == node_count
    }) {
        Some(cached) => {
            #[cfg(any(test, feature = "test-helpers"))]
            {
                this.commit.reuse.layout_scan_hits =
                    this.commit.reuse.layout_scan_hits.wrapping_add(1);
            }
            Some(cached)
        }
        None => this
            .tree
            .node_index
            .committed_scan_flags_if_synced(live_len)
            .map(|bits| {
                #[cfg(any(test, feature = "test-helpers"))]
                {
                    this.commit.reuse.layout_scan_seeds =
                        this.commit.reuse.layout_scan_seeds.wrapping_add(1);
                }
                RelayoutScanCache {
                    commit,
                    nodes_gen,
                    node_count,
                    has_aspect_fit: (bits & crate::runtime::node_index::SCAN_ASPECT_FIT) != 0,
                    has_trailing: (bits & crate::runtime::node_index::SCAN_TRAILING) != 0,
                    has_auto_line_widgets: (bits
                        & crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS)
                        != 0,
                }
            }),
    };
    (prev_scan, has_inputs, no_above_or_span_y)
}

fn cull_viewports_unchanged(
    prev: &[eager_scroll_cull::EagerCullViewport],
    next: &[eager_scroll_cull::EagerCullViewport],
) -> bool {
    prev.len() == next.len()
        && prev.iter().zip(next).all(|(a, b)| {
            a.vp_id == b.vp_id
                && a.list_id == b.list_id
                && a.list_top.to_bits() == b.list_top.to_bits()
                && a.viewport_h.to_bits() == b.viewport_h.to_bits()
                && a.content_h.to_bits() == b.content_h.to_bits()
                && a.active_start == b.active_start
                && a.active_end == b.active_end
                && a.pinned_bottom == b.pinned_bottom
                && a.has_deferred == b.has_deferred
                && a.overscan_incomplete == b.overscan_incomplete
                && a.pinned_children == b.pinned_children
                && a.revealed_rows == b.revealed_rows
        })
}

/// Captures runtime-level cross-boundary state before a `CommitKind::Remount` measurement starts.
#[cfg(any(feature = "virtual-list", test, feature = "test-helpers"))]
pub(super) fn remount_boundary_env(
    this: &mut RuntimeCore,
    selection: &[layout_read::SelectedRange],
    inject_bump: bool,
) -> commit::remount::RemountBoundaryEnv {
    let _ = inject_bump;
    commit::remount::RemountBoundaryEnv {
        selection_paths: this.remount_selection_paths(selection),
        has_focus_or_ime_pending: this.kbd.focus_request.is_some()
            || this.kbd.pending_virtual_focus.is_some()
            || this.edit.caret_follow
            || this.edit.caret_follow_check.is_some()
            || this.edit.app_ime_owner.is_some(),
        has_active_flights: !this.motion.flying.is_empty() || this.motion.launches().pending(),
        above_fit_styles: this.commit.reuse.above_fit_styles.clone(),
        has_active_live_sizes: this.frame.live_size_springs
            || !this.frame.live_size_patches.is_empty(),
        spine_motion_scrolls: this.remount_spine_motion_scrolls(),
        #[cfg(any(test, feature = "test-helpers"))]
        force_full_solve: this.commit.reuse.force_full_remount_solve,
        #[cfg(any(test, feature = "test-helpers"))]
        inject_mid_pass_epoch_bump: if inject_bump {
            std::mem::take(&mut this.commit.reuse.inject_mid_pass_epoch_bump)
        } else {
            false
        },
    }
}

/// Re-places only clamped `anchored_fit` subtrees when `!force_full` (no auto line widgets or
/// width-clamped `content_sizing` root), no `span_y_of` nodes exist, and eager scroll culls did
/// not change during the refit pass; otherwise falls back to full `place`.
#[allow(clippy::too_many_arguments)]
pub(super) fn replace_after_fit(
    m: &mut Measurement<'_>,
    taffy: &LayoutEngine,
    fitted: &[(usize, CompactStyle)],
    summary: &anchor::layout::PlaceSummary,
    force_full: bool,
    prev_culls: &[eager_scroll_cull::EagerCullViewport],
    next_culls: &[eager_scroll_cull::EagerCullViewport],
) -> usize {
    if !force_full
        && !summary.has_span_y
        && cull_viewports_unchanged(prev_culls, next_culls)
        && let Some(count) = m.place_fitted_overlays(taffy, fitted, summary.above_count)
    {
        return count;
    }
    m.place(taffy);
    m.tree.present_count()
}

/// Reusable sparse index of dirty slots and earliest `CommitUndo::updated_nodes` snapshots used
/// during `solve_inner` to distinguish reused slots from inserted/updated/unparked/revived slots.
#[derive(Default)]
pub(super) struct SolveOldIndex {
    dirty: Vec<u64>,
    dirty_touched: Vec<u32>,
    undo_node: Vec<u32>,
    undo_touched: Vec<u32>,
    gap_slots: Vec<usize>,
    indexed_undo: bool,
}

impl SolveOldIndex {
    const fn new() -> Self {
        Self {
            dirty: Vec::new(),
            dirty_touched: Vec::new(),
            undo_node: Vec::new(),
            undo_touched: Vec::new(),
            gap_slots: Vec::new(),
            indexed_undo: false,
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        for w in self.dirty_touched.drain(..) {
            if let Some(cell) = self.dirty.get_mut(w as usize) { *cell = 0; }
        }
        for s in self.undo_touched.drain(..) {
            if let Some(cell) = self.undo_node.get_mut(s as usize) { *cell = u32::MAX; }
        }
        self.gap_slots.clear();
        if self.gap_slots.capacity() > 4096 { self.gap_slots.shrink_to(64); }
        self.indexed_undo = false;
    }

    #[inline(always)]
    fn mark_dirty(&mut self, s: usize, limit: usize) {
        if s >= limit { return; }
        let w = s >> 6;
        if w >= self.dirty.len() { self.dirty.resize(w + 1, 0); }
        if self.dirty[w] == 0 { self.dirty_touched.push(w as u32); }
        self.dirty[w] |= 1u64 << (s & 63);
    }

    #[inline(always)]
    pub(super) fn is_dirty(&self, s: usize) -> bool {
        self.dirty.get(s >> 6).is_some_and(|&w| (w >> (s & 63)) & 1 != 0)
    }

    #[inline(always)]
    fn note_undo_node(&mut self, s: usize, idx: usize, limit: usize) {
        if !self.indexed_undo || s >= limit { return; }
        if s >= self.undo_node.len() { self.undo_node.resize(s + 1, u32::MAX); }
        if self.undo_node[s] == u32::MAX {
            self.undo_node[s] = idx as u32;
            self.undo_touched.push(s as u32);
        }
    }

    #[inline(always)]
    fn undo_node_ref<'a>(&self, s: usize, undo: &'a types::CommitUndo) -> Option<&'a Node> {
        if undo.updated_nodes.is_empty() { return None; }
        if self.indexed_undo {
            let raw = self.undo_node.get(s).copied().unwrap_or(u32::MAX);
            (raw != u32::MAX).then(|| &undo.updated_nodes[raw as usize].1)
        } else {
            undo.updated_nodes.iter().find(|(k, _)| *k == s).map(|(_, n)| n)
        }
    }

    #[inline(always)]
    pub(super) fn has_undo_node(&self, s: usize, undo: &types::CommitUndo) -> bool {
        self.undo_node_ref(s, undo).is_some()
    }

    pub(super) fn populate(&mut self, delta: &types::CommitDelta, undo: &types::CommitUndo) {
        self.clear();
        if !undo.saved_valid || undo.saved_slot_len == 0 { return; }
        let limit = undo.saved_slot_len;
        for &s in delta.inserted.iter().chain(&delta.updated).chain(&delta.unparked).chain(&undo.inserted) {
            self.mark_dirty(s, limit);
        }
        // A slot whose earliest `exiting_changed` entry had `prev_exiting == true` was exiting,
        // not present, in the prior committed tree.
        for (k, &(s, prev_exiting)) in undo.exiting_changed.iter().enumerate() {
            if s < limit && !self.is_dirty(s)
                && !undo.exiting_changed[..k].iter().any(|&(ps, _)| ps == s)
                && prev_exiting
            {
                self.mark_dirty(s, limit);
            }
        }
        if undo.updated_nodes.len() > LINEAR_UNDO_LIMIT {
            self.indexed_undo = true;
            for (i, (s, _)) in undo.updated_nodes.iter().enumerate() {
                let s = *s;
                if s < limit && !self.is_dirty(s) { self.note_undo_node(s, i, limit); }
            }
        }
    }
}

rune_core::tls::thread_local! {
    static SOLVE_OLD_INDEX: std::cell::RefCell<SolveOldIndex> = const {
        std::cell::RefCell::new(SolveOldIndex::new())
    };
}

#[inline(always)]
fn is_in_sorted_spans(spans: &[(usize, usize)], slot: usize) -> bool {
    let idx = spans.partition_point(|&(_, end)| end <= slot);
    spans.get(idx).is_some_and(|&(start, _)| start <= slot)
}

#[inline(always)]
fn next_present_skip_slices(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root: usize,
    mut cur: usize,
) -> Option<usize> {
    while cur != root {
        let mut sib = topo[cur].next_sibling;
        while sib != types::TOPO_NONE {
            let s = sib as usize;
            if !nodes[s].geom_flags.is_exiting() { return Some(s); }
            sib = topo[s].next_sibling;
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline(always)]
pub(super) fn next_present_in_tree(
    nodes: &[Node],
    topo: &[types::SlotTopo],
    root: usize,
    mut cur: usize,
) -> Option<usize> {
    let mut c = topo[cur].first_child;
    while c != types::TOPO_NONE {
        let s = c as usize;
        if !nodes[s].geom_flags.is_exiting() { return Some(s); }
        c = topo[s].next_sibling;
    }
    while cur != root {
        let mut sib = topo[cur].next_sibling;
        while sib != types::TOPO_NONE {
            let s = sib as usize;
            if !nodes[s].geom_flags.is_exiting() { return Some(s); }
            sib = topo[s].next_sibling;
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline(always)]
fn next_present_skip_within(tree: &types::TreeState, root: usize, mut cur: usize) -> Option<usize> {
    while cur != root {
        let mut sib = tree.next_sibling(cur);
        while let Some(s) = sib {
            if tree.is_present(s) { return Some(s); }
            sib = tree.next_sibling(s);
        }
        cur = tree.parent_of(cur)?;
    }
    None
}

pub(super) fn clear_descendant_virtual_mount(
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    row: usize,
) {
    let mut cur = tree.first_present_child(row);
    while let Some(d) = cur {
        let is_vlist_child = tree.parent_of(d).is_some_and(|p| tree.node(p).virtual_list());
        let was = tree.node(d).virtual_mount();
        let next = if was && !tree.node(d).virtual_list() {
            tree.first_present_child(d).or_else(|| next_present_skip_within(tree, row, d))
        } else {
            next_present_skip_within(tree, row, d)
        };
        if was && !is_vlist_child {
            tree.record_node_mutation(d, undo, None);
            tree.node_mut(d).set_virtual_mount(false);
        }
        cur = next;
    }
}

pub(super) fn reset_relayout_slot(
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    delta: &mut types::CommitDelta,
    s: usize,
    has_inputs: bool,
    has_secure_nodes: bool,
) {
    let slot = tree.node(s);
    debug_assert!(has_inputs || slot.input.is_none());
    debug_assert!(has_secure_nodes || !slot.is_secure());
    if (has_inputs && slot.input.is_some()) || (has_secure_nodes && slot.is_secure()) {
        // Move `TextLayout::Paragraphs` out before cloning into `undo.updated_nodes` so its `Rc`
        // stays uniquely owned during `leaf_measure` in-place row transfer; `rollback_undo`
        // carries the layout back onto `prev_node` if this pass aborts.
        let kept = if matches!(slot.text_layout(), Some(TextLayout::Paragraphs(_))) {
            tree.node_mut(s).take_text_layout()
        } else {
            None
        };
        tree.record_node_mutation(s, undo, Some(delta));
        let n = tree.node_mut(s);
        n.set_text_layout(kept);
        n.epoch = crate::runtime::paint::state::next_epoch();
        n.clear_commit_marks();
        n.set_elided(None);
        n.set_virtual_mount(false);
        n.clear_run_layout();
        n.clear_tabular_layout();
    } else if slot.has_table_overflow() {
        let bump = matches!(slot.text_layout(), Some(TextLayout::Paragraphs(_)))
            || slot.text().is_some_and(|t| t.by_paragraph(false));
        tree.record_node_mutation(s, undo, Some(delta));
        let n = tree.node_mut(s);
        if bump { n.epoch = crate::runtime::paint::state::next_epoch(); }
        n.set_virtual_mount(false);
    }
}

/// Drops non-paragraph text layouts (and all layouts on secure nodes) on boxes written with a
/// changed size or inset before rolling back an aborted `Relayout` pass.
#[cold]
#[inline(never)]
pub(crate) fn clear_relayout_aborted_text(tree: &mut types::TreeState, layout: &LayoutEngine) {
    let cap = tree.slot_cap();
    for (wi, &raw) in layout.box_written_slots().iter().enumerate() {
        let mut word = raw;
        while word != 0 {
            let bit = word.trailing_zeros() as usize;
            word &= word - 1;
            let s = (wi << 6) | bit;
            if s >= cap || !tree.is_present(s) { continue; }
            let n = tree.node_mut(s);
            if n.text_layout().is_none() { continue; }
            let (cur, prev) = (layout.try_box_layout(n.taffy), layout.prev_box_layout(n.taffy));
            if cur.w.to_bits() != prev.w.to_bits()
                || cur.h.to_bits() != prev.h.to_bits()
                || cur.inset.map(f32::to_bits) != prev.inset.map(f32::to_bits)
            {
                if n.is_secure() || n.in_secure() {
                    n.set_text_layout(None);
                    n.set_elided(None);
                } else {
                    text_layout::release_non_paragraph_layout(n);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn place_inline_with_undo(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    parent_idx: usize,
    scale: f32,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    undo: &mut types::CommitUndo,
    old_idx: &mut SolveOldIndex,
) {
    if undo.saved_valid {
        let saved_len = undo.saved_slot_len;
        if parent_idx < saved_len
            && nodes[parent_idx].text_spec().is_some_and(|t| t.cold.ellipsis_el.is_some())
            && !old_idx.is_dirty(parent_idx)
            && !old_idx.has_undo_node(parent_idx, undo)
        {
            let idx = undo.updated_nodes.len();
            undo.record_updated_node(parent_idx, nodes[parent_idx].clone());
            old_idx.note_undo_node(parent_idx, idx, saved_len);
        }
        let mut cur = next_present_in_tree(nodes, topo, parent_idx, parent_idx);
        while let Some(d) = cur {
            cur = next_present_in_tree(nodes, topo, parent_idx, d);
            let n = &nodes[d];
            if d < saved_len && d < origins.len() { undo.record_origin(d, origins[d]); }
            if n.id != NodeId(0) { undo.record_override(n.id, overrides.get(&n.id).copied()); }
            if d < saved_len && !old_idx.is_dirty(d) && !old_idx.has_undo_node(d, undo) {
                let idx = undo.updated_nodes.len();
                undo.record_updated_node(d, n.clone());
                old_idx.note_undo_node(d, idx, saved_len);
            }
        }
    }
    inline::place_inline_children_with_glides(
        taffy, text, nodes, topo, tables, overrides, origins, parent_idx, scale, departing_glides,
    );
}

struct TextSlotCtx<'a> { has_old: bool, saved_len: usize, attempt: usize, scale: f32, reflow_widths: Option<&'a HashMap<NodeId, tracks::ReflowState>> }
struct TextLayoutOut { cur_text_epoch: u64, visited: usize, carried_non_reused: bool, bumped_reused_epoch: bool }

fn collect_text_gap_slots(
    alive: &[u64], nodes: &[Node], root: usize, cap: usize,
    clean_text: &[(usize, usize)], para_changed: &[(usize, Option<std::num::NonZeroU64>)], out: &mut Vec<usize>,
) -> bool {
    let (mut covered, mut prev_end) = (0usize, 0usize);
    for &(s, e) in clean_text {
        if s < prev_end || s >= e || e > cap { return false; }
        covered += e - s;
        prev_end = e;
    }
    let gap_count = cap - covered;
    if gap_count.saturating_add(para_changed.len()) > 2048 || gap_count > (cap >> 2).max(16) { return false; }
    let mut push_if_text = |s: usize| -> bool {
        if s >= cap || alive.get(s >> 6).is_none_or(|&w| (w >> (s & 63)) & 1 == 0) || nodes[s].geom_flags.is_exiting() { return true; }
        let Some(tn) = nodes[s].cold.text_ref() else { return true };
        let mut cur = s;
        if nodes[cur].deferred_offscreen() { return true; }
        while cur != root {
            let Some(p) = nodes[cur].parent() else { return true };
            if p == cur || nodes[p].geom_flags.is_exiting() || nodes[p].deferred_offscreen() { return true; }
            cur = p;
        }
        if text_layout::needs_inline_placement(&tn.spec) { return false; }
        out.push(s);
        true
    };
    let mut cursor = 0usize;
    for &(cs, ce) in clean_text {
        for s in cursor..cs { if !push_if_text(s) { return false; } }
        cursor = ce;
    }
    for s in (cursor..cap).chain(para_changed.iter().map(|&(s, _)| s)) {
        if !push_if_text(s) { return false; }
    }
    if out.len() > 1 { out.sort_unstable(); out.dedup(); }
    true
}

#[inline(always)]
fn text_slot_clean_for_stamp(n: &Node, text_epoch: u64, scale_bits: u32) -> bool {
    anchor::layout::node_text_clean_for_skip(n, text_epoch, scale_bits)
        && !n.text_spec().is_some_and(text_layout::needs_inline_placement)
}

#[allow(clippy::too_many_arguments)]
fn layout_one_text_slot(
    lm: &mut types::TreeLayoutMut<'_>, undo: &mut types::CommitUndo,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    taffy: &mut LayoutEngine, text: &mut TextSystem, old_idx: &mut SolveOldIndex,
    ctx: &TextSlotCtx<'_>, i: usize, orig_para: Option<Option<std::num::NonZeroU64>>, out: &mut TextLayoutOut,
) {
    let (w, prev_text_epoch, is_reused, has_inline, is_live, reflow, kept_valid) = {
        let node = &lm.nodes[i];
        let Some(spec) = node.text_spec() else { return };
        out.visited = out.visited.saturating_add(1);
        let curr_geom = types::NodeGeom::curr(taffy, lm.local_overrides, lm.exiting_boxes, &[], lm.root_origins);
        let ins = curr_geom.inset(node);
        let w = (taffy.box_layout(node.taffy).w - ins[0] - ins[2]).max(0.0);
        let prev_text_epoch = node.text_epoch();
        let epoch_stale = prev_text_epoch != out.cur_text_epoch;
        let reused_old = (ctx.has_old && i < ctx.saved_len).then(|| {
            if !old_idx.is_dirty(i) {
                Some(old_idx.undo_node_ref(i, undo).unwrap_or(node))
            } else if node.input.is_some() && !node.rebuilt() && !undo.inserted.contains(&i) {
                // `memo_reuse` puts reused inputs in `delta.updated` via `reset_reused_input_node`;
                // recover the pre-commit node for `can_keep_reused_text_layout`'s ptr-eq check.
                undo.updated_nodes.iter().find(|(k, _)| *k == i).map(|(_, n)| n).filter(|n| !n.geom_flags.is_exiting())
            } else {
                None
            }
        }).flatten();
        let has_inline = text_layout::needs_inline_placement(spec);
        let is_live = spec.cold.live.is_some();
        let reflow = reused_old.and_then(|old| {
            ctx.reflow_widths.filter(|m| !m.is_empty()).and_then(|m| m.get(&old.id).copied())
        });
        let kept_valid = ctx.attempt == 0 && if let Some(old) = reused_old {
            let mut prev_ov_buf: Option<HashMap<NodeId, MRect>> = None;
            if old.geom_flags.has_local_override() && !undo.overrides.is_empty()
                && let Some(&(_, prev_ov)) = undo.overrides.iter().find(|&&(id, _)| id == old.id)
            {
                let mut m = HashMap::default();
                if let Some(r) = prev_ov { m.insert(old.id, r); }
                prev_ov_buf = Some(m);
            }
            let prev_ov_map = prev_ov_buf.as_ref().unwrap_or(&*lm.local_overrides);
            let prev_geom = types::NodeGeom::prev(taffy, prev_ov_map, lm.exiting_boxes, lm.hidden_boxes, lm.root_origins);
            if is_live {
                text_layout::can_keep_live_text_layout(node, spec, old, prev_geom, w, epoch_stale, reflow)
            } else {
                orig_para.is_none_or(|old_id| matches!(node.text_layout(), Some(TextLayout::Paragraphs(p)) if Some(p.id()) == old_id))
                    && text_layout::can_keep_reused_text_layout(node, spec, old, prev_geom, curr_geom, w, ctx.scale, epoch_stale, reflow)
            }
        } else {
            let carried = text_layout::can_keep_carried_single_line_layout(node, spec, w, ctx.scale, epoch_stale);
            if carried { out.carried_non_reused = true; }
            carried
        };
        (w, prev_text_epoch, reused_old.is_some(), has_inline, is_live, reflow, kept_valid)
    };
    if kept_valid {
        if has_inline {
            place_inline_with_undo(taffy, text, lm.nodes, lm.topo, lm.tables, lm.local_overrides, lm.root_origins.as_mut_slice(), i, ctx.scale, departing_glides, undo, old_idx);
            out.cur_text_epoch = text.text_epoch();
        }
        return;
    }
    let reflow_relaid = reflow.is_some();
    let had_waiting = orig_para == Some(None)
        || matches!(lm.nodes[i].text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let prev_para_id = orig_para.unwrap_or_else(|| match lm.nodes[i].text_layout() {
        Some(TextLayout::Paragraphs(p)) if !p.waiting() => Some(p.id()),
        _ => None,
    });
    let mut epoch_bumped = false;
    let curr_geom = types::NodeGeom::curr(taffy, lm.local_overrides, lm.exiting_boxes, &[], lm.root_origins);
    if is_live {
        if lm.nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
            lay_out_text_inner(text, &mut lm.nodes[i], lm.tables, curr_geom, w, ctx.scale, true);
            out.cur_text_epoch = text.text_epoch();
            lm.nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            if is_reused { out.bumped_reused_epoch = true; }
            if has_inline {
                place_inline_with_undo(taffy, text, lm.nodes, lm.topo, lm.tables, lm.local_overrides, lm.root_origins.as_mut_slice(), i, ctx.scale, departing_glides, undo, old_idx);
                out.cur_text_epoch = text.text_epoch();
                if reflow_relaid { inline::bump_inline_descendant_epochs(lm.nodes, lm.topo, i); }
            }
            return;
        }
        if is_reused {
            lm.nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            epoch_bumped = true;
            out.bumped_reused_epoch = true;
        }
    } else {
        tracks::record_departing_glide(departing_glides, &lm.nodes[i]);
        text_layout::release_non_paragraph_layout(&mut lm.nodes[i]);
    }
    lay_out_text(text, &mut lm.nodes[i], lm.tables, curr_geom, w, ctx.scale);
    out.cur_text_epoch = text.text_epoch();
    let para_id_changed = (is_reused || prev_para_id.is_some())
        && matches!(lm.nodes[i].text_layout(), Some(TextLayout::Paragraphs(p)) if Some(p.id()) != prev_para_id);
    if !epoch_bumped && (reflow_relaid || had_waiting || para_id_changed || lm.nodes[i].text_epoch() != prev_text_epoch) {
        lm.nodes[i].epoch = crate::runtime::paint::state::next_epoch();
        if is_reused { out.bumped_reused_epoch = true; }
    }
    if has_inline {
        place_inline_with_undo(taffy, text, lm.nodes, lm.topo, lm.tables, lm.local_overrides, lm.root_origins.as_mut_slice(), i, ctx.scale, departing_glides, undo, old_idx);
        out.cur_text_epoch = text.text_epoch();
        if reflow_relaid {
            inline::bump_inline_descendant_epochs(lm.nodes, lm.topo, i);
            if is_reused { out.bumped_reused_epoch = true; }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_present_text(
    tree: &mut types::TreeState,
    delta: &types::CommitDelta,
    undo: &mut types::CommitUndo,
    reflow_widths: Option<&HashMap<NodeId, tracks::ReflowState>>,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    root: usize,
    attempt: usize,
    text_epoch: u64,
    scale: f32,
    clean_text: &[(usize, usize)],
    para_changed: &[(usize, Option<std::num::NonZeroU64>)],
) -> (usize, bool, bool) {
    let (tree_ptr, nodes_gen, cap, scale_bits) = (
        std::ptr::from_ref(&*tree) as usize, tree.nodes_gen(), tree.slot_cap(), scale.to_bits(),
    );
    let track_clean = anchor::layout::incremental::has_pending_stamp(tree_ptr, nodes_gen);
    let mut all_text_clean = attempt == 0 && reflow_widths.is_none_or(|m| m.is_empty());
    let mut old_idx = SOLVE_OLD_INDEX.with(|c| std::mem::take(&mut *c.borrow_mut()));
    let mut gap_slots = std::mem::take(&mut old_idx.gap_slots);
    gap_slots.clear();
    let ctx = TextSlotCtx {
        has_old: undo.saved_valid && undo.saved_slot_len > 0,
        saved_len: undo.saved_slot_len,
        attempt,
        scale,
        reflow_widths,
    };
    let mut lm = tree.split_layout_mut();
    let mut out = TextLayoutOut { cur_text_epoch: text.text_epoch(), visited: 0, carried_non_reused: false, bumped_reused_epoch: false };
    let lookup_para = |i: usize| {
        if para_changed.is_empty() { None } else {
            para_changed.binary_search_by_key(&i, |&(j, _)| j).ok().map(|k| para_changed[k].1)
        }
    };
    let use_gap_walk = attempt == 0
        && !clean_text.is_empty()
        && out.cur_text_epoch == text_epoch
        && clean_text.len() <= 2048
        && cap > 0
        && collect_text_gap_slots(lm.alive, lm.nodes, root, cap, clean_text, para_changed, &mut gap_slots);
    let (mut run_preorder, mut skip_done) = (true, 0usize);
    if use_gap_walk {
        run_preorder = false;
        if !gap_slots.is_empty() {
            old_idx.populate(delta, undo);
            for (idx, &i) in gap_slots.iter().enumerate() {
                layout_one_text_slot(&mut lm, undo, departing_glides, taffy, text, &mut old_idx, &ctx, i, lookup_para(i), &mut out);
                if track_clean && all_text_clean {
                    all_text_clean = text_slot_clean_for_stamp(&lm.nodes[i], text_epoch, scale_bits);
                }
                if out.cur_text_epoch != text_epoch {
                    all_text_clean = false;
                    skip_done = idx + 1;
                    run_preorder = true;
                    break;
                }
            }
        }
    }
    if run_preorder {
        if skip_done == 0 { old_idx.populate(delta, undo); }
        let done_slice = &gap_slots[..skip_done];
        let (mut clean_idx, mut prev_i, mut cur) = (0usize, 0usize, Some(root));
        while let Some(i) = cur {
            let orig_para = lookup_para(i);
            if !clean_text.is_empty() && out.cur_text_epoch == text_epoch && orig_para.is_none() {
                let in_clean = if i >= prev_i {
                    while clean_idx < clean_text.len() && clean_text[clean_idx].1 <= i { clean_idx += 1; }
                    clean_text.get(clean_idx).is_some_and(|&(s, _)| s <= i)
                } else {
                    is_in_sorted_spans(clean_text, i)
                };
                if in_clean {
                    prev_i = i;
                    cur = if lm.nodes[i].deferred_offscreen() { next_present_skip_slices(lm.nodes, lm.topo, root, i) } else { next_present_in_tree(lm.nodes, lm.topo, root, i) };
                    continue;
                }
            }
            prev_i = i;
            if lm.nodes[i].deferred_offscreen() {
                cur = next_present_skip_slices(lm.nodes, lm.topo, root, i);
                continue;
            }
            cur = next_present_in_tree(lm.nodes, lm.topo, root, i);
            if !done_slice.is_empty() && done_slice.binary_search(&i).is_ok() { continue; }
            if lm.nodes[i].cold.text_ref().is_some() {
                layout_one_text_slot(&mut lm, undo, departing_glides, taffy, text, &mut old_idx, &ctx, i, orig_para, &mut out);
                if track_clean && all_text_clean {
                    all_text_clean = text_slot_clean_for_stamp(&lm.nodes[i], text_epoch, scale_bits);
                }
            }
        }
    }
    if track_clean {
        anchor::layout::incremental::finish_layout_present_text(tree_ptr, nodes_gen, all_text_clean && out.cur_text_epoch == text_epoch);
    }
    old_idx.gap_slots = gap_slots;
    old_idx.clear();
    SOLVE_OLD_INDEX.with(|c| *c.borrow_mut() = old_idx);
    (out.visited, out.carried_non_reused, out.bumped_reused_epoch)
}

#[inline(always)]
pub(super) fn scan_node_solve_flags(n: &Node) -> u8 {
    let mut bits = 0u8;
    if n.is_secure() || n.in_secure() { bits |= crate::runtime::node_index::SCAN_SECURE; }
    if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.aspect_fit.is_some()) {
        bits |= crate::runtime::node_index::SCAN_ASPECT_FIT;
    }
    if let Some(spec) = n.text_spec()
        && let Some(rare) = spec.cold.get().and_then(|c| c.rare.get())
    {
        if rare.trailing_last_line.is_some() { bits |= crate::runtime::node_index::SCAN_TRAILING; }
        if rare.line_widgets.iter().any(|w| w.auto) { bits |= crate::runtime::node_index::SCAN_AUTO_LINE_WIDGETS; }
    }
    bits
}

pub(super) fn discover_solve_scan_flags(
    tree: &types::TreeState,
    delta: &types::CommitDelta,
    undo: &types::CommitUndo,
) -> u8 {
    if undo.saved_valid
        && let Some(prev_flags) = tree.node_index.committed_scan_flags_if_synced(undo.saved_live_count)
    {
        let mut flags = prev_flags;
        let mut visit = |s: usize| {
            if tree.is_present(s) { flags |= scan_node_solve_flags(tree.node(s)); }
        };
        for &s in delta.inserted.iter().chain(&delta.updated).chain(&delta.unparked).chain(&undo.inserted) {
            visit(s);
        }
        for (s, _) in &undo.updated_nodes { visit(*s); }
        for &(s, _) in &undo.exiting_changed { visit(s); }
        return flags;
    }
    let mut flags = 0u8;
    for n in tree.iter_present_nodes() { flags |= scan_node_solve_flags(n); }
    flags
}
