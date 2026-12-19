//! Fused per-commit node summary and fast-path helpers for `RuntimeCore::apply`, skipping
//! `memo_reused` subtrees instead of walking every `Node` across multiple passes.
use super::*;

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
    #[doc(hidden)] pub fn clear_lists(&mut self) {
        self.valid = false;
        self.ready_for_apply = false;
        self.scroll.clear();
        self.hold_landing.clear();
        self.growth.clear();
        self.time_scale.clear();
        self.revealed.clear();
        self.matched_or_loop.clear();
        self.reveal_text.clear();
        self.virtual_list.clear();
        self.scale_track.clear();
        self.instant_animated.clear();
        self.unkeyed_out_of_flow.clear();
        self.mount_whole.clear();
        self.sticky.clear();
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
        if !self.valid {
            return;
        }
        self.nodes_gen = nodes_gen;
        if ready_for_apply {
            self.ready_for_apply = true;
        }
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
        self.valid
            && self.ready_for_apply
            && self.nodes_gen == nodes_gen
            && self.present_len == present_len
            && self.total_len == total_len
            && self.nodes_ptr == nodes_ptr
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

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        for v in [
            &mut self.scroll,
            &mut self.hold_landing,
            &mut self.growth,
            &mut self.time_scale,
            &mut self.revealed,
            &mut self.matched_or_loop,
            &mut self.reveal_text,
            &mut self.virtual_list,
            &mut self.scale_track,
            &mut self.instant_animated,
            &mut self.unkeyed_out_of_flow,
            &mut self.mount_whole,
            &mut self.sticky,
        ] {
            shrink_vec(v, 16);
        }
        self.flags.rest();
        self.node_lists.rest();
    }

    #[doc(hidden)] pub fn rest_clear(&mut self) {
        use crate::runtime::rest::shrink_clear;
        self.invalidate();
        for v in [
            &mut self.scroll,
            &mut self.hold_landing,
            &mut self.growth,
            &mut self.time_scale,
            &mut self.revealed,
            &mut self.matched_or_loop,
            &mut self.reveal_text,
            &mut self.virtual_list,
            &mut self.scale_track,
            &mut self.instant_animated,
            &mut self.unkeyed_out_of_flow,
            &mut self.mount_whole,
            &mut self.sticky,
        ] {
            shrink_clear(v, 16);
        }
        self.flags.rest_clear();
        self.node_lists.rest_clear();
    }

    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        [
            &self.scroll,
            &self.hold_landing,
            &self.growth,
            &self.time_scale,
            &self.revealed,
            &self.matched_or_loop,
            &self.reveal_text,
            &self.virtual_list,
            &self.scale_track,
            &self.instant_animated,
            &self.unkeyed_out_of_flow,
            &self.mount_whole,
            &self.sticky,
        ]
        .into_iter()
        .map(|v| v.capacity() * size_of::<usize>())
        .sum::<usize>()
            + self.flags.estimated_bytes()
            + self.node_lists.estimated_bytes()
    }

    #[inline]
    fn record_node(&mut self, i: usize, n: &Node) {
        let mut instant_anim = n.in_row() == RowLayout::Horizontal && n.animated_changes();
        if let Some(c) = n.cold.get() {
            if c.scroll.is_some() {
                self.scroll.push(i);
            }
            if c.growth.is_some() {
                self.growth.push(i);
            }
            if c.time_scale != 1.0 {
                self.time_scale.push(i);
            }
            if let Some(r) = c.rare.get() {
                if r.matched.is_some() || r.looping.is_some() {
                    self.matched_or_loop.push(i);
                }
                if r.enter_in_instant {
                    instant_anim = true;
                }
                if r.mount_whole { self.mount_whole.push(i); }
                if r.sticky.is_some() { self.sticky.push(i); }
            }
        }
        if let Some(vr) = n.vis.cold.get().and_then(|vc| vc.rare.get()) {
            if vr.hold_landing {
                self.hold_landing.push(i);
            }
            if vr.reflow_motion {
                instant_anim = true;
            }
        }
        if instant_anim {
            self.instant_animated.push(i);
        }
        if is_revealed_node(n) {
            self.revealed.push(i);
        }
        if n.text().is_some_and(|t| t.reveal >= 0.0) {
            self.reveal_text.push(i);
        }
        if n.virtual_list() {
            self.virtual_list.push(i);
        }
        if !n.in_flow() && n.key.is_none() {
            self.unkeyed_out_of_flow.push(i);
        }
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
    if sorted.is_empty() {
        return false;
    }
    let lo = sorted.partition_point(|&i| i < start);
    lo < sorted.len() && sorted[lo] < end
}

#[inline]
fn carry_range(prev: &[usize], old_start: usize, old_end: usize, new_start: usize, out: &mut Vec<usize>) -> bool {
    if prev.is_empty() {
        return false;
    }
    let lo = prev.partition_point(|&i| i < old_start);
    if lo >= prev.len() || prev[lo] >= old_end {
        return false;
    }
    for &oi in &prev[lo..] {
        if oi >= old_end {
            break;
        }
        out.push(new_start + (oi - old_start));
    }
    true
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
        for i in 0..nodes.len() {
            propagate_virtual_mount_at(nodes, scene, i);
            next.record_node(i, &nodes[i]);
        }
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
        for i in cur..span.new_start {
            propagate_virtual_mount_at(nodes, scene, i);
            next.record_node(i, &nodes[i]);
        }
        let r = span.new_start;
        if span.len <= 2 {
            // Wide flat relayouts can emit one tiny span per leaf; classifying 1–2 nodes directly
            // avoids binary-searching every sparse summary vector per leaf (O(N log N)).
            for i in r..r + span.len {
                propagate_virtual_mount_at(nodes, scene, i);
                next.record_node(i, &nodes[i]);
            }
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
            for i in r + 1..r + span.len {
                propagate_virtual_mount_at(nodes, scene, i);
            }
        }
        cur = r + span.len;
    }
    for i in cur..n {
        propagate_virtual_mount_at(nodes, scene, i);
        next.record_node(i, &nodes[i]);
    }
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
    if let Some(prev) = prev
        && span.old_start + span.len <= prev.present_len
    {
        if prev.scale_track.is_empty() {
            return;
        }
        let old_end = span.old_start + span.len;
        let lo = prev.scale_track.partition_point(|&i| i < span.old_start);
        for &oi in &prev.scale_track[lo..] {
            if oi >= old_end {
                break;
            }
            let ni = span.new_start + (oi - span.old_start);
            nodes[ni].set_scale_track(true);
            out.push(ni);
        }
        return;
    }
    for k in 0..span.len {
        let on = old_nodes[span.old_start + k].scale_track();
        nodes[span.new_start + k].set_scale_track(on);
        if on {
            out.push(span.new_start + k);
        }
    }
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
    if !animated || reduced_motion || summary.hold_landing.is_empty() {
        return false;
    }
    summary.hold_landing.iter().any(|&i| {
        let n = &nodes[i];
        !n.has_live_rect()
            && scene.get(n.id, prop::FRAME).is_some_and(|drawn| {
                let was = scene.store().target(n.id, prop::FRAME).unwrap_or(drawn);
                (was.w - geom.w(n)).abs().partial_cmp(&0.5) != Some(std::cmp::Ordering::Less)
            })
    })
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
            e.fold_range = None;
            e.halt();
            e.spring = None;
            e.x.motion = XMotion::Rest;
            e.clear_fling_axis(0);
            e.clear_fling_axis(1);
            e.still();
            continue;
        }
        if concealed.get(i).copied().unwrap_or(false) {
            e.offset = 0.0;
            e.halt();
            e.max = 0.0;
            e.held = false;
            e.fold_range = None;
            e.clear_fling_axis(0);
            e.clear_fling_axis(1);
            e.still();
            let _ = e.snap_phase.step(SnapEvent::Concealed);
            e.slack = scroll_bottom::Slack::landed(viewport);
            e.x = AxisScroll::default();
            e.prev_layout_overflow = None;
            e.paint_drawn_y = 0.0;
            e.paint_exact_y = 0.0;
            e.paint_scroll_idx = None;
        }
        if !sp.stick_bottom {
            e.fold_range = None;
            e.unpin();
            e.let_down = false;
        } else if tx.commit.pins_bottom() {
            e.pin();
        }
        let instant_slack = n.instant_changes()
            || (!growth_indices.is_empty() && {
                let found = if !has_non_preorder {
                    let lo = growth_indices.partition_point(|&g| g <= i);
                    growth_indices[lo..]
                        .iter()
                        .copied()
                        .take_while(|&g| nodes[g].parent() >= Some(i))
                        .find(|&g| nodes[g].parent() == Some(i))
                        .is_some_and(|g| nodes[g].instant_changes())
                } else {
                    nodes[i + 1..]
                        .iter()
                        .take_while(|m| m.parent() >= Some(i))
                        .find(|m| m.parent() == Some(i) && m.cold.get().is_some_and(|c| c.growth.is_some()))
                        .is_some_and(|m| m.instant_changes())
                };
                #[cfg(debug_assertions)]
                if !has_non_preorder {
                    let expected = nodes[i + 1..]
                        .iter()
                        .take_while(|m| m.parent() >= Some(i))
                        .find(|m| m.parent() == Some(i) && m.cold.get().is_some_and(|c| c.growth.is_some()))
                        .is_some_and(|m| m.instant_changes());
                    debug_assert_eq!(found, expected, "sparse growth lookup diverged for scrollport {i}");
                }
                found
            });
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
            if !layer_order_node_same(&old_nodes[i], &nodes[i]) {
                return false;
            }
        }
        // In-place `same_path` spans keep every node's ordering attributes and internal parent
        // offsets identical; only the span root's parent outside the span can change.
        let r = span.new_start;
        if nodes[r].parent() != old_nodes[r].parent() {
            return false;
        }
        cur = r + span.len;
    }
    for i in cur..n {
        if !layer_order_node_same(&old_nodes[i], &nodes[i]) {
            return false;
        }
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
        if old.is_moved_stub() {
            new.parent() == old.parent()
        } else {
            layer_order_node_same(old, new)
        }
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
    mut landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    culled_scratch.clear();
    culled_scratch.resize(old_nodes.len(), false);
    for (i, n) in old_nodes.iter().enumerate() {
        if virtual_culled.contains(n.path.as_str()) || n.parent().is_some_and(|p| culled_scratch[p]) {
            culled_scratch[i] = true;
            if let Some(l) = landed.as_mut() {
                l.note_gone(n.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
            }
            scene.unmount(n.id);
            grows.remove(&n.id);
        }
    }
    for path in virtual_culled {
        if let Some(id) = path_ids.get(path.as_str()) {
            if let Some(l) = landed.as_mut() {
                l.note_gone(path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
            }
            scene.unmount(*id);
            grows.remove(id);
        }
    }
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
    let revealed: HashSet<_> = if has_revealed && kind != relayout::CommitKind::Relayout {
        old_nodes.iter().filter(|n| is_revealed_node(n)).map(|n| n.id).collect()
    } else {
        HashSet::default()
    };
    if revealed.is_empty() {
        return false;
    }
    concealed.resize(nodes.len(), false);
    for (i, n) in nodes.iter().enumerate() {
        let hidden_now = n.input.as_ref().is_some_and(|input| input.edit.is_hidden_multiline())
            || (n.input.is_none() && n.text().is_some_and(|t| t.redacted && !t.cold.secure_revealed));
        if hidden_now && revealed.contains(&n.id) {
            concealed[i] = true;
        }
    }
    mark_ancestors(nodes, concealed);
    concealed.iter().any(|&hidden| hidden)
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
    let has_virtuals = !virtuals.is_empty();
    if fit_ride != 0.0 && nodes.len() > 1 {
        rides_y.resize(nodes.len(), false);
        for idx in 1..nodes.len() {
            let Some(p) = nodes[idx].parent() else { continue };
            if (p == 0 || rides_y[p])
                && nodes[p].growth.is_none()
                && (!has_virtuals || !virtuals.contains_key(nodes[p].path.as_str()))
                && nodes[idx].in_row() != RowLayout::Snaps
                && nodes[idx].above.is_none()
            {
                rides_y[idx] = true;
            }
        }
    }
    if fit_ride != 0.0 || !anchor_unchanged {
        for (idx, node) in nodes.iter().enumerate().skip(1) {
            let id = node.id;
            if scene.contains(id) {
                let factor = if rides_y.get(idx).copied().unwrap_or(false) { fit_ride } else { 0.0 };
                scene.set_ride_vertical(id, factor);
            }
        }
    }
    if !first
        && fit_shift != 0.0
        && let Some(root) = nodes.first()
        && scene.contains(root.id)
        && !matches!(scene.phase(root.id), Some(PresencePhase::Exiting { .. }))
    {
        scene.translate_root_y(root.id, fit_shift);
    }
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
    for &old_i in versioned_shape_nodes {
        if old_i < start || old_i >= end {
            continue;
        }
        let Some(old) = old_slice.get(old_i - start) else { continue };
        let Some(old_sb) = old.vis.shape_builder.as_ref() else { continue };
        let Some(&new_i) = node_index.get(&old.id) else { continue };
        let new_sb = nodes[new_i].vis.shape_builder.as_ref();
        if old_sb.link().is_some() && new_sb.is_none_or(|b| b.link().is_none()) {
            scene.store_mut().remove(old.id, P_SHAPE_MIX);
        }
        if let Some(new_sb) = new_sb && new_sb.carry_last_painted_from(old_sb) {
            let local = crate::runtime::hooks::paint::carry_painted_rev_epoch(paint, old.id, old.epoch, nodes[new_i].epoch);
            if std::rc::Rc::strong_count(new_sb) == 1 {
                new_sb.sync_carried_painted_rev(local);
            }
        }
    }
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
    for &old_i in versioned_shape_nodes {
        let Some(old) = old_nodes.get(old_i) else { continue };
        let Some(old_sb) = old.vis.shape_builder.as_ref() else { continue };
        // Exiting nodes still paint their link. Only a surviving node can drop it here.
        let Some(&new_i) = node_index.get(&old.id) else { continue };
        let new_sb = nodes[new_i].vis.shape_builder.as_ref();
        if old_sb.link().is_some() && new_sb.is_none_or(|b| b.link().is_none()) {
            scene.store_mut().remove(old.id, P_SHAPE_MIX);
        }
        if let Some(new_sb) = new_sb && new_sb.carry_last_painted_from(old_sb) {
            let local = crate::runtime::hooks::paint::carry_painted_rev_epoch(paint, old.id, old.epoch, nodes[new_i].epoch);
            if std::rc::Rc::strong_count(new_sb) == 1 {
                new_sb.sync_carried_painted_rev(local);
            }
        }
    }
}

impl RuntimeCore {
    /// Updates `PaintState::layer_paint_order` (or clears it when no ordering feature is active),
    /// skipping the rebuild when `structurally_same` proved every input unchanged.
    /// Snapshots the sorted `(node_idx, anchor_dep, boundary_dep, owner_dep)` tuples read by
    /// `PaintState::update_layer_paint_order` for `above` and portal nodes when `prev_summary`
    /// matches and at most `LAYER_ORDER_DEP_CAP` such nodes exist (with no exiting nodes).
    fn snapshot_layer_order_deps(&mut self, present_len: usize) -> Option<(LayerOrderDeps, u8)> {
        const NONE: u32 = u32::MAX;
        let (overlays_len, backdrops_len, portals_len) = {
            let summary = &self.commit.apply_scratch.prev_summary;
            if !summary.matches(
                self.tree.nodes_gen(),
                present_len,
                self.tree.nodes.len(),
                self.tree.nodes.as_ptr() as usize,
            ) {
                return None;
            }
            (
                summary.flags.above_overlays.len(),
                summary.flags.above_backdrops.len(),
                summary.flags.portal_roots.len(),
            )
        };
        let mut indices = [0usize; LAYER_ORDER_DEP_CAP];
        let mut len = 0usize;
        let mut key_lookups = 0usize;
        {
            let f = &self.commit.apply_scratch.prev_summary.flags;
            let (a, b, c) = (
                f.above_overlays.as_slice(),
                f.above_backdrops.as_slice(),
                f.portal_roots.as_slice(),
            );
            let (mut ia, mut ib, mut ic) = (0usize, 0usize, 0usize);
            while ia < overlays_len || ib < backdrops_len || ic < portals_len {
                let next = [a.get(ia).copied(), b.get(ib).copied(), c.get(ic).copied()]
                    .into_iter()
                    .flatten()
                    .min()?;
                if a.get(ia) == Some(&next) {
                    ia += 1;
                }
                if b.get(ib) == Some(&next) {
                    ib += 1;
                }
                if c.get(ic) == Some(&next) {
                    ic += 1;
                }
                if len >= LAYER_ORDER_DEP_CAP {
                    return None;
                }
                indices[len] = next;
                if self.tree.nodes[next]
                    .above
                    .as_ref()
                    .is_some_and(|anc| anc.scope_key().is_some() || anc.rect.is_some())
                {
                    key_lookups += 1;
                }
                len += 1;
            }
        }
        if key_lookups > crate::runtime::key_index::SCAN_READS {
            self.tree.prepare_key_index(self.commit.commit_gen(), key_lookups);
        }
        let key_index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
        let mut deps = [[0u32; 4]; LAYER_ORDER_DEP_CAP];
        for (slot, &i) in indices[..len].iter().enumerate() {
            let node = &self.tree.nodes[i];
            let anchor_dep = node
                .above
                .as_ref()
                .and_then(|anc| {
                    crate::runtime::anchor::scope_index_live_in(
                        &self.tree.nodes,
                        key_index,
                        i,
                        anc,
                        |_| false,
                    )
                })
                .and_then(|j| u32::try_from(j).ok().filter(|&v| v != NONE));
            let boundary_dep = node
                .above
                .as_ref()
                .filter(|anc| anc.rect.is_some())
                .and_then(|_| {
                    crate::runtime::anchor::boundary_index_live(
                        &self.tree.nodes,
                        key_index,
                        i,
                        |_| false,
                    )
                })
                .and_then(|j| u32::try_from(j).ok().filter(|&v| v != NONE));
            let owner_dep = node
                .portal_owner_path()
                .and_then(|owner| {
                    self.tree
                        .index_of_path(owner)
                        .filter(|&j| j != i && !self.tree.is_descendant(j, i))
                })
                .and_then(|j| u32::try_from(j).ok().filter(|&v| v != NONE));
            deps[slot] = [
                u32::try_from(i).ok().filter(|&v| v != NONE)?,
                anchor_dep.unwrap_or(NONE),
                boundary_dep.unwrap_or(NONE),
                owner_dep.unwrap_or(NONE),
            ];
        }
        #[cfg(debug_assertions)]
        {
            let expected = self.tree.nodes[..present_len]
                .iter()
                .enumerate()
                .filter(|(_, n)| n.above.is_some() || n.portal_meta().is_some())
                .map(|(i, _)| i);
            debug_assert!(
                indices[..len].iter().copied().eq(expected),
                "sparse layer-order above/portal list diverged from present nodes",
            );
        }
        Some((deps, len as u8))
    }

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
                    let snap = self.snapshot_layer_order_deps(present_len);
                    let matched = snap.is_some_and(|(d, l)| {
                        l == prev_guard.deps_len
                            && d[..usize::from(l)] == prev_guard.deps[..usize::from(l)]
                    });
                    dep_snap = Some(snap);
                    matched
                });
            if !can_keep {
                self.update_layer_paint_order();
            }
            let (clean, deps, deps_len) = if !base_clean {
                (false, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0)
            } else if !has_deps {
                (true, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0)
            } else {
                match dep_snap.unwrap_or_else(|| self.snapshot_layer_order_deps(present_len)) {
                    Some((d, l)) => (true, d, l),
                    None => (false, [[0u32; 4]; LAYER_ORDER_DEP_CAP], 0),
                }
            };
            self.commit.apply_scratch.layer_order_guard = LayerOrderGuard {
                order_gen: self.paint.layer_order_gen(),
                flags: cur_flags,
                clean,
                deps_len,
                deps,
            };
        } else {
            self.paint.clear_layer_paint_order();
            self.commit.apply_scratch.layer_order_guard = LayerOrderGuard::default();
        }
    }
}
