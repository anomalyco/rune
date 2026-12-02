use super::*;
use crate::memo::{MemoCache, region_warnings};
use crate::{Cx, El, Env, Runtime, Tracked, col, el, memo, region, text};

fn test_inherited() -> InheritedFlatten {
    InheritedFlatten {
        motion: crate::tok::motion::DEFAULT,
        in_row: RowLayout::Free,
        parent_is_stack: false,
        instant_changes: false,
        instant_entrances: false,
        inert: false,
        selection_off: false,
        flow: crate::el::Flow::Ltr,
        directed: false,
        trace_namespace: None,
        scale_bits: 1.0f32.to_bits(),
        foreground: None,
    }
}

fn stub_node(id: u64) -> Node {
    Node {
        id: NodeId(id),
        path: String::new(),
        key: None,
        role: "group",
        parent: None,
        taffy: SlotId(0),
        text: None,
        text_layout: None,
        elided: None,
        input: None,
        focus: Default::default(),
        handlers: Default::default(),
        cold: Default::default(),
        vis: Visual::default(),
        vis_flags: crate::el::VisualFlags::default(),
        hover_within: None,
        target: [0.0; 4],
        local: MRect::ZERO,
        inset: [0.0; 4],
        motion: crate::tok::motion::DEFAULT,
        static_scale: 1.0,
        time_scale: 1.0,
        in_row: RowLayout::Free,
        width_leads: false,
        instant_changes: false,
        animated_changes: false,
        instant_entrances: false,
        streaming: false,
        whole: false,
        inert: false,
        selection_off: false,
        flow: crate::el::Flow::Ltr,
        directed: false,
        pin: Default::default(),
        scale_track: false,
        group_fade: false,
        virtual_mount: false,
        virtual_list: false,
        virtual_items: false,
        selection_group: false,
        window_drag: crate::el::WindowDrag::None,
        ime_cursor: false,
        ime_option_as_alt: crate::OptionAsAlt::None,
        ime_purpose: crate::ImePurpose::Normal,
        in_flow: true,
        collapsing: false,
        moved_stub: true,
        text_epoch: 0,
        epoch: 0,
    }
}

fn flat_entry(start: usize, len: usize, nodes: &[Node]) -> FlattenedMemo {
    FlattenedMemo {
        start,
        len,
        root_id: nodes[start].id,
        last_id: nodes[start + len - 1].id,
        inherited: test_inherited(),
        hover_within: None,
    }
}

#[test]
fn commit_flattened_rebases_reordered_shifted_path_rebased_nested_and_drops_uncovered() {
    // Old nodes: 0..20 (ids 100..120).
    let old_nodes: Vec<Node> = (0..20).map(|i| stub_node(100 + i as u64)).collect();
    // New nodes: 0..24 (ids 200..224) so path-rebased spans get distinct root/last ids.
    let new_nodes: Vec<Node> = (0..24).map(|i| stub_node(200 + i as u64)).collect();

    let mut cache = MemoCache::default();
    // 1: unmoved same_path span [1..4) -> [1..4)
    cache.flattened.insert(1, flat_entry(1, 3, &old_nodes));
    // 2: nested memo inside span [1..4): [2..4) -> [2..4)
    cache.flattened.insert(2, flat_entry(2, 2, &old_nodes));
    // 3: shifted same_path span [10..14) -> [6..10) (reordered before [4..8) in reused vec!)
    cache.flattened.insert(3, flat_entry(10, 4, &old_nodes));
    // 4: nested virtual list inside [10..14): [11..13) -> [7..9)
    cache.flattened_lists.insert(4, flat_entry(11, 2, &old_nodes));
    // 5: path-rebased span [4..8) -> [12..16), same_path = false (must refresh root_id & last_id)
    cache.flattened.insert(5, flat_entry(4, 4, &old_nodes));
    // 6: nested virtual list inside path-rebased span [4..8): [5..7) -> [13..15)
    cache.flattened_lists.insert(6, flat_entry(5, 2, &old_nodes));
    // 7: uncovered memo in gap [8..10) -> must be dropped
    cache.flattened.insert(7, flat_entry(8, 2, &old_nodes));
    // 8: memo spanning across two adjacent reused spans [1..4) and [4..8) -> must NOT match!
    cache.flattened.insert(8, flat_entry(1, 7, &old_nodes));
    // 9: list outside all spans [15..18) -> must be dropped
    cache.flattened_lists.insert(9, flat_entry(15, 3, &old_nodes));

    // Deliberately pass reused spans out of old_start order, plus a defensive zero-len span.
    let reused = vec![
        ReusedSpan { new_start: 6, old_start: 10, len: 4, same_path: true, moved: true },
        ReusedSpan { new_start: 0, old_start: 4, len: 0, same_path: true, moved: false },
        ReusedSpan { new_start: 12, old_start: 4, len: 4, same_path: false, moved: false },
        ReusedSpan { new_start: 1, old_start: 1, len: 3, same_path: true, moved: true },
    ];
    let pending = vec![
        PendingFlat { built_id: 20, is_list: false, start: 18, len: 2, inherited: test_inherited(), hover_within: None },
        PendingFlat { built_id: 21, is_list: true, start: 20, len: 3, inherited: test_inherited(), hover_within: None },
    ];

    cache.commit_flattened(&new_nodes, new_nodes.len(), Some(pending), reused, Vec::new());

    // Unmoved same_path retains original ids and start.
    assert_eq!(cache.flattened[&1].start, 1);
    assert_eq!(cache.flattened[&1].root_id, NodeId(101));
    assert_eq!(cache.flattened[&1].last_id, NodeId(103));
    assert_eq!(cache.flattened[&2].start, 2);
    assert_eq!(cache.flattened[&2].root_id, NodeId(102));

    // Shifted same_path updates start only, preserving original ids.
    assert_eq!(cache.flattened[&3].start, 6);
    assert_eq!(cache.flattened[&3].root_id, NodeId(110));
    assert_eq!(cache.flattened[&3].last_id, NodeId(113));
    assert_eq!(cache.flattened_lists[&4].start, 7);
    assert_eq!(cache.flattened_lists[&4].root_id, NodeId(111));
    assert_eq!(cache.flattened_lists[&4].last_id, NodeId(112));

    // Path-rebased (!same_path) updates start AND refreshes root_id/last_id from new_nodes.
    assert_eq!(cache.flattened[&5].start, 12);
    assert_eq!(cache.flattened[&5].root_id, NodeId(212));
    assert_eq!(cache.flattened[&5].last_id, NodeId(215));
    assert_eq!(cache.flattened_lists[&6].start, 13);
    assert_eq!(cache.flattened_lists[&6].root_id, NodeId(213));
    assert_eq!(cache.flattened_lists[&6].last_id, NodeId(214));

    // Uncovered and cross-span entries are dropped.
    assert!(!cache.flattened.contains_key(&7));
    assert!(!cache.flattened.contains_key(&8));
    assert!(!cache.flattened_lists.contains_key(&9));

    // Newly pending entries are installed.
    assert_eq!(cache.flattened[&20].start, 18);
    assert_eq!(cache.flattened[&20].root_id, NodeId(218));
    assert_eq!(cache.flattened_lists[&21].start, 20);
    assert_eq!(cache.flattened_lists[&21].last_id, NodeId(222));

    // Empty reused clears all existing flattened entries while keeping pending.
    let pending2 = vec![PendingFlat { built_id: 30, is_list: false, start: 0, len: 1, inherited: test_inherited(), hover_within: None }];
    cache.commit_flattened(&new_nodes, new_nodes.len(), Some(pending2), Vec::new(), Vec::new());
    assert_eq!(cache.flattened.len(), 1);
    assert!(cache.flattened.contains_key(&30));
    assert!(cache.flattened_lists.is_empty());
}

#[test]
fn commit_flattened_scales_near_linearly_for_large_span_counts() {
    fn bench_once(n: usize) -> std::time::Duration {
        let total = 1 + n * 2;
        let nodes: Vec<Node> = (0..total).map(|i| stub_node(i as u64 + 1)).collect();
        let mut cache = MemoCache::default();
        for i in 0..n {
            let start = 1 + i * 2;
            cache.flattened.insert(i as u64 + 1, flat_entry(start, 2, &nodes));
        }
        // Simulate 1 rebuilt row in the middle; all other n - 1 rows reused.
        let changed = n / 2;
        let mut reused = Vec::with_capacity(n - 1);
        for i in 0..n {
            if i == changed {
                continue;
            }
            let start = 1 + i * 2;
            reused.push(ReusedSpan { new_start: start, old_start: start, len: 2, same_path: true, moved: true });
        }
        let pending = vec![PendingFlat {
            built_id: (n + 10) as u64,
            is_list: false,
            start: 1 + changed * 2,
            len: 2,
            inherited: test_inherited(),
            hover_within: None,
        }];
        let t0 = crate::time::now();
        cache.commit_flattened(&nodes, nodes.len(), Some(pending), reused, Vec::new());
        let elapsed = t0.elapsed();
        assert_eq!(cache.flattened.len(), n);
        assert!(!cache.flattened.contains_key(&(changed as u64 + 1)));
        assert!(cache.flattened.contains_key(&((n + 10) as u64)));
        elapsed
    }

    // Equal total work (8 * 1_000 vs 1 * 8_000):
    // - O(N^2) makes the single 8_000 call ~8x slower than 8x 1_000 calls (64M vs 8M ops).
    // - O(N log N) makes it ~1.3x (8_000 * 13 vs 8 * 1_000 * 10).
    let mut ratios = Vec::with_capacity(3);
    for _ in 0..3 {
        let small: std::time::Duration = (0..8).map(|_| bench_once(1_000)).sum();
        let large = bench_once(8_000);
        ratios.push(large.as_secs_f64() / small.as_secs_f64().max(1e-9));
    }
    ratios.sort_by(f64::total_cmp);
    let median = ratios[1];
    assert!(
        median < 3.5,
        "commit_flattened scaled super-linearly (1x8000 / 8x1000 median ratio = {median:.2}x, ratios = {ratios:?})"
    );
}

#[test]
fn nested_row_regions_reuse_unchanged_rows_and_shift_flattened_spans_on_growth() {
    struct App {
        rows: Vec<Tracked<u32>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().child(region("outer", || {
            col().w_full().children(s.rows.iter().enumerate().map(|(i, cell)| {
                region(format!("row-{i}"), || {
                    let v = **cell;
                    let mut r = col().key(format!("row-{i}")).w_full().child(text(format!("r{i}={v}")).key("label"));
                    // Odd values add a second child node, shifting every following row's span index.
                    if v % 2 == 1 {
                        r = r.child(el().key("badge").size(6.0, 6.0));
                    }
                    r
                })
            }))
        }))
    }

    const N: usize = 64;
    let mut rt = Runtime::new(
        App { rows: (0..N).map(|_| Tracked::new(0)).collect() },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo.flattened.len(), N + 1, "outer + all row regions flattened");

    // Mutate row 10 to odd (adds a node, shifting rows 11..N in the flattened array).
    let builds_before = rt.commit.memo_builds();
    *rt.state.rows[10] = 1;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_builds() - builds_before,
        2,
        "only outer and row 10 should rebuild when row 10 grows"
    );
    assert_eq!(rt.core().commit.memo.flattened.len(), N + 1);

    let builds_before = rt.commit.memo_builds();
    *rt.state.rows[25] = 2;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_builds() - builds_before,
        2,
        "only outer and the single dirty row region should rebuild"
    );
    assert_eq!(rt.core().commit.memo.flattened.len(), N + 1);
    assert!(
        region_warnings().iter().all(|w| !w.contains("row-") && !w.contains("outer")),
        "no stale-region warnings: {:?}",
        region_warnings()
    );
    let els = rt.elements();
    assert!(els.iter().any(|e| e.text.as_deref() == Some("r10=1")));
    assert!(els.iter().any(|e| e.text.as_deref() == Some("r25=2")));
    assert!(els.iter().any(|e| e.text.as_deref() == Some("r63=0")));
}

#[test]
fn many_memo_rows_keep_flattened_entries_across_single_row_updates() {
    struct App {
        versions: Vec<u32>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().children(s.versions.iter().enumerate().map(|(i, &v)| {
            memo(format!("row-{i}"), v, || {
                col().w_full().h(20.0).child(text(format!("row {i} v{v}")).key("t"))
            })
        }))
    }
    const N: usize = 1_500;
    let mut rt = Runtime::new(App { versions: vec![0; N] }, view, (320.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo.flattened.len(), N);

    let builds_before = rt.commit.memo_builds();
    rt.state.versions[N / 2] += 1;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds() - builds_before, 1);
    assert_eq!(rt.core().commit.memo.flattened.len(), N);
}
