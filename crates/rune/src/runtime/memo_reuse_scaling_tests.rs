use super::*;
use crate::memo::region_warnings;
use crate::{Cx, El, Env, Runtime, Tracked, col, el, memo, region, text};

fn test_inherited() -> InheritedFlatten {
    InheritedFlatten {
        motion: crate::tok::motion::DEFAULT,
        in_row: RowLayout::Free,
        parent_is_stack: false,
        instant_changes: false,
        instant_entrances: false,
        hidden: false,
        inert: false,
        selection_off: false,
        freeze_while_selected: false,
        in_secure: false,
        flow: crate::el::Flow::Ltr,
        directed: false, lang: None,
        in_whole_rows: false,
        trace_namespace: None,
        scale_bits: 1.0f32.to_bits(),
        foreground: None,
    }
}

fn stub_node(id: u64) -> Node {
    let mut flags = types::NodeFlags::default();
    flags.set(types::NodeFlags::IN_FLOW, true);
    flags.set(types::NodeFlags::MOVED_STUB, true);
    Node {
        id: NodeId(id),
        path: types::NodePath::empty(),
        key: types::NodeKey::NONE,
        handlers: Default::default(),
        cold: Default::default(),
        vis: Visual::default(),
        target: [0.0; 4],
        taffy: SlotId(0),
        epoch: 0,
        flags,
        parent_idx: types::ParentIdx::NONE,
        role_tag: crate::el::RoleTag::GROUP,
        vis_flags: crate::el::VisualFlags::default(), layout_flags: Default::default(),
        hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
        motion_idx: types::NodeTables::DEFAULT_MOTION,
        geom_flags: types::NodeGeomFlags::ZERO, lang_idx: types::NodeTables::NO_LANG,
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
        flags: FlattenedMemo::slice_flags(&nodes[start..start + len]),
    }
}

#[test]
fn commit_flattened_rebases_reordered_shifted_path_rebased_nested_and_drops_uncovered() {
    // Old nodes: 0..20 (ids 100..120).
    let old_nodes: Vec<Node> = (0..20).map(|i| stub_node(100 + i as u64)).collect();
    // New nodes: 0..24 (ids 200..224) so path-rebased spans get distinct root/last ids.
    let new_nodes: Vec<Node> = (0..24).map(|i| stub_node(200 + i as u64)).collect();

    let mut cache = MemoReuseCache::default();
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
        PendingFlat { target: FlatTarget::Memo(20), start: 18, len: 2, inherited: test_inherited(), hover_within: None },
        PendingFlat { target: FlatTarget::List(21), start: 20, len: 3, inherited: test_inherited(), hover_within: None },
    ];

    cache.commit_flattened(&new_nodes, new_nodes.len(), Some(pending), reused);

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
    let pending2 = vec![PendingFlat { target: FlatTarget::Memo(30), start: 0, len: 1, inherited: test_inherited(), hover_within: None }];
    cache.commit_flattened(&new_nodes, new_nodes.len(), Some(pending2), Vec::new());
    assert_eq!(cache.flattened.len(), 1);
    assert!(cache.flattened.contains_key(&30));
    assert!(cache.flattened_lists.is_empty());
}

#[test]
fn commit_flattened_scales_near_linearly_for_large_span_counts() {
    fn bench_once(n: usize) -> std::time::Duration {
        let total = 1 + n * 2;
        let nodes: Vec<Node> = (0..total).map(|i| stub_node(i as u64 + 1)).collect();
        let mut cache = MemoReuseCache::default();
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
            target: FlatTarget::Memo((n + 10) as u64),
            start: 1 + changed * 2,
            len: 2,
            inherited: test_inherited(),
            hover_within: None,
        }];
        let t0 = crate::time::now();
        cache.commit_flattened(&nodes, nodes.len(), Some(pending), reused);
        let elapsed = t0.elapsed();
        assert_eq!(cache.flattened.len(), n);
        assert!(!cache.flattened.contains_key(&(changed as u64 + 1)));
        assert!(cache.flattened.contains_key(&((n + 10) as u64)));
        elapsed
    }

    // Equal total work (8 * 1_000 vs 1 * 8_000):
    // - O(N^2) makes the single 8_000 call ~8x slower than 8x 1_000 calls (64M vs 8M ops).
    // - O(N log N) makes it ~1.3x (8_000 * 13 vs 8 * 1_000 * 10).
    let _ = bench_once(1_000);
    let _ = bench_once(8_000);
    let mut ratios = Vec::with_capacity(5);
    for _ in 0..5 {
        let small: std::time::Duration = (0..8).map(|_| bench_once(1_000)).sum();
        let large = bench_once(8_000);
        ratios.push(large.as_secs_f64() / small.as_secs_f64().max(1e-9));
    }
    ratios.sort_by(f64::total_cmp);
    let median = ratios[2];
    assert!(
        median < 5.0,
        "commit_flattened scaled super-linearly (1x8000 / 8x1000 median ratio = {median:.2}x, ratios = {ratios:?})"
    );
}

#[test]
fn nested_row_regions_reuse_unchanged_rows_and_shift_flattened_spans_on_growth() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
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
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), N + 1, "outer + all row regions flattened");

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
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), N + 1);

    let builds_before = rt.commit.memo_builds();
    *rt.state.rows[25] = 2;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.commit.memo_builds() - builds_before,
        2,
        "only outer and the single dirty row region should rebuild"
    );
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), N + 1);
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
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), N);

    let builds_before = rt.commit.memo_builds();
    rt.state.versions[N / 2] += 1;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds() - builds_before, 1);
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), N);
}

#[test]
fn clean_apply_spans_emits_maximal_subruns_around_group_fade_matched_and_looping() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(memo("sidebar", 0u32, || {
            col().w_full().children([
                el().key("c0").size(20.0, 10.0),
                el().key("c1").size(20.0, 10.0),
                el().key("fade").size(20.0, 10.0).group_opacity(0.0, 1.0),
                el().key("c3").size(20.0, 10.0),
                el().key("match").size(20.0, 10.0).matched("pill"),
                el().key("c5").size(20.0, 10.0),
                el().key("c6").size(20.0, 10.0),
                el().key("spin").size(20.0, 10.0).looping(crate::LoopSpec::rotation(1.0)),
                el().key("c8").size(20.0, 10.0),
            ])
        }))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let idx_of = |nodes: &[Node], key: &str| {
        nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect(key)
    };
    let sb = idx_of(&rt.core().tree.nodes, "sidebar");
    let fade = idx_of(&rt.core().tree.nodes, "fade");
    let matched = idx_of(&rt.core().tree.nodes, "match");
    let spin = idx_of(&rt.core().tree.nodes, "spin");
    let span_len = rt.core().tree.nodes.len() - sb;
    assert_eq!(span_len, 10);

    // Ensure `old.group_fade` is active on `fade` regardless of hover state.
    rt.core_mut().tree.nodes[fade].set_group_fade(true);
    let nodes = rt.core().tree.nodes.clone();
    let reused = [ReusedSpan { new_start: sb, old_start: sb, len: span_len, same_path: true, moved: false }];
    let empty_live = HashMap::default();
    let mut out = Vec::new();
    {
        let core = rt.core();
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &empty_live, &nodes, core.geom(), &reused, true, |_| 0.0, &mut out);
    }
    let ranges: Vec<(usize, usize)> = out.iter().map(|s| (s.new_start, s.new_start + s.len)).collect();
    assert_eq!(
        ranges,
        vec![
            (sb, fade),
            (fade + 1, matched),
            (matched + 1, spin),
            (spin + 1, sb + span_len),
        ],
        "clean_apply_spans must split around group_fade, matched, and looping instead of dropping the whole span",
    );
    for s in &out {
        assert_eq!(s.new_start, s.old_start);
    }
    assert!(!is_in_clean_spans(&out, fade));
    assert!(!is_in_clean_spans(&out, matched));
    assert!(!is_in_clean_spans(&out, spin));
    assert!(is_in_clean_spans(&out, sb));
    assert!(is_in_clean_spans(&out, sb + 1));
    assert!(is_in_clean_spans(&out, sb + span_len - 1));

    // When the span root itself is unclean, interior clean sub-runs still survive.
    let mut dirty_root_nodes = nodes.clone();
    let sb_r = rt.core().node_local(sb);
    let mut dirty_ov = HashMap::default();
    types::set_local_override(&mut dirty_ov, &mut dirty_root_nodes[sb], MRect::new(sb_r.x + 5.0, sb_r.y, sb_r.w, sb_r.h));
    {
        let core = rt.core();
        let dg = types::NodeGeom::with_overrides(&core.commit.layout, &dirty_ov);
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &empty_live, &dirty_root_nodes, dg, &reused, true, |_| 0.0, &mut out);
    }
    let ranges: Vec<(usize, usize)> = out.iter().map(|s| (s.new_start, s.new_start + s.len)).collect();
    assert_eq!(
        ranges,
        vec![
            (sb + 1, fade),
            (fade + 1, matched),
            (matched + 1, spin),
            (spin + 1, sb + span_len),
        ],
    );
}

#[test]
fn clean_apply_spans_respects_snaps_first_child_flights_and_live_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().child(memo("panel", 0u32, || {
            col().w_full().children([
                el().key("first").size(20.0, 10.0),
                el().key("second").size(20.0, 10.0),
                el().key("third").size(20.0, 10.0),
            ])
        }))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let p = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("panel")).unwrap();
    let len = rt.core().tree.nodes.len() - p;
    assert_eq!(len, 4);
    let reused = [ReusedSpan { new_start: p, old_start: p, len, same_path: true, moved: false }];
    let empty_live = HashMap::default();
    let mut out = Vec::new();

    // 1. Live row entry must stay unskipped so `apply` sets `live_row` for unclean descendants.
    let mut live_rows = HashMap::default();
    live_rows.insert(rt.core().tree.nodes[p].id, row_reorder::LiveRow { ink: true, shift: Some(0.0), joins: false });
    let nodes = rt.core().tree.nodes.clone();
    {
        let core = rt.core();
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &live_rows, &nodes, core.geom(), &reused, true, |_| 0.0, &mut out);
    }
    assert_eq!(out.iter().map(|s| (s.new_start, s.len)).collect::<Vec<_>>(), vec![(p + 1, 3)]);

    // 2. Resting first `RowLayout::Snaps` child with `group_fade` still allows skipping later siblings.
    rt.core_mut().tree.nodes[p + 1].set_group_fade(true);
    let mut snaps_nodes = rt.core().tree.nodes.clone();
    for k in 1..len {
        snaps_nodes[p + k].set_in_row(RowLayout::Snaps);
    }
    {
        let core = rt.core();
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &empty_live, &snaps_nodes, core.geom(), &reused, true, |_| 0.0, &mut out);
    }
    assert_eq!(
        out.iter().map(|s| (s.new_start, s.len)).collect::<Vec<_>>(),
        vec![(p, 1), (p + 2, 2)],
    );

    // 3. Un-resting first `RowLayout::Snaps` child stops skipping remaining siblings in the span
    //    so `top_moved[p]` -> `slide_with_row` runs on them.
    rt.core_mut().tree.nodes[p + 1].set_group_fade(false);
    let sn_r = rt.core().node_local(p + 1);
    let mut sn_ov = HashMap::default();
    types::set_local_override(&mut sn_ov, &mut snaps_nodes[p + 1], MRect::new(sn_r.x, sn_r.y + 12.0, sn_r.w, sn_r.h));
    {
        let core = rt.core();
        let sg = types::NodeGeom::with_overrides(&core.commit.layout, &sn_ov);
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &empty_live, &snaps_nodes, sg, &reused, true, |_| 0.0, &mut out);
    }
    assert_eq!(
        out.iter().map(|s| (s.new_start, s.len)).collect::<Vec<_>>(),
        vec![(p, 1)],
    );

    // 4. Active matched flight inside the span prevents skipping its ancestors (`slid` propagation).
    let flying_id = rt.core().tree.nodes[p + 2].id;
    let flying_rect = rt.core().node_local(p + 2);
    rt.core_mut().motion.flying.push((flying_id, flying_rect));
    {
        let core = rt.core();
        core.commit.clean_apply_spans(&core.tree, &core.scene, &core.motion, &empty_live, &nodes, core.geom(), &reused, true, |_| 0.0, &mut out);
    }
    assert!(out.is_empty(), "span holding a flying node must not skip ancestors");
}

#[test]
fn memo_with_text_input_reuses_flattened_slice_and_keeps_editing_identical_to_fresh() {
    use crate::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

    struct ComposerApp {
        use_region: bool,
        badge: Tracked<u32>,
        draft: Tracked<TextEdit>,
    }

    fn view(s: &ComposerApp, _: &mut Cx<ComposerApp>) -> El {
        let header = text(format!("unread {}", *s.badge)).key("badge").font(TextStyle::new(12.0, 400.0));
        let build_dock = || {
            col().w_full().gap(4.0).children([
                text("Composer").key("dock-title").font(TextStyle::new(11.0, 400.0)),
                text_input(&s.draft, TextStyle::new(13.0, 400.0))
                    .key("prompt")
                    .w_full()
                    .h(48.0)
                    .on_edit(|app: &mut ComposerApp| &mut *app.draft),
                el().key("send-btn").size(40.0, 24.0),
            ])
        };
        let dock = if s.use_region {
            region("composer-dock", build_dock)
        } else {
            build_dock().key("composer-dock")
        };
        col().w_full().h_full().gap(6.0).children([header, dock])
    }

    let make = |use_region| ComposerApp {
        use_region,
        badge: Tracked::new(0),
        draft: Tracked::new(TextEdit::new("line 1\nline 2")),
    };
    let mut rt_m = Runtime::new(make(true), view, (320.0, 200.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (320.0, 200.0), Env::new(true, 1.0));
    rt_m.frame(0.0);
    rt_f.frame(0.0);
    assert_eq!(
        rt_m.core().commit.memo_reuse.flattened.len(),
        1,
        "composer region containing a non-secure TextInput must be flatten-reusable",
    );

    // Unrelated commit must keep the composer region cached and reuse its flattened slice.
    let builds_before = rt_m.commit.memo_builds();
    for _ in 0..4 {
        rt_m.update(|s, _| *s.badge += 1);
        rt_f.update(|s, _| *s.badge += 1);
        rt_m.frame(1.0 / 60.0);
        rt_f.frame(1.0 / 60.0);
    }
    assert_eq!(rt_m.commit.memo_builds(), builds_before);
    assert_eq!(rt_m.core().commit.memo_reuse.flattened.len(), 1);

    // Focus by click, type text, move caret, and verify identical state across memoized and fresh.
    let (px, py) = rt_m.find("prompt").expect("prompt");
    for rt in [&mut rt_m, &mut rt_f] {
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Text("?".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt_m.state.draft.text, rt_f.state.draft.text);
    assert_eq!(rt_m.state.draft.focus, rt_f.state.draft.focus);
    assert_eq!(rt_m.state.draft.anchor, rt_f.state.draft.anchor);
    assert_eq!(rt_m.state.draft.focused, rt_f.state.draft.focused);
    assert!(rt_m.state.draft.focused);
    assert!(rt_m.state.draft.text.contains("?!"));

    // Subsequent unrelated commit while focused still reuses the flattened slice.
    let builds_after_edit = rt_m.commit.memo_builds();
    rt_m.update(|s, _| *s.badge += 1);
    rt_f.update(|s, _| *s.badge += 1);
    rt_m.frame(1.0 / 60.0);
    rt_f.frame(1.0 / 60.0);
    assert_eq!(rt_m.commit.memo_builds(), builds_after_edit);
    assert_eq!(rt_m.core().commit.memo_reuse.flattened.len(), 1);
    let snap = |rt: &Runtime<ComposerApp>| -> Vec<_> {
        rt.elements().into_iter().map(|e| (e.key, e.focused, e.text, e.rect)).collect()
    };
    assert_eq!(snap(&rt_m), snap(&rt_f));
}

#[test]
fn memo_with_secure_text_input_stays_non_reusable() {
    use crate::{TextEdit, TextStyle, text_input};

    struct App {
        pw: TextEdit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().child(memo("auth", 0u32, || {
            col().child(text_input(&s.pw, TextStyle::new(13.0, 400.0)).secure().w(120.0).h(28.0))
        }))
    }
    let mut pw = TextEdit::new("secret");
    pw.set_secure(true);
    let mut rt = Runtime::new(App { pw }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        rt.core().commit.memo_reuse.flattened.is_empty(),
        "memo holding a secure TextInput must not record a reusable flattened slice",
    );
}

#[test]
fn memo_with_input_moves_non_input_siblings_clones_input_and_restores_on_discard() {
    use crate::{TextEdit, TextStyle, text_input};

    struct App {
        draft: TextEdit,
        badge: u32,
        header_h: f32,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let measured_h = cx.layout("hdr").map_or(20.0, |r| r[3]);
        let has_caret = cx.caret("field").is_some();
        col()
            .w_full()
            .child(col().key("hdr").w(120.0).h(s.header_h))
            .child(text(&format!("b:{}:{measured_h:.0}:{}", s.badge, u8::from(has_caret))).key("badge"))
            .child(memo("composer", 0u32, || {
                let mut c = col().w(240.0).child(text("before").key("sib-before"));
                for i in 0..8 {
                    c = c.child(text(&format!("chip-{i}")).key(&format!("chip-{i}")));
                }
                c.child(text_input(&s.draft, TextStyle::new(13.0, 400.0)).key("field").w(180.0).h(28.0).on_edit(|a: &mut App| &mut a.draft))
                    .child(text("after").key("sib-after"))
            }))
    }
    let path_ptr = |rt: &Runtime<App>, key: &str| -> usize {
        rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect(key).path.as_ptr() as usize
    };
    let epoch_of = |rt: &Runtime<App>, key: &str| -> u32 {
        rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect(key).epoch
    };

    let mut draft = TextEdit::new("hello");
    draft.focused = true;
    let mut rt = Runtime::new(App { draft, badge: 0, header_h: 20.0 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), 1);

    let ptr_wrap = path_ptr(&rt, "composer");
    let ptr_before = path_ptr(&rt, "sib-before");
    let ptr_chip = path_ptr(&rt, "chip-5");
    let ptr_after = path_ptr(&rt, "sib-after");
    let ep_before = epoch_of(&rt, "sib-before");
    let ep_after = epoch_of(&rt, "sib-after");
    let ep_field0 = epoch_of(&rt, "field");

    // 1. Small unrelated commit: non-input siblings move in place (same String buffer & epoch),
    //    while the input node is cloned (epoch bumped) and the memo stays cached.
    let builds0 = rt.commit.memo_builds();
    rt.update(|s, _| s.badge += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds(), builds0, "composer memo must be reused");
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), 1, "single ReusedSpan keeps memo cached");
    assert_eq!(path_ptr(&rt, "composer"), ptr_wrap, "memo root moved without cloning path");
    assert_eq!(path_ptr(&rt, "sib-before"), ptr_before, "leading non-input sibling moved");
    assert_eq!(path_ptr(&rt, "chip-5"), ptr_chip, "interior non-input sibling moved");
    assert_eq!(path_ptr(&rt, "sib-after"), ptr_after, "trailing non-input sibling moved");
    assert_eq!(epoch_of(&rt, "sib-before"), ep_before);
    assert_eq!(epoch_of(&rt, "sib-after"), ep_after);
    assert_ne!(epoch_of(&rt, "field"), ep_field0, "cloned input node bumps paint epoch");
    assert!(rt.tree.nodes.iter().all(|n| !n.is_moved_stub()));

    // 2. Direct layout-read change forces `settle_layout_reads` -> `discard_measured` ->
    //    `restore_moved_nodes` -> re-measure on the mixed span (moved siblings + cloned input).
    let ep_field1 = epoch_of(&rt, "field");
    rt.update(|s, _| s.header_h = 48.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds(), builds0, "memo stays reused across discard_measured rollback");
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), 1);
    assert_eq!(path_ptr(&rt, "composer"), ptr_wrap, "root restored and re-moved across discard_measured");
    assert_eq!(path_ptr(&rt, "sib-before"), ptr_before, "leading sibling restored and re-moved");
    assert_eq!(path_ptr(&rt, "chip-5"), ptr_chip, "interior sibling restored and re-moved");
    assert_eq!(path_ptr(&rt, "sib-after"), ptr_after, "trailing sibling restored and re-moved");
    assert_ne!(epoch_of(&rt, "field"), ep_field1);
    assert!(rt.tree.nodes.iter().all(|n| !n.is_moved_stub()));
    let field = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("field")).unwrap();
    assert!(field.input.as_ref().is_some_and(|i| i.edit.focused && i.edit.text == "hello"));

    // 3. Explicit `restore_moved_nodes` rollback check on a raw mixed span leaves `old_nodes` intact.
    let mut old_nodes = rt.tree.nodes.clone();
    let span_start = old_nodes.iter().position(|n| n.key.as_deref() == Some("composer")).unwrap();
    let span_end = old_nodes.iter().position(|n| n.key.as_deref() == Some("sib-after")).unwrap() + 1;
    let span_len = span_end - span_start;
    let input_rel = old_nodes[span_start..span_start + span_len]
        .iter()
        .position(|n| n.input.is_some())
        .unwrap();
    let old_input_epoch = old_nodes[span_start + input_rel].epoch;
    let old_sib_ptr = old_nodes[span_start + 1].path.as_ptr() as usize;
    let mut new_nodes = Vec::with_capacity(span_len);
    for k in 0..span_len {
        let slot = &mut old_nodes[span_start + k];
        if slot.input.is_some() {
            let mut copy = slot.clone();
            copy.epoch = copy.epoch.wrapping_add(99);
            new_nodes.push(copy);
        } else {
            new_nodes.push(Node::take_moved(slot));
        }
    }
    assert!(old_nodes[span_start + 1].is_moved_stub());
    assert!(!old_nodes[span_start + input_rel].is_moved_stub());
    let span = [ReusedSpan { new_start: 0, old_start: span_start, len: span_len, same_path: true, moved: false }];
    restore_moved_nodes(&mut old_nodes, &mut new_nodes, rt.geom(), rt.geom(), &span, &mut Default::default());
    assert!(old_nodes[span_start..span_start + span_len].iter().all(|n| !n.is_moved_stub()));
    assert_eq!(old_nodes[span_start + 1].path.as_ptr() as usize, old_sib_ptr);
    assert_eq!(old_nodes[span_start + input_rel].epoch, old_input_epoch, "cloned input kept intact in old_nodes");
}

#[test]
fn flattened_memo_capability_flags_match_slice_contents_and_pixel_aspect_invalidation() {
    use crate::{Pixels, TextEdit, TextStyle, text_input};

    // 1. Unit-level check on synthetic slices for all four flag bits.
    let plain = stub_node(1);
    assert_eq!(FlattenedMemo::slice_flags(std::slice::from_ref(&plain)), 0);

    let mut overflow = stub_node(2);
    overflow.motion_idx = types::NodeTables::OVERFLOW;
    assert_eq!(
        FlattenedMemo::slice_flags(std::slice::from_ref(&overflow)),
        FlattenedMemo::HAS_OVERFLOW
    );

    let mut sec = stub_node(3);
    sec.cold_mut().a11y.secure = true;
    assert_eq!(
        FlattenedMemo::slice_flags(std::slice::from_ref(&sec)),
        FlattenedMemo::HAS_SECURE
    );

    let mut pa = stub_node(4);
    pa.cold_mut().rare_mut().pixel_aspect = Some(16.0 / 9.0);
    assert_eq!(
        FlattenedMemo::slice_flags(std::slice::from_ref(&pa)),
        FlattenedMemo::HAS_PIXEL_ASPECT
    );

    // 2. Live Runtime memos: plain (0), input (HAS_INPUT), and pixel-aspect (HAS_PIXEL_ASPECT).
    struct State {
        draft: TextEdit,
        px: Pixels,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Mutating `Pixels` inside `view` simulates a background decode landing after
        // `frame.rs::pixel_aspect_changed()` ran, so `old.cold.pixel_aspect` still holds the
        // previous ratio and `reuse_flattened_slice` must reject via `HAS_PIXEL_ASPECT`.
        if s.tick == 1 {
            s.px.set(4, 4, vec![255u8; 64]);
        }
        col()
            .w_full()
            .child(memo("plain-m", 0u32, || col().child(text("static"))))
            .child(memo("input-m", 0u32, || {
                col().child(text_input(&s.draft, TextStyle::new(13.0, 400.0)).key("fld").w(120.0).h(24.0))
            }))
            .child(memo("pic-m", 0u32, || {
                col().child(el().key("pic").w(80.0).pixels(&s.px))
            }))
            .child(text(format!("t{}", s.tick)))
    }
    let px = Pixels::new();
    px.set(4, 2, vec![255u8; 32]);
    let mut rt = Runtime::new(
        State { draft: TextEdit::new("hi"), px: px.clone(), tick: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().commit.memo_reuse.flattened.len(), 3);
    let mut saw_plain = false;
    let mut saw_input = false;
    let mut saw_pic = false;
    for flat in rt.core().commit.memo_reuse.flattened.values() {
        let slice = &rt.tree.nodes[flat.start..flat.start + flat.len];
        assert_eq!(flat.flags, FlattenedMemo::slice_flags(slice));
        if flat.flags == 0 {
            saw_plain = true;
        }
        if flat.has_input() {
            saw_input = true;
        }
        if flat.has_pixel_aspect() {
            saw_pic = true;
        }
    }
    assert!(saw_plain && saw_input && saw_pic, "expected plain, input, and pixel_aspect flags");

    // Triggering `s.tick == 1` changes `px` from 4x2 to 4x4 during commit, rejecting `pic-m` reuse.
    let pic_h_before = rt.geom().h(rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("pic")).unwrap());
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let pic_h_after = rt.geom().h(rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("pic")).unwrap());
    assert!(
        (pic_h_after - pic_h_before * 2.0).abs() < 1.0,
        "pixel aspect change must invalidate reused memo: {pic_h_before} -> {pic_h_after}"
    );

    // Steady commit reuses all three memos (`plain-m`, `input-m`, `pic-m`).
    rt.update(|s, _| s.tick = 2);
    rt.frame(1.0 / 60.0);
    let reused_all = rt.core().commit.memo_reuse.last_reused_nodes;
    assert!(reused_all >= 6, "expected all three memos reused, got {reused_all}");

    // Dynamically promoting an already-mounted input inside `input-m` to secure (as `sync_focus`
    // does in `input/focus/set.rs`) must reject reuse even though `FlattenedMemo::HAS_SECURE` was 0.
    let fld_node = rt
        .core_mut()
        .tree
        .nodes
        .iter_mut()
        .find(|n| n.key.as_deref() == Some("fld"))
        .unwrap();
    fld_node.cold_mut().a11y.secure = true;
    rt.update(|s, _| s.tick = 3);
    rt.frame(1.0 / 60.0);
    let reused_after_secure = rt.core().commit.memo_reuse.last_reused_nodes;
    assert!(
        reused_after_secure < reused_all,
        "dynamically promoted secure input must reject memo reuse ({reused_all} -> {reused_after_secure})"
    );
}

#[test]
fn place_with_reused_stops_before_detached_inline_box_children_in_unchanged_memo() {
    use crate::InlineBox;

    struct State {
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .child(memo("inline-card", 0u32, || {
                col()
                    .key("card")
                    .w(260.0)
                    .padding(6.0)
                    .gap(4.0)
                    .child(text("Header").key("hdr"))
                    .child(
                        text("Status  ready with badge")
                            .key("inline-txt")
                            .w_full()
                            .wrap()
                            .inline(7, InlineBox::new(28.0, 14.0), el().key("badge").size(28.0, 14.0)),
                    )
                    .child(text("Footer").key("ftr"))
            }))
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let badge0 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("badge")).unwrap();
    let (local0, target0) = (rt.node_local_of(badge0), badge0.target);
    assert!(local0.x > 0.0 && local0.w == 28.0 && local0.h == 14.0, "inline badge placed: {local0:?}");

    // Mutate only the sibling below `inline-card`: the memo root keeps bit-identical geometry so
    // `place_with_reused` enters its fast-copy path and must stop cleanly before `inline-txt` /
    // `badge` (whose detached geometry is produced by `place_inline_children`, not Taffy).
    let builds0 = rt.commit.memo_builds();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.memo_builds(), builds0, "inline-card memo must be reused");
    let badge1 = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("badge")).unwrap();
    assert_eq!(rt.node_local_of(badge1), local0);
    assert_eq!(badge1.target, target0);
}

#[test]
fn direct_root_text_input_memo_parity_editing_and_discard_measured_rollback() {
    use crate::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

    struct App { use_region: bool, badge: Tracked<u32>, header_h: Tracked<f32>, draft: Tracked<TextEdit> }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let h = cx.layout("hdr").map_or(20.0, |r| r[3]);
        let build = || text_input(&s.draft, TextStyle::new(13.0, 400.0)).w(180.0).h(48.0).on_edit(|a: &mut App| &mut *a.draft);
        let field = if s.use_region { region("direct-input", build) } else { build().key("direct-input") };
        col().w_full().h_full().gap(4.0)
            .child(col().key("hdr").w(120.0).h(*s.header_h))
            .child(text(format!("b:{}:{h:.0}", *s.badge)).key("badge"))
            .child(field)
    }
    let snap = |rt: &Runtime<App>| -> Vec<_> { rt.elements().into_iter().map(|e| (e.key, e.focused, e.text, e.caret, e.rect)).collect() };
    let both = |a: &mut Runtime<App>, b: &mut Runtime<App>, f: fn(&mut Runtime<App>)| {
        f(a); f(b); a.frame(1.0 / 60.0); b.frame(1.0 / 60.0);
        assert_eq!(snap(a), snap(b));
    };
    let make = |use_region| App {
        use_region, badge: Tracked::new(0), header_h: Tracked::new(20.0), draft: Tracked::new(TextEdit::new("line 1\nline 2")),
    };
    let mut rt_m = Runtime::new(make(true), view, (320.0, 220.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (320.0, 220.0), Env::new(true, 1.0));
    rt_m.frame(0.0); rt_f.frame(0.0);
    assert_eq!(rt_m.core().commit.memo_reuse.flattened.len(), 1);
    assert_eq!(snap(&rt_m), snap(&rt_f));

    let builds0 = rt_m.commit.memo_builds();
    for _ in 0..3 { both(&mut rt_m, &mut rt_f, |rt| rt.update(|s, _| *s.badge += 1)); }
    assert_eq!(rt_m.commit.memo_builds(), builds0);
    assert!(rt_m.core().commit.memo_reuse.last_reused_nodes >= 1);

    let (px, py) = rt_m.find("direct-input").expect("direct-input");
    for rt in [&mut rt_m, &mut rt_f] {
        rt.pointer_down(px, py); rt.pointer_up(px, py); rt.frame(1.0 / 60.0);
        for key in [Key::Text("!".into()), Key::Left, Key::Text("?".into())] {
            rt.key(KeyEvent { key, mods: Mods::default() }); rt.frame(1.0 / 60.0);
        }
    }
    assert!(rt_m.state.draft.focused && rt_m.state.draft.text.contains("?!"));
    assert_eq!(snap(&rt_m), snap(&rt_f));

    // Sibling commit while focused + `cx.layout("hdr")` change forcing `discard_measured` rollback.
    let builds_after_edit = rt_m.commit.memo_builds();
    both(&mut rt_m, &mut rt_f, |rt| rt.update(|s, _| *s.badge += 1));
    assert_eq!(rt_m.commit.memo_builds(), builds_after_edit);
    assert!(rt_m.core().commit.memo_reuse.last_reused_nodes >= 1);
    both(&mut rt_m, &mut rt_f, |rt| rt.update(|s, _| *s.header_h = 48.0));
    assert_eq!((rt_m.commit.memo_builds(), rt_m.core().commit.memo_reuse.flattened.len()), (builds_after_edit, 1));
    assert!(rt_m.core().commit.memo_reuse.last_reused_nodes >= 1 && rt_m.tree.nodes.iter().all(|n| !n.is_moved_stub()));
}

#[test]
fn direct_root_text_input_memo_invalidation_pool_and_security_matrix() {
    use crate::el::InputSpec;
    use crate::{Color, Direction, TextEdit, TextStyle, text_input};
    type Step = fn(&mut Runtime<App>);

    struct App {
        use_memo: bool, doc: TextEdit, doc_ver: u64, tick: u32,
        post_placeholder: bool, post_read_only: bool, post_width: bool,
        fg: Option<Color>, rtl: bool, inert: bool, secure_parent: bool, zoom: f32, prefix: bool,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        if let Some(c) = s.fg { cx.foreground(c); }
        cx.zoom(s.zoom);
        let build = || text_input(&s.doc, TextStyle::new(13.0, 400.0)).w(180.0).h(32.0);
        let mut field = if s.use_memo { memo("field", s.doc_ver, build) } else { build().key("field") };
        if s.post_placeholder { field = field.placeholder("hint", Color::WHITE); }
        if s.post_read_only { field = field.read_only(true); }
        if s.post_width { field = field.w(240.0); }
        let mut host = col().child(field);
        if s.rtl { host = host.dir(Direction::Rtl); }
        if s.inert { host = host.inert(); }
        if s.secure_parent { host = host.secure(); }
        let mut root = col().w_full().child(text(format!("t{}", s.tick)).key("tick"));
        if s.prefix { root = root.child(el().h(4.0)); }
        root.child(host)
    }
    let snap = |rt: &Runtime<App>| -> Vec<_> { rt.elements().into_iter().map(|e| (e.key, e.focused, e.inert, e.text, e.caret, e.rect)).collect() };
    let step = |a: &mut Runtime<App>, b: &mut Runtime<App>, f: Step| {
        f(a); f(b); a.frame(1.0 / 60.0); b.frame(1.0 / 60.0);
        assert_eq!(snap(a), snap(b));
    };
    let assert_reuses = |a: &mut Runtime<App>, b: &mut Runtime<App>| {
        let builds = a.commit.memo_builds();
        step(a, b, |rt| rt.update(|s, _| s.tick += 1));
        assert_eq!(a.commit.memo_builds(), builds);
        assert!(a.core().commit.memo_reuse.last_reused_nodes >= 1);
    };
    let make = |use_memo| App {
        use_memo, doc: TextEdit::new("hello world"), doc_ver: 1, tick: 0,
        post_placeholder: false, post_read_only: false, post_width: false,
        fg: None, rtl: false, inert: false, secure_parent: false, zoom: 1.0, prefix: false,
    };
    let mut rt_m = Runtime::new(make(true), view, (320.0, 220.0), Env::new(true, 1.0));
    let mut rt_f = Runtime::new(make(false), view, (320.0, 220.0), Env::new(true, 1.0));
    rt_m.frame(0.0); rt_f.frame(0.0);
    assert_eq!(rt_m.core().commit.memo_reuse.flattened.len(), 1);
    assert_eq!(snap(&rt_m), snap(&rt_f));

    // External edit + `doc_ver += 1` recycles into `INPUT_SPEC_POOL`, then hits the pooled slot.
    InputSpec::clear_pool(); InputSpec::reset_pool_stats();
    rt_m.update(|s, _| { s.doc.insert("!"); s.doc_ver += 1; }); rt_m.frame(1.0 / 60.0);
    assert_eq!((rt_m.core().commit.memo_reuse.last_reused_nodes, InputSpec::pool_len()), (0, 1));
    rt_f.update(|s, _| { s.doc.insert("!"); s.doc_ver += 1; }); rt_f.frame(1.0 / 60.0);
    assert_eq!(snap(&rt_m), snap(&rt_f));
    InputSpec::reset_pool_stats();
    rt_m.update(|s, _| { s.doc.insert("?"); s.doc_ver += 1; }); rt_m.frame(1.0 / 60.0);
    assert_eq!(InputSpec::pool_stats(), (1, 0));
    rt_f.update(|s, _| { s.doc.insert("?"); s.doc_ver += 1; }); rt_f.frame(1.0 / 60.0);
    assert_eq!(snap(&rt_m), snap(&rt_f));
    assert_reuses(&mut rt_m, &mut rt_f);

    // Post-`memo` modifiers reject reuse and resume once removed; inherited/security/path/env invalidate.
    let toggles: [(Step, Step, bool, bool); 8] = [
        (|rt| rt.update(|s, _| s.post_placeholder = true), |rt| rt.update(|s, _| s.post_placeholder = false), true, false),
        (|rt| rt.update(|s, _| s.post_read_only = true), |rt| rt.update(|s, _| s.post_read_only = false), true, false),
        (|rt| rt.update(|s, _| s.post_width = true), |rt| rt.update(|s, _| s.post_width = false), true, false),
        (|rt| rt.update(|s, _| s.fg = Some(Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 })), |rt| rt.update(|s, _| s.fg = None), false, false),
        (|rt| rt.update(|s, _| s.rtl = true), |rt| rt.update(|s, _| s.rtl = false), false, false),
        (|rt| rt.update(|s, _| s.inert = true), |rt| rt.update(|s, _| s.inert = false), false, false),
        (|rt| rt.update(|s, _| s.secure_parent = true), |rt| rt.update(|s, _| s.secure_parent = false), false, true),
        (|rt| rt.update(|s, _| s.prefix = true), |rt| rt.update(|s, _| s.prefix = false), false, false),
    ];
    for (set_on, set_off, check_re_record, stay_blocked) in toggles {
        step(&mut rt_m, &mut rt_f, set_on);
        assert_eq!(rt_m.core().commit.memo_reuse.last_reused_nodes, 0);
        if stay_blocked {
            step(&mut rt_m, &mut rt_f, |rt| rt.update(|s, _| s.tick += 1));
            assert_eq!(rt_m.core().commit.memo_reuse.last_reused_nodes, 0);
        }
        step(&mut rt_m, &mut rt_f, set_off);
        if check_re_record { assert_eq!(rt_m.core().commit.memo_reuse.flattened.len(), 1); }
        assert_reuses(&mut rt_m, &mut rt_f);
    }
    let env_steps: [Step; 3] = [
        |rt| rt.set_system_dark(false),
        |rt| rt.update(|s, _| s.zoom = 1.5),
        |rt| rt.set_viewport((320.0, 220.0), 2.0),
    ];
    for apply_env in env_steps {
        step(&mut rt_m, &mut rt_f, apply_env);
        assert_eq!(rt_m.core().commit.memo_reuse.last_reused_nodes, 0);
        assert_reuses(&mut rt_m, &mut rt_f);
    }
    InputSpec::clear_pool();
}
