//! Retained node tree, id/key lookup tables, and per-commit node capability flags.

#[doc(hidden)] pub mod gauges;
mod mutate;
mod slots;
mod topo;
mod undo;
#[doc(hidden)] pub use gauges::sync_tracked_slab_gauge;
#[doc(hidden)] pub use slots::{
    ExitingSlots, NodesIter, SavedTreeStorage, SlotNodesIter, TreeLayoutMut,
};
#[doc(hidden)] pub use topo::{WalkNodes, WalkNodesRev, WalkPresentNodes};

use super::*;

#[doc(hidden)] pub use rune_el::runtime::node_pack::NODES_GAUGE;

const QUARTER_OCTAVE_THRESHOLD_BYTES: usize = 128 * 1024;
const QUARTER_OCTAVE_PAGE_BYTES: usize = 4096;

/// Rounds `n` up to the next 3-bit binary-mantissa step (`4/4, 5/4, 6/4, 7/4, 8/4` of each
/// power-of-two octave: e.g. `131_072 -> 163_840 -> 196_608 -> 229_376 -> 262_144`).
#[inline]
fn ceil_quarter_octave(n: usize) -> usize {
    if n <= 4 {
        return n;
    }
    let msb = (usize::BITS - 1) - n.leading_zeros();
    let step = 1usize << (msb - 2);
    let mask = step - 1;
    n.checked_add(mask).map_or(usize::MAX, |v| v & !mask)
}

/// Reserves capacity for at least `additional` more elements, keeping standard doubling below
/// `128 KiB` and stepping by 3-bit quarter-octave increments (`1.25x` at power-of-two boundaries,
/// rounded to `4096 B` page multiples) above `128 KiB` to cap large-arena over-allocation.
#[inline(always)]
#[doc(hidden)] pub fn reserve_quarter_octave<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = size_of::<T>();
    if elem_size == 0 || additional == 0 {
        return;
    }
    if v.capacity().saturating_sub(v.len()) >= additional {
        return;
    }
    reserve_quarter_octave_slow(v, additional);
}

#[cold]
#[inline(never)]
fn reserve_quarter_octave_slow<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = size_of::<T>();
    let len = v.len();
    let Some(needed) = len.checked_add(additional) else {
        v.reserve(additional);
        return;
    };
    let Some(needed_bytes) = needed.checked_mul(elem_size) else {
        v.reserve(additional);
        return;
    };
    if needed_bytes < QUARTER_OCTAVE_THRESHOLD_BYTES {
        v.reserve(additional);
        return;
    }
    let mut target = ceil_quarter_octave(needed);
    if let Some(raw_bytes) = target.checked_mul(elem_size)
        && let Some(aligned_bytes) = raw_bytes
            .checked_add(QUARTER_OCTAVE_PAGE_BYTES - 1)
            .map(|b| b & !(QUARTER_OCTAVE_PAGE_BYTES - 1))
    {
        let aligned_elems = aligned_bytes / elem_size;
        if aligned_elems > target {
            target = aligned_elems;
        }
    }
    let target = target.max(needed);
    let extra = target - len;
    if v.try_reserve_exact(extra).is_err() {
        v.reserve_exact(additional);
    }
}

const BUILT_PREV_INLINE_CAP: usize = 4;

/// Sparse map from `NodeSlot` to its `NodeId` at the last [`TreeState::note_built`].
///
/// Stores up to 4 diverged slots inline (strictly zero heap allocations for single-slot updates
/// and `prune_exited`) and spills to a lazily boxed `HashMap` only when `>= 5` distinct slots
/// diverge. Keys in `inline_slots[..inline_len]` and `overflow` stay strictly disjoint.
struct SmallBuiltPrevIds {
    inline_ids: [NodeId; BUILT_PREV_INLINE_CAP],
    inline_slots: [u32; BUILT_PREV_INLINE_CAP],
    overflow: Option<Box<HashMap<NodeSlot, NodeId>>>,
    inline_len: u8,
}

impl SmallBuiltPrevIds {
    #[inline]
    const fn new() -> Self {
        Self {
            inline_ids: [NodeId(0); BUILT_PREV_INLINE_CAP],
            inline_slots: [0; BUILT_PREV_INLINE_CAP],
            overflow: None,
            inline_len: 0,
        }
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.inline_len == 0 && self.overflow.as_deref().is_none_or(HashMap::is_empty)
    }

    #[inline]
    fn len(&self) -> usize {
        usize::from(self.inline_len) + self.overflow.as_deref().map_or(0, HashMap::len)
    }

    #[inline]
    fn clear(&mut self) {
        self.inline_len = 0;
        if let Some(map) = self.overflow.as_deref_mut() {
            map.clear();
        }
    }

    #[inline]
    fn drop_storage(&mut self) {
        self.inline_len = 0;
        self.overflow = None;
    }

    #[inline]
    fn rest(&mut self) {
        if let Some(map) = self.overflow.as_deref_mut() {
            crate::runtime::rest::shrink_map(map, 16);
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        self.overflow.as_deref().map_or(0, |m| {
            size_of::<HashMap<NodeSlot, NodeId>>().saturating_add(
                m.capacity()
                    .saturating_mul(size_of::<(NodeSlot, NodeId)>().saturating_add(1)),
            )
        })
    }

    #[inline]
    fn inline_pos(&self, slot: NodeSlot) -> Option<usize> {
        let len = usize::from(self.inline_len);
        if len == 0 {
            return None;
        }
        let su = u32::try_from(slot).ok()?;
        self.inline_slots[..len].iter().position(|&s| s == su)
    }

    #[inline]
    fn swap_remove_inline(&mut self, idx: usize) -> NodeId {
        let last = usize::from(self.inline_len) - 1;
        let removed = self.inline_ids[idx];
        self.inline_slots[idx] = self.inline_slots[last];
        self.inline_ids[idx] = self.inline_ids[last];
        self.inline_len = last as u8;
        removed
    }

    #[inline]
    fn get(&self, slot: NodeSlot) -> Option<NodeId> {
        if let Some(i) = self.inline_pos(slot) {
            return Some(self.inline_ids[i]);
        }
        self.overflow
            .as_deref()
            .and_then(|m| if m.is_empty() { None } else { m.get(&slot).copied() })
    }

    /// Records a `slot` transition `old_id -> new_id` (caller guarantees `old_id != new_id`).
    /// Returns `Some(prior)` when the map changed (`None` = inserted `old_id`, `Some(id)` =
    /// existing entry matched `new_id` and was removed), or `None` when unchanged.
    #[inline]
    fn record_change(
        &mut self,
        slot: NodeSlot,
        old_id: NodeId,
        new_id: NodeId,
    ) -> Option<Option<NodeId>> {
        if let Some(i) = self.inline_pos(slot) {
            return if self.inline_ids[i] == new_id {
                Some(Some(self.swap_remove_inline(i)))
            } else {
                None
            };
        }
        if let Some(map) = self.overflow.as_deref_mut()
            && !map.is_empty()
            && let std::collections::hash_map::Entry::Occupied(entry) = map.entry(slot)
        {
            return if *entry.get() == new_id {
                Some(Some(entry.remove()))
            } else {
                None
            };
        }
        let len = usize::from(self.inline_len);
        if len < BUILT_PREV_INLINE_CAP
            && let Ok(su) = u32::try_from(slot)
        {
            self.inline_slots[len] = su;
            self.inline_ids[len] = old_id;
            self.inline_len = (len + 1) as u8;
        } else {
            self.overflow
                .get_or_insert_with(|| Box::new(HashMap::default()))
                .insert(slot, old_id);
        }
        Some(None)
    }

    /// Restores `slot` to `prior` during [`TreeState::rollback_undo`].
    #[inline]
    fn restore(&mut self, slot: NodeSlot, prior: Option<NodeId>) {
        match prior {
            Some(id) => {
                if let Some(i) = self.inline_pos(slot) {
                    self.inline_ids[i] = id;
                    return;
                }
                if let Some(map) = self.overflow.as_deref_mut()
                    && !map.is_empty()
                    && let Some(val) = map.get_mut(&slot)
                {
                    *val = id;
                    return;
                }
                let len = usize::from(self.inline_len);
                if len < BUILT_PREV_INLINE_CAP
                    && let Ok(su) = u32::try_from(slot)
                {
                    self.inline_slots[len] = su;
                    self.inline_ids[len] = id;
                    self.inline_len = (len + 1) as u8;
                } else {
                    self.overflow
                        .get_or_insert_with(|| Box::new(HashMap::default()))
                        .insert(slot, id);
                }
            }
            None => {
                if let Some(i) = self.inline_pos(slot) {
                    self.swap_remove_inline(i);
                    return;
                }
                if let Some(map) = self.overflow.as_deref_mut()
                    && !map.is_empty()
                {
                    map.remove(&slot);
                }
            }
        }
    }

    fn find_slot(&self, id: NodeId) -> Option<NodeSlot> {
        let len = usize::from(self.inline_len);
        for i in 0..len {
            if self.inline_ids[i] == id {
                return Some(self.inline_slots[i] as NodeSlot);
            }
        }
        self.overflow
            .as_deref()
            .and_then(|m| m.iter().find_map(|(&s, &old)| (old == id).then_some(s)))
    }

    #[cold]
    #[inline(never)]
    fn build_id_index(&self) -> HashMap<NodeId, NodeSlot> {
        let mut map = HashMap::with_capacity_and_hasher(self.len(), Default::default());
        let len = usize::from(self.inline_len);
        for i in 0..len {
            let slot = self.inline_slots[i] as NodeSlot;
            let id = self.inline_ids[i];
            if id != NodeId(0) {
                map.entry(id)
                    .and_modify(|s: &mut NodeSlot| *s = (*s).max(slot))
                    .or_insert(slot);
            }
        }
        if let Some(overflow) = self.overflow.as_deref() {
            for (&slot, &id) in overflow {
                if id != NodeId(0) {
                    map.entry(id)
                        .and_modify(|s: &mut NodeSlot| *s = (*s).max(slot))
                        .or_insert(slot);
                }
            }
        }
        map
    }
}

/// Retained node tree, id/key lookup tables and per-commit node capability flags.
/// Ordered hot-first under `#[repr(C)]` so `nodes`, per-commit capability flags and `node_index`
/// sit at offset 0 (landing inside `RuntimeCore`'s 128-byte `disp8` window).
#[repr(C)]
#[doc(hidden)] pub struct TreeState {
    slots: Vec<Node>,
    /// Some element is `El::sticky_top` or `El::sticky_bottom` (see `runtime/scroll/sticky.rs`).
    #[doc(hidden)] pub has_sticky: bool,
    #[doc(hidden)] pub has_dissolve: bool,
    /// Some element sets `El::ride_bottom`.
    #[doc(hidden)] pub has_ride_bottom: bool,
    /// Some element is `El::raise`d: paint order isn't tree order.
    #[doc(hidden)] pub has_raise: bool,
    /// Some element sets `El::paint_order`: its siblings paint out of tree order.
    #[doc(hidden)] pub has_paint_order: bool,
    /// Some element is `El::anchored` / `El::above`.
    #[doc(hidden)] pub has_above: bool,
    /// Some element is a relocated `El::portal` root.
    #[doc(hidden)] pub has_portal: bool,
    #[doc(hidden)] pub has_cache: bool,
    /// Some picture sizes a side from its image's ratio (`pixel_aspect`).
    #[doc(hidden)] pub has_pixel_aspect: bool,
    #[doc(hidden)] pub has_drawn_layout: bool,
    #[doc(hidden)] pub has_mount: bool,
    #[doc(hidden)] pub has_unmount: bool,
    #[doc(hidden)] pub has_key_up: bool,
    #[doc(hidden)] pub has_any_press: bool,
    #[doc(hidden)] pub has_link_hover: bool,
    #[doc(hidden)] pub has_text_hover_offset: bool,
    #[doc(hidden)] pub has_link_help: bool,
    #[doc(hidden)] pub has_icon_help: bool,
    #[doc(hidden)] pub has_text_help: bool,
    #[doc(hidden)] pub has_pointer_lock: bool,
    #[doc(hidden)] pub has_hover_alone: bool,
    #[doc(hidden)] pub has_hover_share: bool,
    #[doc(hidden)] pub has_hover_change: bool,
    /// Some element is marked `El::hover_group` (including `hover_group_pointer` / `hover_group_focus`).
    #[doc(hidden)] pub has_hover_group: bool,
    #[doc(hidden)] pub has_group_motion: bool,
    /// Some element sets `El::hover_scale`.
    #[doc(hidden)] pub has_hover_scale: bool,
    /// Some element sets `El::group_scale`.
    #[doc(hidden)] pub has_group_scale: bool,
    #[doc(hidden)] pub has_hover_or_press_visuals: bool,
    #[doc(hidden)] pub has_live_pixels: bool,
    /// Some element is marked `El::disabled` or `El::aria_disabled`.
    #[doc(hidden)] pub has_disabled: bool,
    /// Some handler-less element (or link-only text) carries an explicit `El::cursor`.
    #[doc(hidden)] pub has_explicit_cursor: bool,
    /// Some mounted or exiting node is secure itself or inside a `.secure()` subtree.
    #[doc(hidden)] pub has_secure_nodes: bool,
    #[doc(hidden)] pub node_index: NodeIndex,
    /// Slot table length (`slots.len()`) at the last [`Self::note_built`].
    built_slot_cap: usize,
    /// Bumped whenever `nodes` may be replaced or renumbered.
    nodes_gen: u64,
    #[doc(hidden)] pub next_id: u64,
    /// The node index the app's view returned when the playground is attached.
    app_root: usize,
    #[doc(hidden)] pub path_ids: HashMap<NodePath, NodeId>,
    /// Pictures whose image changed shape since the last commit, which lays them out at once.
    #[doc(hidden)] pub aspect_snap: Vec<NodeId>,
    /// `inh_scratch` and `row_dy` index `nodes`: no commit since the last build.
    #[doc(hidden)] pub built: bool,
    /// Whether this runtime has an attached playground (`hooks.playground.is_some()`).
    #[doc(hidden)] pub has_playground: bool,
    /// Whether any mounted or exiting node in `nodes` specifies explicit `ScrollFade::stops`.
    #[doc(hidden)] pub has_fade_stops: bool,
    /// Conservative hint that at least one node in `nodes` may have `Node::layout_released()`.
    #[doc(hidden)] pub has_released_text_layouts: bool,
    #[doc(hidden)] pub exit_mask: exit_mask::Mask,
    #[doc(hidden)] pub key_index: key_index::KeyIndex,
    /// Packed explicit piecewise-linear scroll-fade stops (`ScrollFade::stops`) for `Globals::flags[2..4]`.
    #[doc(hidden)] pub fade_stops: [f32; 2],
    /// Incremented on each `build()`.
    #[doc(hidden)] pub build_gen: u64,
    /// Incremented in `finish_paint_frame` only when hit targets, hover-relevant node geometry,
    /// clips, visibility across the `0.001` opacity threshold, turns, scale, or order state changed.
    #[doc(hidden)] pub hit_geom_gen: u64,
    /// Incremented in `finish_paint_frame` only when titlebar `.window_drag()` hit/help geometry
    /// (or overlapping hits/tooltips, scale, tree identity, or window-modal state) changed.
    #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub drag_hit_gen: u64,
    /// Previous paint's hit/order/text-row metadata snapshot used by `update_hit_geom_gens`.
    #[doc(hidden)] pub hit_geom_meta: HitGeomMeta,
    /// Bumped whenever `text_fill` updates a node's lazy `TextLayout` in place without a commit.
    #[doc(hidden)] pub text_fill_gen: u64,
    /// Bumped whenever idle rest releases or lazy rematerialization restores a node's `TextLayout`.
    #[doc(hidden)] pub text_release_gen: u64,
    /// Cached observer-input gates for `report_layout`, `report_drawn`, and `report_visible`.
    #[doc(hidden)] pub report_gates: super::super::layout_read::reports::ReportGates,
    /// The nodes each frame's scans visit (`node_lists.rs`).
    #[doc(hidden)] pub lists: super::super::node_lists::KeptLists,
    /// Indices of mounted nodes carrying a passive revisioned shape builder (`El::shape_with_rev`).
    #[doc(hidden)] pub versioned_shape_nodes: Vec<usize>,
    /// Compact per-commit input-routing node indices built during `refresh_node_flags`, so
    /// key/overlay/textbox/modal queries stay O(K) instead of scanning `0..nodes.len()`.
    #[doc(hidden)] pub input_indices: InputIndices,
    /// Sibling paint-order anchors (`exiting_id -> before_id`) for exiting roots that stood
    /// before a surviving sibling of the same parent. Empty when no exiting node is anchored.
    #[doc(hidden)] pub exit_slots: HashMap<NodeId, NodeId>,
    /// Dense root-space `[x0, y0]` origins parallel to `nodes` (`8 B/node`, not ping-ponged).
    #[doc(hidden)] pub root_origins: Vec<[f32; 2]>,
    /// Intrusive first/last-child and sibling links parallel to `slots` (`16 B/slot`).
    #[doc(hidden)] pub topo: Vec<SlotTopo>,
    /// `nodes_gen` for which `topo` was last synchronized (`0` matches an empty initial tree).
    topo_gen: u64,
    /// Monotonic counter bumped when freeing a non-live parked slot clears a non-empty `topo` entry.
    parked_topo_gen: u64,
    /// Bitset parallel to `slots` (`len == slots.len().div_ceil(64)`): `1` = live, `0` = tombstone.
    alive: Vec<u64>,
    /// Live exiting slots in exit order (0-cap when nothing is exiting).
    exiting_slots: Vec<NodeSlot>,
    /// Primary present root slot, or `None` when the tree has no present root.
    root_slot: Option<NodeSlot>,
    /// Count of live nodes (`present_count + exiting_slots.len()`, popcount of `alive`).
    live_count: usize,
    /// Count of live present (non-exiting) nodes.
    present_count: usize,
    /// Set by test-only slot mutators so `sync_topo()` rebuilds synthetic dense test trees.
    #[cfg(any(test, feature = "test-helpers"))]
    topo_needs_rebuild: bool,
    /// Sparse parent-space `local` overrides (0 B when empty; gated by `HAS_LOCAL_OVERRIDE`).
    #[doc(hidden)] pub local_overrides: HashMap<NodeId, MRect>,
    /// Resolved `BoxLayout` snapshots for exiting nodes (0 B when empty; gated by `EXITING`).
    #[doc(hidden)] pub exiting_boxes: HashMap<NodeId, rune_layout::BoxLayout>,
    /// Lazy bitset parallel to `slots` (`0 B` when unused): `1` = parked (may coexist with `alive`
    /// while `PARKED_EXITING`).
    parked_bits: Vec<u64>,
    /// Count of parked nodes (popcount of `parked_bits`).
    parked_count: usize,
    /// Count of live present nodes carrying `NodeFlags::IMPLICIT_STATIC` (0 B/node storage).
    implicit_static_count: usize,
    /// `Scene::present_gen()` for which `implicit_all_unpresented` / `implicit_unpresented_slots`
    /// apply (`u64::MAX` = none active).
    implicit_unpresented_gen: u64,
    /// `true` when every current implicit-static node is awaiting its first `Scene::present`.
    implicit_all_unpresented: bool,
    /// `true` when a live present slot left `IMPLICIT_STATIC` since the last `PaintKeep`
    /// `origin_moved` cascade (so a newly scene-mounted node cannot stop an earlier ancestor move
    /// from cascading `SCAN_MOVED` into it and its descendants).
    implicit_materialized: bool,
    /// Sparse list of implicit-static slots inserted at `implicit_unpresented_gen` when not all
    /// implicit-static nodes are unpresented (`0 B` cap on initial mount and steady state).
    implicit_unpresented_slots: Vec<u32>,
    /// Pre-retire `(Node, SlotTopo)` backup for slots simultaneously `PARKED` and `EXITING`
    /// (`0 B` on instant switches).
    parked_exiting_backup: HashMap<NodeSlot, (Node, SlotTopo)>,
    /// Root `NodeId`s of non-implicit parked entries evicted while `Scene` was not borrowed
    /// (during `Measurement` memo eviction or view panic), flushed immediately afterward.
    pending_scene_unmounts: Vec<NodeId>,
    /// Sorted `(NodeId, BoxLayout)` snapshots saved during `release_hidden` (0 B when visible).
    #[doc(hidden)] pub hidden_boxes: Vec<(NodeId, rune_layout::BoxLayout)>,
    /// Per-tree interned lookup tables for `Node`'s `motion`, `hover_within`, and `lang`
    /// indices (cold tail keeps hot fields inside `disp8`).
    #[doc(hidden)] pub tables: NodeTables,
    /// Non-parked unmounted path keys still pinned in `path_ids` (by reveals, scrolls, stacks, or
    /// grows), stored as owned `String`s (zero extra `Rc` strong refs) for O(pinned) re-checks.
    #[doc(hidden)] pub pinned_unmounted_paths: Vec<String>,
    /// Runtime-scoped path keys retired by `prune_exited`, drained on the next `path_ids` prune.
    #[doc(hidden)] pub retired_paths: Vec<NodePath>,
    /// `true` while every `ParkedSubtrees::parked_ids` entry is guaranteed resident in `path_ids`;
    /// cleared when `prune_path_ids()` strips parked entries so `parked_id_count()` never hides
    /// detached `Picked` paths.
    #[doc(hidden)] pub parked_paths_exact: bool,
    /// `true` after a non-identity `apply_slot_remap_table` ran while `built_slot_cap > 0`,
    /// failing pre-compaction built-slot lookups closed until the next [`Self::note_built`].
    built_compacted: bool,
    /// `rune.runtime.nodes` heap-breakdown lease (cold tail keeps hot fields inside `disp8`).
    nodes_gauge: procwatch::Lease,
    /// Reused pointer-dedup scratch for `retained_bytes_with_memo` so repeat `rest()` allocates 0.
    seen_scratch: std::cell::RefCell<HashSet<usize>>,
    /// Sparse map of prior `NodeId`s for slots `< built_slot_cap` whose id changed since the last
    /// [`Self::note_built`] (cold tail; 0 heap allocs when `<= 4` slots diverge).
    built_prev_ids: SmallBuiltPrevIds,
}

/// Previous paint's hit/order/text-row metadata snapshot used by `update_hit_geom_gens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct HitGeomMeta {
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub flags: u8,
    #[doc(hidden)] pub text_rows_stamp: u64,
    #[doc(hidden)] pub text_fill_gen: u64,
}

/// Compact ascending indices into `TreeState::nodes` collected once per commit/prune in
/// `refresh_node_flags`. Guarded by `stamp = (nodes_gen, len, ptr)` so mid-commit node swaps
/// (`sync_requested_focus`) or direct test edits cleanly fall back to a scan.
#[derive(Default)]
#[doc(hidden)] pub struct InputIndices {
    stamp: Option<(u64, usize, *const Node)>,
    /// Nodes with `El::key_layer` or `El::key_layer_up`.
    #[doc(hidden)] pub key_layers: Vec<usize>,
    /// Non-backdrop anchored overlays (`above.is_some_and(|a| !a.backdrop)`).
    #[doc(hidden)] pub above_overlays: Vec<usize>,
    /// Nodes carrying `El::span_y_of`.
    #[doc(hidden)] pub span_y_nodes: Vec<usize>,
    /// Nodes carrying an `InputSpec` (`n.input.is_some()`).
    #[doc(hidden)] pub inputs: Vec<usize>,
    /// Nodes with `focus.default && handlers.on_press.is_some()`.
    #[doc(hidden)] pub default_buttons: Vec<usize>,
    /// Nodes with `El::on_escape`.
    #[doc(hidden)] pub escape_nodes: Vec<usize>,
    /// Nodes with `El::on_key_up` (`focus.key_up.is_some()`).
    #[doc(hidden)] pub key_up_nodes: Vec<usize>,
    /// Nodes with `El::on_any_press`.
    #[doc(hidden)] pub any_press_nodes: Vec<usize>,
    /// Nodes with `handlers.modal.is_some()`.
    #[doc(hidden)] pub modal_nodes: Vec<usize>,
    /// Relocated `El::portal` root nodes (`n.portal_meta().is_some()`).
    #[doc(hidden)] pub portal_roots: Vec<usize>,
    /// Whether any node registers `El::on_pointer_move`.
    #[doc(hidden)] pub has_pointer_move: bool,
    /// Whether any `anchored_backdrop` node carries an `El::anchored_in` boundary or `fit` flag.
    #[doc(hidden)] pub has_backdrop_boundary: bool,
    /// True when every node satisfies `parent.is_none_or(|p| p < idx)` (descendants have `j > i`).
    #[doc(hidden)] pub preorder: bool,
}

impl InputIndices {
    #[doc(hidden)] pub fn clear(&mut self) {
        self.stamp = None;
        self.key_layers.clear();
        self.above_overlays.clear();
        self.span_y_nodes.clear();
        self.inputs.clear();
        self.default_buttons.clear();
        self.escape_nodes.clear();
        self.key_up_nodes.clear();
        self.any_press_nodes.clear();
        self.modal_nodes.clear();
        self.portal_roots.clear();
        self.has_pointer_move = false;
        self.has_backdrop_boundary = false;
        self.preorder = true;
    }

    #[inline]
    #[doc(hidden)] pub fn mark_fresh(&mut self, nodes_gen: u64, slot_cap: usize, ptr: *const Node) {
        self.stamp = Some((nodes_gen, slot_cap, ptr));
    }

    #[inline]
    #[doc(hidden)] pub fn is_fresh(&self, nodes_gen: u64, slot_cap: usize, ptr: *const Node) -> bool {
        self.stamp == Some((nodes_gen, slot_cap, ptr))
    }

    #[inline]
    #[doc(hidden)] pub fn forget(&mut self) {
        self.stamp = None;
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.key_layers, 16);
        shrink_vec(&mut self.above_overlays, 16);
        shrink_vec(&mut self.span_y_nodes, 16);
        shrink_vec(&mut self.inputs, 16);
        shrink_vec(&mut self.default_buttons, 16);
        shrink_vec(&mut self.escape_nodes, 16);
        shrink_vec(&mut self.key_up_nodes, 16);
        shrink_vec(&mut self.any_press_nodes, 16);
        shrink_vec(&mut self.modal_nodes, 16);
        shrink_vec(&mut self.portal_roots, 16);
    }

    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        [
            self.key_layers.capacity(),
            self.above_overlays.capacity(),
            self.span_y_nodes.capacity(),
            self.inputs.capacity(),
            self.default_buttons.capacity(),
            self.escape_nodes.capacity(),
            self.key_up_nodes.capacity(),
            self.any_press_nodes.capacity(),
            self.modal_nodes.capacity(),
            self.portal_roots.capacity(),
        ]
        .into_iter()
        .sum::<usize>()
        .saturating_mul(size_of::<usize>())
    }
}

impl TreeState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            has_sticky: false,
            has_dissolve: false,
            has_ride_bottom: false,
            has_raise: false,
            has_paint_order: false,
            has_above: false,
            has_portal: false,
            has_cache: false,
            has_pixel_aspect: false,
            has_drawn_layout: false,
            has_mount: false,
            has_unmount: false,
            has_key_up: false,
            has_any_press: false,
            has_link_hover: false,
            has_text_hover_offset: false,
            has_link_help: false,
            has_icon_help: false,
            has_text_help: false,
            has_pointer_lock: false,
            has_hover_alone: false,
            has_hover_share: false,
            has_hover_change: false,
            has_hover_group: false,
            has_group_motion: false,
            has_hover_scale: false,
            has_group_scale: false,
            has_hover_or_press_visuals: false,
            has_live_pixels: false,
            has_disabled: false,
            has_explicit_cursor: false,
            has_secure_nodes: false,
            built: false,
            has_playground: false,
            has_fade_stops: false,
            has_released_text_layouts: false,
            node_index: NodeIndex::default(),
            path_ids: HashMap::default(),
            built_slot_cap: 0,
            nodes_gen: 0,
            aspect_snap: Vec::new(),
            next_id: 1,
            app_root: 0,
            exit_mask: Default::default(),
            key_index: Default::default(),
            fade_stops: [0.0; 2],
            build_gen: 0,
            hit_geom_gen: 0,
            #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
            drag_hit_gen: 0,
            hit_geom_meta: HitGeomMeta::default(),
            text_fill_gen: 0,
            text_release_gen: 0,
            report_gates: Default::default(),
            lists: Default::default(),
            versioned_shape_nodes: Vec::new(),
            input_indices: InputIndices::default(),
            exit_slots: HashMap::default(),
            root_origins: Vec::new(),
            topo: Vec::new(),
            topo_gen: 0,
            parked_topo_gen: 0,
            alive: Vec::new(),
            exiting_slots: Vec::new(),
            root_slot: None,
            live_count: 0,
            present_count: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            topo_needs_rebuild: false,
            local_overrides: HashMap::default(),
            exiting_boxes: HashMap::default(),
            parked_bits: Vec::new(),
            parked_count: 0,
            implicit_static_count: 0,
            implicit_unpresented_gen: u64::MAX,
            implicit_all_unpresented: false,
            implicit_materialized: false,
            implicit_unpresented_slots: Vec::new(),
            parked_exiting_backup: HashMap::default(),
            pending_scene_unmounts: Vec::new(),
            hidden_boxes: Vec::new(),
            tables: NodeTables::default(),
            pinned_unmounted_paths: Vec::new(),
            retired_paths: Vec::new(),
            parked_paths_exact: true,
            built_compacted: false,
            nodes_gauge: procwatch::Lease::empty(&NODES_GAUGE),
            seen_scratch: std::cell::RefCell::new(HashSet::default()),
            built_prev_ids: SmallBuiltPrevIds::new(),
        }
    }

    /// Compacts per-tree `NodeTables` against live `self.nodes` when `spare_nodes` is empty
    /// and any table crossed its compaction threshold, preventing permanent saturation after
    /// responsive resize drags or dynamic inset/motion churn.
    #[inline]
    #[doc(hidden)] pub fn maybe_compact_tables(&mut self) {
        if self.tables.needs_compact() {
            self.tables.compact_alive(
                &mut self.slots,
                &self.alive,
                &self.parked_bits,
                self.parked_exiting_backup.values_mut().map(|(n, _)| n),
            );
        }
    }

    /// Whether any node in the tree is `El::sticky_top` or `El::sticky_bottom`.
    #[inline]
    #[doc(hidden)] pub fn has_sticky(&self) -> bool {
        self.has_sticky
    }
    #[inline]
    #[doc(hidden)] pub fn has_drawn_layout(&self) -> bool {
        self.has_drawn_layout
    }
    #[inline]
    #[doc(hidden)] pub fn has_versioned_shapes(&self) -> bool {
        !self.versioned_shape_nodes.is_empty()
    }
    #[inline]
    #[doc(hidden)] pub fn is_built(&self) -> bool {
        self.built
    }
    /// Marks this tree as hosting a live playground so [`Self::app_root`] tracks the story root.
    #[inline]
    #[doc(hidden)] pub fn attach_playground(&mut self) {
        self.has_playground = true
    }

    /// The node the app's view returned: the first, or with the playground attached, the one
    /// above its bar or on its stage. Root handlers (window focus, paste, file drops) are there.
    #[inline]
    #[doc(hidden)] pub fn app_root(&self) -> usize {
        if self.has_playground {
            self.app_root
        } else {
            self.view_root()
        }
    }

    /// The node the view returned: the first, or the first inside the frame that holds the
    /// Windows caption buttons over it (`titlebar::frame`).
    #[inline]
    fn view_root(&self) -> usize {
        let Some(root) = self.root_slot else { return 0 };
        if self.slots[root].key.as_deref() == Some(crate::titlebar::FRAME_KEY) {
            if self.topo_is_synced() {
                self.first_present_child(root).unwrap_or(root)
            } else {
                self.iter_present_slot_nodes()
                    .find_map(|(s, n)| (n.parent() == Some(root)).then_some(s))
                    .unwrap_or(root)
            }
        } else {
            root
        }
    }

    #[doc(hidden)] pub fn find_app_root(&mut self) {
        let view_root = self.view_root();
        if !self.has_playground {
            self.app_root = view_root;
            return;
        }
        // A scrolling stage holds the root in a margin.
        let margin = |k: Option<&str>| k == Some("playground-margin");
        let wraps =
            |k: &str| k == "playground-closed" || margin(Some(k)) || crate::runtime::tooling_hooks::is_playground_stage(k);
        let app_root = self
            .walk_present_nodes()
            .find_map(|(i, n)| {
                (!margin(n.key.as_deref())
                    && n.parent()
                        .and_then(|p| self.get_node(p))
                        .and_then(|pn| pn.key.as_deref())
                        .is_some_and(wraps))
                .then_some(i)
            })
            .unwrap_or(view_root);
        self.app_root = app_root;
    }

    /// The kept key index, when `nodes` are the current nodes as of `commit`.
    #[inline]
    #[doc(hidden)] pub fn key_index_for(
        &self,
        nodes: &[Node],
        commit: u64,
    ) -> Option<&key_index::KeyIndex> {
        self.key_index.get(nodes, commit)
    }

    /// Prepares the key index for this tree's live slots as of `commit` when `lookups` warrants it.
    #[inline]
    #[doc(hidden)] pub fn prepare_key_index(&mut self, commit: u64, lookups: usize) {
        let topo_synced = self.topo_is_synced();
        self.key_index.prepare_slots(
            &self.slots,
            &self.alive,
            &self.topo,
            topo_synced,
            self.root_slot,
            &self.exiting_slots,
            self.live_count,
            commit,
            lookups,
        );
    }

    /// Records a `slot` id transition against the last-built snapshot, logging the prior
    /// delta entry in `undo` when present so [`Self::rollback_undo`] restores it exactly.
    #[inline]
    pub(crate) fn record_built_id_change(
        &mut self,
        slot: NodeSlot,
        old_id: NodeId,
        new_id: NodeId,
        undo: Option<&mut CommitUndo>,
    ) {
        if self.built_compacted || slot >= self.built_slot_cap || old_id == new_id {
            return;
        }
        if let Some(prior) = self.built_prev_ids.record_change(slot, old_id, new_id)
            && let Some(u) = undo
        {
            u.record_built_prev_id(slot, prior);
        }
    }

    /// Resets last-built slot tracking while retaining `built_prev_ids`'s overflow capacity.
    #[inline]
    pub(crate) fn clear_built_state(&mut self) {
        self.built_slot_cap = 0;
        self.built_compacted = false;
        self.built_prev_ids.clear();
    }

    /// Resets last-built slot tracking and frees `built_prev_ids`'s overflow storage.
    #[inline]
    pub(crate) fn release_built_state(&mut self) {
        self.built_slot_cap = 0;
        self.built_compacted = false;
        self.built_prev_ids.drop_storage();
    }

    /// Shrinks excess overflow capacity in `built_prev_ids` during idle rest.
    #[inline]
    pub(crate) fn rest_built_prev_ids(&mut self) {
        self.built_prev_ids.rest();
    }

    /// `self.slots` changed without a commit: kept per-node answers no longer hold.
    #[inline]
    #[doc(hidden)] pub fn nodes_replaced(&mut self) {
        self.nodes_changed();
        self.key_index.forget();
        self.exit_mask.forget();
        self.lists.forget();
        self.input_indices.forget();
    }

    /// Per-commit input routing index tables, when they match the current `slots` buffer and
    /// `nodes_gen`.
    #[inline]
    #[doc(hidden)] pub fn fresh_input_indices(&self) -> Option<&InputIndices> {
        self.input_indices
            .is_fresh(self.nodes_gen, self.slots.len(), self.slots.as_ptr())
            .then_some(&self.input_indices)
    }

    #[inline]
    #[doc(hidden)] pub fn index_of_id(&self, id: NodeId) -> Option<usize> {
        self.node_index.get(&id)
    }
    #[inline]
    #[doc(hidden)] pub fn node_by_id(&self, id: NodeId) -> Option<&Node> {
        self.get_node(self.node_index.get(&id)?)
    }
    #[inline]
    #[doc(hidden)] pub fn id_of_path(&self, path: &str) -> Option<NodeId> {
        self.path_ids.get(path).copied()
    }

    /// Current node index for `path`, verified against `self.nodes` so stale ids return `None`.
    #[inline]
    #[doc(hidden)] pub fn index_of_path(&self, path: &str) -> Option<usize> {
        self.path_ids
            .get(path)
            .and_then(|id| self.node_index.get(id))
            .filter(|&i| self.get_node(i).is_some_and(|n| n.path == path))
    }

    /// Pre-collected relocated [`El::portal`](crate::El::portal) root indices when fresh.
    #[inline]
    #[doc(hidden)] pub fn portal_roots(&self) -> Option<&[usize]> {
        self.fresh_input_indices()
            .map(|idx| idx.portal_roots.as_slice())
    }

    /// Whether node `i` is `ancestor` or a descendant of `ancestor`.
    #[inline]
    #[doc(hidden)] pub fn is_descendant(&self, i: usize, ancestor: usize) -> bool {
        self.is_alive(i)
            && std::iter::successors(Some(i), |&p| self.parent_of(p)).any(|p| p == ancestor)
    }

    /// Whether node `i` or an ancestor has a key `is` takes.
    #[inline]
    #[doc(hidden)] pub fn under(&self, i: usize, is: impl Fn(&str) -> bool) -> bool {
        self.is_alive(i)
            && std::iter::successors(Some(i), |&j| self.parent_of(j))
                .any(|j| self.get_node(j).and_then(|n| n.key.as_deref()).is_some_and(&is))
    }

    /// The path of the element keyed `key`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn key_path(&self, key: &str) -> Option<String> {
        self.walk_nodes()
            .find(|(_, n)| n.key.as_deref() == Some(key))
            .map(|(_, n)| n.path.to_string())
    }

    #[inline]
    #[doc(hidden)] pub fn selects_index(&self, selector: &str) -> Option<usize> {
        self.walk_nodes()
            .find_map(|(i, n)| crate::flight::selects(selector, &n.path, n.key.as_deref()).then_some(i))
    }

    /// Drops entries for pruned exiting nodes and forwards any entry whose anchor was pruned
    /// to that anchor's own recorded slot, preserving sibling order across staggered exits.
    #[doc(hidden)] pub fn prune_exit_slots(&mut self) {
        if self.exit_slots.is_empty() {
            return;
        }
        let old = std::mem::take(&mut self.exit_slots);
        let limit = old.len();
        for (&id, &first) in &old {
            let Some(ei) = self.node_index.get(&id) else {
                continue;
            };
            let mut target = first;
            let mut steps = 0usize;
            while !self.node_index.contains_key(&target) {
                let Some(&next) = old.get(&target) else { break };
                steps += 1;
                if next == id || steps > limit {
                    target = id;
                    break;
                }
                target = next;
            }
            if target != id
                && let Some(ti) = self.node_index.get(&target)
                && self.is_alive(ti)
                && self.is_alive(ei)
                && self.slots[ti].parent() == self.slots[ei].parent()
            {
                self.exit_slots.insert(id, target);
            }
        }
    }

    /// Index of the last node inside `root`'s contiguous pre-order subtree (`root` if leaf).
    /// Only exact when storage is dense pre-order; callers in sparse mode should walk `SlotTopo`.
    #[inline]
    #[doc(hidden)] pub fn subtree_end(&self, root: usize) -> usize {
        let (n, mut j) = (self.slots.len(), root.saturating_add(1));
        if !self.is_alive(root) {
            return root;
        }
        if j < n && self.fresh_input_indices().is_some_and(|idx| idx.preorder) && self.live_count == n {
            while j < n && self.slots[j].parent().is_some_and(|p| p >= root) { j += 1; }
            return j - 1;
        }
        (j..n).take_while(|&k| self.is_alive(k) && self.is_descendant(k, root)).last().unwrap_or(root)
    }

    /// Direct child of `parent` whose path equals `path`.
    #[inline]
    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn direct_child_by_path(
        &self,
        parent: usize,
        _end: usize,
        path: &str,
    ) -> Option<usize> {
        if self.topo_is_synced() {
            self.children(parent).find(|&j| self.is_alive(j) && self.slots[j].path == path)
        } else {
            self.iter_slot_nodes()
                .find_map(|(j, n)| (n.parent() == Some(parent) && n.path == path).then_some(j))
        }
    }
}
/// Displayed byte threshold enabling automatic viewport-bounded fill and eviction on clipped inputs.
#[doc(hidden)] pub const AUTO_VIEWPORT_FILL_MIN_BYTES: usize = 64 * 1024;
/// Extra viewport heights retained around the painted clip during continuous background eviction.
#[doc(hidden)]
pub const EVICT_VIEWPORTS: f32 = 4.0;

#[inline]
#[doc(hidden)] pub fn effective_reach(is_input: bool, viewport_bounded: bool, rows: (f32, f32), reach: Option<f32>) -> f32 {
    if is_input && reach.is_none() && !viewport_bounded {
        f32::INFINITY
    } else {
        (rows.1 - rows.0).max(0.0) * reach.unwrap_or(1.0) + 1.0
    }
}

/// Whether `p` has any unshaped paragraph overlapping the inclusive vertical band `[top, bottom]`.
#[inline]
#[doc(hidden)] pub fn has_waiting_in_rows(p: &crate::text::ParagraphLayout, top: f32, bottom: f32) -> bool {
    p.has_waiting_in_rows(top, bottom)
}

#[inline]
#[doc(hidden)] pub fn has_waiting_in_reach(
    p: &crate::text::ParagraphLayout,
    rows: (f32, f32),
    eff_reach: f32,
) -> bool {
    if !p.waiting() {
        return false;
    }
    if eff_reach.is_infinite() {
        return true;
    }
    has_waiting_in_rows(p, rows.0 - eff_reach, rows.1 + eff_reach)
}

#[inline]
fn has_finite_vertical_clip(rows: (f32, f32)) -> bool {
    rows.0.is_finite() && rows.1.is_finite() && rows.1 > rows.0 && (rows.1 - rows.0) < NO_CLIP[3] * 0.5
}

#[inline]
#[doc(hidden)]
pub fn is_viewport_bounded_policy(n: &Node) -> bool {
    let Some(inp) = n.input.as_deref() else { return false };
    if inp.single_line || inp.edit.is_secure() { return false; }
    match inp.viewport_text_fill {
        Some(v) => v,
        None => n.text().is_some_and(|spec| spec.display_str(Some(inp)).len() >= AUTO_VIEWPORT_FILL_MIN_BYTES),
    }
}

#[inline]
#[doc(hidden)]
pub fn is_viewport_bounded_input(n: &Node, rows: (f32, f32)) -> bool {
    has_finite_vertical_clip(rows) && is_viewport_bounded_policy(n)
}

#[inline]
#[doc(hidden)]
pub fn keep_rows_for(rows: (f32, f32), viewports: f32) -> (f32, f32) {
    let margin = (rows.1 - rows.0).max(0.0) * viewports + 1.0;
    (rows.0 - margin, rows.1 + margin)
}

#[doc(hidden)]
pub fn collect_pinned_bytes(spec: &crate::el::TextSpec, inp: &crate::el::InputSpec, content: &str) -> Vec<(usize, usize)> {
    let len = content.len();
    let edit = &inp.edit;
    let mlen = edit.text.len();
    let dmap = edit.display_map_cow();
    let mut out = Vec::with_capacity(4);
    if let Some((pre, _)) = edit.preedit() {
        let ps = edit.display_preedit_start().min(len);
        out.push((ps, (ps + pre.len()).min(len)));
        let c = crate::runtime::caret_index(edit, content).min(len);
        out.push((c, c));
    }
    let mut push_model = |a: usize, b: usize| {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let da = dmap.model_to_display(lo.min(mlen)).min(len);
        let db = dmap.model_to_display_end(hi.min(mlen)).min(len);
        out.push((da.min(db), da.max(db)));
    };
    push_model(edit.anchor, edit.focus);
    if edit.has_extra_carets() {
        for (sa, sf, _) in edit.secondary_carets() {
            push_model(sa, sf);
        }
    }
    if let Some(rare) = spec.cold.get().and_then(|c| c.rare.get()) {
        for h in &rare.highlights {
            if h.is_caret() {
                let at = (h.start as usize).min(len);
                out.push((at, at));
            } else {
                let (s, e) = ((h.start as usize).min(len), (h.end as usize).min(len));
                out.push((s.min(e), s.max(e)));
            }
        }
    }
    out
}

#[doc(hidden)]
pub fn node_evict_due(n: &Node, p: &std::rc::Rc<crate::text::ParagraphLayout>, rows: (f32, f32), viewports: f32) -> bool {
    let keep_rows = keep_rows_for(rows, viewports);
    if keep_rows.0 <= 0.0 && keep_rows.1 >= TextFlow::Paragraphs(p).height() {
        return false;
    }
    let (Some(spec), Some(inp)) = (n.text(), n.input.as_deref()) else { return false };
    let content = spec.display_str(Some(inp));
    let pinned = collect_pinned_bytes(spec, inp, content);
    crate::text::ParagraphLayout::has_evictable_offscreen(p, keep_rows, &pinned)
}

impl TreeState {
    /// Whether any painted text still has unshaped paragraphs needing a background fill frame:
    /// every waiting paragraph for an input field, or those within a viewport's height of the
    /// painted clip for a read-only `by_line` block (whose off-screen lines stay compact runs).
    #[doc(hidden)] pub fn text_fill_due(&self, text_rows: &HashMap<NodeId, (f32, f32)>) -> bool {
        text_rows.iter().any(|(&id, &rows)| {
            let Some(n) = self.node_by_id(id) else { return false };
            let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout() else { return false };
            let vp = is_viewport_bounded_input(n, rows);
            has_waiting_in_reach(p, rows, effective_reach(n.input.is_some(), vp, rows, None))
                || (vp && node_evict_due(n, p, rows, EVICT_VIEWPORTS))
        })
    }
}
