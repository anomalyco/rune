//! Unit tests for collision-resistant stable path-hash `Tape` keying across remounts/tab switches,
//! historical `.runecap` capture ID stability, and physical `heap_bytes()` budget enforcement.

use std::collections::{BTreeMap, VecDeque};

use super::capture::{CaptureIdTable, CaptureOptions, CaptureRecorder, prepare_from_runtime};
use super::tape::ring::CHUNK_SIZE;
use super::tape::{
    DeltaRing, FIELDS, FrameClock, MASK_BITS, Mark, REWIND_GAUGE, StableKey, Tape, quantize,
};
use super::*;
use crate::{Color, Cx, El, Env, Runtime, col, el};

#[test]
fn stable_key_hashes_paths_separates_empty_fallback_and_handles_primary_collisions() {
    let a1 = StableKey::for_path("root/tabs/tab-0/row-4", 10);
    let a2 = StableKey::for_path("root/tabs/tab-0/row-4", 99_999);
    let b = StableKey::for_path("root/tabs/tab-1/row-4", 10);
    let c = StableKey::for_path("root/tabs/tab-0/row-5", 10);

    assert_eq!(a1, a2, "same non-empty path must ignore transient NodeId");
    assert_ne!(a1, b);
    assert_ne!(a1, c);
    assert_ne!(b, c);

    // Top two bits are `00` for path hashes, `10` for empty-path NodeId fallbacks, and `11` for
    // synthetic capture IDs — three completely disjoint domains.
    const TAG_MASK: u64 = 0b11u64 << 62;
    assert_eq!(a1.primary & TAG_MASK, 0);
    assert_eq!(b.primary & TAG_MASK, 0);

    let fb0 = StableKey::for_path("", 0);
    let fb1 = StableKey::for_path("", 1);
    let fb2 = StableKey::for_path("", 2);
    assert_eq!(fb0.primary & TAG_MASK, 0b10u64 << 62);
    assert_eq!(fb1.primary & TAG_MASK, 0b10u64 << 62);
    assert_ne!(fb1, fb2);
    assert_ne!(fb1, a1);
    assert_eq!(fb1.legacy_id(), 1);

    let synth = StableKey::synthetic(1);
    assert_eq!(synth.primary & TAG_MASK, 0b11u64 << 62);
    assert_ne!(synth, fb1);
    assert_ne!(synth, a1);

    // Synthetic primary-hash collision with distinct secondary digests must never merge in Tape
    // or CaptureIdTable, and `scrub_key_name` / `lookup_present_slot` must stay isolated.
    let col_a = StableKey {
        primary: 0x0000_1234_5678_9abc,
        secondary: 0x1111_2222_3333_4444,
    };
    let col_b = StableKey {
        primary: 0x0000_1234_5678_9abc,
        secondary: 0x5555_6666_7777_8888,
    };
    let qa = quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    let qb = quantize([40.0, 80.0, 120.0, 24.0], 0.5);

    let mut t = Tape::new(Rewind::DEFAULT_WINDOW_SECS, Rewind::DEFAULT_MAX_BYTES);
    t.begin(0.0, (400.0, 300.0));
    t.sample_tagged_str(col_a, qa, false, None, || "path-alpha");
    t.sample_tagged_str(col_b, qb, false, None, || "path-beta");
    t.end_for(1);

    assert_eq!(
        t.names.len(),
        2,
        "primary-hash collision must allocate two distinct slots"
    );
    let slot_a = t.lookup_present_slot(col_a).expect("slot a");
    let slot_b = t.lookup_present_slot(col_b).expect("slot b");
    assert_ne!(slot_a, slot_b);
    assert_eq!(t.names[slot_a as usize], "path-alpha");
    assert_eq!(t.names[slot_b as usize], "path-beta");

    t.scrub_key_name(col_a);
    assert_eq!(t.names[slot_a as usize], "");
    assert_eq!(t.names[slot_b as usize], "path-beta");

    let mut cids = CaptureIdTable::default();
    assert_ne!(cids.intern_key(col_a), cids.intern_key(col_b));
}

#[test]
fn tab_switches_minting_fresh_node_ids_reuse_tape_entries_with_zero_dup_dyn_allocs() {
    const TABS: usize = 7;
    const PER_TAB: usize = 50;
    let paths: Vec<Vec<String>> = (0..TABS)
        .map(|tab| {
            (0..PER_TAB)
                .map(|i| format!("root/workspace/tab-{tab}/message-row-{i}"))
                .collect()
        })
        .collect();
    let keys: Vec<Vec<String>> = (0..TABS)
        .map(|tab| {
            (0..PER_TAB)
                .map(|i| format!("tab-{tab}-message-row-{i}"))
                .collect()
        })
        .collect();

    let mut t = Tape::new(Rewind::DEFAULT_WINDOW_SECS, Rewind::DEFAULT_MAX_BYTES);
    let mut dyn_calls = 0usize;
    let mut next_node_id = 1_000u64;

    // Visit all 7 tabs once, then switch 43 more times (50 total switches) minting brand-new
    // transient NodeIds on every single tab re-entry.
    for switch in 0..50usize {
        let tab = switch % TABS;
        let now = switch as f64 * 0.1;
        t.begin(now, (1280.0, 800.0));
        for i in 0..PER_TAB {
            let nid = next_node_id;
            next_node_id += 1;
            let stable_key = StableKey::for_path(&paths[tab][i], nid);
            let q = quantize([16.0, (i as f32) * 28.0, 600.0, 24.0], 1.0);
            t.sample_tagged_str(stable_key, q, false, None, || {
                dyn_calls += 1;
                keys[tab][i].as_str()
            });
        }
        t.end_for(1);

        if switch == TABS - 1 {
            assert_eq!(t.names.len(), TABS * PER_TAB);
            assert_eq!(dyn_calls, TABS * PER_TAB);
        }
    }

    // Subsequent 43 tab switches must allocate ZERO duplicate TapeName::Dyn slots while entries
    // remain interned.
    assert_eq!(
        t.names.len(),
        TABS * PER_TAB,
        "repeated tab switches must reuse stable-path Tape entries"
    );
    assert_eq!(
        dyn_calls,
        TABS * PER_TAB,
        "zero duplicate TapeName::Dyn allocations after initial tab visit"
    );

    // Consecutive-frame NodeId replacement for the same stable path must emit ZERO delta bytes
    // when unchanged and record a clean move/jump (never a false disappear/reappear) when moved.
    let active_tab = 49 % TABS;
    let ring_before = t.ring.len();
    t.begin(5.0, (1280.0, 800.0));
    for i in 0..PER_TAB {
        let nid = next_node_id;
        next_node_id += 1;
        let stable_key = StableKey::for_path(&paths[active_tab][i], nid);
        let q = quantize([16.0, (i as f32) * 28.0, 600.0, 24.0], 1.0);
        t.sample_tagged_str(stable_key, q, false, None, || {
            panic!("already-interned path must not re-evaluate dynamic name")
        });
    }
    t.end_for(1);
    assert_eq!(
        t.ring.len(),
        ring_before,
        "unchanged element with fresh NodeId at same path must emit zero delta bytes"
    );

    // Move element 0 by 12 pt while minting yet another fresh NodeId: Clip must report a single
    // move with `before.is_some()` and `after.is_some()`, preserving immutable `stable_key`.
    let moved_key = StableKey::for_path(&paths[active_tab][0], next_node_id);
    t.begin(5.02, (1280.0, 800.0));
    for i in 0..PER_TAB {
        let nid = next_node_id + i as u64;
        let y = if i == 0 { 12.0 } else { (i as f32) * 28.0 };
        let stable_key = StableKey::for_path(&paths[active_tab][i], nid);
        let q = quantize([16.0, y, 600.0, 24.0], 1.0);
        t.sample_tagged_str(stable_key, q, false, None, || unreachable!());
    }
    t.end_for(1);

    let clip = Clip::from_tape(&t);
    let last_changes = clip.changes(clip.len() - 1);
    assert_eq!(last_changes.len(), 1);
    assert!(last_changes[0].before.is_some());
    assert!(last_changes[0].after.is_some());
    assert!(
        !last_changes[0].jump,
        "final frame has no following frame to confirm a single-frame jump"
    );
    assert_eq!(clip.stable_key(last_changes[0].id), Some(moved_key));

    // Once a stationary follow-up frame confirms it did not keep moving smoothly, the 12 pt step
    // is flagged as a single-frame jump while keeping the same immutable `stable_key`.
    assert!(t.record_unchanged(1, 5.04, (1280.0, 800.0)));
    let settled = Clip::from_tape(&t);
    let moved_changes = settled.changes(settled.len() - 2);
    assert_eq!(moved_changes.len(), 1);
    assert!(moved_changes[0].jump);
    assert_eq!(settled.stable_key(moved_changes[0].id), Some(moved_key));
}

#[test]
fn runtime_tab_switches_preserve_historical_runecap_ids_across_remounts() {
    struct TabState {
        active_tab: usize,
        rewind: Rewind,
    }

    fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
        let mut pane = col()
            .key(format!("tab-pane-{}", s.active_tab))
            .size(320.0, 240.0);
        for row in 0..12usize {
            let mut item = el()
                .key(format!("tab-{}-row-{row}", s.active_tab))
                .size(280.0, 16.0)
                .fill(Color::WHITE);
            if s.active_tab == 0 && row == 0 {
                item = item.trace_name("tab0_anchor_row");
            }
            pane = pane.child(item);
        }
        col().key("root").size(320.0, 240.0).child(pane)
    }

    let mut rt = Runtime::new(
        TabState {
            active_tab: 0,
            rewind: Rewind::new(),
        },
        tab_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let mut recorder = CaptureRecorder::default();

    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
    recorder.record_semantic(&rt);

    let find_node_id = |rt: &Runtime<TabState>, key: &str| {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.id.0)
            .unwrap_or_else(|| panic!("missing live node for key {key}"))
    };
    let initial_tab0_row0_id = find_node_id(&rt, "tab-0-row-0");

    // Switch to tab 1 and tab 2, recording real semantic deltas as tab 0 unmounts.
    for tab in [1usize, 2usize] {
        rt.update(|s, tx| {
            s.active_tab = tab;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        recorder.record_semantic(&rt);
    }

    let names_after_all_tabs = rt.state.rewind.lock().names.len();
    let name_heap_after_all_tabs = rt.state.rewind.lock().name_heap_bytes();

    // Switch back and forth 18 more times (landing on tab 0 at step 17), recording deltas.
    for step in 0..18usize {
        let tab = (step + 1) % 3;
        rt.update(|s, tx| {
            s.active_tab = tab;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        recorder.record_semantic(&rt);
    }
    assert_eq!(rt.state.active_tab, 0);

    let remounted_tab0_row0_id = find_node_id(&rt, "tab-0-row-0");
    assert_ne!(
        remounted_tab0_row0_id, initial_tab0_row0_id,
        "prune_path_ids across tab switches must have minted a fresh NodeId"
    );
    assert_eq!(
        rt.state.rewind.lock().names.len(),
        names_after_all_tabs,
        "tab switches minting fresh NodeIds must not grow Tape::names"
    );
    assert_eq!(
        rt.state.rewind.lock().name_heap_bytes(),
        name_heap_after_all_tabs,
        "tab switches minting fresh NodeIds must incur zero duplicate TapeName::Dyn allocations"
    );

    // Real populated CaptureRecorder with historical semantic deltas: the anchor row must keep
    // the EXACT same capture-local ID across live `semantic.nodes`, `timeline_elements`, the
    // earliest historical unmount delta (`removed`), and the remount deltas (`added`).
    let cap = prepare_from_runtime(&rt, Some(&recorder), 22, &CaptureOptions::default());
    let sem_id = cap
        .semantic
        .nodes
        .iter()
        .find(|n| n.static_name.as_deref() == Some("tab0_anchor_row"))
        .expect("semantic tab0_anchor_row")
        .id;
    let tl_id = cap
        .timeline_elements
        .iter()
        .find(|e| e.static_name.as_deref() == Some("tab0_anchor_row"))
        .expect("timeline tab0_anchor_row")
        .id;
    assert_eq!(sem_id, tl_id);

    assert!(
        !cap.semantic_deltas.is_empty(),
        "expected recorded historical semantic deltas across tab switches"
    );
    assert!(
        cap.semantic_deltas[0].removed.contains(&sem_id),
        "first unmount delta must reference the exact same capture-local ID {sem_id}"
    );
    let remount_added_ids: Vec<u32> = cap
        .semantic_deltas
        .iter()
        .flat_map(|d| d.added.iter())
        .filter(|n| n.static_name.as_deref() == Some("tab0_anchor_row"))
        .map(|n| n.id)
        .collect();
    assert!(
        !remount_added_ids.is_empty() && remount_added_ids.iter().all(|&id| id == sem_id),
        "every historical remount delta must keep stable capture-local ID {sem_id}: {remount_added_ids:?}"
    );
}

#[test]
fn physical_heap_eviction_bounds_equal_size_churn_preserves_history_and_never_loops() {
    // 1. Equal-size ephemeral churn (150 elements replaced by 150 brand-new elements every frame,
    //    so `live_base_count` stays flat at 170) under a 256 KiB physical cap (sized for the raised
    //    256-slot compaction batch so 2+ frames survive without draining to a single frame).
    let max_bytes = 256 * 1024usize;
    let mut t = Tape::new(Rewind::DEFAULT_WINDOW_SECS, max_bytes);
    let mut expected_steady: BTreeMap<StableKey, Q> = BTreeMap::new();

    for frame in 0..120u32 {
        let now = f64::from(frame) * (1.0 / 60.0);
        t.begin(now, (1280.0, 800.0));

        for i in 1..=20u64 {
            let q = quantize(
                [
                    (i as f32) * 20.0 + (frame as f32) * 0.5,
                    (frame as f32) * 1.25,
                    60.0,
                    20.0,
                ],
                1.0,
            );
            let path = format!("root/steady-bar/item-{i}");
            let key = StableKey::for_path(&path, i);
            t.sample_tagged_str(key, q, false, None, || path.as_str());
            expected_steady.insert(key, q);
        }

        for j in 0..150u64 {
            let nid = 10_000 + u64::from(frame) * 1_000 + j;
            let path = format!("root/ephemeral-stream/frame-{frame}/long-dynamic-row-key-{j}");
            let key = StableKey::for_path(&path, nid);
            let q = quantize([(j as f32) * 8.0, (frame as f32) * 2.0, 120.0, 24.0], 0.9);
            t.sample_tagged_str(key, q, false, None, || path.as_str());
        }

        t.end_for(1);

        assert!(
            t.heap_bytes() <= max_bytes,
            "frame {frame}: physical heap_bytes {} exceeded cap {max_bytes}",
            t.heap_bytes()
        );
        if frame >= 1 {
            assert!(
                t.frames.len() > 1,
                "frame {frame}: equal-size churn must compact dead IDs instead of draining to 1 frame"
            );
            assert!(
                t.next_present_capacity() >= 170,
                "frame {frame}: active scratch `next_present` must not thrash below active count"
            );
        }
        if procwatch::gauges_enabled() {
            assert_eq!(t.gauge_bytes(), t.heap_bytes());
            assert!(REWIND_GAUGE.get() >= t.heap_bytes() as i64);
        }
    }

    assert!(
        t.names.len() < 2_000,
        "evict compaction must keep interned table bounded under churn, got {}",
        t.names.len()
    );
    assert!(t.evicted_frames > 0);

    // Frozen clip from the churned tape must still decode the final frame's steady elements cleanly.
    let clip = Clip::from_tape(&t);
    let last_frame = clip.frame(clip.len() - 1);
    let last_by_key: BTreeMap<StableKey, Shot> = last_frame
        .into_iter()
        .filter_map(|(cid, shot)| clip.stable_key(cid).map(|k| (k, shot)))
        .collect();
    for (&key, q) in &expected_steady {
        assert_eq!(
            last_by_key.get(&key),
            Some(&Shot::of(q)),
            "steady element must match exact final Shot after budget compaction"
        );
    }

    // 2. Frame-mark VecDeque capacity growth under a tight physical cap preserves kept frames
    //    instead of draining the ring down to 1 frame.
    let tight_budget = 24 * 1024usize;
    let mut tight = Tape::new(Rewind::DEFAULT_WINDOW_SECS, tight_budget);
    for frame in 0..600u32 {
        tight.begin(f64::from(frame) * (1.0 / 60.0), (400.0, 300.0));
        for i in 1..=4u64 {
            let q = quantize([(frame % 60) as f32, (i as f32) * 24.0, 80.0, 20.0], 1.0);
            tight.sample_tagged(i, q, false, Some("tight_row"), || unreachable!());
        }
        tight.end_for(1);
        assert!(
            tight.heap_bytes() <= tight_budget,
            "frame {frame}: heap_bytes {} > tight_budget {tight_budget}",
            tight.heap_bytes()
        );
    }
    assert!(
        tight.frames.len() > 100,
        "shrinking VecDeque slack during eviction must preserve kept frames, got {}",
        tight.frames.len()
    );

    // 3. Zero and sub-chunk budgets never loop infinitely, keep 1 frame, and preserve reusable
    //    `frames` capacity floor (`>= 16`) instead of collapsing to 0 every frame.
    for tiny in [0usize, 64usize] {
        let mut zero_cap = Tape::new(Rewind::DEFAULT_WINDOW_SECS, tiny);
        for frame in 0..16u32 {
            zero_cap.begin(f64::from(frame) * 0.016, (320.0, 200.0));
            let nid = u64::from(frame) + 1;
            let q = quantize([frame as f32, 0.0, 40.0, 20.0], 1.0);
            zero_cap.sample_tagged(nid, q, false, None, || format!("tiny-budget-node-{frame}"));
            zero_cap.end_for(1);
            assert_eq!(zero_cap.frames.len(), 1);
        }
        assert!(zero_cap.record_unchanged(1, 0.5, (320.0, 200.0)));
        assert_eq!(zero_cap.frames.len(), 1);
    }
}

#[test]
fn shrink_deque_hysteresis_keeps_headroom_and_push_frame_reuses_expired_slots() {
    let q = quantize([10.0, 20.0, 60.0, 20.0], 1.0);
    let mark_bytes = std::mem::size_of::<Mark>();

    // 1. `Tape::frames` shrinks only past 2x `max(len, 16)` and keeps 1.25x growth headroom, so
    //    subsequent pushes stay on the same backing buffer without frame-by-frame sawtooth.
    let mut t = Tape::new(30.0, 1 << 20);
    t.begin(0.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("steady"), || unreachable!());
    t.end_for(1);
    for step in 1..200u32 {
        assert!(t.record_unchanged(1, f64::from(step) * 0.01, (400.0, 300.0)));
    }
    t.frames.reserve(600);
    let inflated_cap = t.frames.capacity();
    assert!(inflated_cap >= 800);
    let non_frames = t.heap_bytes() - inflated_cap * mark_bytes;
    t.max_bytes = non_frames + 300 * mark_bytes;

    assert!(t.record_unchanged(1, 2.00, (400.0, 300.0)));
    assert_eq!(t.frames.len(), 201);
    let shrunk_cap = t.frames.capacity();
    assert!(
        shrunk_cap >= 201 + 201 / 4,
        "frames shrink must preserve 1.25x headroom, got {shrunk_cap}"
    );
    assert!(
        shrunk_cap < inflated_cap && shrunk_cap <= 300,
        "frames shrink must release >2x slack ({inflated_cap} -> {shrunk_cap})"
    );
    assert!(t.heap_bytes() <= t.max_bytes);
    for step in 201..241u32 {
        assert!(t.record_unchanged(1, f64::from(step) * 0.01, (400.0, 300.0)));
        assert_eq!(
            t.frames.capacity(),
            shrunk_cap,
            "step {step}: growth within 1.25x headroom must not reallocate frames"
        );
    }

    // 2. `FrameClock::shrink_hysteresis` keeps 1.25x headroom (floor 4).
    let anchor_bytes = std::mem::size_of::<(u64, f64)>();
    let mut clock = FrameClock::default();
    let mut marks = VecDeque::new();
    for k in 0..51u64 {
        let dt_us = clock.push((k as f64) * 5_000.0, marks.is_empty());
        marks.push_back(Mark { dt_us, byte_len: 0 });
    }
    assert_eq!(clock.anchor_count(), 50);
    let peak_anchor_cap = clock.heap_bytes() / anchor_bytes;
    for _ in 0..40 {
        assert!(marks.pop_front().is_some());
        clock.on_pop_front(marks.front_mut());
    }
    assert_eq!(clock.anchor_count(), 10);
    clock.shrink_hysteresis();
    let shrunk_anchor_cap = clock.heap_bytes() / anchor_bytes;
    assert!(
        shrunk_anchor_cap >= 10 + 10 / 4,
        "clock shrink must keep 1.25x headroom, got {shrunk_anchor_cap}"
    );
    assert!(
        shrunk_anchor_cap < peak_anchor_cap,
        "clock shrink must reduce capacity ({peak_anchor_cap} -> {shrunk_anchor_cap})"
    );

    // 3. `DeltaRing::shrink_chunk_table_hysteresis` keeps 1.25x headroom across 25% growth.
    let mut ring = DeltaRing::new();
    for _ in 0..(33 * CHUNK_SIZE) {
        ring.push_entry(0, 0, &[0; FIELDS]);
    }
    ring.drain_decode_prefix(25 * CHUNK_SIZE, |_, _, _| {});
    assert_eq!(ring.chunk_count(), 8);
    let table_before = ring.heap_bytes() - 8 * CHUNK_SIZE;
    ring.shrink_chunk_table_hysteresis();
    let table_after = ring.heap_bytes() - 8 * CHUNK_SIZE;
    assert!(
        table_after < table_before,
        "chunk table shrink must drop >2x slack ({table_before} -> {table_after})"
    );
    for _ in 0..(2 * CHUNK_SIZE) {
        ring.push_entry(0, 0, &[0; FIELDS]);
    }
    assert_eq!(ring.chunk_count(), 10);
    assert_eq!(
        ring.heap_bytes() - 10 * CHUNK_SIZE,
        table_after,
        "growing 8 -> 10 chunks (1.25x) must reuse the retained chunk table"
    );

    // 4. `push_frame` pre-evicts expired front frames before appending when `frames` is full,
    //    so a steady-state window does not double `frames`.
    let mut win = Tape::new(10.0, 1 << 20);
    win.frames = VecDeque::with_capacity(64);
    let cap = win.frames.capacity();
    assert!(cap >= 64);
    win.window = (cap as f64 - 0.5) * 0.01;
    win.begin(0.0, (400.0, 300.0));
    win.sample_tagged(1, q, false, Some("win"), || unreachable!());
    win.end_for(1);
    for step in 1..cap {
        assert!(win.record_unchanged(1, (step as f64) * 0.01, (400.0, 300.0)));
    }
    assert_eq!(win.frames.len(), cap);
    assert_eq!(win.frames.capacity(), cap);
    for step in cap..(cap + 120) {
        assert!(win.record_unchanged(1, (step as f64) * 0.01, (400.0, 300.0)));
        assert_eq!(win.frames.len(), cap);
        assert_eq!(
            win.frames.capacity(),
            cap,
            "step {step}: steady-state window push must reuse expired front slot"
        );
    }
}

#[test]
fn reclaim_for_budget_skips_ring_scans_via_refcounts_even_with_nonempty_eviction() {
    let q = quantize([12.0, 24.0, 80.0, 20.0], 1.0);
    let mark_bytes = std::mem::size_of::<Mark>();

    // Expire frame 0 (which contains the initial sample) so the front of `frames` holds strictly
    // empty (`byte_len == 0`) frames ahead of the 400 in-ring appear/disappear frames.
    let mut t = Tape::new(1.5, 1 << 20);
    t.begin(0.0, (400.0, 300.0));
    t.sample_tagged(999, q, false, Some("steady"), || unreachable!());
    t.end_for(1);
    for step in 1..=200u32 {
        assert!(t.record_unchanged(1, f64::from(step) * 0.01, (400.0, 300.0)));
    }
    t.window = 100.0;
    t.begin(2.01, (400.0, 300.0));
    t.sample_tagged(999, q, false, Some("steady"), || unreachable!());
    for i in 1..=400u64 {
        t.sample_tagged(i, q, false, Some("in_ring"), || unreachable!());
    }
    t.end_for(1);
    t.begin(2.02, (400.0, 300.0));
    t.sample_tagged(999, q, false, Some("steady"), || unreachable!());
    t.end_for(1);
    // Clear transient `present` / `next_present` slack from the 401-element frame while 400 < 512
    // so `trim_unused` does not scan or compact `ring`, leaving `non_frames` strictly steady.
    t.trim_unused();
    assert_eq!(t.ring_live_scans(), 0);

    let mut now = 2.02;
    while t.frames.len() < t.frames.capacity() {
        now += 0.01;
        assert!(t.record_unchanged(1, now, (400.0, 300.0)));
    }
    let cap1 = t.frames.capacity();
    let non_frames = t.heap_bytes() - cap1 * mark_bytes;
    t.max_bytes = non_frames + (cap1 + cap1 / 2) * mark_bytes;
    assert!(
        t.ring.heap_bytes() <= t.max_bytes / 2,
        "test requires table-dominated budget so reclaim_for_budget runs eagerly"
    );
    assert_eq!(t.ring_live_scans(), 0);

    // First over-budget growth: all 400 disappeared slots remain referenced in `ring`
    // (`ring_refs > 0`, `free_slots == 0`), so `reclaim_for_budget` exits in O(1) with 0 scans.
    now += 0.01;
    assert!(t.record_unchanged(1, now, (400.0, 300.0)));
    assert_eq!(t.names.len(), 401);
    assert_eq!(t.free_slots_len(), 0);
    assert_eq!(t.ring_live_scans(), 0);
    assert!(t.heap_bytes() <= t.max_bytes);
    let evicted_after_first = t.evicted_frames;

    // Grow again until the next doubling: still zero ring scans.
    while t.frames.len() < t.frames.capacity() {
        now += 0.01;
        assert!(t.record_unchanged(1, now, (400.0, 300.0)));
    }
    let cap2 = t.frames.capacity();
    t.max_bytes = non_frames + (cap2 + cap2 / 2) * mark_bytes;
    now += 0.01;
    assert!(t.record_unchanged(1, now, (400.0, 300.0)));
    assert!(t.evicted_frames > evicted_after_first);
    assert_eq!(t.names.len(), 401);
    assert_eq!(t.ring_live_scans(), 0, "refcounted reclamation never scans the ring");
    assert!(t.heap_bytes() <= t.max_bytes);

    // Once the 400 appear/disappear frames evict, `ring_refs` drops to 0 and compaction reclaims
    // all 400 dead slots without scanning `ring`.
    t.max_bytes = 1024;
    now += 0.01;
    assert!(t.record_unchanged(1, now, (400.0, 300.0)));
    assert_eq!(t.names.len(), 1);
    assert_eq!(t.free_slots_len(), 0);
    assert_eq!(t.ring_live_scans(), 0);

    // Even when a non-empty frame is evicted repeatedly under a table-dominated budget while
    // 400 disappeared elements stay alive in `ring`, `ring_refs` performs zero ring scans.
    let mut steady = Tape::new(100.0, 1 << 20);
    for step in 0..80u32 {
        steady.begin(f64::from(step) * 0.01, (400.0, 300.0));
        steady.sample_tagged(
            999,
            quantize([step as f32, 0.0, 40.0, 20.0], 1.0),
            false,
            Some("mover"),
            || unreachable!(),
        );
        steady.end_for(1);
    }
    steady.begin(0.80, (400.0, 300.0));
    steady.sample_tagged(
        999,
        quantize([80.0, 0.0, 40.0, 20.0], 1.0),
        false,
        Some("mover"),
        || unreachable!(),
    );
    for i in 1..=400u64 {
        steady.sample_tagged(i, q, false, Some("in_ring"), || unreachable!());
    }
    steady.end_for(1);
    steady.begin(0.81, (400.0, 300.0));
    steady.sample_tagged(
        999,
        quantize([81.0, 0.0, 40.0, 20.0], 1.0),
        false,
        Some("mover"),
        || unreachable!(),
    );
    steady.end_for(1);
    // Clear transient `present` / `next_present` slack from the 401-element frame (matching `t.trim_unused()` above).
    steady.trim_unused();
    let evicted0 = steady.evicted_frames;
    steady.max_bytes = steady.heap_bytes().saturating_sub(1);
    assert!(
        steady.ring.heap_bytes() <= steady.max_bytes / 2,
        "steady non-empty eviction check must remain table-dominated"
    );
    for step in 82..120u32 {
        steady.begin(f64::from(step) * 0.01, (400.0, 300.0));
        steady.sample_tagged(
            999,
            quantize([step as f32, 0.0, 40.0, 20.0], 1.0),
            false,
            Some("mover"),
            || unreachable!(),
        );
        steady.end_for(1);
    }
    assert!(steady.evicted_frames > evicted0);
    assert_eq!(steady.ring_live_scans(), 0);
}

#[test]
fn remap_ids_recycles_chunks_and_preserves_clip_output() {
    let mut t = Tape::new(0.2, 8 << 20);
    // Intern 600 ephemeral nodes first so the 20 steady nodes occupy high IDs (600..620) and later
    // remap down to 0..20.
    for frame in 0..26u32 {
        let now = f64::from(frame) * 0.01;
        t.begin(now, (800.0, 600.0));
        if frame == 0 {
            for e in 10_000..10_600u64 {
                t.sample_tagged(
                    e,
                    [e as i32, -(e as i32), 100, 100, 1000],
                    false,
                    Some("eph"),
                    || unreachable!(),
                );
            }
        }
        for n in 1..=20u64 {
            let q: Q = [
                (frame as i32) * 37 + (n as i32) * 19,
                -((frame as i32) * 13 + (n as i32) * 29),
                4000 + ((frame + n as u32) % 7) as i32 * 50,
                2000 + (frame % 5) as i32 * 40,
                ((frame * 17 + n as u32 * 31) % 1001) as i32,
            ];
            t.sample_tagged(n, q, false, None, || format!("steady-{n}"));
        }
        t.end_for(1);
    }
    assert!(t.evicted_frames > 0);

    // Keep all subsequent frames so the ring spans many `16 KiB` chunks with a partially drained
    // front chunk and mixed disappear/reappear plus extreme `i32` wraps.
    t.window = 100.0;
    for frame in 26..480u32 {
        let now = f64::from(frame) * 0.01;
        t.begin(now, (800.0, 600.0));
        for n in 1..=20u64 {
            if n <= 4 && (frame % 31 == 0) {
                continue;
            }
            let q: Q = if n == 1 && frame % 97 == 0 {
                [i32::MIN, i32::MAX, -1, 1, 1000]
            } else if n == 1 && frame % 97 == 1 {
                [i32::MAX, i32::MIN, 500, -500, 0]
            } else {
                [
                    (frame as i32) * 101 - (n as i32) * 53,
                    (frame as i32) * -47 + (n as i32) * 89,
                    5000 + ((frame + n as u32) % 11) as i32 * 73,
                    2400 + ((frame * 3 + n as u32) % 9) as i32 * 61,
                    ((frame * 23 + n as u32 * 41) % 1001) as i32,
                ]
            };
            t.sample_tagged(n, q, false, None, || unreachable!());
        }
        t.end_for(1);
    }

    let chunks_before = t.ring.chunk_count();
    assert!(
        chunks_before >= 6,
        "expected >= 6 chunks, got {chunks_before}"
    );

    let snapshot_clip = |clip: &Clip| -> (Vec<f64>, BTreeMap<u64, Q>, Vec<BTreeMap<u64, Q>>) {
        let mut state: BTreeMap<u32, Q> = clip.initial_quantized().iter().copied().collect();
        let init: BTreeMap<u64, Q> = state
            .iter()
            .map(|(&cid, &q)| (clip.node_id(cid).unwrap(), q))
            .collect();
        let mut frames = Vec::with_capacity(clip.len());
        for k in 0..clip.len() {
            Tape::decode(clip.frame_words(k), |id, mask, values| {
                let bits = mask & ((1 << MASK_BITS) - 1);
                if bits == 0 {
                    state.remove(&id);
                } else {
                    let entry = state.entry(id).or_insert([0; FIELDS]);
                    for f in 0..FIELDS {
                        if bits & (1 << f) != 0 {
                            entry[f] = values[f];
                        }
                    }
                }
            });
            frames.push(
                state
                    .iter()
                    .map(|(&cid, &q)| (clip.node_id(cid).unwrap(), q))
                    .collect(),
            );
        }
        (clip.raw_times().to_vec(), init, frames)
    };

    let before = snapshot_clip(&Clip::from_tape(&t));
    let bytes_before = t.ring.len();
    t.trim_unused();
    assert_eq!(t.names.len(), 20);
    assert!(t.ring.len() < bytes_before);
    assert!(t.ring.chunk_count() >= 5);
    assert!(
        t.ring.chunk_allocs() <= 1,
        "remap_ids must recycle drained chunks across {chunks_before} chunks, allocated {}",
        t.ring.chunk_allocs()
    );

    let after = snapshot_clip(&Clip::from_tape(&t));
    assert_eq!(after.0, before.0, "timestamps must match after remap_ids");
    assert_eq!(
        after.1, before.1,
        "initial state must match after remap_ids"
    );
    assert_eq!(
        after.2, before.2,
        "every frame must match bit-identically after remap_ids"
    );

    // Empty ring remap performs zero allocations.
    let mut empty = DeltaRing::new();
    let mut empty_marks = VecDeque::new();
    empty.remap_ids(&mut empty_marks, &[]);
    assert_eq!(empty.chunk_allocs(), 0);
}

#[test]
fn ring_dominated_eviction_and_frame_end_compaction_skip_small_dead_batches() {
    let q = quantize([8.0, 16.0, 64.0, 20.0], 1.0);

    // 1. When `ring.heap_bytes() > max_bytes / 2` and `frames.len() > 16`, `evict()` drops oldest
    //    frames to stay within budget instead of scanning `ring` for dead IDs.
    let max_bytes = 160 * 1024usize;
    let mut t = Tape::new(100.0, max_bytes);
    t.begin(0.0, (800.0, 600.0));
    for i in 1..=380u64 {
        t.sample_tagged(i, q, false, Some("dead_cand"), || unreachable!());
    }
    for i in 1000..1040u64 {
        t.sample_tagged(i, q, false, Some("mover"), || unreachable!());
    }
    t.end_for(1);

    let mut reached_ring_dom = false;
    let mut scans_at_dom = 0u64;
    for frame in 1..340u32 {
        t.begin(f64::from(frame) * 0.01, (800.0, 600.0));
        for i in 1000..1040u64 {
            let x = (frame as f32) * 3.0 + ((i - 1000) as f32) * 12.0;
            let y = ((frame * 5 + (i - 1000) as u32) % 97) as f32 * 4.0;
            t.sample_tagged(
                i,
                quantize(
                    [x, y, 60.0 + (frame % 7) as f32, 20.0],
                    0.5 + (frame % 5) as f32 * 0.1,
                ),
                false,
                Some("mover"),
                || unreachable!(),
            );
        }
        t.end_for(1);
        assert!(
            t.heap_bytes() <= max_bytes,
            "frame {frame}: heap_bytes {} > max_bytes {max_bytes}",
            t.heap_bytes()
        );
        if !reached_ring_dom && t.ring.heap_bytes() > max_bytes / 2 && t.frames.len() > 16 {
            reached_ring_dom = true;
            scans_at_dom = t.ring_live_scans();
        }
    }
    assert!(reached_ring_dom, "expected ring to dominate budget");
    assert!(t.evicted_frames > 0);
    assert!(t.frames.len() > 16);
    assert_eq!(
        t.ring_live_scans(),
        scans_at_dom,
        "ring-dominated eviction must not scan the ring on hot frames"
    );

    // 2. `maybe_compact_after_frame` respects `budget_min_dead` instead of compacting on 1 dead
    //    slot, and still advances `compact_at` so it does not re-trigger on every frame.
    let mut mc = Tape::new(0.2, 8 << 20);
    mc.begin(0.0, (400.0, 300.0));
    for i in 1..=2047u64 {
        mc.sample_tagged(i, q, false, Some("slot"), || unreachable!());
    }
    mc.end_for(1);
    mc.begin(0.05, (400.0, 300.0));
    for i in 11..=2047u64 {
        mc.sample_tagged(i, q, false, Some("slot"), || unreachable!());
    }
    mc.end_for(1);
    mc.begin(0.50, (400.0, 300.0));
    for i in 11..=2048u64 {
        mc.sample_tagged(i, q, false, Some("slot"), || unreachable!());
    }
    mc.end_for(1);
    assert_eq!(
        mc.names.len(),
        2048,
        "10 dead slots must not trigger hot-frame compaction at 2048 names"
    );
    assert_eq!(mc.compact_at(), 3072);
    #[cfg(not(target_arch = "wasm32"))]
    {
        mc.rest();
        assert_eq!(
            mc.names.len(),
            2038,
            "idle rest() still compacts with min_dead = 1"
        );
    }
}
