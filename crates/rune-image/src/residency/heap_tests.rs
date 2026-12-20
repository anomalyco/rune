//! Unit and differential tests for [`super::heap::IndexedMinHeap`] and [`super::heap::HeadArena`].

use std::collections::BTreeMap;
use std::sync::Weak;

use super::heap::{HeadArena, IndexedMinHeap, LruKey, NO_HEAP};
use super::{HeadKey, HeadRecord, HeadState, SmallAtlasSet};

fn assert_heap_invariants(heap: &IndexedMinHeap, positions: &[u32], expected: &BTreeMap<LruKey, u32>) {
    let entries = heap.as_slice();
    assert_eq!(entries.len(), expected.len());
    for (idx, &(key, slot)) in entries.iter().enumerate() {
        assert_eq!(positions[slot as usize] as usize, idx);
        assert_eq!(expected.get(&key), Some(&slot));
        if idx > 0 {
            let parent = (idx - 1) / 2;
            assert!(entries[parent].0 <= key);
        }
    }
    let mut in_heap = vec![false; positions.len()];
    for &(_, slot) in entries {
        in_heap[slot as usize] = true;
    }
    for (slot, &pos) in positions.iter().enumerate() {
        if !in_heap[slot] {
            assert_eq!(pos, NO_HEAP);
        }
    }
    let expected_min = expected.first_key_value().map(|(_, &slot)| slot);
    assert_eq!(heap.peek_slot(), expected_min);
}

fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn indexed_min_heap_edge_cases_and_invariants() {
    let mut heap = IndexedMinHeap::default();
    let mut pos = [NO_HEAP; 4];
    let mut model = BTreeMap::new();

    assert_eq!(heap.peek_slot(), None);
    assert_eq!(heap.pop(|s, p| pos[s as usize] = p), None);
    heap.remove(NO_HEAP, |s, p| pos[s as usize] = p);
    heap.remove(99, |s, p| pos[s as usize] = p);
    heap.update_key(NO_HEAP, (1, 1, 1), |s, p| pos[s as usize] = p);
    heap.update_key(99, (1, 1, 1), |s, p| pos[s as usize] = p);

    for (slot, touch) in [(0u32, 30u64), (1, 10), (2, 20), (3, 40)] {
        let key = (touch, u64::from(slot), 1);
        heap.push(key, slot, |s, p| pos[s as usize] = p);
        model.insert(key, slot);
        assert_heap_invariants(&heap, &pos, &model);
    }

    // Equal-key update is a no-op; decrease and increase both maintain heap order.
    heap.update_key(pos[2], (20, 2, 1), |s, p| pos[s as usize] = p);
    assert_heap_invariants(&heap, &pos, &model);

    model.remove(&(40, 3, 1));
    model.insert((5, 3, 1), 3);
    heap.update_key(pos[3], (5, 3, 1), |s, p| pos[s as usize] = p);
    assert_heap_invariants(&heap, &pos, &model);

    model.remove(&(5, 3, 1));
    model.insert((50, 3, 1), 3);
    heap.update_key(pos[3], (50, 3, 1), |s, p| pos[s as usize] = p);
    assert_heap_invariants(&heap, &pos, &model);

    // Removing a middle element and the last element keeps all back-indices valid.
    model.remove(&(20, 2, 1));
    heap.remove(pos[2], |s, p| pos[s as usize] = p);
    assert_eq!(pos[2], NO_HEAP);
    assert_heap_invariants(&heap, &pos, &model);

    let &(last_key, last_slot) = heap.as_slice().last().expect("non-empty");
    model.remove(&last_key);
    heap.remove(pos[last_slot as usize], |s, p| pos[s as usize] = p);
    assert_eq!(pos[last_slot as usize], NO_HEAP);
    assert_heap_invariants(&heap, &pos, &model);

    heap.clear();
    assert!(heap.as_slice().is_empty());
}

#[test]
fn indexed_min_heap_matches_btreemap_under_random_ops_and_skips() {
    const SLOTS: usize = 64;
    let mut heap = IndexedMinHeap::default();
    let mut pos = vec![NO_HEAP; SLOTS];
    let mut slot_keys: Vec<Option<LruKey>> = vec![None; SLOTS];
    let mut model: BTreeMap<LruKey, u32> = BTreeMap::new();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut clock = 1u64;

    for _ in 0..5_000 {
        let op = next_rand(&mut seed) % 10;
        let slot_idx = usize::try_from(next_rand(&mut seed) % (SLOTS as u64)).expect("slot fits");
        let slot = u32::try_from(slot_idx).expect("slot fits in u32");
        if op < 3 {
            clock += 1;
            let key = (clock, u64::from(slot), 7);
            if let Some(old) = slot_keys[slot_idx].replace(key) {
                model.remove(&old);
                model.insert(key, slot);
                heap.update_key(pos[slot_idx], key, |s, p| pos[s as usize] = p);
            } else {
                model.insert(key, slot);
                heap.push(key, slot, |s, p| pos[s as usize] = p);
            }
        } else if op < 5 {
            if let Some(old) = slot_keys[slot_idx] {
                let touch = next_rand(&mut seed) % (clock + 5);
                let key = (touch, u64::from(slot), 7);
                slot_keys[slot_idx] = Some(key);
                model.remove(&old);
                model.insert(key, slot);
                heap.update_key(pos[slot_idx], key, |s, p| pos[s as usize] = p);
            }
        } else if op < 7 {
            if let Some(old) = slot_keys[slot_idx].take() {
                model.remove(&old);
                heap.remove(pos[slot_idx], |s, p| pos[s as usize] = p);
                assert_eq!(pos[slot_idx], NO_HEAP);
            }
        } else if op < 9 {
            let got = heap.pop(|s, p| pos[s as usize] = p);
            let want = model.pop_first();
            assert_eq!(got, want);
            if let Some((_, popped)) = got {
                slot_keys[popped as usize] = None;
                assert_eq!(pos[popped as usize], NO_HEAP);
            }
        } else {
            let skip_mask = next_rand(&mut seed);
            let want_victim = model
                .iter()
                .find(|&(_, &s)| (skip_mask & (1u64 << (s as usize))) == 0)
                .map(|(&k, &s)| (k, s));
            let mut skipped = Vec::new();
            let mut got_victim = None;
            while let Some((k, s)) = heap.pop(|sl, p| pos[sl as usize] = p) {
                if (skip_mask & (1u64 << (s as usize))) != 0 {
                    skipped.push((k, s));
                } else {
                    got_victim = Some((k, s));
                    break;
                }
            }
            for (k, s) in skipped {
                heap.push(k, s, |sl, p| pos[sl as usize] = p);
            }
            assert_eq!(got_victim, want_victim);
            if let Some((k, s)) = got_victim {
                model.remove(&k);
                slot_keys[s as usize] = None;
                assert_eq!(pos[s as usize], NO_HEAP);
            }
        }
        assert_heap_invariants(&heap, &pos, &model);
    }
}

fn dummy_record(bytes: u64, state: HeadState) -> HeadRecord {
    HeadRecord {
        generation: 1,
        alloc_id: 1,
        bytes,
        last_touch: 1,
        heap_pos: NO_HEAP,
        state,
        live: Weak::new(),
        drawn_this_frame: SmallAtlasSet::default(),
        pinned_for_submit: SmallAtlasSet::default(),
        shown_last_frame: SmallAtlasSet::default(),
        control: None,
        supports_purgeable: false,
        mock_purged: false,
    }
}

#[test]
fn head_arena_recycles_freed_slots_and_preserves_index() {
    let mut arena = HeadArena::default();
    let k0 = HeadKey { scope: 1, source_id: 10 };
    let k1 = HeadKey { scope: 1, source_id: 20 };
    let k2 = HeadKey { scope: 2, source_id: 10 };

    let s0 = arena.insert(k0, dummy_record(100, HeadState::Resident));
    let s1 = arena.insert(k1, dummy_record(200, HeadState::Volatile));
    assert_eq!((s0, s1), (0, 1));
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.slot_of(&k0), Some(0));
    assert_eq!(arena.get(&k1).map(|r| r.bytes), Some(200));

    let removed = arena.remove_slot(s0).expect("removed slot 0");
    assert_eq!(removed.0, k0);
    assert_eq!(arena.slot_of(&k0), None);
    assert!(arena.get_slot_opt(s0).is_none());
    assert!(arena.remove_slot(s0).is_none());
    assert_eq!(arena.len(), 1);

    let s2 = arena.insert(k2, dummy_record(300, HeadState::Resident));
    assert_eq!(s2, s0);
    assert_eq!(arena.slot_of(&k2), Some(s0));
    assert_eq!(arena.len(), 2);

    arena.get_mut(&k2).expect("k2").bytes = 350;
    for rec in arena.values_mut() {
        rec.generation += 1;
    }
    let collected: Vec<(HeadKey, u64, u64)> =
        arena.iter().map(|(&k, r)| (k, r.bytes, r.generation)).collect();
    assert_eq!(collected.len(), 2);
    assert!(collected.contains(&(k2, 350, 2)));
    assert!(collected.contains(&(k1, 200, 2)));

    let drained = arena.drain_records().count();
    assert_eq!(drained, 2);
    assert_eq!(arena.len(), 0);
    assert_eq!(arena.slot_of(&k1), None);

    arena.insert(k0, dummy_record(50, HeadState::Resident));
    arena.clear();
    assert_eq!(arena.len(), 0);
}
