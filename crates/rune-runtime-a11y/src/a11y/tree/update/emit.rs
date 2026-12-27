//! Assembly of `Full` and `Delta` [`A11yCommitBatch`]es paired with lock-free UI-thread
//! `sent_prints`, `sent_top_ids`, `sent_sub_children`, `sticky_geom`, `sub_prints`, and
//! `live_sigs` mirror updates, plus test-only parity verification (`check_sent`).

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use rune_a11y::{Action, Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role};
use rune_core::fx::{FxHashMap, FxHashSet};
use rune_runtime::a11y::batch::{
    A11yCommitBatch, BatchGeomPatch, BatchNode, DeferredReconcile, DeferredTextPayload,
    NO_DEFERRED_TEXT, RecycledBatchBufs,
};

use super::super::{
    ANNOUNCER, ROOT, Slot, TOOLTIP, WalkView, cache, is_owned_sub_id, is_top_sent_id, line_id,
    lines_box_id, mix, remove_sent_subtree, split_id, tree_info, walk,
};
#[cfg(any(test, feature = "test-helpers"))]
use super::super::{CHECK_SENT, accessibility_tree};
use crate::a11y::actions::emitted_delegated_text_hash;
#[cfg(any(test, feature = "test-helpers"))]
use crate::a11y_ext::SemanticViewA11yExt;
use crate::dirty::DfsMap;
use crate::runtime::HashMap;
use crate::runtime::semantic::SemanticView;

/// Compact UI-thread snapshot of an emitted top-level element's structural and geometric fields,
/// used by `fast::suppress_bounds_only_slots` without locking `SharedA11yTree`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SentSlotMeta {
    pub(crate) role: Role,
    pub(crate) size_of_set: Option<usize>,
    pub(crate) has_lbox: bool,
    pub(crate) focus_action: bool,
    pub(crate) elem_kids_print: u64,
    pub(crate) elem_kids_count: u32,
    pub(crate) bounds: Option<AkRect>,
    pub(crate) transform: Option<Affine>,
}

impl SentSlotMeta {
    pub(super) fn from_node(id: AkId, node: &AkNode) -> Self {
        let lbox = lines_box_id(split_id(id).0);
        let mut has_lbox = false;
        let mut elem_kids_print = 0u64;
        let mut elem_kids_count = 0u32;
        for &c in node.children() {
            if c == lbox {
                has_lbox = true;
            } else if split_id(c).1 == 0 {
                elem_kids_print = mix(elem_kids_print, c.0);
                elem_kids_count += 1;
            }
        }
        Self {
            role: node.role(),
            size_of_set: node.size_of_set(),
            has_lbox,
            focus_action: node.supports_action(Action::Focus),
            elem_kids_print,
            elem_kids_count,
            bounds: node.bounds(),
            transform: node.transform().copied(),
        }
    }
}

pub(super) struct MirrorState {
    pub(super) top_count: usize,
    pub(super) sub_prints: HashMap<u64, u64>,
    pub(super) live_sigs: HashMap<u64, u64>,
    pub(super) sent_prints: FxHashMap<AkId, u64>,
    pub(super) sent_top_ids: FxHashSet<u64>,
    pub(super) sent_sub_children: FxHashMap<u64, Vec<AkId>>,
    pub(super) sent_slot_meta: FxHashMap<u64, SentSlotMeta>,
    pub(super) sent_text_hashes: FxHashMap<u64, u64>,
    pub(super) sticky_geom: FxHashMap<u64, (Option<AkRect>, Option<Affine>)>,
}

#[inline]
fn for_each_direct_sub(b: &walk::BuiltNode, mut f: impl FnMut(AkId) -> bool) {
    if b.deferred_run_count > 0 {
        let nid = split_id(b.id).0;
        for k in 0..b.deferred_run_count {
            if !f(line_id(nid, k)) {
                return;
            }
        }
    }
    for &c in b.node.children() {
        if is_owned_sub_id(c) && !f(c) {
            return;
        }
    }
}

#[inline]
fn direct_subs_eq(b: &walk::BuiltNode, old: &[AkId]) -> bool {
    if b.deferred_run_count > old.len() {
        return false;
    }
    let mut pos = 0;
    let mut eq = true;
    for_each_direct_sub(b, |id| {
        if old.get(pos).is_some_and(|&prev| prev == id) {
            pos += 1;
            true
        } else {
            eq = false;
            false
        }
    });
    eq && pos == old.len()
}

#[inline]
fn collect_direct_subs(b: &walk::BuiltNode) -> Vec<AkId> {
    let mut subs = Vec::new();
    if b.deferred_run_count > 0 {
        subs.reserve(b.deferred_run_count);
    }
    for_each_direct_sub(b, |id| {
        subs.push(id);
        true
    });
    subs
}

#[inline]
fn has_non_lbox_subs(b: &walk::BuiltNode) -> bool {
    if b.deferred_run_count > 0 {
        return true;
    }
    let lbox = lines_box_id(split_id(b.id).0);
    b.node
        .children()
        .iter()
        .any(|&c| split_id(c).1 != 0 && c != lbox)
}

#[inline]
fn insert_deferred_run_prints(sent_prints: &mut FxHashMap<AkId, u64>, b: &walk::BuiltNode) {
    if b.deferred_run_count > 0 {
        let nid = split_id(b.id).0;
        for k in 0..b.deferred_run_count {
            sent_prints.insert(line_id(nid, k), b.print);
        }
    }
}

/// Returns whether element slot `i` is in `sticky`. Callers in `update` always pass
/// `cache::walk_cached` output, which is strictly ascending by DFS preorder index (`dfs_map`).
#[inline]
pub(crate) fn is_sticky_elem(
    sticky: &[(usize, [f64; 2])],
    dfs_map: DfsMap<'_>,
    i: usize,
) -> bool {
    if sticky.len() <= 8 {
        sticky.iter().any(|&(si, _)| si == i)
    } else if dfs_map.identity {
        sticky.binary_search_by_key(&i, |&(si, _)| si).is_ok()
    } else {
        let Some(target) = dfs_map.dfs_of(i) else {
            return false;
        };
        sticky
            .binary_search_by_key(&target, |&(si, _)| dfs_map.dfs_of(si).unwrap_or(usize::MAX))
            .is_ok()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_full_batch(
    m: &mut MirrorState,
    view: SemanticView<'_>,
    found: WalkView<'_>,
    dfs_map: DfsMap<'_>,
    nodes: Vec<walk::BuiltNode>,
    deferred_texts: Vec<Option<DeferredTextPayload>>,
    pass: u32,
    heap_bytes: Option<Arc<AtomicUsize>>,
    bufs: &mut RecycledBatchBufs,
) -> A11yCommitBatch {
    m.top_count = 0;
    m.sub_prints.clear();
    m.live_sigs.clear();
    m.sent_prints.clear();
    m.sent_top_ids.clear();
    m.sent_sub_children.clear();
    m.sent_slot_meta.clear();
    m.sent_text_hashes.clear();
    m.sticky_geom.clear();
    for s in found.slots {
        if let Some(sig) = s.live_sig {
            m.live_sigs.insert(s.id.0, sig);
        }
    }
    let mut batch_nodes = bufs.take_nodes(nodes.len());
    for b in nodes {
        if is_top_sent_id(b.id.0) && m.sent_top_ids.insert(b.id.0) {
            m.top_count += 1;
        }
        if split_id(b.id).1 == 0 && !b.reused_subs && b.text_sub_print != 0 && has_non_lbox_subs(&b)
        {
            m.sub_prints.insert(b.id.0, b.text_sub_print);
        }
        if b.id != ROOT {
            let subs = collect_direct_subs(&b);
            if !subs.is_empty() {
                m.sent_sub_children.insert(b.id.0, subs);
            }
        }
        m.sent_prints.insert(b.id, b.print);
        insert_deferred_run_prints(&mut m.sent_prints, &b);
        if let Some(i) = b.element {
            m.sent_slot_meta
                .insert(b.id.0, SentSlotMeta::from_node(b.id, &b.node));
            if let Some(hash) = view
                .get_node(i)
                .and_then(|n| emitted_delegated_text_hash(n, &b.node))
            {
                m.sent_text_hashes.insert(b.id.0, hash);
            }
            if is_sticky_elem(found.sticky_nodes, dfs_map, i) {
                m.sticky_geom
                    .insert(b.id.0, (b.node.bounds(), b.node.transform().copied()));
            }
        }
        batch_nodes.push(BatchNode {
            id: b.id,
            node: b.node,
            print: b.print,
            reused_subs: b.reused_subs,
            inherit_text_selection: b.inherit_text_selection,
            defer_if_bounds_only: false,
            deferred_idx: b.deferred_idx,
        });
    }
    A11yCommitBatch::Full {
        info: tree_info(),
        focus: found.focus,
        pass,
        nodes: batch_nodes,
        deferred_texts,
        heap_bytes,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_delta_batch(
    m: &mut MirrorState,
    view: SemanticView<'_>,
    found: WalkView<'_>,
    dfs_map: DfsMap<'_>,
    prev_slots: &[Slot],
    root_changed: bool,
    nodes: Vec<walk::BuiltNode>,
    geom_patches: Vec<BatchGeomPatch>,
    sticky_geom_patches: &[u32],
    defer_candidates: &[bool],
    deferred_texts: Vec<Option<DeferredTextPayload>>,
    kept_boxes: &[AkId],
    sub_stack: &mut Vec<u64>,
    live_slots: &mut FxHashSet<u64>,
    remove_stack: &mut Vec<AkId>,
    pass: u32,
    heap_bytes: Option<Arc<AtomicUsize>>,
    deferred_reconcile: Option<Arc<DeferredReconcile>>,
    bufs: &mut RecycledBatchBufs,
) -> (A11yCommitBatch, bool) {
    let prev_sent_len = m.sent_prints.len();
    let mut prev_top_count = m.top_count;
    let mut kept_top = 0usize;
    if !m.sent_top_ids.is_empty() {
        for s in found.slots {
            if m.sent_top_ids.contains(&s.id.0) {
                kept_top += 1;
                if let Some(sig) = s.live_sig {
                    m.live_sigs.insert(s.id.0, sig);
                } else {
                    m.live_sigs.remove(&s.id.0);
                }
            }
        }
        if !root_changed {
            for top_id in [ANNOUNCER, TOOLTIP] {
                if m.sent_top_ids.contains(&top_id.0) {
                    kept_top += 1;
                }
            }
        }
    }
    sub_stack.clear();
    let mut tooltip_rebuilt = false;
    let mut had_defer_candidates = false;
    let mut batch_nodes = bufs.take_nodes(nodes.len());
    for (idx, b) in nodes.into_iter().enumerate() {
        if b.id == TOOLTIP {
            tooltip_rebuilt = true;
        }
        let defer_flag = defer_candidates.get(idx).copied().unwrap_or(false);
        if defer_flag {
            had_defer_candidates = true;
            m.sticky_geom.remove(&b.id.0);
            m.sent_slot_meta.remove(&b.id.0);
        } else {
            if let Some(sig) = b.live_sig {
                m.live_sigs.insert(b.id.0, sig);
            }
            if split_id(b.id).1 == 0 && !b.reused_subs {
                if b.text_sub_print != 0 && has_non_lbox_subs(&b) {
                    m.sub_prints.insert(b.id.0, b.text_sub_print);
                } else {
                    m.sub_prints.remove(&b.id.0);
                }
            }
            if root_changed
                && (b.id == ANNOUNCER || b.id == TOOLTIP)
                && m.sent_top_ids.contains(&b.id.0)
            {
                kept_top += 1;
            }
            if b.id != ROOT && !b.reused_subs {
                let unchanged = direct_subs_eq(
                    &b,
                    m.sent_sub_children
                        .get(&b.id.0)
                        .map_or(&[][..], Vec::as_slice),
                );
                if !unchanged {
                    let new_subs = collect_direct_subs(&b);
                    let prev_subs = if new_subs.is_empty() {
                        m.sent_sub_children.remove(&b.id.0)
                    } else {
                        m.sent_sub_children.insert(b.id.0, new_subs)
                    };
                    if let Some(old_subs) = prev_subs {
                        sub_stack.extend(old_subs.into_iter().map(|c| c.0));
                    }
                }
            }
            m.sent_prints.insert(b.id, b.print);
            insert_deferred_run_prints(&mut m.sent_prints, &b);
            if is_top_sent_id(b.id.0) && m.sent_top_ids.insert(b.id.0) {
                m.top_count += 1;
            }
            if let Some(i) = b.element {
                m.sent_slot_meta
                    .insert(b.id.0, SentSlotMeta::from_node(b.id, &b.node));
                if let Some(hash) = view
                    .get_node(i)
                    .and_then(|n| emitted_delegated_text_hash(n, &b.node))
                {
                    m.sent_text_hashes.insert(b.id.0, hash);
                } else {
                    m.sent_text_hashes.remove(&b.id.0);
                }
                if is_sticky_elem(found.sticky_nodes, dfs_map, i) {
                    m.sticky_geom
                        .insert(b.id.0, (b.node.bounds(), b.node.transform().copied()));
                }
            }
        }
        batch_nodes.push(BatchNode {
            id: b.id,
            node: b.node,
            print: b.print,
            reused_subs: b.reused_subs,
            inherit_text_selection: b.inherit_text_selection,
            defer_if_bounds_only: defer_flag,
            deferred_idx: b.deferred_idx,
        });
    }
    for p in &geom_patches {
        m.sent_prints.insert(p.id, p.print);
        if let Some(meta) = m.sent_slot_meta.get_mut(&p.id.0) {
            meta.bounds = p.bounds;
            meta.transform = p.transform;
        }
    }
    for &idx in sticky_geom_patches {
        let p = geom_patches[idx as usize];
        m.sticky_geom.insert(p.id.0, (p.bounds, p.transform));
    }
    if !sub_stack.is_empty() {
        // Reuse `live_slots` across its disjoint lifetime before the unmounted-slot sweep below,
        // trimming back any transient multi-line spike so it never flushes `line_cache`.
        let written_subs: &mut FxHashSet<u64> = live_slots;
        let prev_cap = written_subs.capacity();
        written_subs.clear();
        for bn in &batch_nodes {
            if is_owned_sub_id(bn.id) {
                written_subs.insert(bn.id.0);
            }
            if bn.deferred_idx != NO_DEFERRED_TEXT
                && let Some(Some(payload)) = deferred_texts.get(bn.deferred_idx as usize)
            {
                for k in 0..payload.lines.len() {
                    written_subs.insert(line_id(payload.node_id, k).0);
                }
            }
        }
        for &box_id in kept_boxes {
            written_subs.insert(box_id.0);
        }
        while let Some(k) = sub_stack.pop() {
            if written_subs.contains(&k) {
                continue;
            }
            m.sent_prints.remove(&AkId(k));
            if let Some(kids) = m.sent_sub_children.remove(&k) {
                sub_stack.extend(kids.into_iter().map(|c| c.0));
            }
        }
        written_subs.clear();
        if written_subs.capacity() > prev_cap
            && cache::is_hash_oversized(written_subs.capacity(), found.slots.len(), 64)
        {
            written_subs.shrink_to(cache::target_cap(found.slots.len(), 64));
        }
    }
    let mut removed_top_ids = Vec::new();
    if root_changed && !tooltip_rebuilt && m.sent_top_ids.remove(&TOOLTIP.0) {
        m.sent_prints.remove(&TOOLTIP);
        m.top_count -= 1;
        prev_top_count -= 1;
        removed_top_ids.push(TOOLTIP);
    }
    if kept_top < prev_top_count {
        let mut remaining = prev_top_count - kept_top;
        live_slots.clear();
        live_slots.reserve(found.slots.len());
        live_slots.extend(found.slots.iter().map(|s| s.id.0));
        let mut cur = 0usize;
        for ps in prev_slots {
            if found.slots.get(cur).is_some_and(|s| s.id == ps.id) {
                cur += 1;
                continue;
            }
            if !live_slots.contains(&ps.id.0) && m.sent_top_ids.remove(&ps.id.0) {
                m.top_count -= 1;
                m.sub_prints.remove(&ps.id.0);
                m.live_sigs.remove(&ps.id.0);
                m.sticky_geom.remove(&ps.id.0);
                m.sent_slot_meta.remove(&ps.id.0);
                m.sent_text_hashes.remove(&ps.id.0);
                remove_sent_subtree(&mut m.sent_prints, &mut m.sent_sub_children, remove_stack, ps.id);
                removed_top_ids.push(ps.id);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
        debug_assert_eq!(remaining, 0, "prev_walk_slots missed unmounted top-level nodes");
        if remaining != 0 {
            let stale: Vec<u64> = m
                .sent_top_ids
                .iter()
                .copied()
                .filter(|id| *id != ANNOUNCER.0 && *id != TOOLTIP.0 && !live_slots.contains(id))
                .collect();
            for id in stale {
                if m.sent_top_ids.remove(&id) {
                    m.top_count -= 1;
                    m.sub_prints.remove(&id);
                    m.live_sigs.remove(&id);
                    m.sticky_geom.remove(&id);
                    m.sent_slot_meta.remove(&id);
                    m.sent_text_hashes.remove(&id);
                    remove_sent_subtree(&mut m.sent_prints, &mut m.sent_sub_children, remove_stack, AkId(id));
                    removed_top_ids.push(AkId(id));
                }
            }
        }
        live_slots.clear();
    }
    if found.sticky_nodes.is_empty() && !m.sticky_geom.is_empty() {
        m.sticky_geom.clear();
    }
    let shrink_if_oversized = !removed_top_ids.is_empty()
        || m.sent_prints.len() < prev_sent_len
        || m.sent_prints.capacity() > m.sent_prints.len().saturating_mul(2).max(512);
    let batch = A11yCommitBatch::Delta {
        focus: found.focus,
        pass,
        nodes: batch_nodes,
        geom_patches,
        deferred_texts,
        kept_boxes: kept_boxes.to_vec(),
        removed_top_ids,
        shrink_if_oversized,
        heap_bytes,
        deferred_reconcile: deferred_reconcile.filter(|_| had_defer_candidates),
    };
    (batch, had_defer_candidates)
}

/// Tests: the single canonical shared `A11yTree` matches a full rebuild via exact `Node == Node`,
/// and the UI-thread-owned `sent_prints` / `sent_top_ids` mirrors stay in exact parity with it.
#[cfg(any(test, feature = "test-helpers"))]
pub(super) fn check_sent(view: SemanticView<'_>, suppressed_bounds: bool) {
    if !CHECK_SENT.get() {
        return;
    }
    let Some(tree) = view.a11y() else { return };
    let shared = tree.shared.read();
    assert_eq!(
        shared.tracked_node_heap_bytes(),
        shared.exact_node_heap_bytes(),
        "incremental A11yTree node_heap_bytes diverged"
    );
    assert_eq!(
        tree.top_count,
        shared.count_nodes_matching(is_top_sent_id),
        "incremental top_count diverged"
    );
    assert_eq!(
        tree.sent_top_ids.len(),
        tree.top_count,
        "UI-thread sent_top_ids count diverged from top_count"
    );
    assert_eq!(
        tree.sent_prints.len(),
        shared.node_count(),
        "UI-thread sent_prints count diverged from SharedA11yTree"
    );
    for (&id, &print) in &tree.sent_prints {
        let entry = shared.entry(id).unwrap_or_else(|| {
            panic!("sent_prints contains node {id:?} missing from SharedA11yTree")
        });
        assert_eq!(entry.print, print, "sent_prints print diverged for node {id:?}");
    }
    for (&id, &meta) in &tree.sent_slot_meta {
        let entry = shared.entry(AkId(id)).unwrap_or_else(|| {
            panic!("sent_slot_meta contains node {id} missing from SharedA11yTree")
        });
        assert_eq!(
            SentSlotMeta::from_node(AkId(id), &entry.node),
            meta,
            "sent_slot_meta diverged for node {id}"
        );
    }
    assert_eq!(
        tree.scroll_rels_heap_bytes,
        tree.scroll_rels
            .values()
            .map(crate::a11y::key_index::ResolvedRels::heap_bytes)
            .sum::<usize>(),
        "incremental scroll_rels_heap_bytes diverged"
    );
    assert!(
        tree.cache.spoken_bytes_exact(),
        "incremental SpokenCache string_bytes diverged"
    );
    let whole = accessibility_tree(view);
    assert_eq!(
        whole.nodes.len(),
        shared.node_count(),
        "the canonical shared tree has the whole tree's nodes"
    );
    for (id, node) in &whole.nodes {
        let live = shared.entry(*id).map(|e| &e.node);
        assert!(
            live.is_some_and(|l| {
                l == node || (suppressed_bounds && l.eq_ignoring_geometry(node))
            }),
            "node {id:?} changed without its fingerprint"
        );
    }
}