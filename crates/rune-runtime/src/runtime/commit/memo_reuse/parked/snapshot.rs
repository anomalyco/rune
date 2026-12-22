//! Staging eligible unmounted flattened memo/list/sibling subtrees into `Arc<ParkedHeader>`
//! in place in `TreeState::slots` before unvisited slots are removed and retired.

#![forbid(unsafe_code)]

mod cold;

use crate::el::virtual_list::VirtualList;

use super::check::{
    attach_taffy_children, collect_old_present_preorder, is_descendant_path, scope_eq,
    under_mounted_virtual_list, validate_flat_slots, virtual_has_offscreen_focus_or_pin,
};
use super::*;

#[inline]
pub(super) fn should_clear_parked_cache(node: &Node) -> bool {
    !attach_taffy_children(node)
        || node.text_spec().is_some_and(super::super::super::inline::has_auto_line_widgets)
}

#[inline]
fn effective_parked_epoch(n: &Node) -> u32 {
    if n.has_text() && super::text_layout_invalidates_epoch(n) {
        0
    } else {
        n.epoch
    }
}

#[inline]
fn hash_parked_node(
    h: &mut rune_core::fx::FxHasher,
    n: &Node,
    rel_parent: Option<u32>,
    effective_epoch: u32,
) {
    use std::hash::Hasher as _;
    h.write_u64(n.id.0);
    h.write_u32(rel_parent.unwrap_or(u32::MAX));
    h.write_u32(effective_epoch);
    h.write_usize(n.path.len());
    h.write(n.path.as_bytes());
}

#[cold] #[inline(never)]
fn release_park_staging(
    staging: &mut Vec<ParkedFlatSubtree>,
    taffy: &mut LayoutEngine,
    tree: &mut types::TreeState,
    slot_buf: &mut Vec<SlotId>,
) {
    for entry in staging.drain(..) {
        super::release_staged_entry(&entry, taffy, tree, slot_buf);
    }
}

#[inline]
const fn key_rank(key: ParkedKey) -> u8 {
    match key {
        ParkedKey::Memo(_) => 0,
        ParkedKey::List(_) => 1,
        ParkedKey::Sibling(_) => 2,
    }
}

#[derive(Clone, Copy)]
enum CandidateFlat<'a> {
    Memo(&'a FlattenedMemo),
    Sibling(&'a FlattenedSiblingSpan),
}

impl<'a> CandidateFlat<'a> {
    #[inline]
    fn roots(self) -> &'a [types::NodeSlot] {
        match self {
            Self::Memo(f) => std::slice::from_ref(&f.root_slot),
            Self::Sibling(s) => s.roots.as_slice(),
        }
    }
    #[inline]
    fn root_ids(self) -> &'a [u64] {
        match self {
            Self::Memo(f) => std::slice::from_ref(&f.root_id.0),
            Self::Sibling(s) => s.root_ids.as_slice(),
        }
    }
    #[inline]
    fn root_id(self) -> NodeId {
        match self {
            Self::Memo(f) => f.root_id,
            Self::Sibling(s) => NodeId(s.root_ids[0]),
        }
    }
    #[inline]
    fn node_count(self) -> usize {
        match self { Self::Memo(f) => f.node_count, Self::Sibling(s) => s.node_count }
    }
    #[inline]
    fn inherited(self) -> InheritedFlatten {
        match self { Self::Memo(f) => f.inherited, Self::Sibling(s) => s.inherited }
    }
    #[inline]
    fn hover_within(self) -> Option<(Anim, Anim)> {
        match self { Self::Memo(f) => f.hover_within, Self::Sibling(s) => s.hover_within }
    }
}

#[cold] #[inline(never)]
fn live_header_virtuals_match(
    core: &ParkedHeader, slots: &[types::NodeSlot], old: &types::OldTreeView<'_>,
    taffy: &LayoutEngine, virtuals: &HashMap<String, VirtualList>,
) -> bool {
    let has_nested = core.virtuals.iter().any(|vm| vm.nested.is_some());
    let mut vlist_slots: Vec<types::NodeSlot> =
        if has_nested { Vec::with_capacity(core.virtuals.len()) } else { Vec::new() };
    let mut scan_k = 0usize;
    for (vi, vm) in core.virtuals.iter().enumerate() {
        let Some(v) = virtuals.get(vm.path.as_ref()) else { return false; };
        if !v.indexed
            || v.mounted.as_ref() != Some(&vm.mounted)
            || !v.mounted_indices().map(|i| v.keys[i].as_str()).eq(vm.mounted_keys.iter().map(AsRef::as_ref))
            || v.measured_env() != Some(vm.measured_env)
            || v.has_unhydrated_prefix()
            || vm.deferred_row_range != v.has_deferred_overscan_fill().then(|| v.mounted_row_range())
            || v.reveal_selected.is_some()
            || v.scroll_path.as_str() != vm.scroll_path.as_ref()
            || v.top.to_bits() != vm.top.to_bits()
            || v.horizontal != vm.horizontal
            || v.grid_cols != vm.grid_cols
            || !scope_eq(&v.selection.scope, &vm.selection_scope)
            || virtual_has_offscreen_focus_or_pin(v)
            || !vm.row_reads.hold()
            || !v.row_reads.hold()
            || vm.deps_gen != cold::virtual_deps_gen(v)
        {
            return false;
        }
        if has_nested {
            let Some(rel) = slots[scan_k..]
                .iter()
                .position(|&s| old.old_node(s).is_some_and(Node::virtual_list))
            else { return false; };
            let k = scan_k + rel;
            scan_k = k + 1;
            let list_slot = slots[k];
            if old.old_node(list_slot).is_none_or(|n| n.path.as_str() != vm.path.as_ref()) {
                return false;
            }
            if let Some(nm) = vm.nested.as_deref() {
                let Some(outer_idx) = core.virtuals[..vi]
                    .iter()
                    .position(|o| is_descendant_path(vm.path.as_ref(), o.path.as_ref()))
                else { return false; };
                let outer = &core.virtuals[outer_idx];
                let nested_ctx = cold::NestedMetaCtx {
                    old: *old, taffy, virtuals,
                    outer_scroll_path: outer.scroll_path.as_ref(), outer_horizontal: outer.horizontal,
                };
                let Some(live_nm) =
                    cold::capture_nested_meta(list_slot, vlist_slots[outer_idx], v, &nested_ctx)
                else { return false; };
                if !nm.matches(&live_nm) { return false; }
            }
            vlist_slots.push(list_slot);
        }
    }
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn live_header_matches(
    core: &ParkedHeader, key: ParkedKey, flat: CandidateFlat<'_>, slots: &[types::NodeSlot],
    old: &types::OldTreeView<'_>, taffy: &LayoutEngine,
    virtuals: &HashMap<String, VirtualList>, outgoing_epoch: u64,
) -> bool {
    use std::hash::Hasher as _;

    let (roots, root_ids) = (flat.roots(), flat.root_ids());
    let is_sibling = matches!(key, ParkedKey::Sibling(_));
    if roots.is_empty()
        || roots.len() != root_ids.len()
        || roots.len() != core.root_count as usize
        || (!is_sibling && roots.len() != 1)
        || core.root_id != flat.root_id()
        || core.node_count as usize != flat.node_count()
        || slots.len() != core.node_count as usize
        || slots[0] != roots[0]
        || core.inherited != flat.inherited()
        || core.hover_within != flat.hover_within()
        || core.text_epoch != outgoing_epoch
        || core.scale_bits != flat.inherited().scale_bits
    {
        return false;
    }
    let Some(old_parent) = old.old_parent_of(roots[0]) else { return false; };
    let mut parent_stack = rune_core::SmallVec::<(types::NodeSlot, u32), 32>::new();
    let mut hasher = rune_core::fx::FxHasher::default();
    let mut root_seen = 0usize;
    for (k, &s) in slots.iter().enumerate() {
        let Some(n) = old.old_node(s) else { return false; };
        let sid = SlotId(s as u32);
        if n.taffy != sid
            || n.is_secure()
            || n.in_secure()
            || (n.has_text() && n.text_epoch() != outgoing_epoch)
            || taffy.is_slot_mounted(sid)
            || !taffy.can_reuse(n.id.0, sid)
        {
            return false;
        }
        let np = n.parent();
        let rel_parent = if np == Some(old_parent) {
            if (k > 0 && !is_sibling)
                || roots.get(root_seen).copied() != Some(s)
                || root_ids.get(root_seen).copied() != Some(n.id.0)
            {
                return false;
            }
            parent_stack.clear();
            root_seen += 1;
            None
        } else {
            while let Some(&(ps, _)) = parent_stack.last() {
                if Some(ps) == np {
                    break;
                }
                parent_stack.pop();
            }
            let Some(&(_, pk)) = parent_stack.last() else {
                return false;
            };
            Some(pk)
        };
        parent_stack.push((s, k as u32));
        hash_parked_node(&mut hasher, n, rel_parent, n.epoch);
        if core.has_pixel_aspect
            && !n.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                n.vis.pixels.as_ref().is_some_and(|p| super::super::super::flatten::pixel_ratio(p) == r)
            })
        {
            return false;
        }
    }
    root_seen == roots.len()
        && hasher.finish() == core.structure_hash
        && (core.virtuals.is_empty() || live_header_virtuals_match(core, slots, old, taffy, virtuals))
}

#[derive(Clone, Copy)]
pub(super) struct SpanEntry {
    pub(super) first_root: types::NodeSlot,
    pub(super) node_count: usize,
    pub(super) target: FlatTarget,
    pub(super) inherited: InheritedFlatten,
    pub(super) hover_within: Option<(Anim, Anim)>,
}

#[derive(Default)]
pub(super) struct ParkStageBufs {
    pub(super) pending_keys: HashSet<ParkedKey>,
    pub(super) candidates: Vec<(ParkedKey, types::NodeSlot, usize)>,
    pub(super) all_spans: Vec<SpanEntry>,
    pub(super) spans_by_root: Vec<(types::NodeSlot, u32)>,
    pub(super) slot_buf: Vec<types::NodeSlot>,
    pub(super) slot_ids_buf: Vec<SlotId>,
    pub(super) to_park_roots: Vec<types::NodeSlot>,
    pub(super) to_park_slots: Vec<types::NodeSlot>,
    pub(super) walk_stack: Vec<types::NodeSlot>,
    pub(super) slot_to_k: HashMap<types::NodeSlot, u32>,
    pub(super) covered_slots: HashSet<types::NodeSlot>,
    pub(super) wanted_ids: HashSet<u64>,
    pub(super) memo_owned: HashSet<usize>,
    pub(super) local_seen: HashSet<usize>,
    pub(super) probe_seen: HashSet<usize>,
}

impl ParkStageBufs {
    #[inline]
    fn is_all_empty(&self) -> bool {
        self.pending_keys.is_empty() && self.candidates.is_empty() && self.all_spans.is_empty()
            && self.spans_by_root.is_empty() && self.slot_buf.is_empty()
            && self.slot_ids_buf.is_empty() && self.to_park_roots.is_empty()
            && self.to_park_slots.is_empty()
            && self.walk_stack.is_empty() && self.slot_to_k.is_empty()
            && self.covered_slots.is_empty() && self.wanted_ids.is_empty()
            && self.memo_owned.is_empty() && self.local_seen.is_empty() && self.probe_seen.is_empty()
    }

    #[inline]
    fn clear_non_empty(&mut self) {
        if !self.is_all_empty() { self.clear_non_empty_cold(); }
    }

    #[cold] #[inline(never)]
    fn clear_non_empty_cold(&mut self) {
        if !self.pending_keys.is_empty() { self.pending_keys.clear(); }
        self.candidates.clear();
        self.all_spans.clear();
        self.spans_by_root.clear();
        self.slot_buf.clear();
        self.slot_ids_buf.clear();
        self.to_park_roots.clear();
        self.to_park_slots.clear();
        self.walk_stack.clear();
        if !self.slot_to_k.is_empty() { self.slot_to_k.clear(); }
        if !self.covered_slots.is_empty() { self.covered_slots.clear(); }
        if !self.wanted_ids.is_empty() { self.wanted_ids.clear(); }
        if !self.memo_owned.is_empty() { self.memo_owned.clear(); }
        if !self.local_seen.is_empty() { self.local_seen.clear(); }
        if !self.probe_seen.is_empty() { self.probe_seen.clear(); }
    }

    #[inline]
    fn capacity_bytes(&self) -> usize {
        use super::super::cache::{map_cap_bytes, set_cap_bytes, vec_cap_bytes};
        set_cap_bytes(&self.pending_keys)
            .saturating_add(vec_cap_bytes(&self.candidates))
            .saturating_add(vec_cap_bytes(&self.all_spans))
            .saturating_add(vec_cap_bytes(&self.spans_by_root))
            .saturating_add(vec_cap_bytes(&self.slot_buf))
            .saturating_add(vec_cap_bytes(&self.slot_ids_buf))
            .saturating_add(vec_cap_bytes(&self.to_park_roots))
            .saturating_add(vec_cap_bytes(&self.to_park_slots))
            .saturating_add(vec_cap_bytes(&self.walk_stack))
            .saturating_add(map_cap_bytes(&self.slot_to_k))
            .saturating_add(set_cap_bytes(&self.covered_slots))
            .saturating_add(set_cap_bytes(&self.wanted_ids))
            .saturating_add(set_cap_bytes(&self.memo_owned))
            .saturating_add(set_cap_bytes(&self.local_seen))
            .saturating_add(set_cap_bytes(&self.probe_seen))
    }

    #[cold] #[inline(never)]
    fn shrink_sparse(&mut self) {
        #[cold] #[inline(never)]
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            if v.capacity() > floor { v.shrink_to(floor); }
        }
        #[cold] #[inline(never)]
        fn shrink_set<T: Eq + std::hash::Hash>(s: &mut HashSet<T>, floor: usize) {
            if !s.is_empty() { s.clear(); }
            if s.capacity() > crate::runtime::hash_usable_cap(floor) { s.shrink_to(floor); }
        }
        #[cold] #[inline(never)]
        fn shrink_map<K: Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, floor: usize) {
            if !m.is_empty() { m.clear(); }
            if m.capacity() > crate::runtime::hash_usable_cap(floor) { m.shrink_to(floor); }
        }
        shrink_set(&mut self.pending_keys, 32);
        shrink_vec(&mut self.candidates, 32);
        shrink_vec(&mut self.all_spans, 64);
        shrink_vec(&mut self.spans_by_root, 64);
        shrink_vec(&mut self.slot_buf, 64);
        shrink_vec(&mut self.slot_ids_buf, 64);
        shrink_vec(&mut self.to_park_roots, 16);
        shrink_vec(&mut self.to_park_slots, 64);
        shrink_vec(&mut self.walk_stack, 32);
        shrink_map(&mut self.slot_to_k, 64);
        shrink_set(&mut self.covered_slots, 64);
        shrink_set(&mut self.wanted_ids, 32);
        shrink_set(&mut self.memo_owned, 64);
        shrink_set(&mut self.local_seen, 64);
        shrink_set(&mut self.probe_seen, 16);
    }
}

/// Reusable scratch buffers owned by [`MemoReuseCache`] for [`stage_unmounted_for_park`].
///
/// Cleared on every return via `ClearBufsOnDrop` while retaining backing capacity across tab
/// switches; `MemoReuseCache::trim_unused` shrinks sparse tables back to small floors and
/// `MemoReuseCache::{clear_parked, clear}` drops them completely.
#[derive(Default)]
#[doc(hidden)] pub struct ParkStageScratch {
    old_tree: types::OldTreeScratch,
    bufs: ParkStageBufs,
}

impl ParkStageScratch {
    #[inline]
    #[doc(hidden)] pub fn capacity_bytes(&self) -> usize {
        self.old_tree.heap_bytes().saturating_add(self.bufs.capacity_bytes())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.bufs.is_all_empty() }

    #[cold] #[inline(never)]
    pub(crate) fn shrink_sparse(&mut self) {
        self.old_tree.trim();
        self.bufs.shrink_sparse();
    }
}

struct ClearBufsOnDrop<'a>(&'a mut ParkStageBufs);
impl Drop for ClearBufsOnDrop<'_> {
    #[inline]
    fn drop(&mut self) { self.0.clear_non_empty(); }
}

struct ResetOldTreeOnDrop<'a> {
    scratch: &'a mut types::OldTreeScratch,
    undo: &'a types::CommitUndo,
}
impl Drop for ResetOldTreeOnDrop<'_> {
    #[inline]
    fn drop(&mut self) { self.scratch.reset(self.undo); }
}

#[cold] #[inline(never)]
fn fill_pending(pending: &[PendingFlat], set: &mut HashSet<ParkedKey>) {
    if set.is_empty() {
        for p in pending { set.insert(ParkedKey::from_flat_target(p.target)); }
    }
}

#[cold] #[inline(never)]
fn retain_retry_staging(
    park_staging: &mut Vec<ParkedFlatSubtree>, pending: &[PendingFlat],
    pending_keys: &mut HashSet<ParkedKey>, taffy: &mut LayoutEngine,
    tree: &mut types::TreeState, slot_buf: &mut Vec<SlotId>,
) {
    fill_pending(pending, pending_keys);
    let pending_keys = &*pending_keys;
    park_staging.retain(|entry| {
        let keep = !pending_keys.contains(&entry.core.key)
            && !taffy.is_used_this_commit(entry.core.root_id.0)
            && entry.all_slots_staged_in(taffy, tree, slot_buf);
        if !keep {
            super::release_staged_entry(entry, taffy, tree, slot_buf);
        }
        keep
    });
}

#[cfg(feature = "text-full")]
#[cold] #[inline(never)]
fn promote_slots_layouts(
    text: &mut crate::text::TextSystem, old: &types::OldTreeView<'_>, slots: &[types::NodeSlot],
) {
    for &s in slots {
        if let Some(n) = old.old_node(s) && n.has_text() && let Some(laid) = n.text_layout() {
            text.promote_layout(laid);
        }
    }
}

#[cfg(not(feature = "text-full"))]
#[inline]
fn promote_slots_layouts(
    _text: &mut crate::text::TextSystem, _old: &types::OldTreeView<'_>, _slots: &[types::NodeSlot],
) {}

struct StageEnv<'a> {
    flattened: &'a HashMap<u64, FlattenedMemo>,
    flattened_lists: &'a HashMap<u64, FlattenedMemo>,
    flattened_siblings: &'a HashMap<SiblingSpanKey, FlattenedSiblingSpan>,
    parked: &'a ParkedSubtrees,
    memo: &'a crate::memo::MemoCache,
    old: types::OldTreeView<'a>,
    tree: &'a types::TreeState,
    pending: &'a [PendingFlat],
    virtuals: &'a HashMap<String, VirtualList>,
    outgoing_epoch: u64,
}

#[cold] #[inline(never)]
fn stage_candidates(
    env: &StageEnv<'_>, park_staging: &mut Vec<ParkedFlatSubtree>, bufs: &mut ParkStageBufs,
    taffy: &mut LayoutEngine, text: &mut crate::text::TextSystem,
) {
    fill_pending(env.pending, &mut bufs.pending_keys);
    let pending_keys = &bufs.pending_keys;
    bufs.candidates.retain(|&(key, _, _)| {
        !pending_keys.contains(&key) && !park_staging.iter().any(|e| e.core.key == key)
    });
    if bufs.candidates.is_empty() { return; }

    let total_spans =
        env.flattened.len() + env.flattened_lists.len() + env.flattened_siblings.len();
    bufs.all_spans.reserve(total_spans);
    bufs.spans_by_root.reserve(total_spans);
    let mut push_span = |first_root, node_count, target, inherited, hover_within| {
        if node_count > 0 {
            let idx = bufs.all_spans.len() as u32;
            bufs.all_spans.push(SpanEntry { first_root, node_count, target, inherited, hover_within });
            bufs.spans_by_root.push((first_root, idx));
        }
    };
    for (&id, nf) in env.flattened {
        push_span(nf.root_slot, nf.node_count, FlatTarget::Memo(id), nf.inherited, nf.hover_within);
    }
    for (&id, nf) in env.flattened_lists {
        push_span(nf.root_slot, nf.node_count, FlatTarget::List(id), nf.inherited, nf.hover_within);
    }
    for (&k, span) in env.flattened_siblings {
        if let Some(&first_root) = span.roots.first() {
            push_span(first_root, span.node_count, FlatTarget::Sibling(k), span.inherited, span.hover_within);
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut bufs.spans_by_root, |a, b| a.0 < b.0);
    // Process larger subtrees first so enclosing memos stage before any nested memo inside them;
    // `covered_slots` skips inner candidates already claimed by an outer entry.
    rune_core::sort::small_sort_unstable_by(&mut bufs.candidates, |a, b| {
        (b.2, a.1, key_rank(a.0)) < (a.2, b.1, key_rank(b.0))
    });

    for entry in park_staging.iter() {
        if entry.collect_slots(env.tree, &mut bufs.slot_ids_buf) {
            bufs.covered_slots.extend(bufs.slot_ids_buf.iter().map(|s| s.0 as types::NodeSlot));
        }
    }

    let build_ctx = cold::BuildCtx {
        old: env.old, virtuals: env.virtuals, outgoing_epoch: env.outgoing_epoch,
    };
    let max_bytes = env.parked.byte_budget();
    let mut staged_nodes: usize = park_staging.iter().map(|e| e.core.node_count as usize).sum();
    let mut staged_bytes: usize = park_staging
        .iter()
        .map(|e| e.core.estimated_bytes)
        .sum();
    let mut memo_seeded = false;

    for ci in 0..bufs.candidates.len() {
        let (key, first_root, len) = bufs.candidates[ci];
        if park_staging.len() >= MAX_PARKED_SUBTREES
            || staged_nodes.saturating_add(len) > MAX_PARKED_NODES
            || staged_bytes >= max_bytes
        {
            break;
        }
        if bufs.covered_slots.contains(&first_root)
            || (matches!(key, ParkedKey::Memo(_))
                && under_mounted_virtual_list(&env.old, first_root, taffy))
        {
            continue;
        }
        let Some(flat) = (match key {
            ParkedKey::Memo(id) => env.flattened.get(&id).map(CandidateFlat::Memo),
            ParkedKey::List(id) => env.flattened_lists.get(&id).map(CandidateFlat::Memo),
            ParkedKey::Sibling(k) => env.flattened_siblings.get(&k).map(CandidateFlat::Sibling),
        }) else { continue; };
        let roots = flat.roots();
        if roots.is_empty()
            || roots.iter().any(|r| bufs.covered_slots.contains(r))
            || !collect_old_present_preorder(&env.old, roots, len, &mut bufs.walk_stack, &mut bufs.slot_buf)
            || bufs.slot_buf.len() != len
        {
            continue;
        }

        let mut had_live_header = false;
        if let Some(core) = env.parked.live_header(key) {
            had_live_header = true;
            if core.estimated_bytes <= max_bytes.saturating_sub(staged_bytes)
                && live_header_matches(core, key, flat, &bufs.slot_buf, &env.old, taffy, env.virtuals, env.outgoing_epoch)
            {
                #[cfg(any(test, feature = "test-helpers"))]
                env.parked.core_reuses.set(env.parked.core_reuses.get() + 1);
                bufs.slot_ids_buf.clear();
                bufs.slot_ids_buf.extend(bufs.slot_buf.iter().map(|&s| SlotId(s as u32)));
                let single_root = roots.len() == 1;
                let slot_buf_slice = bufs.slot_buf.as_slice();
                taffy.stage_park_slots(
                    &bufs.slot_ids_buf,
                    |k| if single_root { k == 0 } else { roots.contains(&slot_buf_slice[k]) },
                    |k| should_clear_parked_cache(env.old.old_node(slot_buf_slice[k]).expect("validated slot")),
                );
                promote_slots_layouts(text, &env.old, &bufs.slot_buf);
                bufs.to_park_roots.extend_from_slice(roots);
                bufs.to_park_slots.extend_from_slice(&bufs.slot_buf);
                bufs.covered_slots.extend(bufs.slot_buf.iter().copied());
                let mut entry_roots = rune_core::SmallVec::<SlotId, 4>::with_capacity(roots.len());
                for &r in roots {
                    entry_roots.push(SlotId(r as u32));
                }
                let reused_core = Arc::clone(core);
                staged_nodes += reused_core.node_count as usize;
                staged_bytes = staged_bytes.saturating_add(reused_core.estimated_bytes);
                park_staging.push(ParkedFlatSubtree::new_pending(reused_core, entry_roots));
                continue;
            }
        }
        // Validate eligibility and populate `slot_to_k` before allocating nested metadata.
        if !validate_flat_slots(
            key, roots, flat.root_ids(), len, &bufs.slot_buf, &env.old, taffy,
            env.virtuals, env.outgoing_epoch, &mut bufs.slot_to_k,
        ) {
            continue;
        }
        let nested = cold::collect_nested_spans(
            &env.old, env.flattened_siblings, &bufs.all_spans, &bufs.spans_by_root,
            key, &bufs.slot_buf, &bufs.slot_to_k,
        );
        if !env.memo.is_empty() {
            if !memo_seeded {
                memo_seeded = true;
                cold::seed_memo_candidates(env.memo, env.parked, bufs, taffy, ci);
            } else if had_live_header {
                cold::seed_memo_single(env.memo, bufs, key, &nested);
            }
        }
        if let Some(parked_entry) = cold::build_parked_subtree(
            &build_ctx, key, flat.root_id(), roots, flat.inherited(), flat.hover_within(),
            &bufs.slot_buf, &bufs.slot_to_k, &mut bufs.slot_ids_buf, taffy, nested,
            &bufs.memo_owned, &mut bufs.local_seen, &mut bufs.probe_seen,
            max_bytes.saturating_sub(staged_bytes),
        ) {
            promote_slots_layouts(text, &env.old, &bufs.slot_buf);
            bufs.to_park_roots.extend_from_slice(roots);
            bufs.to_park_slots.extend_from_slice(&bufs.slot_buf);
            bufs.covered_slots.extend(bufs.slot_buf.iter().copied());
            staged_nodes += parked_entry.core.node_count as usize;
            staged_bytes = staged_bytes.saturating_add(parked_entry.core.estimated_bytes);
            park_staging.push(parked_entry);
        }
    }
}

/// Snapshots eligible unmounted flattened memo/list/sibling subtrees into `memo_reuse.park_staging`
/// before unvisited slots are removed from `tree` and retired in `taffy`, recording newly staged
/// slots into `delta.parked`.
///
/// Preserves Pass 1's staged outgoing snapshots across measurement retries of the same commit
/// (`memo_reuse.park_staging_commit == Some(commit_seq)`), filtering out any subtree that the retry
/// pass mounted while skipping parking altogether when the outgoing committed `text_epoch` already
/// lags `incoming_text_epoch`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn stage_unmounted_for_park(
    memo_reuse: &mut MemoReuseCache,
    memo: &crate::memo::MemoCache,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    taffy: &mut LayoutEngine,
    text: &mut crate::text::TextSystem,
    pending: &[PendingFlat],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    incoming_text_epoch: u64,
    commit_seq: u64,
    delta: &mut types::CommitDelta,
) {
    let same_commit_retry = memo_reuse.park_staging_commit == Some(commit_seq);
    let outgoing_epoch = memo_reuse.committed_text_epoch;
    let epoch_changed = outgoing_epoch != incoming_text_epoch;
    if epoch_changed || !same_commit_retry {
        if !memo_reuse.park_staging.is_empty() {
            release_park_staging(
                &mut memo_reuse.park_staging,
                taffy,
                tree,
                &mut memo_reuse.park_scratch.bufs.slot_ids_buf,
            );
            memo_reuse.park_scratch.bufs.slot_ids_buf.clear();
        }
        memo_reuse.park_staging_commit = Some(commit_seq);
        if epoch_changed { return; }
    }

    let flattened = &memo_reuse.flattened;
    let flattened_lists = &memo_reuse.flattened_lists;
    let flattened_siblings = &memo_reuse.flattened_siblings;
    let parked = &memo_reuse.parked;
    let park_staging = &mut memo_reuse.park_staging;
    let old_tree_scratch = &mut memo_reuse.park_scratch.old_tree;
    let mut bufs_guard = ClearBufsOnDrop(&mut memo_reuse.park_scratch.bufs);
    let bufs = &mut *bufs_guard.0;
    bufs.clear_non_empty();

    if same_commit_retry && !park_staging.is_empty() {
        retain_retry_staging(
            park_staging,
            pending,
            &mut bufs.pending_keys,
            taffy,
            tree,
            &mut bufs.slot_ids_buf,
        );
        if delta.parked.is_empty() {
            for entry in park_staging.iter() {
                if entry.collect_slots(tree, &mut bufs.slot_ids_buf) {
                    delta.parked.extend(bufs.slot_ids_buf.iter().map(|s| s.0 as types::NodeSlot));
                }
            }
        }
    }

    let (cap, old_present_count) = if undo.saved_valid {
        (undo.saved_slot_len, undo.saved_present_count)
    } else {
        (tree.slot_cap(), tree.present_count())
    };
    if old_present_count < MIN_PARK_LEN
        || (flattened.is_empty() && flattened_lists.is_empty() && flattened_siblings.is_empty())
    {
        return;
    }

    let eligible_memo = |flat: &FlattenedMemo| -> bool {
        let sid = SlotId(flat.root_slot as u32);
        (MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&flat.node_count)
            && flat.root_slot < cap
            && !taffy.is_slot_mounted(sid)
            && taffy.can_reuse(flat.root_id.0, sid)
    };
    for (&id, flat) in flattened {
        if eligible_memo(flat) {
            bufs.candidates.push((ParkedKey::Memo(id), flat.root_slot, flat.node_count));
        }
    }
    for (&id, flat) in flattened_lists {
        if eligible_memo(flat) {
            bufs.candidates.push((ParkedKey::List(id), flat.root_slot, flat.node_count));
        }
    }
    for (&key, span) in flattened_siblings {
        if (MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&span.node_count)
            && !span.roots.is_empty()
            && span.roots.len() == span.root_ids.len()
        {
            let first = span.roots[0];
            let sid = SlotId(first as u32);
            if first < cap && !taffy.is_slot_mounted(sid) && taffy.can_reuse(span.root_ids[0], sid) {
                bufs.candidates.push((ParkedKey::Sibling(key), first, span.node_count));
            }
        }
    }
    if bufs.candidates.is_empty() { return; }

    {
        let tree_ref: &types::TreeState = tree;
        let undo_ref: &types::CommitUndo = undo;
        old_tree_scratch.populate(tree_ref.slot_cap(), undo_ref, &undo_ref.inserted);
        let ot_guard = ResetOldTreeOnDrop { scratch: old_tree_scratch, undo: undo_ref };
        let old = tree_ref.old_tree_view(ot_guard.scratch, undo_ref);
        let env = StageEnv {
            flattened, flattened_lists, flattened_siblings, parked, memo, old,
            tree: tree_ref, pending, virtuals, outgoing_epoch,
        };
        stage_candidates(&env, park_staging, bufs, taffy, text);
    }
    if !bufs.to_park_slots.is_empty() {
        tree.stage_park_subtree(&bufs.to_park_roots, &bufs.to_park_slots, undo, delta);
    }
}
