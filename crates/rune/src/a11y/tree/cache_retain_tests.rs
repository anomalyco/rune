//! Tests for `WalkCache` 2x scratch hysteresis / pre-reserve, persistent CSR `KeyIndexCache`
//! reuse and invalidation, and `A11yTree::sync_gauge()` / `heap_bytes()` parity across `rest()`.

use std::mem::size_of;

use super::*;
use crate::a11y::key_index::{KeyIndexCache, NodeIx, Relations};
use crate::a11y::tree::cache::target_cap;

#[test]
fn cache_scratch_retained_across_idle_settle_and_freed_on_rest() {
    struct S {
        count: usize,
        tick: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut c = col().key("root").size(320.0, 800.0);
        for i in 0..s.count {
            let label = if i == 0 {
                format!("Item 0 ({})", s.tick)
            } else {
                format!("Item {i}")
            };
            c = c.child(
                el().key(format!("item-{i}"))
                    .role("button")
                    .label(label)
                    .size(160.0, 20.0),
            );
        }
        c
    }

    let mut rt = Runtime::new(S { count: 600, tick: 0 }, view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Populate both `prev` and `next` above `OVERSIZED_FLOOR` (512) and settle idle.
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "warm second walk");
    rt.core_mut()
        .semantic_host()
        .a11y_mut()
        .expect("active tree")
        .shrink_if_oversized(true);

    let (n_len, s_len, k_len, warm_caps) = {
        let tree = rt.core().semantic_view().a11y().expect("active tree");
        let (n, s, k) = tree.cache.prev_lens();
        (n, s, k, tree.cache.scratch_capacities())
    };
    assert!(n_len > 512, "expected n_len > 512, got {n_len}");
    assert!(warm_caps[0] >= n_len, "next.nodes retained: {warm_caps:?}");
    assert!(warm_caps[1] >= s_len, "next.slots retained: {warm_caps:?}");
    assert!(warm_caps[2] >= k_len, "next.kids retained: {warm_caps:?}");
    assert!(warm_caps[3] >= n_len, "geom_hashes retained: {warm_caps:?}");
    assert!(warm_caps[4] >= n_len, "child_inh retained: {warm_caps:?}");
    assert!(warm_caps[5] >= s_len, "kid_prints retained: {warm_caps:?}");
    assert!(warm_caps[6] >= s_len, "slot_is_new retained: {warm_caps:?}");

    // Steady-state idle walks swap the two warm `WalkBuf`s without reallocating either buffer.
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "steady walk even parity");
    let even_caps = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .scratch_capacities();
    assert!(even_caps[0] >= n_len && even_caps[1] >= s_len && even_caps[2] >= k_len);
    assert_eq!(&even_caps[3..], &warm_caps[3..], "scan scratch stays fixed across idle walks");
    rt.update(|s, tx| {
        s.tick = 3;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "steady walk odd parity");
    let odd_caps = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .scratch_capacities();
    assert_eq!(odd_caps, warm_caps, "alternating idle walks must keep both WalkBuf capacities");

    // Grow > 2x across two walks so both `prev` and `next` reach >= 2001, then drop back to 600.
    for tick in [4, 5] {
        rt.update(|s, tx| {
            s.count = 2_000;
            s.tick = tick;
            tx.instant();
        });
        let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "grow to peak");
    }
    let peak_caps = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .scratch_capacities();
    assert!(peak_caps[0] >= 2_001, "peak next.nodes={peak_caps:?}");

    rt.update(|s, tx| {
        s.count = 600;
        s.tick = 6;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "shrink to 600");
    let (n_len, s_len, k_len, shrunk_caps) = {
        let tree = rt.core().semantic_view().a11y().expect("active tree");
        let (n, s, k) = tree.cache.prev_lens();
        (n, s, k, tree.cache.scratch_capacities())
    };
    let (n_target, s_target, k_target) = (
        target_cap(n_len, 64),
        target_cap(s_len, 64),
        target_cap(k_len, 64),
    );
    let targets = [n_target, s_target, k_target, n_target, n_target, s_target, s_target];
    for (idx, (&cap, (&peak, &target))) in shrunk_caps
        .iter()
        .zip(peak_caps.iter().zip(targets.iter()))
        .enumerate()
    {
        assert!(
            cap > 0 && cap <= target && cap < peak,
            "scratch[{idx}] must shrink to target_cap (not 0): peak={peak}, shrunk={cap}, target={target}"
        );
    }

    // Full idle rest drops `next` and scan scratch to 0 while keeping live `prev` intact.
    rt.core_mut()
        .semantic_host()
        .a11y_mut()
        .expect("active tree")
        .rest();
    {
        let tree = rt.core().semantic_view().a11y().expect("active tree");
        assert_eq!(tree.cache.scratch_capacities(), [0; 7], "rest() must zero scratch");
        assert!(tree.cache.nodes_capacity() >= n_len, "rest() must keep live prev");
    }

    // Post-rest walk pre-reserves `next.slots` / `next.kids` from live `prev` cleanly.
    for tick in [7, 8] {
        rt.update(|s, tx| {
            s.tick = tick;
            tx.instant();
        });
        let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "post-rest walk");
    }
    let post_caps = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active tree")
        .cache
        .scratch_capacities();
    assert!(post_caps[1] >= s_len && post_caps[2] >= k_len);
}

#[test]
fn key_index_cache_reused_and_matches_relations() {
    struct S {
        show_a: bool,
        show_b: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut inner = col().key("inner").size(120.0, 60.0).child(
            row()
                .key("nested-btn")
                .role("button")
                .focusable(true)
                .labelled_by("title")
                .described_by("desc")
                .controls("panel")
                .owns("overlay/list")
                .size(80.0, 20.0),
        );
        if s.show_a {
            inner = inner.child(
                text("Inner Title")
                    .key("title")
                    .transition(Transition::opacity()),
            );
        }
        let mut lb = col()
            .key("lb")
            .role("listbox")
            .focusable(true)
            .active_descendant("opt")
            .size(100.0, 40.0);
        if s.show_a {
            lb = lb.child(
                row()
                    .key("opt")
                    .role("option")
                    .label("Opt A")
                    .size(40.0, 16.0)
                    .transition(Transition::opacity()),
            );
        }
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(text("Outer Title").key("title"))
            .child(text("Outer Desc").key("desc"))
            .child(col().key("panel").role("tabpanel").label("Root Panel").size(40.0, 20.0))
            .child(col().key("row/0").role("region").label("Slash Key").size(40.0, 20.0))
            .child(col().key("#7").role("region").label("Hash Key").size(40.0, 20.0))
            .child(
                col().key("overlay").child(
                    col()
                        .key("list")
                        .role("listbox")
                        .label("Overlay List")
                        .size(60.0, 20.0)
                        .child(row().key("opt").role("option").label("Overlay Opt").size(40.0, 16.0)),
                ),
            )
            .child(inner)
            .child(lb);
        if s.show_b {
            root = root.child(
                col()
                    .key("extra")
                    .role("region")
                    .label("Extra")
                    .size(40.0, 20.0)
                    .transition(Transition::opacity()),
            );
        }
        root
    }

    let probes: &[&str] = &[
        "",
        "missing",
        "title",
        "desc",
        "panel",
        "opt",
        "extra",
        "row/0",
        "#7",
        "overlay/list",
        "overlay/opt",
        "root/overlay/list",
        "root/#0",
        "#!row%2F0",
        "missing/#0",
    ];
    let check_parity = |rt: &Runtime<S>, cache: &mut KeyIndexCache, phase: &str| -> bool {
        let core = rt.core();
        let view = core.semantic_view();
        let mask = core.a11y_modal_mask();
        let rels = Relations::with_modal_mask_and_cache(mask.as_ref(), std::mem::take(cache));
        for i in 0..core.tree.nodes.len() {
            assert_eq!(
                rels.active_descendant(view, i),
                core.a11y_active_descendant(i),
                "{phase}: active_descendant mismatch at {i}"
            );
            for &k in probes {
                assert_eq!(
                    rels.keyed(view, i, k),
                    core.a11y_keyed(i, k),
                    "{phase}: keyed({k:?}) mismatch at {i}"
                );
                assert_eq!(
                    rels.related_target(view, i, k),
                    core.a11y_related_target(i, k),
                    "{phase}: related_target({k:?}) mismatch at {i}"
                );
            }
        }
        let rebuilt = rels.is_built();
        *cache = rels.into_cache();
        assert!(cache.slash_live_bytes_exact(), "{phase}: slash_live_bytes exact");
        rebuilt
    };

    let mut rt = Runtime::new(S { show_a: true, show_b: true }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut cache = KeyIndexCache::default();
    assert_eq!(cache.build_count(), 0);
    assert_eq!(cache.heap_bytes(), 0);

    // 1. Cold build populates CSR tables and matches linear scans.
    assert!(check_parity(&rt, &mut cache, "initial"));
    assert_eq!(cache.build_count(), 1);
    assert!(cache.is_cached());
    let caps1 = cache.capacities();
    assert!(caps1[0] > 0 && caps1[1] > 0 && caps1[5] > 0 && caps1[6] > 0);
    assert!(caps1[7] > 0 && caps1[8] > 0 && caps1[9] > 0);

    // 2. Unchanged view reuses the cached CSR index with zero rebuild or reallocation.
    assert!(!check_parity(&rt, &mut cache, "unchanged"));
    assert_eq!(cache.build_count(), 1);
    assert_eq!(cache.capacities(), caps1);

    // 3. Exiting transition via commit invalidates and rebuilds while reusing capacities.
    rt.update(|s, _| s.show_a = false);
    rt.frame(1.0 / 60.0);
    assert!(check_parity(&rt, &mut cache, "exiting A"));
    assert_eq!(cache.build_count(), 2);
    let caps2 = cache.capacities();
    assert_eq!(caps2[0], caps1[0]);
    assert_eq!(caps2[1], caps1[1]);
    assert_eq!(caps2[5], caps1[5]);
    assert_eq!(caps2[6], caps1[6]);
    assert!(caps2[2] > 0, "exiting mask allocated");

    // 4. Direct scene presence mutation (same `nodes_gen` and same `exiting_len`) still invalidates.
    let ng_before = rt.core().tree.nodes_gen();
    let exiting_len_before = rt.core().scene.exiting().len();
    assert!(exiting_len_before >= 1);
    let first_exiting = rt.core().scene.exiting()[0];
    let extra_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("extra"))
        .expect("extra node")
        .id;
    let overlay_opt_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("opt") && n.path.contains("overlay"))
        .expect("overlay opt node")
        .id;
    rt.core_mut().scene.unmount(first_exiting);
    rt.core_mut().scene.remove(extra_id);
    rt.core_mut().scene.unmount(overlay_opt_id);
    assert_eq!(rt.core().tree.nodes_gen(), ng_before, "nodes_gen unchanged");
    assert_eq!(rt.core().scene.exiting().len(), exiting_len_before, "exiting_len unchanged");
    assert_eq!(
        rt.core().a11y_keyed(1, "title"),
        None,
        "unmounted tail node must not resolve via a11y_keyed"
    );
    assert!(check_parity(&rt, &mut cache, "same-gen presence swap"));
    assert_eq!(cache.build_count(), 3);

    // 5. No-relation `A11yTree` stays completely lazy (never builds `key_index`).
    let mut rt_plain = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| col().size(200.0, 100.0).child(text("plain")),
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    let _ = activate_mirror(&mut rt_plain);
    let plain_ki = &rt_plain.core().semantic_view().a11y().expect("active").key_index;
    assert_eq!(plain_ki.build_count(), 0);
    assert_eq!(plain_ki.heap_bytes(), 0);
    assert!(!plain_ki.is_cached());

    // 6. Active `A11yTree` persists `key_index` across updates and frees it on `rest()`.
    let mut rt_tree = Runtime::new(S { show_a: true, show_b: true }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt_tree.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt_tree);
    assert_eq!(rt_tree.core().semantic_view().a11y().expect("active").key_index.build_count(), 1);
    rt_tree
        .core_mut()
        .semantic_host()
        .a11y_mut()
        .expect("active")
        .full = true;
    let _ = step_and_assert(&mut rt_tree, &mut link, &mut mirror, "same-gen forced full walk");
    assert_eq!(rt_tree.core().semantic_view().a11y().expect("active").key_index.build_count(), 1);
    rt_tree.update(|s, tx| {
        s.show_a = false;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt_tree, &mut link, &mut mirror, "commit after relation change");
    assert!(rt_tree.core().semantic_view().a11y().expect("active").key_index.build_count() >= 2);
    rt_tree
        .core_mut()
        .semantic_host()
        .a11y_mut()
        .expect("active")
        .rest();
    let rested_ki = &rt_tree.core().semantic_view().a11y().expect("active").key_index;
    assert_eq!(rested_ki.heap_bytes(), 0);
    assert_eq!(rested_ki.capacities(), [0; 10]);
    assert!(!rested_ki.is_cached());
}

#[test]
fn a11y_gauge_and_key_index_heap_bytes_match_before_and_after_rest() {
    struct S {
        tick: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 800.0)
            .child(text(format!("Header {}", s.tick)).key("hdr"))
            .child(
                row()
                    .key("slash-btn")
                    .role("button")
                    .labelled_by("hdr")
                    .controls("missing/#0")
                    .size(100.0, 20.0),
            );
        for i in 0..600 {
            root = root.child(
                el().key(format!("item-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(120.0, 20.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(S { tick: 0 }, view, (320.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "populate next and key_index");

    let (ki_bytes, cache_bytes_before, total_before) = {
        let tree = rt.core().semantic_view().a11y().expect("active tree");
        let c = tree.key_index.capacities();
        assert!(tree.key_index.slash_live_bytes_exact());
        let expected_ki = c[0] * size_of::<u32>()
            + c[1] * size_of::<bool>()
            + c[2] * size_of::<bool>()
            + c[3] * size_of::<u32>()
            + c[4] * size_of::<(u64, u32)>()
            + c[5] * size_of::<u32>()
            + c[6] * size_of::<(u64, (u32, u32))>()
            + c[7] * size_of::<u32>()
            + c[8] * size_of::<(u64, (u32, u32))>()
            + c[9] * size_of::<(String, Option<NodeIx>)>()
            + tree.key_index.slash_live_string_bytes();
        let ki = tree.key_index.heap_bytes();
        assert_eq!(ki, expected_ki, "KeyIndexCache::heap_bytes must match exact capacities");
        assert!(ki > 0 && tree.key_index.slash_live_string_bytes() > 0);
        if procwatch::gauges_enabled() {
            assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
        }
        (ki, tree.cache.heap_bytes(), tree.heap_bytes())
    };

    // Resting `key_index` alone drops `heap_bytes()` and `gauge_bytes()` by exact `ki_bytes`.
    {
        let mut host = rt.core_mut().semantic_host();
        let tree = host.a11y_mut().expect("active tree");
        tree.key_index.rest();
        tree.sync_gauge();
        assert_eq!(tree.key_index.heap_bytes(), 0);
        assert_eq!(tree.heap_bytes(), total_before - ki_bytes);
        if procwatch::gauges_enabled() {
            assert_eq!(tree.gauge_bytes(), total_before - ki_bytes);
        }
    }

    // Re-populate `key_index`, then call `A11yTree::rest()` and verify exact post-rest gauge.
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "re-populate key_index");
    assert!(rt.core().semantic_view().a11y().expect("active").key_index.heap_bytes() > 0);

    {
        let mut host = rt.core_mut().semantic_host();
        let tree = host.a11y_mut().expect("active tree");
        tree.rest();
        assert_eq!(tree.key_index.heap_bytes(), 0);
        assert_eq!(tree.cache.scratch_capacities(), [0; 7]);
        assert!(tree.cache.heap_bytes() < cache_bytes_before);
        if procwatch::gauges_enabled() {
            assert_eq!(tree.gauge_bytes(), tree.heap_bytes());
        }
    }
}

#[test]
fn presence_swap_without_nodes_gen_updates_a11y_tree_end_to_end() {
    struct S {
        show_decoys: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let inner = col()
            .key("inner")
            .size(160.0, 80.0)
            .child(
                row()
                    .key("btn")
                    .role("button")
                    .focusable(true)
                    .labelled_by("title")
                    .controls("panel")
                    .size(80.0, 20.0),
            )
            .child(
                text("Inner Title")
                    .key("title")
                    .transition(Transition::opacity()),
            )
            .child(
                col()
                    .key("panel")
                    .role("tabpanel")
                    .label("Inner Panel")
                    .size(40.0, 20.0)
                    .transition(Transition::opacity()),
            );
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .child(text("Outer Title").key("title"))
            .child(
                col()
                    .key("panel")
                    .role("tabpanel")
                    .label("Outer Panel")
                    .size(40.0, 20.0),
            )
            .child(inner);
        if s.show_decoys {
            root = root
                .child(
                    col()
                        .key("decoy-1")
                        .role("region")
                        .label("Decoy 1")
                        .size(40.0, 20.0)
                        .transition(Transition::opacity()),
                )
                .child(
                    col()
                        .key("decoy-2")
                        .role("region")
                        .label("Decoy 2")
                        .size(40.0, 20.0)
                        .transition(Transition::opacity()),
                );
        }
        root
    }
    let find_id = |rt: &Runtime<S>, key: &str, seg: &str| {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key) && n.path.contains(seg))
            .unwrap_or_else(|| panic!("missing node {key:?} in {seg:?}"))
            .id
    };

    // 1. Put two decoys into `Exiting` so `exiting_len == 2`, while `btn` still resolves inner.
    let mut rt = Runtime::new(S { show_decoys: true }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);
    rt.update(|s, _| s.show_decoys = false);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "start decoy exits");

    let outer_panel_id = crate::a11y::tree::element_id(
        rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("panel") && !n.path.contains("inner")).expect("outer panel").id,
    );
    let inner_panel_id = find_id(&rt, "panel", "inner");
    let inner_title_id = find_id(&rt, "title", "inner");
    let inner_panel_ak = crate::a11y::tree::element_id(inner_panel_id);
    assert_eq!(mirror.by_key("btn").expect("btn").1.label(), Some("Inner Title"));
    assert_eq!(mirror.by_key("btn").expect("btn").1.controls(), &[inner_panel_ak]);

    // 2. Swap the exiting set with `inner/title` + `inner/panel` at identical `nodes_gen`,
    //    `commits`, `drawn_gen`, and `exiting_len == 2`. Outer `Stamp` and `walk_cached` gates
    //    must invalidate via `presence_gen` without setting `tree.full` or running `rt.frame`.
    let ng_before = rt.core().tree.nodes_gen();
    let exiting_ids: Vec<_> = rt.core().scene.exiting().to_vec();
    assert_eq!(exiting_ids.len(), 2, "expected 2 exiting decoys");
    let builds_before = rt
        .core()
        .semantic_view()
        .a11y()
        .expect("active")
        .key_index
        .build_count();
    for id in exiting_ids {
        rt.core_mut().scene.unmount(id);
    }
    rt.core_mut().scene.remove(inner_title_id);
    rt.core_mut().scene.remove(inner_panel_id);
    assert_eq!(rt.core().tree.nodes_gen(), ng_before);
    assert_eq!(rt.core().scene.exiting().len(), 2);
    assert!(
        crate::a11y::tree::dirty_state(rt.core().semantic_view()).geometry_dirty,
        "dirty_state must reflect presence_gen change"
    );
    let upd = link
        .service(&mut rt, "Window")
        .expect("presence swap with unchanged exiting_len must emit TreeUpdate");
    mirror.apply(upd);
    mirror.assert_matches_full(&rt, "unchanged-count exiting swap");
    let (_, btn) = mirror.by_key("btn").expect("btn");
    assert_eq!(btn.label(), Some("Outer Title"));
    assert_eq!(btn.controls(), &[outer_panel_id]);
    assert!(
        rt.core()
            .semantic_view()
            .a11y()
            .expect("active")
            .key_index
            .build_count()
            > builds_before
    );

    // 3. Zero-exiting (`0 -> 0`) direct unmount of `inner/panel` also updates `controls` via
    //    `presence_gen` without skipping the interior subtree.
    let mut rt2 = Runtime::new(S { show_decoys: false }, view, (400.0, 400.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    let (mut link2, mut mirror2) = activate_mirror(&mut rt2);
    let outer_panel_id2 = crate::a11y::tree::element_id(
        rt2.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("panel") && !n.path.contains("inner")).expect("outer panel 2").id,
    );
    let inner_panel_id2 = find_id(&rt2, "panel", "inner");
    let ng2 = rt2.core().tree.nodes_gen();
    assert_eq!(rt2.core().scene.exiting().len(), 0);
    rt2.core_mut().scene.unmount(inner_panel_id2);
    assert_eq!(rt2.core().tree.nodes_gen(), ng2);
    assert_eq!(rt2.core().scene.exiting().len(), 0);
    let upd2 = link2
        .service(&mut rt2, "Window")
        .expect("direct unmount with exiting_len == 0 must emit TreeUpdate");
    mirror2.apply(upd2);
    mirror2.assert_matches_full(&rt2, "zero-exiting direct unmount");
    assert_eq!(mirror2.by_key("btn").expect("btn").1.controls(), &[outer_panel_id2]);
}

#[test]
fn sent_map_oversized_check_uses_hash_usable_cap_floor() {
    // 400 entries with 896 usable capacity: raw 2x threshold is 800, while
    // `hash_usable_cap(target_cap(400, 64)) == hash_usable_cap(500) == 896`.
    let mut tree = crate::a11y::tree::A11yTree::default();
    for k in 1..=400u64 {
        tree.sent_prints.insert(NodeId(k), k);
        tree.sent_top_ids.insert(k);
    }
    tree.sent_prints.reserve(100);
    tree.sent_top_ids.reserve(100);
    assert_eq!(tree.sent_prints.len(), 400);
    assert_eq!(tree.sent_prints.capacity(), 896);
    assert_eq!(tree.sent_top_ids.capacity(), 896);
    assert!(!tree.is_oversized(), "400/896 must not trigger oscillation");
    tree.shrink_if_oversized(false);
    assert!(!tree.is_oversized());
    assert_eq!(tree.sent_prints.capacity(), 896);

    // Burst to 1792: genuinely oversized, shrinks back to 896, then idempotently stays false.
    tree.sent_prints.reserve(600);
    assert!(tree.sent_prints.capacity() > 896);
    assert!(tree.is_oversized());
    tree.shrink_if_oversized(false);
    assert!(!tree.is_oversized());
    assert_eq!(tree.sent_prints.capacity(), 896);
}
