//! Unit and parity tests for `BuildScratch` pooling (`modal_keep`, `remove_stack`), empty
//! `sync_modal_live` fast paths, `has_live_modal` guard parity, pooled `remove_sent_subtree`
//! traversal, and `scroll::prune_stale_long_field_kids` threshold parity.

use std::mem::size_of;

use rune_a11y::{Node as AkNode, NodeId as AkId, Role};
use rune_core::fx::{FxHashMap, FxHashSet};

use super::BuildScratch;
use super::super::cache::{OVERSIZED_FLOOR, is_hash_oversized, target_cap};
use super::super::scroll::{LONG_FIELD_HASH_THRESHOLD, prune_stale_long_field_kids};
use super::super::{A11yTree, ModalLive, ROOT, Slot, Walk, WalkView, remove_sent_subtree};
use crate::runtime::{HashMap, hash_usable_cap};

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    *state
}

fn slot(id: u64, live_sig: Option<u64>) -> Slot {
    Slot {
        id: AkId(id), element: None, walk: Walk::default(), role: Role::GenericContainer,
        print: id, text_sub_print: 0, live_sig, set_size: None,
    }
}

fn walk_view<'a>(slots: &'a [Slot], modal_hidden_live: &'a [(u64, u64)]) -> WalkView<'a> {
    WalkView {
        slots, kids: &[], focus: ROOT, proxy_focus: None,
        scrollers: &[], sticky_nodes: &[], long_fields: &[], modal_hidden_live,
    }
}

fn make_built(sub_ids: &[u64]) -> Vec<(AkId, AkNode)> {
    let mut built = Vec::with_capacity(sub_ids.len() + 1);
    built.push((AkId(1), AkNode::new(Role::GenericContainer)));
    built.extend(sub_ids.iter().map(|&id| (AkId(id), AkNode::new(Role::TextRun))));
    built
}

fn expected_scratch_bytes(scratch: &BuildScratch) -> usize {
    let c = scratch.capacities();
    c[0] * size_of::<u32>()
        + c[1] * size_of::<u32>()
        + c[2] * size_of::<u32>()
        + c[3] * size_of::<AkId>()
        + c[4] * size_of::<(u64, u32)>()
        + c[5] * size_of::<(AkId, AkNode)>()
        + c[6] * size_of::<u64>()
        + scratch.modal_keep.capacity() * size_of::<u64>()
        + scratch.remove_stack.capacity() * size_of::<AkId>()
}

fn ref_sync_modal_live(
    live_modal: &mut HashMap<u64, ModalLive>,
    live_sigs: &HashMap<u64, u64>,
    sent_top_ids: &FxHashSet<u64>,
    slots: &[Slot],
    modal_hidden_live: &[(u64, u64)],
    full: bool,
) {
    if full {
        live_modal.clear();
        for &(id, sig) in modal_hidden_live { live_modal.insert(id, ModalLive::Hidden(sig)); }
        return;
    }
    let mut keep = FxHashSet::default();
    for &(id, _) in modal_hidden_live {
        match live_modal.get(&id).copied() {
            Some(ModalLive::Hidden(_)) => { keep.insert(id); }
            Some(ModalLive::Muted(sig)) => {
                live_modal.insert(id, ModalLive::Hidden(sig)); keep.insert(id);
            }
            None => if let Some(prev) = live_sigs.get(&id).copied() {
                live_modal.insert(id, ModalLive::Hidden(prev)); keep.insert(id);
            },
        }
    }
    for s in slots {
        let id = s.id.0;
        let Some(entry) = live_modal.get(&id).copied() else { continue };
        let Some(cur) = s.live_sig else { continue };
        match entry {
            ModalLive::Hidden(prev) if cur == prev && !sent_top_ids.contains(&id) => {
                live_modal.insert(id, ModalLive::Muted(prev)); keep.insert(id);
            }
            ModalLive::Muted(prev) if cur == prev => { keep.insert(id); }
            _ => {}
        }
    }
    live_modal.retain(|id, _| keep.contains(id));
}

fn check_prune_parity(
    prints: &mut FxHashMap<AkId, u64>,
    subs: &mut FxHashMap<u64, Vec<AkId>>,
    live_slots: &mut FxHashSet<u64>,
    remove_stack: &mut Vec<AkId>,
    old_kids: Vec<AkId>,
    built: &[(AkId, AkNode)],
) {
    let mut ref_prints = prints.clone();
    let mut ref_subs = subs.clone();
    for &old_k in &old_kids {
        if !built.iter().skip(1).any(|(id, _)| *id == old_k) {
            let mut stack = vec![old_k];
            while let Some(id) = stack.pop() {
                ref_prints.remove(&id);
                if let Some(kids) = ref_subs.remove(&id.0) { stack.extend(kids); }
            }
        }
    }
    prune_stale_long_field_kids(prints, subs, live_slots, remove_stack, old_kids, built);
    assert!(live_slots.is_empty());
    assert!(remove_stack.is_empty());
    assert_eq!(*prints, ref_prints);
    assert_eq!(*subs, ref_subs);
}

#[test]
fn build_scratch_accounts_modal_keep_and_remove_stack() {
    let mut tree = A11yTree::default();
    let base_bytes = tree.heap_bytes();
    assert_eq!(tree.build_scratch.capacities(), [0; 7]);
    assert_eq!(tree.build_scratch.modal_keep.capacity(), 0);
    assert_eq!(tree.build_scratch.remove_stack.capacity(), 0);
    assert_eq!(tree.build_scratch.heap_bytes(), 0);
    assert!(!tree.build_scratch.is_oversized(0, 0, 0));

    for i in 0u64..64 { tree.build_scratch.modal_keep.insert(i); }
    for i in 0u64..32 { tree.build_scratch.remove_stack.push(AkId(i)); }
    let expected = expected_scratch_bytes(&tree.build_scratch);
    assert!(expected > 0);
    assert_eq!(tree.build_scratch.heap_bytes(), expected);
    assert_eq!(tree.heap_bytes(), base_bytes + expected);
    tree.sync_gauge();
    if procwatch::gauges_enabled() {
        assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
    }

    tree.build_scratch.rest();
    assert_eq!(tree.build_scratch.capacities(), [0; 7]);
    assert_eq!(tree.build_scratch.modal_keep.capacity(), 0);
    assert!(tree.build_scratch.modal_keep.is_empty());
    assert_eq!(tree.build_scratch.remove_stack.capacity(), 0);
    assert!(tree.build_scratch.remove_stack.is_empty());
    assert_eq!(tree.build_scratch.heap_bytes(), 0);
    assert_eq!(tree.heap_bytes(), base_bytes);
}

#[test]
fn build_scratch_is_oversized_and_shrink_covers_new_fields() {
    let mut tree = A11yTree::default();
    let spike = OVERSIZED_FLOOR + 128;

    for i in 0u64..(spike as u64) { tree.build_scratch.modal_keep.insert(i); }
    let mk_cap = tree.build_scratch.modal_keep.capacity();
    assert!(mk_cap > OVERSIZED_FLOOR);
    assert!(tree.build_scratch.is_oversized(0, 0, 0));
    assert!(!tree.build_scratch.is_oversized(0, 0, mk_cap));
    assert!(tree.is_oversized());

    tree.shrink_if_oversized(false);
    assert!(tree.build_scratch.modal_keep.is_empty());
    assert!(tree.build_scratch.modal_keep.capacity() <= hash_usable_cap(target_cap(0, 16)));
    assert!(!is_hash_oversized(tree.build_scratch.modal_keep.capacity(), 0, 16));
    assert!(!tree.build_scratch.is_oversized(0, 0, 0));
    assert!(!tree.is_oversized());

    tree.build_scratch.remove_stack.reserve(spike);
    tree.build_scratch.remove_stack.push(AkId(42));
    let rs_cap = tree.build_scratch.remove_stack.capacity();
    assert!(rs_cap > OVERSIZED_FLOOR);
    assert!(tree.build_scratch.is_oversized(0, 0, 0));
    assert!(!tree.build_scratch.is_oversized(0, rs_cap, 0));
    assert!(tree.is_oversized());

    tree.shrink_if_oversized(false);
    assert!(tree.build_scratch.remove_stack.is_empty());
    assert!(tree.build_scratch.remove_stack.capacity() <= target_cap(0, 64));
    assert!(!tree.is_oversized());
    assert_eq!(tree.build_scratch.heap_bytes(), expected_scratch_bytes(&tree.build_scratch));

    tree.rest();
    assert_eq!(tree.build_scratch.modal_keep.capacity(), 0);
    assert_eq!(tree.build_scratch.remove_stack.capacity(), 0);
    assert_eq!(tree.build_scratch.heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
    }
}

#[test]
fn sync_modal_live_empty_fast_path_and_reuse() {
    let mut tree = A11yTree::default();
    let mut keep = std::mem::take(&mut tree.build_scratch.modal_keep);
    let slots = [slot(10, Some(100)), slot(20, Some(200))];

    tree.sync_modal_live(walk_view(&slots, &[]), false, &mut keep);
    assert_eq!(keep.capacity(), 0);
    tree.sync_modal_live(walk_view(&slots, &[]), true, &mut keep);
    assert_eq!(keep.capacity(), 0);
    // Untracked hidden live ids leave `live_modal` empty without allocating `keep`.
    tree.sync_modal_live(walk_view(&slots, &[(99, 999)]), false, &mut keep);
    assert_eq!(keep.capacity(), 0);
    assert!(tree.live_modal.is_empty());

    tree.live_sigs.insert(10, 100);
    tree.live_sigs.insert(20, 200);
    tree.sync_modal_live(walk_view(&[], &[(10, 100), (20, 200), (99, 999)]), false, &mut keep);
    assert!(keep.is_empty());
    let warm_cap = keep.capacity();
    assert!(warm_cap > 0);
    assert_eq!(tree.live_modal.get(&10), Some(&ModalLive::Hidden(100)));
    assert_eq!(tree.live_modal.get(&20), Some(&ModalLive::Hidden(200)));
    assert!(tree.live_modal.get(&99).is_none());

    tree.sync_modal_live(walk_view(&[], &[(10, 100), (20, 200)]), false, &mut keep);
    assert_eq!(keep.capacity(), warm_cap);

    // Unchanged return -> `Muted`; changed return -> evicted; stale `keep` cleared.
    let returned = [slot(10, Some(100)), slot(20, Some(201)), slot(30, Some(300))];
    keep.insert(777);
    tree.sync_modal_live(walk_view(&returned, &[]), false, &mut keep);
    assert!(keep.is_empty());
    assert_eq!(keep.capacity(), warm_cap);
    assert_eq!(tree.live_modal.get(&10), Some(&ModalLive::Muted(100)));
    assert!(tree.live_modal.get(&20).is_none());
    assert!(tree.is_live_muted(AkId(10)));
    assert!(!tree.is_live_muted(AkId(20)));

    // Re-hide -> `Hidden`; already-sent return -> evicted; `full` replaces and clears.
    tree.sync_modal_live(walk_view(&[], &[(10, 100)]), false, &mut keep);
    assert_eq!(tree.live_modal.get(&10), Some(&ModalLive::Hidden(100)));
    tree.sent_top_ids.insert(10);
    tree.sync_modal_live(walk_view(&returned, &[]), false, &mut keep);
    assert!(tree.live_modal.is_empty());

    tree.sync_modal_live(walk_view(&[], &[(50, 500)]), true, &mut keep);
    assert_eq!(tree.live_modal.get(&50), Some(&ModalLive::Hidden(500)));
    keep.insert(888);
    tree.sync_modal_live(walk_view(&[], &[]), true, &mut keep);
    assert!(tree.live_modal.is_empty() && keep.is_empty());

    tree.build_scratch.modal_keep = keep;
    assert_eq!(tree.build_scratch.heap_bytes(), expected_scratch_bytes(&tree.build_scratch));
    tree.rest();
    assert_eq!(tree.build_scratch.modal_keep.capacity(), 0);
}

#[test]
fn sync_modal_live_and_has_live_modal_parity() {
    let mut tree = A11yTree::default();
    let mut ref_modal = HashMap::default();
    let mut keep = FxHashSet::default();
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;

    for _ in 0..200usize {
        tree.live_sigs.clear();
        tree.sent_top_ids.clear();
        let mut slots = Vec::new();
        let mut hidden = Vec::new();
        for id in 1u64..=12 {
            let r = next_u64(&mut rng);
            if r & 1 != 0 { tree.live_sigs.insert(id, (r >> 1) & 3); }
            if r & 8 != 0 { tree.sent_top_ids.insert(id); }
            if r & 16 != 0 { hidden.push((id, (r >> 5) & 3)); }
            slots.push(slot(id, (r & 128 != 0).then_some((r >> 8) & 3)));
        }
        let full = next_u64(&mut rng) & 7 == 0;
        ref_sync_modal_live(&mut ref_modal, &tree.live_sigs, &tree.sent_top_ids, &slots, &hidden, full);
        tree.sync_modal_live(walk_view(&slots, &hidden), full, &mut keep);
        assert!(keep.is_empty());
        assert_eq!(tree.live_modal, ref_modal);
        let has_live_modal = !tree.live_modal.is_empty();
        for s in &slots {
            assert_eq!(has_live_modal && tree.is_live_muted(s.id), tree.is_live_muted(s.id));
        }
    }
}

#[test]
fn remove_sent_subtree_nested_and_reuses_stack() {
    let mut prints = FxHashMap::default();
    let mut subs = FxHashMap::default();
    let mut stack = Vec::new();

    prints.insert(AkId(10), 1);
    prints.insert(AkId(777), 9);
    remove_sent_subtree(&mut prints, &mut subs, &mut stack, AkId(10));
    assert_eq!(stack.capacity(), 0);
    assert!(!prints.contains_key(&AkId(10)));

    for id in [1u64, 2, 3, 4, 5, 6, 100, 101] { prints.insert(AkId(id), id); }
    subs.insert(1, vec![AkId(2), AkId(3)]);
    subs.insert(2, vec![AkId(4), AkId(5)]);
    subs.insert(5, vec![AkId(6)]);
    subs.insert(100, vec![AkId(101)]);

    remove_sent_subtree(&mut prints, &mut subs, &mut stack, AkId(1));
    assert!(stack.is_empty());
    let warm_cap = stack.capacity();
    assert!(warm_cap > 0);
    for id in [1u64, 2, 3, 4, 5, 6] {
        assert!(!prints.contains_key(&AkId(id)) && !subs.contains_key(&id));
    }
    assert_eq!(prints.get(&AkId(100)), Some(&100));
    assert_eq!(subs[&100], [AkId(101)]);

    for id in [20u64, 21, 22] { prints.insert(AkId(id), id); }
    subs.insert(20, vec![AkId(21), AkId(22)]);
    stack.push(AkId(777));
    remove_sent_subtree(&mut prints, &mut subs, &mut stack, AkId(20));
    assert!(stack.is_empty() && stack.capacity() == warm_cap);
    assert_eq!(prints.get(&AkId(777)), Some(&9));
    assert!(!prints.contains_key(&AkId(20)) && !prints.contains_key(&AkId(22)));

    stack.push(AkId(777));
    remove_sent_subtree(&mut prints, &mut subs, &mut stack, AkId(101));
    assert!(stack.is_empty());
    assert_eq!(prints.get(&AkId(777)), Some(&9));
}

#[test]
fn prune_stale_long_field_kids_boundaries_and_parity() {
    let mut live_slots = FxHashSet::default();
    let mut remove_stack = Vec::new();
    assert_eq!(LONG_FIELD_HASH_THRESHOLD, 64);

    // `8 * 8 == 64` stays linear with zero `live_slots` allocation.
    let old_8: Vec<AkId> = (10u64..18).map(AkId).collect();
    let mut prints: FxHashMap<AkId, u64> = old_8.iter().map(|&id| (id, id.0)).collect();
    let mut subs = FxHashMap::default();
    check_prune_parity(&mut prints, &mut subs, &mut live_slots, &mut remove_stack, old_8, &make_built(&[10, 12, 14, 16, 20, 21, 22, 23]));
    assert_eq!(live_slots.capacity(), 0);

    // `5 * 13 == 65` switches to the pooled hash path and excludes `built[0]`.
    let old_5: Vec<AkId> = [1u64, 10, 11, 999_999, 12].into_iter().map(AkId).collect();
    let built_13 = make_built(&[10, 12, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]);
    let mut prints: FxHashMap<AkId, u64> = old_5.iter().map(|&id| (id, id.0)).collect();
    check_prune_parity(&mut prints, &mut subs, &mut live_slots, &mut remove_stack, old_5, &built_13);
    assert!(live_slots.capacity() >= 13);
    assert!(!prints.contains_key(&AkId(1)));

    // Stale `live_slots` entry is cleared before lookup on `50 * 50`, and capacity is reused.
    let old_50: Vec<AkId> = (100u64..150).map(AkId).collect();
    let new_50: Vec<u64> = (125u64..175).collect();
    let built_50 = make_built(&new_50);
    let mut prints: FxHashMap<AkId, u64> = (100u64..150).map(|i| (AkId(i), i)).collect();
    prints.insert(AkId(500), 500);
    subs.insert(105, vec![AkId(500)]);
    live_slots.insert(100);
    check_prune_parity(&mut prints, &mut subs, &mut live_slots, &mut remove_stack, old_50.clone(), &built_50);
    let warm_live = live_slots.capacity();
    assert!(warm_live >= 50 && !prints.contains_key(&AkId(100)) && !prints.contains_key(&AkId(500)));
    check_prune_parity(&mut prints, &mut subs, &mut live_slots, &mut remove_stack, old_50, &built_50);
    assert_eq!(live_slots.capacity(), warm_live);

    // Empty/singleton `built`, empty `old_kids`, duplicates, and random sweep straddling 64.
    let mut rng = 0xD1B5_4A32_D192_ED03u64;
    for case in 0..100usize {
        let (n_old, n_new) = match case {
            0 => (0, 0), 1 | 7 => (5, 0), 2 => (0, 20), 3 => (1, 64), 4 => (64, 1),
            5 => (1, 65), 6 => (65, 1),
            _ => ((next_u64(&mut rng) % 18) as usize, (next_u64(&mut rng) % 18) as usize),
        };
        let old_kids: Vec<AkId> = (0..n_old).map(|_| AkId(1 + (next_u64(&mut rng) % 24))).collect();
        let new_ids: Vec<u64> = (0..n_new).map(|_| 1 + (next_u64(&mut rng) % 24)).collect();
        let built = if case == 1 { Vec::new() } else { make_built(&new_ids) };
        let mut prints: FxHashMap<AkId, u64> = (1u64..=30).map(|id| (AkId(id), id)).collect();
        let mut subs = FxHashMap::default();
        prints.insert(AkId(900), 900);
        subs.insert(7, vec![AkId(900)]);
        check_prune_parity(&mut prints, &mut subs, &mut live_slots, &mut remove_stack, old_kids, &built);
    }
}

#[test]
fn is_sticky_elem_matches_non_monotonic_slots_in_dfs_order() {
    use super::super::update::is_sticky_elem;
    use crate::dirty::{DfsMap, DfsMapBuilder};

    // Identity DFS map: linear (<= 8) and binary-search (> 8) branches.
    let mut d2s = Vec::new();
    let mut s2d = Vec::new();
    let mut b = DfsMapBuilder::start(&mut d2s, &mut s2d, 20, 20);
    for slot in 0..20 {
        b.push(slot);
    }
    let identity = b.finish();
    assert!(identity);
    let id_map = DfsMap::new(&d2s, &s2d, identity);
    let small: Vec<(usize, [f64; 2])> = [2, 5, 9, 14].into_iter().map(|s| (s, [0.0, 0.0])).collect();
    let large_id: Vec<(usize, [f64; 2])> =
        [1, 3, 4, 6, 8, 10, 12, 13, 15, 17, 19].into_iter().map(|s| (s, [0.0, 0.0])).collect();
    for slot in 0..24 {
        assert_eq!(is_sticky_elem(&small, id_map, slot), small.iter().any(|&(s, _)| s == slot));
        assert_eq!(
            is_sticky_elem(&large_id, id_map, slot),
            large_id.iter().any(|&(s, _)| s == slot)
        );
    }

    // Non-identity sparse DFS map: newly inserted popover/select slots (20..30) precede
    // existing sibling slots (16..19) in DFS order while slots 1..4 and 11..13 remain free holes.
    let dfs_order = [0usize, 5, 10, 14, 15, 20, 21, 22, 23, 24, 25, 26, 27, 16, 17, 18, 19];
    let slot_cap = 32;
    let mut b = DfsMapBuilder::start(&mut d2s, &mut s2d, slot_cap, dfs_order.len());
    for &slot in &dfs_order {
        b.push(slot);
    }
    let identity = b.finish();
    assert!(!identity);
    let sparse_map = DfsMap::new(&d2s, &s2d, identity);

    // Sticky slice in DFS order with > 8 entries and non-monotonic slot indices.
    let sticky: Vec<(usize, [f64; 2])> = [10, 14, 15, 20, 21, 22, 23, 24, 25, 26, 16, 17, 18]
        .into_iter()
        .map(|s| (s, [0.0, 0.0]))
        .collect();
    assert!(sticky.len() > 8);
    assert!(!sticky.is_sorted_by_key(|&(si, _)| si));
    for slot in 0..slot_cap + 4 {
        let expected = sticky.iter().any(|&(s, _)| s == slot);
        assert_eq!(
            is_sticky_elem(&sticky, sparse_map, slot),
            expected,
            "slot {slot} lookup must match linear membership"
        );
    }
}
