//! Fused per-commit node summary and fast-path helpers for `RuntimeCore::apply`, skipping
//! `memo_reused` subtrees instead of walking every `Node` across multiple passes.
use super::*;

mod cold;

/// Sorted node indices (within `0..present_len`) of rare per-node properties from a committed
/// tree. Carrying these sparse lists across `memo_reused` spans avoids repeated full-tree scans
/// in `apply` (`virtual_mount`/`revealed`, `landing_holds`, `growth`, `time_scale`, `scroll`,
/// `scale_track`, and `clean_apply_spans`).
#[derive(Default)]
#[doc(hidden)] pub struct TreeScanSummary {
    valid: bool,
    ready_for_apply: bool,
    nodes_gen: u64,
    present_len: usize,
    total_len: usize,
    nodes_ptr: usize,
    #[doc(hidden)] pub scroll: Vec<usize>,
    #[doc(hidden)] pub hold_landing: Vec<usize>,
    #[doc(hidden)] pub growth: Vec<usize>,
    #[doc(hidden)] pub time_scale: Vec<usize>,
    #[doc(hidden)] pub revealed: Vec<usize>,
    /// Indices where `cold.matched.is_some() || cold.looping.is_some()`.
    #[doc(hidden)] pub matched_or_loop: Vec<usize>,
    /// Indices where `text().is_some_and(|t| t.reveal >= 0.0)`.
    #[doc(hidden)] pub reveal_text: Vec<usize>,
    /// Indices where `virtual_list()` is set (so `kept_lists` or `relayout` could mark rows).
    #[doc(hidden)] pub virtual_list: Vec<usize>,
    /// Indices where `scale_track()` is true after `apply`'s main diff loop.
    #[doc(hidden)] pub scale_track: Vec<usize>,
    /// Indices that can still animate during an `instant` commit (`enter_in_instant`,
    /// `vis.reflow_motion`, or horizontal animated streaming rows), gating `unseen_before_and_after`.
    #[doc(hidden)] pub instant_animated: Vec<usize>,
    /// Indices where `!n.in_flow() && n.key.is_none()` (superset of unkeyed `Position::Absolute`).
    #[doc(hidden)] pub unkeyed_out_of_flow: Vec<usize>,
    /// Indices where `cold.rare.mount_whole` is true (`El::mount_whole`).
    #[doc(hidden)] pub mount_whole: Vec<usize>,
    #[doc(hidden)] pub sticky: Vec<usize>,
    /// Sparse node flags, `InputIndices`, `versioned_shape_nodes`, `fade_stops`, and `return_to`
    /// for `0..present_len`, carried across `memo_reused` spans.
    #[doc(hidden)] pub flags: super::super::prune::FlagSummary,
    /// Sparse `NodeLists` for `0..present_len`, carried across `memo_reused` spans.
    #[doc(hidden)] pub node_lists: crate::runtime::node_lists::NodeLists,
}

impl TreeScanSummary {
    #[inline(always)]
    fn sparse_lists_mut(&mut self) -> [&mut Vec<usize>; 13] {
        [
            &mut self.scroll, &mut self.hold_landing, &mut self.growth, &mut self.time_scale,
            &mut self.revealed, &mut self.matched_or_loop, &mut self.reveal_text,
            &mut self.virtual_list, &mut self.scale_track, &mut self.instant_animated,
            &mut self.unkeyed_out_of_flow, &mut self.mount_whole, &mut self.sticky,
        ]
    }

    #[doc(hidden)] pub fn clear_lists(&mut self) {
        self.valid = false;
        self.ready_for_apply = false;
        for v in self.sparse_lists_mut() {
            v.clear();
        }
        self.flags.clear();
        self.node_lists.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn matches(
        &self,
        nodes_gen: u64,
        present_len: usize,
        total_len: usize,
        nodes_ptr: usize,
    ) -> bool {
        self.valid
            && self.nodes_gen == nodes_gen
            && self.present_len == present_len
            && self.total_len == total_len
            && self.nodes_ptr == nodes_ptr
    }

    #[inline]
    #[doc(hidden)] pub fn advance_gen(&mut self, nodes_gen: u64, ready_for_apply: bool) {
        if !self.valid { return; }
        self.nodes_gen = nodes_gen;
        if ready_for_apply { self.ready_for_apply = true; }
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate(&mut self) {
        self.valid = false;
        self.ready_for_apply = false;
    }

    #[inline]
    #[doc(hidden)] pub fn mark_valid(&mut self, nodes_gen: u64, present_len: usize, total_len: usize, nodes_ptr: usize) {
        self.valid = true;
        self.ready_for_apply = false;
        self.nodes_gen = nodes_gen;
        self.present_len = present_len;
        self.total_len = total_len;
        self.nodes_ptr = nodes_ptr;
    }

    #[inline]
    #[doc(hidden)] pub fn is_ready_for_apply(
        &self,
        nodes_gen: u64,
        present_len: usize,
        total_len: usize,
        nodes_ptr: usize,
    ) -> bool {
        self.ready_for_apply && self.matches(nodes_gen, present_len, total_len, nodes_ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn has_any_in_matched_or_loop(&self, start: usize, end: usize) -> bool {
        has_any_in_range(&self.matched_or_loop, start, end)
    }

    #[inline]
    #[doc(hidden)] pub fn has_any_in_reveal_text(&self, start: usize, end: usize) -> bool {
        has_any_in_range(&self.reveal_text, start, end)
    }

    /// Pre-warms `mount_whole` capacity on the alternating summary buffer so steady-state commits
    /// with an already-mounted `El::mount_whole` node never allocate on buffer swap.
    #[inline]
    #[doc(hidden)] pub fn warm_mount_whole(&mut self, len: usize) {
        if self.mount_whole.capacity() < len {
            self.mount_whole.reserve(len);
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) { self.rest_cold(); }

    #[doc(hidden)] pub fn rest_clear(&mut self) { self.rest_clear_cold(); }

    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize { self.estimated_bytes_cold() }

    #[inline]
    fn record_node(&mut self, i: usize, n: &Node) {
        let mut instant_anim = n.in_row() == RowLayout::Horizontal && n.animated_changes();
        if let Some(c) = n.cold.get() {
            if c.scroll.is_some() { self.scroll.push(i); }
            if c.growth.is_some() { self.growth.push(i); }
            if c.time_scale != 1.0 { self.time_scale.push(i); }
            if let Some(r) = c.rare.get() {
                instant_anim |= self.record_node_rare_cold(i, r);
            }
        }
        if let Some(vr) = n.vis.cold.get().and_then(|vc| vc.rare.get()) {
            instant_anim |= self.record_vis_rare_cold(i, vr);
        }
        if instant_anim { self.instant_animated.push(i); }
        if is_revealed_node(n) { self.revealed.push(i); }
        if n.text().is_some_and(|t| t.reveal >= 0.0) { self.reveal_text.push(i); }
        if n.virtual_list() { self.virtual_list.push(i); }
        if !n.in_flow() && n.key.is_none() { self.unkeyed_out_of_flow.push(i); }
        self.flags.record_node(i, n);
        self.node_lists.push_node(i, n);
    }
}

/// Maximum `above` / portal nodes tracked inline in [`LayerOrderGuard`] before falling back to
/// a full `update_layer_paint_order` rebuild.
const LAYER_ORDER_DEP_CAP: usize = 16;

type LayerOrderDeps = [[u32; 4]; LAYER_ORDER_DEP_CAP];

/// Previous commit's `layer_paint_order` structural snapshot, letting `apply` skip rebuilding
/// `layer_paint_order` on commits whose tree structure, ordering flags, and resolved
/// anchor/boundary/portal-owner indices did not change.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct LayerOrderGuard {
    #[doc(hidden)] pub order_gen: u64,
    #[doc(hidden)] pub flags: u8,
    #[doc(hidden)] pub clean: bool,
    deps_len: u8,
    deps: LayerOrderDeps,
}

#[inline]
#[doc(hidden)] pub fn layer_order_flags(tree: &types::TreeState) -> u8 {
    u8::from(tree.has_sticky)
        | (u8::from(tree.has_raise) << 1)
        | (u8::from(tree.has_paint_order) << 2)
        | (u8::from(tree.has_above) << 3)
        | (u8::from(tree.has_portal) << 4)
}

#[inline]
fn has_any_in_range(sorted: &[usize], start: usize, end: usize) -> bool {
    if sorted.is_empty() { return false; }
    let lo = sorted.partition_point(|&i| i < start);
    lo < sorted.len() && sorted[lo] < end
}

#[inline(never)]
fn carry_range_non_empty(
    prev: &[usize],
    old_start: usize,
    old_end: usize,
    new_start: usize,
    out: &mut Vec<usize>,
) -> bool {
    let lo = prev.partition_point(|&i| i < old_start);
    if lo >= prev.len() || prev[lo] >= old_end { return false; }
    for &oi in &prev[lo..] {
        if oi >= old_end { break; }
        out.push(new_start + (oi - old_start));
    }
    true
}

#[inline]
fn carry_range(prev: &[usize], old_start: usize, old_end: usize, new_start: usize, out: &mut Vec<usize>) -> bool {
    if prev.is_empty() { return false; }
    carry_range_non_empty(prev, old_start, old_end, new_start, out)
}

#[inline]
fn propagate_virtual_mount_at(nodes: &mut [Node], scene: &Scene, i: usize) {
    if let Some(p) = nodes[i].parent()
        && nodes[p].virtual_mount()
        && !scene.contains(nodes[p].id)
    {
        nodes[i].set_virtual_mount(true);
    }
}

#[inline]
fn scan_node_range(nodes: &mut [Node], scene: &Scene, start: usize, end: usize, next: &mut TreeScanSummary) {
    for i in start..end {
        propagate_virtual_mount_at(nodes, scene, i);
        next.record_node(i, &nodes[i]);
    }
}

/// Propagates `virtual_mount` down newly mounting virtual subtrees and populates `next` with the
/// sparse feature indices of `nodes`, skipping interior nodes of `memo_reused` spans whenever
/// `prev` is valid.
#[doc(hidden)] pub fn scan_new_tree(
    nodes: &mut [Node],
    scene: &Scene,
    reused: &[memo_reuse::ReusedSpan],
    prev: Option<&TreeScanSummary>,
    has_virtuals: bool,
    next: &mut TreeScanSummary,
) {
    next.clear_lists();
    let Some(prev) = prev else {
        scan_node_range(nodes, scene, 0, nodes.len(), next);
        return;
    };
    if !prev.mount_whole.is_empty() {
        next.warm_mount_whole(prev.mount_whole.len());
    }

    debug_assert!(
        reused.windows(2).all(|w| w[0].new_start + w[0].len <= w[1].new_start),
        "scan_new_tree expects memo_reused spans sorted and non-overlapping by new_start",
    );
    let n = nodes.len();
    let mut cur = 0usize;
    for span in reused {
        if span.len == 0
            || span.new_start < cur
            || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
            || span.old_start.checked_add(span.len).is_none_or(|e| e > prev.present_len)
        {
            continue;
        }
        scan_node_range(nodes, scene, cur, span.new_start, next);
        let r = span.new_start;
        if span.len <= 2 {
            // Wide flat relayouts can emit one tiny span per leaf; classifying 1–2 nodes directly
            // avoids binary-searching every sparse summary vector per leaf (O(N log N)).
            scan_node_range(nodes, scene, r, r + span.len, next);
            cur = r + span.len;
            continue;
        }
        let old_end = span.old_start + span.len;
        carry_range(&prev.scroll, span.old_start, old_end, r, &mut next.scroll);
        carry_range(&prev.hold_landing, span.old_start, old_end, r, &mut next.hold_landing);
        carry_range(&prev.growth, span.old_start, old_end, r, &mut next.growth);
        carry_range(&prev.time_scale, span.old_start, old_end, r, &mut next.time_scale);
        carry_range(&prev.revealed, span.old_start, old_end, r, &mut next.revealed);
        carry_range(&prev.matched_or_loop, span.old_start, old_end, r, &mut next.matched_or_loop);
        carry_range(&prev.reveal_text, span.old_start, old_end, r, &mut next.reveal_text);
        carry_range(&prev.instant_animated, span.old_start, old_end, r, &mut next.instant_animated);
        carry_range(&prev.unkeyed_out_of_flow, span.old_start, old_end, r, &mut next.unkeyed_out_of_flow);
        carry_range(&prev.mount_whole, span.old_start, old_end, r, &mut next.mount_whole);
        carry_range(&prev.sticky, span.old_start, old_end, r, &mut next.sticky);
        let span_has_virtual_list = carry_range(&prev.virtual_list, span.old_start, old_end, r, &mut next.virtual_list);
        let root_non_preorder = nodes[r].parent().is_some_and(|p| p >= r);
        next.flags.carry_range(&prev.flags, span.old_start, old_end, r, root_non_preorder);
        next.node_lists.carry_range(&prev.node_lists, span.old_start, old_end, r);

        propagate_virtual_mount_at(nodes, scene, r);
        if span.len > 1
            && ((nodes[r].virtual_mount() && !scene.contains(nodes[r].id))
                || (span_has_virtual_list && has_virtuals))
        {
            cold::propagate_virtual_mount_range_cold(nodes, scene, r + 1, r + span.len);
        }
        cur = r + span.len;
    }
    scan_node_range(nodes, scene, cur, n, next);
}

/// Copies `scale_track` flags across a skipped `CleanApplySpan` and appends tracked indices to
/// `out`, taking O(1) when `prev` has no `scale_track` nodes.
#[inline]
#[doc(hidden)] pub fn sync_scale_tracks_for_span(
    old_nodes: &[Node],
    nodes: &mut [Node],
    span: &memo_reuse::CleanApplySpan,
    prev: Option<&TreeScanSummary>,
    out: &mut Vec<usize>,
) {
    if let Some(prev) = prev && span.old_start + span.len <= prev.present_len {
        if !prev.scale_track.is_empty() {
            cold::sync_scale_tracks_sparse_cold(&prev.scale_track, nodes, span, out);
        }
        return;
    }
    cold::sync_scale_tracks_fallback_cold(old_nodes, nodes, span, out);
}

#[cold] #[inline(never)]
fn any_landing_hold_changing_cold(
    nodes: &[Node], geom: types::NodeGeom<'_>, scene: &Scene, hold_landing: &[usize],
) -> bool {
    hold_landing.iter().any(|&i| {
        let n = &nodes[i];
        !n.has_live_rect()
            && scene.get(n.id, prop::FRAME).is_some_and(|drawn| {
                let was = scene.store().target(n.id, prop::FRAME).unwrap_or(drawn);
                (was.w - geom.w(n)).abs().partial_cmp(&0.5) != Some(std::cmp::Ordering::Less)
            })
    })
}

/// O(1) guard for `MotionState::landing_holds`: checks only the sparse `hold_landing` indices
/// recorded in `summary` instead of scanning every `Node`.
#[doc(hidden)] pub fn any_landing_hold_changing(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scene: &Scene,
    summary: &TreeScanSummary,
    animated: bool,
    reduced_motion: bool,
) -> bool {
    if !animated || reduced_motion || summary.hold_landing.is_empty() { return false; }
    any_landing_hold_changing_cold(nodes, geom, scene, &summary.hold_landing)
}

#[inline]
fn growth_child_instant(nodes: &[Node], growth_indices: &[usize], scroll_idx: usize, has_non_preorder: bool) -> bool {
    let found = if !has_non_preorder {
        let lo = growth_indices.partition_point(|&g| g <= scroll_idx);
        growth_indices[lo..]
            .iter()
            .copied()
            .take_while(|&g| nodes[g].parent() >= Some(scroll_idx))
            .find(|&g| nodes[g].parent() == Some(scroll_idx))
            .is_some_and(|g| nodes[g].instant_changes())
    } else {
        cold::growth_child_instant_non_preorder_cold(nodes, scroll_idx)
    };
    #[cfg(debug_assertions)]
    if !has_non_preorder {
        let expected = cold::growth_child_instant_non_preorder_cold(nodes, scroll_idx);
        debug_assert_eq!(found, expected, "sparse growth lookup diverged for scrollport {scroll_idx}");
    }
    found
}

/// Synchronizes `ScrollState` entries for every scroll viewport in `nodes` using the sparse
/// `summary.scroll` indices instead of scanning all nodes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn sync_scroll_viewports(
    scrolls: &mut HashMap<NodeId, ScrollState>,
    nodes: &[Node],
    scroll_indices: &[usize],
    growth_indices: &[usize],
    has_non_preorder: bool,
    concealed: &[bool],
    viewport: (f32, f32),
    tx: &Tx,
) {
    for &i in scroll_indices {
        let n = &nodes[i];
        let Some(sp) = n.cold.get().and_then(|c| c.scroll) else { continue };
        let e = scrolls.entry(n.id).or_insert(ScrollState {
            mode: if sp.stick_bottom { ScrollMode::following() } else { ScrollMode::rest() },
            ..ScrollState::default()
        });
        e.x.flow = n.flow();
        if n.hidden() {
            cold::reset_hidden_scroll_cold(e);
            continue;
        }
        if concealed.get(i).copied().unwrap_or(false) {
            cold::reset_concealed_scroll_cold(e, viewport);
        }
        if !sp.stick_bottom {
            e.fold_range = None;
            e.unpin();
            e.let_down = false;
        } else if tx.commit.pins_bottom() {
            e.pin();
        }
        let instant_slack = n.instant_changes()
            || (!growth_indices.is_empty() && growth_child_instant(nodes, growth_indices, i, has_non_preorder));
        // A window resize, a settle or an explicit instant change lands the slack: the rows go
        // straight to the bottom, not on a glide a moment later. Internal bookkeeping instant
        // passes (`preserve_scroll_slack`) leave active slack untouched.
        if tx.commit.lands() || (tx.commit == Commit::Instant && !tx.preserve_scroll_slack) || instant_slack || e.slack.window != viewport {
            e.slack = scroll_bottom::Slack::landed(viewport);
        }
        if tx.follow_edge && sp.stick_bottom && !tx.commit.snaps() && !instant_slack {
            e.slack.follow = true;
        }
    }
}

#[inline]
fn node_sticky_place(n: &Node) -> u16 {
    n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.sticky.as_deref())
        .filter(|s| s.has_edge())
        .map_or(0, |s| 256 - u16::from(s.depth()))
}

#[inline]
fn node_is_overlay_place(n: &Node) -> bool {
    n.above.is_some()
        || n.handlers.get().is_some_and(|h| h.modal.is_some())
        || n.portal_meta().is_some()
}

#[inline]
fn layer_order_node_same(old: &Node, new: &Node) -> bool {
    !old.is_moved_stub()
        && new.parent() == old.parent()
        && new.vis.paint_order == old.vis.paint_order
        && new.vis_flags.raise() == old.vis_flags.raise()
        && node_sticky_place(new) == node_sticky_place(old)
        && node_is_overlay_place(new) == node_is_overlay_place(old)
}

/// Checks whether every input to `PaintState::update_layer_paint_order` that depends on node
/// structure is unchanged from `old_nodes` to `nodes`, skipping interior nodes of in-place
/// `same_path` reused memo spans.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn layer_order_unchanged(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    guard: LayerOrderGuard,
    paint_order_gen: u64,
    prev_summary_valid: bool,
    any_gone: bool,
    has_flying: bool,
    landed: bool,
    has_scroll_holds: bool,
    has_exiting: bool,
) -> bool {
    if !prev_summary_valid
        || any_gone
        || !guard.clean
        || guard.order_gen != paint_order_gen
        || old_nodes.len() != nodes.len()
        || has_flying
        || landed
        || has_scroll_holds
        || has_exiting
    {
        return false;
    }
    let n = nodes.len();
    let mut cur = 0usize;
    for span in reused {
        if !span.same_path
            || span.len == 0
            || span.new_start != span.old_start
            || span.new_start < cur
            || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
        {
            continue;
        }
        for i in cur..span.new_start {
            if !layer_order_node_same(&old_nodes[i], &nodes[i]) { return false; }
        }
        // In-place `same_path` spans keep every node's ordering attributes and internal parent
        // offsets identical; only the span root's parent outside the span can change.
        let r = span.new_start;
        if nodes[r].parent() != old_nodes[r].parent() { return false; }
        cur = r + span.len;
    }
    for i in cur..n {
        if !layer_order_node_same(&old_nodes[i], &nodes[i]) { return false; }
    }
    true
}

/// Like [`layer_order_unchanged`] when only a contiguous same-size slice changed in place.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn layer_order_unchanged_slice(
    old_slice: &[Node],
    new_slice: &[Node],
    guard: LayerOrderGuard,
    paint_order_gen: u64,
    prev_summary_valid: bool,
    any_gone: bool,
    has_flying: bool,
    landed: bool,
    has_scroll_holds: bool,
    has_exiting: bool,
) -> bool {
    if !prev_summary_valid
        || any_gone
        || !guard.clean
        || guard.order_gen != paint_order_gen
        || old_slice.len() != new_slice.len()
        || has_flying
        || landed
        || has_scroll_holds
        || has_exiting
    {
        return false;
    }
    old_slice.iter().zip(new_slice).all(|(old, new)| {
        if old.is_moved_stub() { new.parent() == old.parent() } else { layer_order_node_same(old, new) }
    })
}

/// Retires offscreen virtual-culled nodes from `Scene` and `MotionState::grows` immediately so
/// re-entering historical rows mount settled instead of replaying streaming entrances.
#[doc(hidden)] pub fn retire_virtual_culled(
    virtual_culled: &HashSet<String>,
    old_nodes: &[Node],
    path_ids: &HashMap<types::NodePath, NodeId>,
    scene: &mut Scene,
    grows: &mut HashMap<NodeId, GrowTrack>,
    culled_scratch: &mut Vec<bool>,
    landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    cold::retire_virtual_culled_cold(virtual_culled, old_nodes, path_ids, scene, grows, culled_scratch, landed);
}

/// Detects secure fields or redacted text transitioning from revealed to concealed so `apply`
/// snaps geometry, scroll momentum, and sibling motion across the security boundary.
#[doc(hidden)] pub fn detect_concealing(
    has_revealed: bool,
    kind: relayout::CommitKind,
    old_nodes: &[Node],
    nodes: &[Node],
    concealed: &mut Vec<bool>,
) -> bool {
    debug_assert!(
        has_revealed || !old_nodes.iter().any(is_revealed_node),
        "apply: has_revealed flag missed a revealed secure node",
    );
    if !has_revealed || kind == relayout::CommitKind::Relayout { return false; }
    cold::detect_concealing_cold(old_nodes, nodes, concealed)
}

/// Marks children that ride their parent's anchored vertical edge in a bottom/centre-anchored
/// fitted window and updates `Scene::set_ride_vertical` / root translation.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn sync_fit_ride(
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    fit_ride: f32,
    fit_shift: f32,
    anchor_unchanged: bool,
    first: bool,
    rides_y: &mut Vec<bool>,
) {
    let fit = cold::FitRide { ride: fit_ride, shift: fit_shift, anchor_unchanged, first };
    cold::sync_fit_ride_cold(nodes, virtuals, scene, fit, rides_y);
}

/// Like [`carry_versioned_shapes`] for a same-size in-place retained splice covering `start..end`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn carry_versioned_shapes_slice(
    versioned_shape_nodes: &[usize],
    old_slice: &[Node],
    start: usize,
    end: usize,
    nodes: &[Node],
    node_index: &NodeIndex,
    scene: &mut Scene,
    paint: &mut crate::runtime::paint_state::PaintState,
) {
    if versioned_shape_nodes.is_empty() { return; }
    cold::carry_versioned_shapes_cold(
        versioned_shape_nodes, old_slice, Some((start, end)),
        cold::ShapeCarryCtx { nodes, node_index, scene, paint },
    );
}

/// Carry paint revisions and retire abandoned morphs on the old versioned shapes only.
#[doc(hidden)] pub fn carry_versioned_shapes(
    versioned_shape_nodes: &[usize],
    old_nodes: &[Node],
    nodes: &[Node],
    node_index: &NodeIndex,
    scene: &mut Scene,
    paint: &mut crate::runtime::paint_state::PaintState,
) {
    if versioned_shape_nodes.is_empty() { return; }
    cold::carry_versioned_shapes_cold(
        versioned_shape_nodes, old_nodes, None,
        cold::ShapeCarryCtx { nodes, node_index, scene, paint },
    );
}

impl RuntimeCore {
    /// Updates `PaintState::layer_paint_order` (or clears it when no ordering feature is active),
    /// skipping the rebuild when `structurally_same` proved every input unchanged.
    #[doc(hidden)] pub fn sync_layer_paint_order(&mut self, present_len: usize, landed: bool, structurally_same: bool) {
        let need = self.tree.nodes.len() > present_len
            || !self.motion.flying.is_empty()
            || landed
            || self.tree.has_sticky
            || self.tree.has_raise
            || self.tree.has_paint_order
            || self.tree.has_above
            || self.tree.has_portal;
        let cur_flags = layer_order_flags(&self.tree);
        if need {
            let has_deps = self.tree.has_above || self.tree.has_portal;
            let base_clean = self.tree.nodes.len() == present_len
                && self.scene.exiting().is_empty()
                && self.motion.flying.is_empty()
                && self.tree.exit_slots.is_empty()
                && !self.scroll.requests.keeps().any(|k| k.hold.is_some());
            let prev_guard = self.commit.apply_scratch.layer_order_guard;
            let mut dep_snap: Option<Option<(LayerOrderDeps, u8)>> = None;
            let can_keep = structurally_same
                && base_clean
                && cur_flags == prev_guard.flags
                && self.paint.layer_order_gen() == prev_guard.order_gen
                && (!has_deps || {
                    let snap = self.snapshot_layer_order_deps_cold(present_len);
                    let matched = snap.is_some_and(|(d, l)| {
                        l == prev_guard.deps_len && d[..usize::from(l)] == prev_guard.deps[..usize::from(l)]
                    });
                    dep_snap = Some(snap);
                    matched
                });
            if !can_keep { self.update_layer_paint_order(); }
            let (clean, deps, deps_len) = if !base_clean {
                (false, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0)
            } else if !has_deps {
                (true, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0)
            } else {
                match dep_snap.unwrap_or_else(|| self.snapshot_layer_order_deps_cold(present_len)) {
                    Some((d, l)) => (true, d, l),
                    None => (false, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0),
                }
            };
            self.commit.apply_scratch.layer_order_guard = LayerOrderGuard {
                order_gen: self.paint.layer_order_gen(), flags: cur_flags, clean, deps_len, deps,
            };
        } else {
            self.paint.clear_layer_paint_order();
            self.commit.apply_scratch.layer_order_guard = LayerOrderGuard::default();
        }
    }
}
