//! Fused per-commit node summary updated incrementally in place in `O(|delta|)`, plus fast-path
//! helpers for `RuntimeCore::apply` over sparse-slot `TreeState` storage.
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;

use super::unkeyed::{PooledScratch, PooledScratchPool};
use super::*;
use crate::runtime::rest::shrink_clear;

mod cold;

/// Sparse node-slot lists (covering live present slots only) of rare per-node properties from a
/// committed tree. Because surviving `NodeSlot`s remain stable between compactions, a single
/// `TreeScanSummary` is updated in place in `O(|delta|)` without ping-pong copying.
///
/// The 13 `Vec<usize>` lists and `flags` stay sorted ascending by `NodeSlot`; `node_lists` stays
/// in exact `TreeState::walk_present_nodes()` order so `TreeState::install_node_lists_tree`
/// installs them directly in `O(|node_lists|)`.
#[derive(Default)]
#[doc(hidden)] pub struct TreeScanSummary {
    valid: bool,
    ready_for_apply: bool,
    nodes_gen: u64,
    present_count: usize,
    live_count: usize,
    slot_cap: usize,
    storage_ptr: usize,
    #[doc(hidden)] pub scroll: Vec<usize>,
    #[doc(hidden)] pub hold_landing: Vec<usize>,
    #[doc(hidden)] pub growth: Vec<usize>,
    #[doc(hidden)] pub time_scale: Vec<usize>,
    #[doc(hidden)] pub revealed: Vec<usize>,
    /// Slots where `cold.matched.is_some() || cold.looping.is_some()`.
    #[doc(hidden)] pub matched_or_loop: Vec<usize>,
    /// Slots where `text().is_some_and(|t| t.reveal >= 0.0)`.
    #[doc(hidden)] pub reveal_text: Vec<usize>,
    /// Slots where `virtual_list()` is set.
    #[doc(hidden)] pub virtual_list: Vec<usize>,
    /// Slots where `scale_track()` is true after `apply`'s main diff loop.
    #[doc(hidden)] pub scale_track: Vec<usize>,
    /// Slots that can still animate during an `instant` commit (`enter_in_instant`,
    /// `vis.reflow_motion`, or horizontal animated streaming rows), gating `unseen_before_and_after`.
    #[doc(hidden)] pub instant_animated: Vec<usize>,
    /// Slots where `!n.in_flow() && n.key.is_none()` (superset of unkeyed `Position::Absolute`).
    #[doc(hidden)] pub unkeyed_out_of_flow: Vec<usize>,
    /// Slots where `cold.rare.mount_whole` is true (`El::mount_whole`).
    #[doc(hidden)] pub mount_whole: Vec<usize>,
    #[doc(hidden)] pub sticky: Vec<usize>,
    /// Sparse node flags, `InputIndices`, `versioned_shape_nodes`, `fade_stops`, and `return_to`
    /// for live present slots, sorted ascending by `NodeSlot`.
    #[doc(hidden)] pub flags: super::super::prune::FlagSummary,
    /// Sparse `NodeLists` for live present slots in `TreeState::walk_present_nodes()` order.
    #[doc(hidden)] pub node_lists: crate::runtime::node_lists::NodeLists,
}

pub(super) const TAG_OLD: u64 = 0b01;
pub(super) const TAG_NEW: u64 = 0b10;
pub(super) const TAG_BOTH: u64 = 0b11;
pub(super) const SCAN_TRIM_CAP: usize = 64;
pub(super) const SCAN_MAX_CAP: usize = 512;

#[derive(Default)]
pub(super) struct ScanDeltaScratch { pub(super) entries: Vec<u64> }

impl ScanDeltaScratch {
    #[inline(always)]
    pub(super) fn push_tagged(&mut self, slot: usize, tag: u64) {
        debug_assert!((slot as u64) <= (u64::MAX >> 2));
        self.entries.push(((slot as u64) << 2) | tag);
    }
    #[inline]
    pub(super) fn for_each_coalesced(&mut self, mut visit: impl FnMut(usize, u64)) {
        if self.entries.len() > 1 { self.entries.sort_unstable(); }
        let mut i = 0usize;
        while i < self.entries.len() {
            let (slot, mut tag) = ((self.entries[i] >> 2) as usize, self.entries[i] & 0b11);
            i += 1;
            while i < self.entries.len() && (self.entries[i] >> 2) as usize == slot {
                tag |= self.entries[i] & 0b11;
                i += 1;
            }
            visit(slot, tag);
        }
    }
    fn shrink_to_cap(&mut self, max_cap: usize) -> bool {
        shrink_clear(&mut self.entries, max_cap);
        if self.entries.capacity() > max_cap { self.entries = Vec::new(); }
        self.entries.capacity() > 0
    }
}

impl PooledScratch for ScanDeltaScratch {
    #[inline] fn clear(&mut self) { self.entries.clear(); }
    #[inline] fn has_capacity(&self) -> bool { self.entries.capacity() > 0 }
    fn cap(&mut self) -> bool { self.shrink_to_cap(SCAN_MAX_CAP) }
    fn trim(&mut self) -> bool { self.shrink_to_cap(SCAN_TRIM_CAP) }
}

rune_core::tls::thread_local! {
    pub(super) static SCAN_DELTA_SCRATCH: RefCell<Option<ScanDeltaScratch>> = const { RefCell::new(None) };
    pub(super) static SCAN_DELTA_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static SCAN_DELTA_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn trim_scan_scratch() { scan_pool().trim(); }
fn release_scan_scratch() { scan_pool().release(); }
#[inline(always)]
pub(super) fn scan_pool() -> PooledScratchPool<ScanDeltaScratch> {
    PooledScratchPool {
        slot: &SCAN_DELTA_SCRATCH, epoch: &SCAN_DELTA_REST_EPOCH, registered: &SCAN_DELTA_HOOKS_REGISTERED,
        on_trim: trim_scan_scratch, on_rest: release_scan_scratch,
    }
}
#[inline]
pub(super) fn with_scan_delta_scratch<R>(f: impl FnOnce(&mut ScanDeltaScratch) -> R) -> R {
    let mut guard = scan_pool().checkout();
    let out = f(&mut guard);
    drop(guard);
    out
}

#[inline]
fn insert_sorted(v: &mut Vec<usize>, idx: usize) {
    if v.last().is_none_or(|&last| last < idx) {
        v.push(idx);
    } else if let Err(pos) = v.binary_search(&idx) {
        v.insert(pos, idx);
    }
}

#[inline]
fn remove_sorted(v: &mut Vec<usize>, idx: usize) {
    if v.last() == Some(&idx) {
        v.pop();
    } else if let Ok(pos) = v.binary_search(&idx) {
        v.remove(pos);
    }
}

#[inline]
fn sparse_list_mask(n: &Node) -> u16 {
    let mut mask = 0u16;
    let mut instant_anim = n.in_row() == RowLayout::Horizontal && n.animated_changes();
    if let Some(c) = n.cold.get() {
        if c.scroll.is_some() { mask |= 1 << 0; }
        if c.growth.is_some() { mask |= 1 << 2; }
        if c.time_scale != 1.0 { mask |= 1 << 3; }
        if let Some(r) = c.rare.get() {
            if r.matched.is_some() || r.looping.is_some() { mask |= 1 << 5; }
            if r.mount_whole { mask |= 1 << 11; }
            if r.sticky.is_some() { mask |= 1 << 12; }
            instant_anim |= r.enter_in_instant || r.opacity_in_unprompted;
        }
    }
    if let Some(vr) = n.vis.cold.get().and_then(|vc| vc.rare.get()) {
        if vr.hold_landing { mask |= 1 << 1; }
        instant_anim |= vr.reflow_motion;
    }
    if is_revealed_node(n) { mask |= 1 << 4; }
    if n.text().is_some_and(|t| t.reveal >= 0.0) { mask |= 1 << 6; }
    if n.virtual_list() { mask |= 1 << 7; }
    if instant_anim { mask |= 1 << 9; }
    if !n.in_flow() && n.key.is_none() { mask |= 1 << 10; }
    mask
}

impl TreeScanSummary {
    #[inline(always)]
    pub(super) fn sparse_lists_mut(&mut self) -> [&mut Vec<usize>; 13] {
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
        present_count: usize,
        live_count: usize,
        slot_cap: usize,
        storage_ptr: usize,
    ) -> bool {
        self.valid
            && self.nodes_gen == nodes_gen
            && self.present_count == present_count
            && self.live_count == live_count
            && self.slot_cap == slot_cap
            && self.storage_ptr == storage_ptr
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
    #[doc(hidden)] pub fn mark_valid(
        &mut self,
        nodes_gen: u64,
        present_count: usize,
        live_count: usize,
        slot_cap: usize,
        storage_ptr: usize,
    ) {
        self.valid = true;
        self.ready_for_apply = false;
        self.nodes_gen = nodes_gen;
        self.present_count = present_count;
        self.live_count = live_count;
        self.slot_cap = slot_cap;
        self.storage_ptr = storage_ptr;
    }

    /// Checks whether this summary matches the pre-commit tree state recorded in `OldTreeView`.
    /// Omits `storage_ptr` because `TreeState`'s backing slot buffer may reallocate during flatten.
    #[inline]
    #[doc(hidden)] pub fn is_ready_for_apply(
        &self,
        nodes_gen: u64,
        old_present_count: usize,
        old_live_count: usize,
        old_slot_cap: usize,
    ) -> bool {
        self.ready_for_apply
            && self.valid
            && self.nodes_gen == nodes_gen
            && self.present_count == old_present_count
            && self.live_count == old_live_count
            && self.slot_cap == old_slot_cap
    }

    /// Sets or clears `slot` in `self.scale_track`, keeping it sorted ascending by `NodeSlot`.
    #[inline]
    #[doc(hidden)] pub fn set_scale_track(&mut self, slot: usize, active: bool) {
        if active {
            insert_sorted(&mut self.scale_track, slot);
        } else if !self.scale_track.is_empty() {
            remove_sorted(&mut self.scale_track, slot);
        }
    }

    /// Pre-warms `mount_whole` capacity so steady-state commits with an already-mounted
    /// `El::mount_whole` node never allocate.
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
    pub(super) fn record_node(&mut self, i: usize, n: &Node) {
        let mut mask = sparse_list_mask(n);
        if mask != 0 {
            let mut lists = self.sparse_lists_mut();
            while mask != 0 {
                let k = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                lists[k].push(i);
            }
        }
        self.flags.record_node(i, n);
        self.node_lists.push_node(i, n);
    }

    #[inline]
    fn apply_sparse_mask(&mut self, s: usize, mut drop_mask: u16, mut add_mask: u16) {
        if drop_mask == 0 && add_mask == 0 {
            return;
        }
        let mut lists = self.sparse_lists_mut();
        while drop_mask != 0 {
            let k = drop_mask.trailing_zeros() as usize;
            drop_mask &= drop_mask - 1;
            remove_sorted(lists[k], s);
        }
        while add_mask != 0 {
            let k = add_mask.trailing_zeros() as usize;
            add_mask &= add_mask - 1;
            insert_sorted(lists[k], s);
        }
    }

    /// Updates `self` in place to describe all live present slots in `tree`.
    /// When `!prev_valid` (or `tree.topo` is unsynced), rescans `tree.walk_present_nodes()`;
    /// otherwise patches only the slots touched by `delta` and `old.undo()` in `O(|delta|)`.
    #[doc(hidden)] pub fn apply_delta(
        &mut self,
        old: &types::OldTreeView<'_>,
        tree: &types::TreeState,
        delta: &types::CommitDelta,
        prev_valid: bool,
    ) {
        self.valid = false;
        self.ready_for_apply = false;
        if !prev_valid || !tree.topo_is_synced() {
            self.apply_delta_full_cold(tree);
            return;
        }
        let undo = old.undo();
        if delta.is_empty() && undo.updated_nodes.is_empty() && undo.exiting_changed.is_empty() {
            return;
        }
        let reordered = !delta.topo_changed.is_empty() && cold::topo_may_have_reordered(old, tree, delta);
        let rebuild_nl = reordered && self.node_lists.lists().iter().any(|l| l.len() > 64);

        let nl_adds = with_scan_delta_scratch(|sc| {
            sc.entries.reserve(delta.removed.len() + delta.parked.len() + delta.inserted.len()
                + delta.unparked.len() + delta.updated.len() + undo.updated_nodes.len() + undo.exiting_changed.len());
            for &s in delta.removed.iter().chain(&delta.parked) { sc.push_tagged(s, TAG_OLD); }
            for &s in delta.inserted.iter().chain(&delta.unparked) { sc.push_tagged(s, TAG_NEW); }
            for s in delta.updated.iter().copied()
                .chain(undo.updated_nodes.iter().map(|(s, _)| *s))
                .chain(undo.exiting_changed.iter().map(|&(s, _)| s))
            {
                sc.push_tagged(s, TAG_BOTH);
            }
            let mut nl_adds: rune_core::SmallVec<(usize, u16), 16> = rune_core::SmallVec::new();
            sc.for_each_coalesced(|s, tag| {
                let old_n = ((tag & TAG_OLD) != 0 && old.old_is_present(s)).then(|| old.old_node(s)).flatten();
                let new_n = ((tag & TAG_NEW) != 0 && tree.is_present(s)).then(|| tree.node(s));
                match (old_n, new_n) {
                    (Some(on), Some(nn)) => {
                        if std::ptr::eq(on, nn) { return; }
                        let om = sparse_list_mask(on);
                        let nm = sparse_list_mask(nn);
                        if om != nm {
                            self.apply_sparse_mask(s, om & !nm, nm & !om);
                        }
                        if on.scale_track() != nn.scale_track() {
                            self.set_scale_track(s, nn.scale_track());
                        }
                        self.flags.remove_node(s, on);
                        self.flags.insert_node_sorted(s, nn);
                        if !rebuild_nl {
                            let onl = cold::node_lists_mask(on);
                            let nnl = cold::node_lists_mask(nn);
                            if onl != nnl {
                                let mut drop_nl = onl & !nnl;
                                while drop_nl != 0 {
                                    let k = drop_nl.trailing_zeros() as usize;
                                    drop_nl &= drop_nl - 1;
                                    cold::remove_preorder(cold::node_list_mut(&mut self.node_lists, k), s);
                                }
                                let add_nl = nnl & !onl;
                                if add_nl != 0 {
                                    nl_adds.push((s, add_nl));
                                }
                            }
                        }
                    }
                    (Some(on), None) => {
                        self.apply_sparse_mask(s, sparse_list_mask(on), 0);
                        if on.scale_track() && !self.scale_track.is_empty() {
                            remove_sorted(&mut self.scale_track, s);
                        }
                        self.flags.remove_node(s, on);
                        if !rebuild_nl {
                            let mut drop_nl = cold::node_lists_mask(on);
                            while drop_nl != 0 {
                                let k = drop_nl.trailing_zeros() as usize;
                                drop_nl &= drop_nl - 1;
                                cold::remove_preorder(cold::node_list_mut(&mut self.node_lists, k), s);
                            }
                        }
                    }
                    (None, Some(nn)) => {
                        self.apply_sparse_mask(s, 0, sparse_list_mask(nn));
                        if nn.scale_track() {
                            insert_sorted(&mut self.scale_track, s);
                        }
                        self.flags.insert_node_sorted(s, nn);
                        if !rebuild_nl {
                            let add_nl = cold::node_lists_mask(nn);
                            if add_nl != 0 {
                                nl_adds.push((s, add_nl));
                            }
                        }
                    }
                    (None, None) => {}
                }
            });
            nl_adds
        });
        cold::finish_node_lists_delta(&mut self.node_lists, tree, nl_adds.as_slice(), rebuild_nl, reordered);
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

/// Propagates `virtual_mount` down newly mounting virtual subtrees using `SlotTopo`.
/// Must be called after any `OldTreeView` borrowing `tree` has been dropped.
#[doc(hidden)] pub fn propagate_virtual_mount(
    tree: &mut types::TreeState,
    scene: &Scene,
    delta: &types::CommitDelta,
    virtual_list: &[usize],
    has_virtuals: bool,
    full_scan: bool,
) {
    cold::propagate_virtual_mount_inner(tree, scene, delta, virtual_list, has_virtuals, full_scan);
}

/// Updates `summary` in place via [`TreeScanSummary::apply_delta`] and then propagates
/// `virtual_mount` down newly mounting virtual subtrees without overlapping `OldTreeView` and
/// mutable `tree` borrows.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn scan_new_tree(
    tree: &mut types::TreeState,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    delta: &types::CommitDelta,
    scene: &Scene,
    prev_valid: bool,
    has_virtuals: bool,
    summary: &mut TreeScanSummary,
) {
    {
        let old = tree.old_tree_view(old_scratch, undo);
        summary.apply_delta(&old, tree, delta, prev_valid);
    }
    propagate_virtual_mount(tree, scene, delta, &summary.virtual_list, has_virtuals, !prev_valid);
}

#[cold] #[inline(never)]
fn any_landing_hold_changing_cold(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    old_ctx: Option<(&types::OldTreeView<'_>, types::NodeGeom<'_>)>,
    scene: &Scene,
    hold_landing: &[usize],
) -> bool {
    hold_landing.iter().any(|&i| {
        let n = tree.node(i);
        let frame_opt = match old_ctx {
            Some((old, old_geom)) => scene_access::frame_or_old_at(tree, old, old_geom, scene, i, n.id),
            None => scene_access::get_at(scene_access::SceneReadCtx::from_geom(tree, geom, scene), i, n.id, prop::FRAME),
        };
        !n.has_live_rect()
            && frame_opt.is_some_and(|drawn| {
                let was = scene.store().target(n.id, prop::FRAME).unwrap_or(drawn);
                (was.w - geom.w(n)).abs().partial_cmp(&0.5) != Some(Ordering::Less)
            })
    })
}

/// O(1) guard for `MotionState::landing_holds`: checks only the sparse `hold_landing` slots
/// recorded in `summary` instead of scanning every `Node`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn any_landing_hold_changing(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    old_ctx: Option<(&types::OldTreeView<'_>, types::NodeGeom<'_>)>,
    scene: &Scene,
    summary: &TreeScanSummary,
    animated: bool,
    reduced_motion: bool,
) -> bool {
    if !animated || reduced_motion || summary.hold_landing.is_empty() { return false; }
    any_landing_hold_changing_cold(tree, geom, old_ctx, scene, &summary.hold_landing)
}

#[inline]
fn growth_child_instant(tree: &types::TreeState, growth_indices: &[usize], scroll_idx: usize) -> bool {
    let mut first: Option<usize> = None;
    for &g in growth_indices {
        if tree.parent_of(g) == Some(scroll_idx) {
            if first.is_some() {
                return cold::growth_child_instant_first_cold(tree, scroll_idx);
            }
            first = Some(g);
        }
    }
    first.is_some_and(|g| tree.node(g).instant_changes())
}

/// Synchronizes `ScrollState` entries for every scroll viewport in `tree` using the sparse
/// `summary.scroll` slots instead of scanning all nodes.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn sync_scroll_viewports(
    scrolls: &mut HashMap<NodeId, ScrollState>,
    tree: &types::TreeState,
    scroll_indices: &[usize],
    growth_indices: &[usize],
    concealed: &[bool],
    viewport: (f32, f32),
    tx: &Tx,
) {
    for &i in scroll_indices {
        let n = tree.node(i);
        let Some(sp) = n.cold.get().and_then(|c| c.scroll) else { continue };
        let e = scrolls.entry(n.id).or_insert(ScrollState {
            mode: if sp.stick_bottom { ScrollMode::following() } else { ScrollMode::rest() },
            ..ScrollState::default()
        });
        e.x.flow = n.flow();
        e.defer_upper_clamp = [false; 2];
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
            || (!growth_indices.is_empty() && growth_child_instant(tree, growth_indices, i));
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
    new.parent() == old.parent()
        && new.vis.paint_order == old.vis.paint_order
        && new.vis_flags.raise() == old.vis_flags.raise()
        && node_sticky_place(new) == node_sticky_place(old)
        && node_is_overlay_place(new) == node_is_overlay_place(old)
}

/// Checks whether every input to `PaintState::update_layer_paint_order` that depends on node
/// structure is unchanged from `old` to `tree`, inspecting only `delta.updated` (plus
/// `old.undo().updated_nodes`) when no structural delta occurred.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn layer_order_unchanged(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    delta: &types::CommitDelta,
    guard: LayerOrderGuard,
    paint_order_gen: u64,
    prev_summary_valid: bool,
    any_gone: bool,
    has_flying: bool,
    landed: bool,
    has_scroll_holds: bool,
    has_exiting: bool,
) -> bool {
    let undo = old.undo();
    if !prev_summary_valid
        || any_gone
        || !guard.clean
        || guard.order_gen != paint_order_gen
        || has_flying
        || landed
        || has_scroll_holds
        || has_exiting
        || tree.has_exiting()
        || !delta.inserted.is_empty()
        || !delta.removed.is_empty()
        || !delta.topo_changed.is_empty()
        || !delta.parked.is_empty()
        || !delta.unparked.is_empty()
        || !undo.exiting_changed.is_empty()
        || old.old_root_slot() != tree.root_slot()
        || old.old_present_count() != tree.present_count()
        || old.old_live_count() != tree.live_len()
    {
        return false;
    }
    for s in delta.updated.iter().copied().chain(undo.updated_nodes.iter().map(|(s, _)| *s)) {
        let (Some(old_n), Some(new_n)) = (old.old_node(s), tree.get_node(s)) else {
            return false;
        };
        if !layer_order_node_same(old_n, new_n) {
            return false;
        }
    }
    true
}

/// Retires offscreen virtual-culled nodes from `Scene` and `MotionState::grows` immediately so
/// re-entering historical rows mount settled instead of replaying streaming entrances.
#[doc(hidden)] pub fn retire_virtual_culled(
    virtual_culled: &HashSet<String>,
    old: &types::OldTreeView<'_>,
    path_ids: &HashMap<types::NodePath, NodeId>,
    scene: &mut Scene,
    grows: &mut HashMap<NodeId, GrowTrack>,
    culled_scratch: &mut Vec<bool>,
    landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    cold::retire_virtual_culled_cold(virtual_culled, old, path_ids, scene, grows, culled_scratch, landed);
}

/// Detects secure fields or redacted text transitioning from revealed to concealed so `apply`
/// snaps geometry, scroll momentum, and sibling motion across the security boundary.
#[doc(hidden)] pub fn detect_concealing(
    has_revealed: bool,
    kind: relayout::CommitKind,
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    concealed: &mut Vec<bool>,
) -> bool {
    debug_assert!(
        has_revealed || !(0..old.saved_slot_len()).any(|s| old.old_node(s).is_some_and(is_revealed_node)),
        "apply: has_revealed flag missed a revealed secure node",
    );
    if !has_revealed || kind == relayout::CommitKind::Relayout { return false; }
    cold::detect_concealing_cold(old, tree, concealed)
}

/// Marks children that ride their parent's anchored vertical edge in a bottom/centre-anchored
/// fitted window and updates `Scene::set_ride_vertical` / root translation.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn sync_fit_ride(
    tree: &mut types::TreeState,
    taffy: &LayoutEngine,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    fit_ride: f32,
    fit_shift: f32,
    anchor_unchanged: bool,
    first: bool,
    rides_y: &mut Vec<bool>,
) {
    let fit = cold::FitRide { ride: fit_ride, shift: fit_shift, anchor_unchanged, first };
    cold::sync_fit_ride_cold(tree, taffy, old_scratch, undo, virtuals, scene, fit, rides_y);
}

/// Carry paint revisions and retire abandoned morphs on the old versioned shapes only.
#[doc(hidden)] pub fn carry_versioned_shapes(
    versioned_shape_nodes: &[usize],
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    scene: &mut Scene,
    paint: &mut crate::runtime::paint_state::PaintState,
) {
    if versioned_shape_nodes.is_empty() { return; }
    cold::carry_versioned_shapes_cold(versioned_shape_nodes, old, tree, scene, paint);
}

impl RuntimeCore {
    /// Updates `PaintState::layer_paint_order` (or clears it when no ordering feature is active),
    /// skipping the rebuild when `structurally_same` proved every input unchanged.
    #[doc(hidden)] pub fn sync_layer_paint_order(&mut self, landed: bool, structurally_same: bool) {
        let need = self.tree.has_exiting()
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
            let base_clean = !self.tree.has_exiting()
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
                    let snap = self.snapshot_layer_order_deps_cold();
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
                match dep_snap.unwrap_or_else(|| self.snapshot_layer_order_deps_cold()) {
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
