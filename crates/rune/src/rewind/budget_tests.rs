//! Unit tests for stable path-hash `Tape` keying across remounts/tab switches and physical
//! `heap_bytes()` budget enforcement in `Tape::evict`.

use std::collections::BTreeMap;

use super::capture::{CaptureOptions, prepare_from_runtime};
use super::tape::{REWIND_GAUGE, Tape, quantize, stable_element_key};
use super::*;
use crate::{Color, Cx, El, Env, Runtime, col, el};

#[test]
fn stable_element_key_hashes_non_empty_paths_and_separates_empty_path_fallback() {
    let a1 = stable_element_key("root/tabs/tab-0/row-4", 10);
    let a2 = stable_element_key("root/tabs/tab-0/row-4", 99_999);
    let b = stable_element_key("root/tabs/tab-1/row-4", 10);
    let c = stable_element_key("root/tabs/tab-0/row-5", 10);

    assert_eq!(a1, a2, "same non-empty path must ignore transient NodeId");
    assert_ne!(a1, b);
    assert_ne!(a1, c);
    assert_ne!(b, c);

    // Bit 63 is clear for every path hash and set for every empty-path NodeId fallback.
    const NODE_BIT: u64 = 1u64 << 63;
    assert_eq!(a1 & NODE_BIT, 0);
    assert_eq!(b & NODE_BIT, 0);

    let fb0 = stable_element_key("", 0);
    let fb1 = stable_element_key("", 1);
    let fb2 = stable_element_key("", 2);
    assert_ne!(fb0 & NODE_BIT, 0);
    assert_ne!(fb1 & NODE_BIT, 0);
    assert_ne!(fb2 & NODE_BIT, 0);
    assert_ne!(fb1, fb2);
    assert_ne!(fb1, a1);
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
            let stable_key = stable_element_key(&paths[tab][i], nid);
            let q = quantize([16.0, (i as f32) * 28.0, 600.0, 24.0], 1.0);
            t.sample_tagged_str(stable_key, nid, q, false, None, || {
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

    // Subsequent 43 tab switches must allocate ZERO duplicate TapeName::Dyn slots.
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
    let mut latest_nids = Vec::with_capacity(PER_TAB);
    t.begin(5.0, (1280.0, 800.0));
    for i in 0..PER_TAB {
        let nid = next_node_id;
        next_node_id += 1;
        latest_nids.push(nid);
        let stable_key = stable_element_key(&paths[active_tab][i], nid);
        let q = quantize([16.0, (i as f32) * 28.0, 600.0, 24.0], 1.0);
        t.sample_tagged_str(stable_key, nid, q, false, None, || {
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
    // move with `before.is_some()` and `after.is_some()`, and expose the updated latest `NodeId`.
    let moved_nid = next_node_id;
    t.begin(5.02, (1280.0, 800.0));
    for i in 0..PER_TAB {
        let nid = if i == 0 { moved_nid } else { latest_nids[i] };
        let y = if i == 0 { 12.0 } else { (i as f32) * 28.0 };
        let stable_key = stable_element_key(&paths[active_tab][i], nid);
        let q = quantize([16.0, y, 600.0, 24.0], 1.0);
        t.sample_tagged_str(stable_key, nid, q, false, None, || unreachable!());
    }
    t.end_for(1);

    let clip = Clip::from_tape(&t);
    let last_changes = clip.changes(clip.len() - 1);
    assert_eq!(last_changes.len(), 1);
    assert!(last_changes[0].before.is_some());
    assert!(last_changes[0].after.is_some());
    assert!(last_changes[0].jump);
    assert_eq!(clip.node_id(last_changes[0].id), Some(moved_nid));
}

#[test]
fn runtime_tab_switches_reuse_rewind_entries_and_unify_runecap_ids() {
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
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);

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

    // Visit tabs 1 and 2 so all 3 tabs have interned their stable paths once.
    for tab in [1usize, 2usize] {
        rt.update(|s, tx| {
            s.active_tab = tab;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
    }

    let names_after_all_tabs = rt.state.rewind.lock().names.len();
    let name_heap_after_all_tabs = rt.state.rewind.lock().name_heap_bytes();

    // Switch back and forth 18 more times (landing on tab 0 at step 17).
    for step in 0..18usize {
        let tab = (step + 1) % 3;
        rt.update(|s, tx| {
            s.active_tab = tab;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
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

    // `.runecap` capture must still unify `semantic.nodes` and `timeline_elements` to the
    // remounted live NodeId after tab switches.
    let cap = prepare_from_runtime(&rt, None, 22, &CaptureOptions::default());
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
}

#[test]
fn physical_heap_eviction_bounds_heap_bytes_under_heavy_churn_and_never_loops() {
    // 1. Heavy ephemeral-ID churn with dynamic names under a 128 KiB physical cap.
    let max_bytes = 128 * 1024usize;
    let mut t = Tape::new(Rewind::DEFAULT_WINDOW_SECS, max_bytes);
    let mut expected_steady: BTreeMap<u64, Q> = BTreeMap::new();

    for frame in 0..120u32 {
        let now = f64::from(frame) * (1.0 / 60.0);
        t.begin(now, (1280.0, 800.0));

        // 20 steady elements that move slightly each frame.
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
            let key = stable_element_key(&path, i);
            t.sample_tagged_str(key, i, q, false, None, || path.as_str());
            expected_steady.insert(i, q);
        }

        // 150 brand-new ephemeral dynamic-named elements per frame (18,000 total unique IDs).
        for j in 0..150u64 {
            let nid = 10_000 + u64::from(frame) * 1_000 + j;
            let path = format!("root/ephemeral-stream/frame-{frame}/long-dynamic-row-key-{j}");
            let key = stable_element_key(&path, nid);
            let q = quantize([(j as f32) * 8.0, (frame as f32) * 2.0, 120.0, 24.0], 0.9);
            t.sample_tagged_str(key, nid, q, false, None, || path.as_str());
        }

        t.end_for(1);

        assert!(
            t.heap_bytes() <= max_bytes,
            "frame {frame}: physical heap_bytes {} exceeded cap {max_bytes}",
            t.heap_bytes()
        );
        assert!(!t.frames.is_empty());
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
    let last_by_node: BTreeMap<u64, Shot> = last_frame
        .into_iter()
        .filter_map(|(cid, shot)| clip.node_id(cid).map(|nid| (nid, shot)))
        .collect();
    for (&nid, q) in &expected_steady {
        assert_eq!(
            last_by_node.get(&nid),
            Some(&Shot::of(q)),
            "steady node {nid} must match exact final Shot after budget compaction"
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

    // 3. Zero and sub-chunk budgets never loop infinitely (including when frames are empty or
    //    only a single frame remains).
    for tiny in [0usize, 64usize] {
        let mut zero_cap = Tape::new(Rewind::DEFAULT_WINDOW_SECS, tiny);
        // Empty tape push + repeated changing/unchanged frames must terminate cleanly.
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
