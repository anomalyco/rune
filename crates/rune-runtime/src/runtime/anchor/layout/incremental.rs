//! Incremental `O(|dirty| + |box_written|)` placement pass and TLS clean-tree stamp for
//! [`Measurement::place_inner`].
//!
//! After a full `place_for_solve` -> `layout_present_text` -> `finalize_apply` confirms a present
//! tree holds only plain, non-exiting, non-RTL, non-inline, non-secure, non-input, non-live nodes
//! with canonical `EMPTY`/`ZERO` `geom_flags` and identity `node.taffy == SlotId(slot)`, the next
//! committing pass with unchanged topology updates only `delta.updated`, `undo.updated_nodes`, and
//! `taffy.box_written_slots()`, returning their sorted complement in `0..cap` as `clean_text_spans`.
//! Any non-leaf origin shift, forbidden flag, or generation mismatch fails closed to the full walk
//! before mutating `tree` or `undo`.

#![forbid(unsafe_code)]

#[cfg(any(test, feature = "test-helpers"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::sync::Arc;

use super::{
    Flow, LayoutEngine, Measurement, Node, NodeId, PlaceScratch, PlaceSummary, deferred,
    needs_inline_placement, origin_bits_eq, types,
};
use crate::runtime::commit::eager_scroll_cull::EagerCullViewport;
use crate::runtime::commit::measurement::MeasureTree;
use types::NodeGeomFlags as GF;

const PLACE_STAMP_SLOTS: usize = 8;
const MAX_RAW_CANDIDATES: usize = 2048;
const MAX_CULL_PROBE_END: u32 = 512;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CullEntryStamp {
    vp_id: u64,
    list_id: u64,
    bits: [u32; 6],
    active_start: u32,
    active_end: u32,
    pinned_bottom: bool,
    pinned_len: usize,
    pinned_hash: u64,
    /// `(slot, epoch)` of first and last unpinned rows in `active_start..active_end`, catching
    /// scroll-away/scroll-back round-trips without an intervening paint.
    probes: [(usize, u32); 2],
}

#[inline]
fn hash_u32_slice(slice: &[u32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &v in slice {
        h ^= u64::from(v);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline]
fn cull_bits(e: &EagerCullViewport) -> [u32; 6] {
    [
        e.list_top.to_bits(), e.viewport_h.to_bits(), e.content_h.to_bits(),
        e.scroll_y.to_bits(), e.mat_y0.to_bits(), e.mat_y1.to_bits(),
    ]
}

impl CullEntryStamp {
    #[inline]
    fn from_viewport(e: &EagerCullViewport, probes: [(usize, u32); 2]) -> Self {
        Self {
            vp_id: e.vp_id.0,
            list_id: e.list_id.0,
            bits: cull_bits(e),
            active_start: e.active_start,
            active_end: e.active_end,
            pinned_bottom: e.pinned_bottom,
            pinned_len: e.pinned_children.len(),
            pinned_hash: hash_u32_slice(&e.pinned_children),
            probes,
        }
    }

    #[inline]
    fn matches_meta(&self, e: &EagerCullViewport) -> bool {
        e.has_deferred
            && !e.overscan_incomplete
            && e.revealed_rows.is_empty()
            && e.revealed_rows.capacity() == 0
            && self.vp_id == e.vp_id.0
            && self.list_id == e.list_id.0
            && self.bits == cull_bits(e)
            && self.active_start == e.active_start
            && self.active_end == e.active_end
            && self.pinned_bottom == e.pinned_bottom
            && self.pinned_len == e.pinned_children.len()
            && self.pinned_hash == hash_u32_slice(&e.pinned_children)
    }
}

#[derive(Clone, Copy)]
struct PlaceCleanStamp {
    tree_ptr: usize,
    memo_reuse_ptr: usize,
    live_clock_ptr: usize,
    storage_ptr: usize,
    origins_ptr: usize,
    nodes_gen: u64,
    commits: u64,
    text_epoch: u64,
    scale_bits: u32,
    text_fill_gen: u64,
    text_release_gen: u64,
    defer_flag_gen: u64,
    eager_cull_release_gen: u64,
    live_layout_gen: u64,
    cap: usize,
    present_count: usize,
    root_slot: usize,
    root_id: u64,
    cull: Option<CullEntryStamp>,
    text_verified: bool,
    committed: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    deferred_count: u64,
}

struct PlaceCleanCache {
    entries: [Option<PlaceCleanStamp>; PLACE_STAMP_SLOTS],
    next_evict: usize,
    dropped_text: Vec<usize>,
}

impl PlaceCleanCache {
    const fn new() -> Self {
        Self { entries: [None; PLACE_STAMP_SLOTS], next_evict: 0, dropped_text: Vec::new() }
    }

    #[inline]
    fn clear_dropped_text(&mut self) {
        self.dropped_text.clear();
        if self.dropped_text.capacity() > 4096 {
            self.dropped_text.shrink_to_fit();
        }
    }

    #[inline]
    fn find_slot(&self, tree_ptr: usize) -> Option<usize> {
        self.entries.iter().position(|e| e.is_some_and(|s| s.tree_ptr == tree_ptr))
    }

    #[inline]
    fn remove(&mut self, tree_ptr: usize) {
        if let Some(idx) = self.find_slot(tree_ptr) { self.entries[idx] = None; }
        self.clear_dropped_text();
    }

    #[inline]
    fn insert(&mut self, stamp: PlaceCleanStamp) {
        self.clear_dropped_text();
        if let Some(idx) = self.find_slot(stamp.tree_ptr)
            .or_else(|| self.entries.iter().position(Option::is_none))
        {
            self.entries[idx] = Some(stamp);
            return;
        }
        let idx = self.next_evict % PLACE_STAMP_SLOTS;
        self.next_evict = self.next_evict.wrapping_add(1);
        self.entries[idx] = Some(stamp);
    }
}

rune_core::tls::thread_local! {
    static PLACE_CLEAN_CACHE: RefCell<PlaceCleanCache> = const { RefCell::new(PlaceCleanCache::new()) };
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static PLACE_INCREMENTAL_HITS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn place_incremental_hits() -> u64 {
    PLACE_INCREMENTAL_HITS.try_with(Cell::get).unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_place_incremental_hits() {
    PLACE_INCREMENTAL_HITS.try_with(|c| c.set(0)).ok();
}

#[inline]
pub(super) fn clear_place_clean_cache() {
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            *cache = PlaceCleanCache::new();
        }
    }).ok();
}

/// Records a slot whose kept `TextLayout` was cleared in place by `drop_kept_for_measure`
/// during `taffy.compute_layout` so incremental placement never marks it in `clean_text_spans`.
#[inline]
#[doc(hidden)] pub fn note_measure_dropped_text(slot: usize) {
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() && cache.entries.iter().any(Option::is_some) {
            cache.dropped_text.push(slot);
        }
    }).ok();
}

#[inline]
pub(crate) fn invalidate_place_clean_stamp(tree: &types::TreeState) {
    let tree_ptr = std::ptr::from_ref(tree) as usize;
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() { cache.remove(tree_ptr); }
    }).ok();
}

/// Drops a committed clean-placement stamp if an out-of-commit scroll-cull materialization/release
/// or live-size layout pass ran since the commit that sealed it.
#[inline]
#[doc(hidden)] pub fn validate_place_clean_gens(
    tree: &types::TreeState,
    eager_cull_release_gen: u64,
    live_layout_gen: u64,
) {
    let tree_ptr = std::ptr::from_ref(tree) as usize;
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut()
            && let Some(idx) = cache.find_slot(tree_ptr)
            && let Some(s) = cache.entries[idx]
            && s.committed
            && (s.eager_cull_release_gen != eager_cull_release_gen || s.live_layout_gen != live_layout_gen)
        {
            cache.entries[idx] = None;
        }
    }).ok();
}

#[inline]
pub(crate) fn has_pending_stamp(tree_ptr: usize, nodes_gen: u64) -> bool {
    PLACE_CLEAN_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok().is_some_and(|cache| {
                cache.find_slot(tree_ptr).is_some_and(|idx| {
                    cache.entries[idx].is_some_and(|s| !s.committed && s.nodes_gen == nodes_gen)
                })
            })
        })
        .unwrap_or(false)
}

#[inline]
pub(crate) fn finish_layout_present_text(tree_ptr: usize, nodes_gen: u64, all_text_clean: bool) {
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut()
            && let Some(idx) = cache.find_slot(tree_ptr)
            && let Some(s) = cache.entries[idx].as_mut()
            && !s.committed
            && s.nodes_gen == nodes_gen
        {
            if all_text_clean { s.text_verified = true; } else { cache.entries[idx] = None; }
        }
    }).ok();
}

#[inline(always)]
fn node_has_plain_place_flags(n: &Node, slot: usize) -> bool {
    if n.id == NodeId(0)
        || n.taffy != rune_layout::SlotId(slot as u32)
        || n.flow() == Flow::Rtl
        || n.is_secure()
        || n.in_secure()
        || n.input.is_some()
    {
        return false;
    }
    n.cold.extra().is_none_or(|e| {
        !e.text.as_ref().is_some_and(|tn| needs_inline_placement(&tn.spec))
            && e.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.above.is_none() && r.span_y_of.is_none() && !r.contents)
    })
}

#[inline(always)]
pub(super) fn node_stamp_eligible(tree: &types::TreeState, i: usize, parent: Option<usize>) -> bool {
    let n = tree.node(i);
    if !node_has_plain_place_flags(n, i) { return false; }
    if n.deferred_offscreen() {
        parent.is_some() && n.geom_flags == GF::ZERO
    } else {
        parent.is_none_or(|p| !tree.node(p).deferred_offscreen()) && n.geom_flags == GF::EMPTY
    }
}

#[inline]
pub(super) fn record_pending_stamp(
    m: &Measurement<'_>,
    root: usize,
    text_epoch: u64,
    scale_bits: u32,
    #[cfg(any(test, feature = "test-helpers"))] deferred_count: u64,
) {
    if !m.committing || !matches!(m.tree, MeasureTree::Borrowed(_)) { return; }
    let tree: &types::TreeState = &m.tree;
    let stamp = PlaceCleanStamp {
        tree_ptr: std::ptr::from_ref(tree) as usize,
        memo_reuse_ptr: std::ptr::from_ref(&*m.memo_reuse) as usize,
        live_clock_ptr: Arc::as_ptr(m.live_clock) as usize,
        storage_ptr: tree.storage_ptr(),
        origins_ptr: tree.root_origins.as_ptr() as usize,
        nodes_gen: tree.nodes_gen(),
        commits: m.commits,
        text_epoch,
        scale_bits,
        text_fill_gen: tree.text_fill_gen,
        text_release_gen: tree.text_release_gen,
        defer_flag_gen: m.memo_reuse.defer_flag_gen,
        eager_cull_release_gen: 0,
        live_layout_gen: 0,
        cap: tree.slot_cap(),
        present_count: tree.present_count(),
        root_slot: root,
        root_id: tree.node(root).id.0,
        cull: None,
        text_verified: false,
        committed: false,
        #[cfg(any(test, feature = "test-helpers"))]
        deferred_count,
    };
    deferred::ensure_place_hooks();
    PLACE_CLEAN_CACHE.try_with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() { cache.insert(stamp); }
    }).ok();
}

/// Inputs passed by `RuntimeCore::finalize_apply` to promote a verified pending stamp.
pub(crate) struct CommitStampInput<'a> {
    pub(crate) tree: &'a types::TreeState,
    pub(crate) memo_reuse_ptr: usize,
    pub(crate) live_clock_ptr: usize,
    pub(crate) prev_nodes_gen: u64,
    pub(crate) cur_nodes_gen: u64,
    pub(crate) commits: u64,
    pub(crate) text_epoch: u64,
    pub(crate) scale_bits: u32,
    pub(crate) defer_flag_gen: u64,
    pub(crate) eager_cull_release_gen: u64,
    pub(crate) live_layout_gen: u64,
    pub(crate) culls: &'a [EagerCullViewport],
    pub(crate) eligible: bool,
}

fn build_cull_stamp(tree: &types::TreeState, culls: &[EagerCullViewport]) -> Option<Option<CullEntryStamp>> {
    if culls.is_empty() { return Some(None); }
    if culls.len() != 1 || !tree.topo_is_synced() { return None; }
    let e = &culls[0];
    if !e.has_deferred
        || e.overscan_incomplete
        || !e.revealed_rows.is_empty()
        || e.revealed_rows.capacity() != 0
        || e.active_end > MAX_CULL_PROBE_END
    {
        return None;
    }
    let list_idx = e.list_idx();
    if list_idx >= tree.slot_cap() || !tree.is_present(list_idx) || tree.node(list_idx).id != e.list_id {
        return None;
    }
    let (mut ord, mut first, mut last) = (0u32, None, None);
    for c in tree.children(list_idx) {
        if !tree.is_present(c) { continue; }
        if ord >= e.active_end { break; }
        if ord >= e.active_start && !e.is_pinned(ord) {
            let pair = (c, tree.node(c).epoch);
            if first.is_none() { first = Some(pair); }
            last = Some(pair);
        }
        ord += 1;
    }
    Some(Some(CullEntryStamp::from_viewport(e, [first?, last?])))
}

pub(crate) fn commit_pending_stamp(inp: CommitStampInput<'_>) {
    if !inp.eligible {
        invalidate_place_clean_stamp(inp.tree);
        return;
    }
    let tree_ptr = std::ptr::from_ref(inp.tree) as usize;
    PLACE_CLEAN_CACHE.try_with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        let Some(idx) = cache.find_slot(tree_ptr) else { return };
        let Some(entry) = cache.entries[idx] else { return };
        let ok = !entry.committed
            && entry.text_verified
            && entry.memo_reuse_ptr == inp.memo_reuse_ptr
            && entry.live_clock_ptr == inp.live_clock_ptr
            && entry.nodes_gen == inp.prev_nodes_gen
            && inp.tree.nodes_gen() == inp.cur_nodes_gen
            && entry.commits.wrapping_add(1) == inp.commits
            && entry.text_epoch == inp.text_epoch
            && entry.scale_bits == inp.scale_bits
            && entry.text_fill_gen == inp.tree.text_fill_gen
            && entry.text_release_gen == inp.tree.text_release_gen
            && entry.defer_flag_gen == inp.defer_flag_gen
            && entry.storage_ptr == inp.tree.storage_ptr()
            && entry.cap == inp.tree.slot_cap()
            && entry.present_count == inp.tree.present_count()
            && inp.tree.live_len() == entry.present_count
            && inp.tree.root_slot() == Some(entry.root_slot)
            && inp.tree.is_present(entry.root_slot)
            && inp.tree.node(entry.root_slot).id.0 == entry.root_id
            && inp.tree.root_origins.len() == entry.cap
            && entry.origins_ptr == inp.tree.root_origins.as_ptr() as usize;
        let cull = if ok { build_cull_stamp(inp.tree, inp.culls) } else { None };
        let Some(cull) = cull else {
            cache.entries[idx] = None;
            return;
        };
        cache.entries[idx] = Some(PlaceCleanStamp {
            nodes_gen: inp.cur_nodes_gen,
            commits: inp.commits,
            eager_cull_release_gen: inp.eager_cull_release_gen,
            live_layout_gen: inp.live_layout_gen,
            cull,
            committed: true,
            text_verified: false,
            ..entry
        });
    }).ok();
}

#[inline]
fn lookup_committed_stamp(
    m: &Measurement<'_>,
    root: usize,
    cap: usize,
    text_epoch: u64,
    scale_bits: u32,
) -> Option<PlaceCleanStamp> {
    let tree: &types::TreeState = &m.tree;
    let tree_ptr = std::ptr::from_ref(tree) as usize;
    let memo_reuse_ptr = std::ptr::from_ref(&*m.memo_reuse) as usize;
    let live_clock_ptr = Arc::as_ptr(m.live_clock) as usize;
    PLACE_CLEAN_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            let s = cache.entries[cache.find_slot(tree_ptr)?]?;
            let ok = s.committed
                && s.memo_reuse_ptr == memo_reuse_ptr
                && s.live_clock_ptr == live_clock_ptr
                && s.storage_ptr == tree.storage_ptr()
                && s.origins_ptr == tree.root_origins.as_ptr() as usize
                && s.nodes_gen.wrapping_add(1) == tree.nodes_gen()
                && s.commits == m.commits
                && s.text_epoch == text_epoch
                && s.scale_bits == scale_bits
                && s.text_fill_gen == tree.text_fill_gen
                && s.text_release_gen == tree.text_release_gen
                && s.defer_flag_gen == m.memo_reuse.defer_flag_gen
                && s.cap == cap
                && s.present_count == tree.present_count()
                && s.root_slot == root
                && tree.node(root).id.0 == s.root_id;
            ok.then_some(s)
        })
        .ok()
        .flatten()
}

#[inline]
fn collect_candidates(m: &Measurement<'_>, taffy: &LayoutEngine, cap: usize, out: &mut Vec<usize>) -> bool {
    let tree: &types::TreeState = &m.tree;
    let push_slot = |out: &mut Vec<usize>, packed: usize| -> bool {
        if out.len() >= MAX_RAW_CANDIDATES { return false; }
        out.push(packed);
        true
    };
    for &s in &m.delta.updated {
        if s >= cap { return false; }
        if tree.is_present(s) && !push_slot(out, (s << 1) | 1) { return false; }
    }
    for (s, prev) in &m.undo.updated_nodes {
        let s = *s;
        if s >= cap { return false; }
        if !tree.is_present(s) { continue; }
        if prev.deferred_offscreen() != tree.node(s).deferred_offscreen() { return false; }
        if !push_slot(out, (s << 1) | 1) { return false; }
    }
    for (wi, &raw) in taffy.box_written_slots().iter().enumerate() {
        let mut word = raw;
        while word != 0 {
            let s = (wi << 6) | (word.trailing_zeros() as usize);
            word &= word - 1;
            if s >= cap { break; }
            if tree.is_present(s) && !push_slot(out, s << 1) { return false; }
        }
    }
    PLACE_CLEAN_CACHE.try_with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return false };
        if cache.dropped_text.is_empty() { return true; }
        let mut fit = true;
        for s in cache.dropped_text.drain(..) {
            if s < cap && tree.is_present(s) && !push_slot(out, s << 1) {
                fit = false;
                break;
            }
        }
        cache.clear_dropped_text();
        fit
    }).unwrap_or(false)
}

#[inline]
fn sort_and_dedup_candidates(candidates: &mut Vec<usize>) {
    if candidates.len() <= 1 { return; }
    candidates.sort_unstable();
    let mut write = 0usize;
    for read in 1..candidates.len() {
        let entry = candidates[read];
        if (entry >> 1) == (candidates[write] >> 1) {
            candidates[write] |= entry & 1;
        } else {
            write += 1;
            candidates[write] = entry;
        }
    }
    candidates.truncate(write + 1);
}

#[inline]
fn pre_commit_epoch(tree: &types::TreeState, undo: &types::CommitUndo, candidates: &[usize], slot: usize) -> Option<u32> {
    if slot >= tree.slot_cap() || !tree.is_present(slot) { return None; }
    if candidates.binary_search(&((slot << 1) | 1)).is_ok()
        && let Some((_, prev)) = undo.updated_nodes.iter().find(|(s, _)| *s == slot)
    {
        return Some(prev.epoch);
    }
    Some(tree.node(slot).epoch)
}

#[inline]
fn state_allows_incremental(m: &Measurement<'_>, root: usize, cap: usize, prev_origins_len: usize) -> bool {
    m.committing
        && matches!(m.tree, MeasureTree::Borrowed(_))
        && cap > 0
        && cap < (usize::MAX >> 1)
        && u32::try_from(cap).is_ok()
        && prev_origins_len == cap
        && m.undo.saved_valid
        && m.undo.saved_slot_len == cap
        && !m.tree.has_exiting()
        && m.tree.present_count() == m.tree.live_len()
        && m.tree.local_overrides.is_empty()
        && m.tree.hidden_boxes.is_empty()
        && m.tree.node(root).parent().is_none()
        && m.reflow_widths.is_none_or(|rw| rw.is_empty())
        && m.delta.inserted.is_empty()
        && m.delta.removed.is_empty()
        && m.delta.topo_changed.is_empty()
        && m.delta.parked.is_empty()
        && m.delta.unparked.is_empty()
        && m.undo.inserted.is_empty()
        && m.undo.removed.is_empty()
        && m.undo.topo.is_empty()
        && m.undo.exiting_changed.is_empty()
        && m.undo.origins.is_empty()
        && m.undo.overrides.is_empty()
        && m.undo.unparked.is_empty()
        && m.undo.unparked_exiting.is_empty()
        && m.undo.parked_staged.is_empty()
        && m.undo.overwritten_parked.is_empty()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_place_incremental(
    m: &mut Measurement<'_>,
    taffy: &LayoutEngine,
    root: usize,
    cap: usize,
    prev_origins_len: usize,
    text_epoch: u64,
    scale_bits: u32,
    scratch: &mut PlaceScratch,
) -> Option<PlaceSummary> {
    if !state_allows_incremental(m, root, cap, prev_origins_len) { return None; }
    let stamp = lookup_committed_stamp(m, root, cap, text_epoch, scale_bits)?;
    match stamp.cull {
        None if !m.prev_eager_culls.is_empty() => return None,
        Some(ref cs) if m.prev_eager_culls.len() != 1 || !cs.matches_meta(&m.prev_eager_culls[0]) => return None,
        _ => {}
    }
    scratch.moved_roots.clear();
    if !collect_candidates(m, taffy, cap, &mut scratch.moved_roots) { return None; }
    sort_and_dedup_candidates(&mut scratch.moved_roots);
    if let Some(ref cs) = stamp.cull {
        for (slot, expected) in cs.probes {
            if pre_commit_epoch(&m.tree, &m.undo, &scratch.moved_roots, slot) != Some(expected) {
                return None;
            }
        }
    }

    // Phase 1: validate every candidate read-only before mutating `tree` or `undo`.
    #[cfg(any(test, feature = "test-helpers"))]
    let mut dirty_deferred = 0u64;
    {
        let tree: &types::TreeState = &m.tree;
        let topo = tree.topo();
        for &entry in &scratch.moved_roots {
            let s = entry >> 1;
            let n = tree.node(s);
            let parent = n.parent();
            if !node_has_plain_place_flags(n, s) { return None; }
            let parent_origin = parent.map_or([0.0, 0.0], |p| tree.root_origins[p]);
            let next_origin = if n.deferred_offscreen() {
                parent?;
                #[cfg(any(test, feature = "test-helpers"))]
                { dirty_deferred = dirty_deferred.wrapping_add(1); }
                parent_origin
            } else {
                if parent.is_some_and(|p| tree.node(p).deferred_offscreen()) { return None; }
                let l = taffy.box_layout(n.taffy);
                [parent_origin[0] + l.x, parent_origin[1] + l.y]
            };
            // Leaf origin shifts cannot move any descendant; any non-leaf shift fails closed to
            // the full preorder walk so every present descendant propagates cleanly.
            if !origin_bits_eq(tree.root_origins[s], next_origin) && topo[s].first_child != types::TOPO_NONE {
                return None;
            }
            debug_assert_eq!(tree.path_ids.get(n.path.as_str()).copied(), Some(n.id));
        }
    }

    // Phase 2: apply candidate updates and emit sorted complement spans in `0..cap`.
    // Phase 1 proved no non-leaf origin changed, so reading `root_origins[p]` in slot order
    // always sees each parent's final origin even when `p > s`.
    {
        let (candidates, clean_spans) = (&scratch.moved_roots, &mut scratch.clean_text_spans);
        let (tree, undo) = (&mut *m.tree, &mut m.undo);
        let tl = tree.split_layout_mut();
        let saved_len = undo.saved_slot_len;
        let mut cursor = 0usize;
        for &entry in candidates {
            let (s, already_in_undo) = (entry >> 1, (entry & 1) != 0);
            if s > cursor { clean_spans.push((cursor, s)); }
            cursor = s + 1;
            let parent_origin = tl.nodes[s].parent().map_or([0.0, 0.0], |p| tl.root_origins[p]);
            let (target_gf, next_origin) = if tl.nodes[s].deferred_offscreen() {
                (GF::ZERO, parent_origin)
            } else {
                let l = taffy.box_layout(tl.nodes[s].taffy);
                (GF::EMPTY, [parent_origin[0] + l.x, parent_origin[1] + l.y])
            };
            if tl.nodes[s].geom_flags != target_gf {
                if s < saved_len && !already_in_undo {
                    undo.record_updated_node(s, tl.nodes[s].clone());
                }
                tl.nodes[s].geom_flags = target_gf;
            }
            let prev_origin = tl.root_origins[s];
            if !origin_bits_eq(prev_origin, next_origin) {
                if s < saved_len { undo.record_origin(s, prev_origin); }
                tl.root_origins[s] = next_origin;
            }
        }
        if cursor < cap { clean_spans.push((cursor, cap)); }
    }

    #[cfg(debug_assertions)]
    debug_verify_incremental_place(m, taffy, cap, text_epoch, scale_bits, &scratch.clean_text_spans);

    #[cfg(any(test, feature = "test-helpers"))]
    {
        let skipped = stamp.deferred_count.saturating_sub(dirty_deferred);
        if skipped > 0 { deferred::note_deferred_fast_copy(skipped); }
        PLACE_INCREMENTAL_HITS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
    }

    record_pending_stamp(
        m, root, text_epoch, scale_bits,
        #[cfg(any(test, feature = "test-helpers"))] stamp.deferred_count,
    );
    Some(PlaceSummary {
        has_above_fit: false,
        has_span_y: false,
        above_count: 0,
        clean_text_spans: std::mem::take(&mut scratch.clean_text_spans),
    })
}

#[cfg(debug_assertions)]
fn debug_verify_incremental_place(
    m: &Measurement<'_>,
    taffy: &LayoutEngine,
    cap: usize,
    text_epoch: u64,
    scale_bits: u32,
    clean_text_spans: &[(usize, usize)],
) {
    let mut prev_end = 0usize;
    for &(s, e) in clean_text_spans {
        debug_assert!(s >= prev_end && s < e && e <= cap, "invalid clean_text_span ({s}, {e})");
        prev_end = e;
    }
    let in_clean = |slot: usize| {
        let idx = clean_text_spans.partition_point(|&(_, end)| end <= slot);
        clean_text_spans.get(idx).is_some_and(|&(s, _)| s <= slot)
    };
    let tree: &types::TreeState = &m.tree;
    for (i, n) in tree.iter_present_slot_nodes() {
        let parent = n.parent();
        debug_assert!(node_stamp_eligible(tree, i, parent), "incremental place invariant violated at slot {i}");
        debug_assert_eq!(tree.path_ids.get(n.path.as_str()).copied(), Some(n.id));
        let [px, py] = parent.map_or([0.0, 0.0], |p| tree.root_origins[p]);
        if n.deferred_offscreen() {
            debug_assert_eq!(n.geom_flags, GF::ZERO, "incremental deferred geom_flags at {i}");
            debug_assert!(origin_bits_eq(tree.root_origins[i], [px, py]), "incremental deferred origin at {i}");
        } else {
            let l = taffy.box_layout(n.taffy);
            debug_assert_eq!(n.geom_flags, GF::EMPTY, "incremental geom_flags at {i}");
            debug_assert!(origin_bits_eq(tree.root_origins[i], [px + l.x, py + l.y]), "incremental origin mismatch at {i}");
            if in_clean(i) {
                debug_assert!(
                    super::node_text_clean_for_skip(n, text_epoch, scale_bits),
                    "incremental clean_text_spans included dirty text slot {i}"
                );
            }
        }
    }
}
