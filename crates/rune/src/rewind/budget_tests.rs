//! Unit tests for collision-resistant stable path-hash `Tape` keying across remounts/tab switches,
//! historical `.runecap` capture ID stability, and physical `heap_bytes()` budget enforcement.

use std::collections::BTreeMap;

use super::capture::{CaptureIdTable, CaptureOptions, CaptureRecorder, prepare_from_runtime};
use super::tape::{REWIND_GAUGE, StableKey, Tape, quantize};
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
    assert!(last_changes[0].jump);
    assert_eq!(clip.stable_key(last_changes[0].id), Some(moved_key));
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
    //    so `live_base_count` stays flat at 170) under a 160 KiB physical cap. Actual disappearance
    //    counting must trigger batched compaction and keep > 1 frame in history.
    let max_bytes = 160 * 1024usize;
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
