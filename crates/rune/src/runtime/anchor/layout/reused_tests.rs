use super::{NodeId, deferred, types};
use crate::el::{Align, Side};
use crate::runtime::MRect;
use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el, memo, row, text};

#[test]
fn place_with_reused_bulk_copy_restores_zero_flags_and_reuses_node_index() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w(300.0)
            .gap(6.0)
            .child(el().key("hdr").size(40.0, 10.0))
            .child(memo("card", 0u32, || {
                col()
                    .key("card")
                    .w(240.0)
                    .padding(8.0)
                    .gap(4.0)
                    .child(el().key("swatch").size(24.0, 16.0))
                    .child(col().key("body").w_full().child(el().key("inner").size(100.0, 12.0)))
            }))
            .child(el().key("tail").size(80.0, 20.0))
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let base = rt.core().tree.slots_slice().to_vec();
    let orig0 = rt.core().tree.root_origins.clone();
    let rebuilds0 = rt.core().tree.node_index.rebuilds();
    assert_eq!(orig0.len(), base.len());

    let card_i = base.iter().position(|n| n.key.as_deref() == Some("card")).expect("card node");
    let mut card_end = card_i + 1;
    while card_end < base.len() && base[card_end].parent().is_some_and(|p| p >= card_i) {
        card_end += 1;
    }
    assert!(card_end - card_i >= 4);
    assert_eq!(base[card_i + 1].geom_flags, types::NodeGeomFlags::EMPTY);
    assert_ne!(orig0[card_i + 1], [0.0, 0.0]);

    let bits = |v: &[[f32; 2]]| -> Vec<[u32; 2]> { v.iter().map(|p| p.map(f32::to_bits)).collect() };
    let orig0_bits = bits(&orig0);

    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, true);
    let text_epoch = m.text_epoch;
    let mut taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    taffy.clear_box_written();
    assert!(m.tree.local_overrides.is_empty());
    assert!(taffy.boxes_clean_since_apply() && !taffy.has_any_box_written());
    assert!(m.tree.node_index.is_synced_len(base.len()));

    // Preserved `card` subtree with unmemoized `NodeId(0)` siblings:
    // reuses `NodeIndex` via `path_ids` without rebuilding and restores exact `root_origins`.
    m.tree.set_dense_nodes_for_test(base.clone());
    for (i, n) in m.tree.slots_slice_mut().iter_mut().enumerate() {
        if i < card_i || i >= card_end {
            n.id = NodeId(0);
        }
    }
    m.tree.root_origins = vec![[999.0, -999.0]; base.len()];
    m.delta.clear();
    m.undo.clear();
    m.tree.sync_topo();
    let _ = m.place_for_solve(&taffy, text_epoch, 1.0_f32.to_bits());
    assert_eq!(m.tree.node_index.rebuilds(), rebuilds0);
    assert_eq!(bits(&m.tree.root_origins), orig0_bits);
    for (got, want) in m.tree.slots_slice().iter().zip(&base) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }

    // Reused subtree whose interior `geom_flags` were cleared to `ZERO` must still restore
    // `geom_flags` and exact `root_origins` even when `root_origins` starts truncated.
    m.tree.set_dense_nodes_for_test(base.clone());
    for n in &mut m.tree.slots_slice_mut()[(card_i + 1)..card_end] {
        n.geom_flags = types::NodeGeomFlags::ZERO;
    }
    m.tree.root_origins = vec![[-1.0, 2.0]; 1];
    m.delta.clear();
    m.delta.updated.push(0);
    m.undo.clear();
    m.tree.sync_topo();
    let _ = m.place_for_solve(&taffy, text_epoch, 1.0_f32.to_bits());
    assert_eq!(m.tree.node_index.rebuilds(), rebuilds0);
    assert_eq!(bits(&m.tree.root_origins), orig0_bits);
    for (got, want) in m.tree.slots_slice().iter().zip(&base) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }

    // Full placement matches bit-for-bit and restores every `NodeId` and `geom_flags`.
    m.tree.set_dense_nodes_for_test(base.clone());
    for n in m.tree.slots_slice_mut() {
        n.id = NodeId(0);
    }
    m.tree.root_origins = vec![[42.0, 42.0]; base.len()];
    m.delta.clear();
    m.undo.clear();
    m.tree.sync_topo();
    m.place(&taffy);
    assert_eq!(bits(&m.tree.root_origins), orig0_bits);
    for (got, want) in m.tree.slots_slice().iter().zip(&base) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }
    *m.layout = taffy;
}

#[test]
fn place_with_reused_keeps_anchored_overlay_and_origins_len_exact() {
    struct State {
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().w(300.0).gap(4.0).child(memo("card", 0u32, || {
            col()
                .key("card")
                .w(200.0)
                .padding(6.0)
                .child(el().key("anchor").size(30.0, 20.0))
                .child(el().key("pop").size(50.0, 16.0).anchored("anchor", Side::Bottom, Align::Start, 4.0))
                .child(el().key("after").size(20.0, 10.0))
        }));
        if s.tick == 0 {
            root = root.child(el().key("extra").size(10.0, 10.0));
        }
        root.child(el().key("foot").size(20.0, 10.0))
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let pop0 = rt.tree.find_slot(|n| n.key.as_deref() == Some("pop")).expect("pop");
    let target0 = rt.node_target(pop0);
    assert_eq!(rt.tree.root_origins.len(), rt.tree.slot_cap());

    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let pop1 = rt.tree.find_slot(|n| n.key.as_deref() == Some("pop")).expect("pop");
    assert_eq!(rt.tree.root_origins.len(), rt.tree.slot_cap());
    assert_eq!(rt.node_target(pop1), target0);
}

#[test]
fn deferred_coalesced_rows_overlay_span_y_and_zero_geom_parity() {
    fn view(with_overlays: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..96).map(|i| {
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(format!("row-{i:02}")))
                        .child(text("meta"))
                }))),
        );
        if *with_overlays {
            root = root
                .child(el().key("pop").size(40.0, 16.0).anchored("r0", Side::Bottom, Align::Start, 4.0))
                .child(el().key("bar").w(4.0).span_y_of("list"));
        }
        root
    }

    let bits = |v: &[[f32; 2]]| -> Vec<[u32; 2]> { v.iter().map(|p| p.map(f32::to_bits)).collect() };
    let assert_parity = |culled: &Runtime<bool>, unculled: &Runtime<bool>| {
        let cn_all = &culled.core().tree;
        let un_all = &unculled.core().tree;
        assert_eq!(cn_all.live_len(), un_all.live_len());
        for ((ci, cn), (ui, un)) in cn_all.walk_nodes().zip(un_all.walk_nodes()) {
            if cn.deferred_offscreen() {
                assert_eq!(cn.geom_flags, types::NodeGeomFlags::ZERO);
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                let p = cn.parent().unwrap();
                assert_eq!(
                    culled.core().tree.root_origins[ci].map(f32::to_bits),
                    culled.core().tree.root_origins[p].map(f32::to_bits)
                );
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un));
                assert_eq!(culled.node_target(ci).map(f32::to_bits), unculled.node_target(ui).map(f32::to_bits));
            }
        }
    };

    for with_overlays in [false, true] {
        let mut culled = Runtime::new(with_overlays, view, (600.0, 240.0), Env::new(true, 1.0));
        let mut unculled = Runtime::new(with_overlays, view, (600.0, 240.0), Env::new(true, 1.0));
        unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
        culled.frame(0.0);
        unculled.frame(0.0);
        let flags = &culled.core().commit.apply_scratch.prev_summary.flags;
        assert_eq!((flags.flag_bits & crate::runtime::commit::prune::flags::F_ABOVE) != 0, with_overlays);
        assert_eq!(!flags.span_y_nodes.is_empty(), with_overlays);

        // Width resizes exercise coalesced `extend_from_slice` when `!with_overlays` and the
        // single-row fallback when `above` / `span_y_of` are present; the height shrink newly
        // defers previously active rows whose `prev_origins` differ from their parent's origin.
        for (step, size) in [(1u32, (780.0, 240.0)), (2, (520.0, 240.0)), (3, (520.0, 128.0))] {
            deferred::reset_deferred_span_fast_copies();
            culled.set_viewport(size, 1.0);
            unculled.set_viewport(size, 1.0);
            culled.frame(f64::from(step) / 60.0);
            unculled.frame(f64::from(step) / 60.0);
            assert_eq!(culled.stats.layout_commit_kind, Some("relayout"));
            if step <= 2 {
                assert!(deferred::deferred_span_fast_copies() > 20);
            }
            assert_parity(&culled, &unculled);
        }

        if with_overlays {
            continue;
        }
        // Direct check: `place_for_solve` skips clean deferred offscreen rows in place and clears
        // stale `local_overrides` / dirty `geom_flags` while preserving bit-exact origins.
        let base = culled.core().tree.slots_slice().to_vec();
        let orig0 = culled.core().tree.root_origins.clone();
        let list_i = base.iter().position(|n| n.key.as_deref() == Some("list")).unwrap();
        let first_row = (list_i + 1..base.len())
            .find(|&i| {
                base[i].parent() == Some(list_i)
                    && !base[i].deferred_offscreen()
                    && base.get(i + 1).is_some_and(|c| c.deferred_offscreen())
            })
            .expect("deferred row");
        let end_row = base.len();
        assert!(end_row - first_row >= 30 && (end_row - first_row) % 3 == 0);
        let deferred_count = base[first_row..end_row].iter().filter(|n| n.deferred_offscreen()).count() as u64;

        let (core, app) = culled.split_mut();
        let (mut m, _text) = core.measurement(&app, true);
        let text_epoch = m.text_epoch;
        let mut taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
        taffy.clear_box_written();

        m.no_above_or_span_y = true;
        m.tree.set_dense_nodes_for_test(base.clone());
        m.tree.root_origins = orig0.clone();
        m.tree.local_overrides.clear();
        m.delta.clear();
        m.undo.clear();
        m.tree.sync_topo();
        deferred::reset_deferred_span_fast_copies();
        let summary = m.place_for_solve(&taffy, text_epoch, 1.0_f32.to_bits());
        assert_eq!(deferred::deferred_span_fast_copies(), deferred_count);
        assert!(
            (first_row..end_row).all(|i| summary.clean_text_spans.iter().any(|&(s, e)| s <= i && i < e)),
            "deferred offscreen rows must be reported in clean_text_spans: {:?}",
            summary.clean_text_spans,
        );
        assert_eq!(bits(&m.tree.root_origins[..end_row]), bits(&orig0[..end_row]));

        m.tree.set_dense_nodes_for_test(base);
        m.tree.root_origins = orig0.clone();
        m.tree.local_overrides.clear();
        let ov_id = m.tree.node(first_row + 1).id;
        m.tree.local_overrides.insert(ov_id, MRect::new(1.0, 2.0, 3.0, 4.0));
        m.tree.node_mut(first_row + 1).geom_flags = types::NodeGeomFlags(types::NodeGeomFlags::HAS_LOCAL_OVERRIDE);
        m.tree.node_mut(first_row + 3).geom_flags = types::NodeGeomFlags::ZERO;
        m.tree.node_mut(first_row + 4).geom_flags = types::NodeGeomFlags::EMPTY;
        m.delta.clear();
        m.undo.clear();
        m.tree.sync_topo();
        let _ = m.place_for_solve(&taffy, text_epoch, 1.0_f32.to_bits());
        assert!(!m.tree.local_overrides.contains_key(&ov_id));
        for n in &m.tree.slots_slice()[first_row..end_row] {
            let want = if n.deferred_offscreen() { types::NodeGeomFlags::ZERO } else { types::NodeGeomFlags::EMPTY };
            assert_eq!(n.geom_flags, want);
        }
        assert_eq!(bits(&m.tree.root_origins[..end_row]), bits(&orig0[..end_row]));
        *m.layout = taffy;
    }
}

fn find_key(tree: &types::TreeState, key: &str) -> usize {
    match tree.find_slot(|n| n.key.as_deref() == Some(key)) {
        Some(idx) => idx,
        None => panic!("missing node keyed {key:?}"),
    }
}

#[test]
fn preceding_deferred_anchor_keeps_downstream_deferred_span_fast_copies_active() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("early-pop")
                    .size(48.0, 20.0)
                    .child(el().key("early-child").absolute(4.0, 6.0).size(12.0, 8.0))
                    .anchored("late-trig", Side::Top, Align::Start, 4.0),
            )
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .scroll(ScrollSpec::default())
                    .child(col().key("list").w_full().children((0..96).map(|i| {
                        row()
                            .key(format!("r{i}"))
                            .w_full()
                            .h(32.0)
                            .child(text(format!("row-{i:02}")))
                            .child(text("meta"))
                    }))),
            )
            .child(el().key("late-trig").absolute(240.0, 120.0).size(60.0, 20.0))
    }

    let mut culled = Runtime::new((), view, (600.0, 240.0), Env::new(true, 1.0));
    let mut unculled = Runtime::new((), view, (600.0, 240.0), Env::new(true, 1.0));
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    culled.frame(0.0);
    unculled.frame(0.0);
    let early_i = find_key(&culled.core().tree, "early-pop");
    let late_i = find_key(&culled.core().tree, "late-trig");
    assert!(early_i < late_i, "early-pop ({early_i}) must precede late-trig ({late_i})");

    for (step, size) in [(1u32, (780.0, 240.0)), (2, (520.0, 240.0))] {
        deferred::reset_deferred_span_fast_copies();
        culled.set_viewport(size, 1.0);
        unculled.set_viewport(size, 1.0);
        culled.frame(f64::from(step) / 60.0);
        unculled.frame(f64::from(step) / 60.0);
        assert_eq!(culled.stats.layout_commit_kind, Some("relayout"));
        assert!(
            deferred::deferred_span_fast_copies() > 20,
            "step {step}: preceding deferred anchor must not disable downstream fast copies",
        );
        let cn_all = &culled.core().tree;
        let un_all = &unculled.core().tree;
        assert_eq!(cn_all.live_len(), un_all.live_len());
        for ((ci, cn), (ui, un)) in cn_all.walk_nodes().zip(un_all.walk_nodes()) {
            if cn.deferred_offscreen() {
                assert_eq!(cn.geom_flags, types::NodeGeomFlags::ZERO);
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                let Some(p) = cn.parent() else { panic!("deferred node {ci} missing parent") };
                assert_eq!(
                    culled.core().tree.root_origins[ci].map(f32::to_bits),
                    culled.core().tree.root_origins[p].map(f32::to_bits),
                );
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un));
                assert_eq!(
                    culled.node_target(ci).map(f32::to_bits),
                    unculled.node_target(ui).map(f32::to_bits),
                );
            }
        }
    }
}

#[test]
fn deferred_anchor_isolation_reused_span_chain_and_live_check_parity() {
    fn view(_tick: &u32, _: &mut Cx<u32>) -> El {
        col()
            .key("root-0")
            .size(800.0, 600.0)
            .child(el().key("early-ref").absolute(20.0, 20.0).size(60.0, 20.0))
            .child(
                col()
                    .key("early-pop")
                    .size(80.0, 40.0)
                    .child(el().key("early-child").absolute(10.0, 10.0).size(20.0, 10.0))
                    .child(
                        col()
                            .key("inner-card")
                            .size(24.0, 12.0)
                            .child(el().key("inner-leaf").size(8.0, 4.0)),
                    )
                    .child(
                        el().key("nested-pop")
                            .size(40.0, 20.0)
                            .anchored("early-ref", Side::Right, Align::Start, 4.0),
                    )
                    .anchored("late-trig", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                el().key("dep-on-early")
                    .size(40.0, 16.0)
                    .anchored("early-child", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                el().key("sib-pop")
                    .size(50.0, 16.0)
                    .anchored("early-ref", Side::Bottom, Align::Start, 4.0),
            )
            .child(memo("card", 0u32, || {
                col()
                    .key("card")
                    .absolute(20.0, 200.0)
                    .size(200.0, 60.0)
                    .padding(6.0)
                    .child(el().key("c1").size(20.0, 10.0))
                    .child(el().key("c2").size(30.0, 10.0))
            }))
            .child(
                el().key("chain-a")
                    .size(40.0, 16.0)
                    .anchored("chain-b", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                el().key("chain-b")
                    .size(40.0, 16.0)
                    .anchored("chain-c", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                el().key("chain-c")
                    .size(40.0, 16.0)
                    .anchored("late-trig", Side::Right, Align::Start, 4.0),
            )
            .child(
                el().key("cyc-a")
                    .size(40.0, 16.0)
                    .anchored("cyc-b", Side::Bottom, Align::Start, 4.0),
            )
            .child(
                el().key("cyc-b")
                    .size(40.0, 16.0)
                    .anchored("cyc-a", Side::Bottom, Align::Start, 4.0),
            )
            .child(el().key("late-trig").absolute(200.0, 100.0).size(60.0, 20.0))
    }

    let mut rt = Runtime::new(0u32, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = &rt.core().tree;
    let early_i = find_key(tree, "early-pop");
    let inner_i = find_key(tree, "inner-card");
    let inner_end = tree.subtree_skip_next(inner_i).unwrap_or(tree.live_len());
    let card_i = find_key(tree, "card");
    let card_end = tree.subtree_skip_next(card_i).unwrap_or(tree.live_len());
    assert!(early_i < inner_i && inner_end <= card_i && card_end - card_i >= 3);

    assert_eq!(rt.node_target(early_i), [200.0, 124.0, 280.0, 164.0]);
    assert_eq!(rt.node_target(find_key(tree, "early-child")), [210.0, 134.0, 230.0, 144.0]);
    assert_eq!(rt.node_target(find_key(tree, "nested-pop")), [84.0, 20.0, 124.0, 40.0]);
    assert_eq!(rt.node_target(find_key(tree, "dep-on-early")), [210.0, 148.0, 250.0, 164.0]);
    assert_eq!(rt.node_target(find_key(tree, "sib-pop")), [20.0, 44.0, 70.0, 60.0]);
    assert_eq!(rt.node_target(find_key(tree, "chain-c")), [264.0, 100.0, 304.0, 116.0]);
    assert_eq!(rt.node_target(find_key(tree, "chain-b")), [264.0, 120.0, 304.0, 136.0]);
    assert_eq!(rt.node_target(find_key(tree, "chain-a")), [264.0, 140.0, 304.0, 156.0]);
    assert_eq!(rt.node_target(find_key(tree, "cyc-a")), [0.0; 4]);
    assert_eq!(rt.node_target(find_key(tree, "cyc-b")), [0.0; 4]);

    #[cfg(debug_assertions)]
    {
        let before = rt.core().view_print();
        rt.update(|tick, _| *tick = 1);
        rt.frame(1.0 / 60.0);
        rt.core_mut().compare_live_check(Some(("anchor_parity".to_owned(), before)));
        assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    }

    let base = rt.core().tree.slots_slice().to_vec();
    let base_ov = rt.core().tree.local_overrides.clone();
    let orig0 = rt.core().tree.root_origins.clone();
    let bits = |v: &[[f32; 2]]| -> Vec<[u32; 2]> { v.iter().map(|p| p.map(f32::to_bits)).collect() };
    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, true);
    let text_epoch = m.text_epoch;
    let mut taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    taffy.clear_box_written();

    let summary = m.place_for_solve(&taffy, text_epoch, 1.0_f32.to_bits());
    let is_clean = |i: usize| summary.clean_text_spans.iter().any(|&(s, e)| s <= i && i < e);
    for i in card_i..card_end {
        assert!(is_clean(i), "card slot {i} must be in clean_text_spans: {:?}", summary.clean_text_spans);
    }
    for i in inner_i..inner_end {
        assert!(!is_clean(i), "deferred-anchor descendant {i} must not be in clean_text_spans: {:?}", summary.clean_text_spans);
    }
    let reused_origins = bits(&m.tree.root_origins);
    let reused_nodes: Vec<_> = m.tree.slots_slice().iter().map(|n| (n.id, n.geom_flags)).collect();

    m.tree.set_dense_nodes_for_test(base);
    m.tree.local_overrides = base_ov;
    for n in m.tree.slots_slice_mut() {
        n.id = NodeId(0);
    }
    m.tree.root_origins = vec![[42.0, 42.0]; orig0.len()];
    m.delta.clear();
    m.undo.clear();
    m.tree.sync_topo();
    m.place(&taffy);
    assert_eq!(reused_origins, bits(&m.tree.root_origins));
    assert_eq!(reused_origins, bits(&orig0));
    for (got, want) in reused_nodes.iter().zip(m.tree.slots_slice()) {
        assert_eq!(*got, (want.id, want.geom_flags));
    }
    *m.layout = taffy;
}

#[test]
fn incremental_place_hits_on_rebuild_and_leaf_shift_and_falls_back_cleanly() {
    use super::incremental;
    use crate::Color;
    use crate::el::Direction;

    struct State {
        tick: u32,
        grow_header: bool,
        wide_meta: bool,
        with_above: bool,
        with_span_y: bool,
        rtl: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let hi = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
        let lo = Color { r: 0.05, g: 0.05, b: 0.05, a: 1.0 };
        let mut root = col()
            .key("root")
            .size(400.0, 400.0)
            .gap(4.0)
            .child(el().key("hdr").size(200.0, if s.grow_header { 48.0 } else { 20.0 }));
        let mut list = col().key("list").w_full().gap(2.0);
        for i in 0..8usize {
            let active = (s.tick as usize) % 8 == i;
            let meta = if s.wide_meta && i == 0 { "wider-meta-text-9999" } else { "m" };
            let mut r = row()
                .key(format!("r{i}"))
                .w_full()
                .h(24.0)
                .fill(if active { hi } else { lo })
                .child(text(format!("item-{i}")).grow(1.0).truncate())
                .child(text(meta));
            if s.rtl && i == 1 {
                r = r.dir(Direction::Rtl);
            }
            list = list.child(r);
        }
        root = root.child(list);
        if s.with_above {
            root = root.child(el().key("pop").size(40.0, 16.0).anchored("hdr", Side::Bottom, Align::Start, 4.0));
        }
        if s.with_span_y {
            root = root.child(el().key("bar").w(4.0).span_y_of("list"));
        }
        root
    }

    let mut rt = Runtime::new(
        State { tick: 0, grow_header: false, wide_meta: false, with_above: false, with_span_y: false, rtl: false },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Fill-only rebuild hits the incremental path and matches full place.
    incremental::reset_place_incremental_hits();
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(incremental::place_incremental_hits() >= 1, "fill-only rebuild should hit incremental place");

    // 2. Leaf text width change shifts leaf origin without shifting any parent: stays incremental.
    let before = incremental::place_incremental_hits();
    rt.update(|s, _| s.wide_meta = true);
    rt.frame(2.0 / 60.0);
    assert!(incremental::place_incremental_hits() > before, "leaf-only origin shift should stay incremental");

    // 3. Non-leaf height change shifts downstream siblings + clean children: falls back & propagates.
    let r2_y_before = rt.node_target(find_key(&rt.core().tree, "r2"))[1];
    let r2_child = rt.core().tree.first_present_child(find_key(&rt.core().tree, "r2")).unwrap();
    let child_y_before = rt.core().tree.root_origins[r2_child][1];
    rt.update(|s, _| s.grow_header = true);
    rt.frame(3.0 / 60.0);
    let dy = rt.node_target(find_key(&rt.core().tree, "r2"))[1] - r2_y_before;
    assert!((dy - 28.0).abs() < 0.01, "expected sibling shift of 28.0, got {dy}");
    assert!((rt.core().tree.root_origins[r2_child][1] - child_y_before - 28.0).abs() < 0.01);

    // 4. `discard_measured` invalidates the stamp cleanly and preserves exact rollback + next frame.
    let before_origins: Vec<[u32; 2]> = rt.core().tree.root_origins.iter().map(|p| p.map(f32::to_bits)).collect();
    rt.update(|s, _| s.tick = 2);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    rt.core_mut().discard_measured(measured);
    assert_eq!(
        rt.core().tree.root_origins.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>(),
        before_origins,
    );
    incremental::reset_place_incremental_hits();
    rt.frame(4.0 / 60.0);
    assert_eq!(incremental::place_incremental_hits(), 0, "discard_measured must invalidate incremental stamp");

    // 5. `above`, `span_y_of`, and `Direction::Rtl` fail closed to the full walk.
    for (label, apply_flag) in [
        ("above", (|s: &mut State| s.with_above = true) as fn(&mut State)),
        ("span_y", |s: &mut State| s.with_span_y = true),
        ("rtl", |s: &mut State| s.rtl = true),
    ] {
        rt.update(|s, _| {
            s.with_above = false;
            s.with_span_y = false;
            s.rtl = false;
            apply_flag(s);
            s.tick += 1;
        });
        rt.frame(5.0 / 60.0);
        incremental::reset_place_incremental_hits();
        rt.update(|s, _| s.tick += 1);
        rt.frame(6.0 / 60.0);
        assert_eq!(incremental::place_incremental_hits(), 0, "{label} must stay on full place walk");
    }
}

#[test]
fn incremental_place_hits_on_deferred_offscreen_list_rebuild() {
    use super::incremental;
    use crate::Color;

    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let hi = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
        let lo = Color { r: 0.03, g: 0.03, b: 0.03, a: 1.0 };
        col().key("root").w_full().h_full().child(
            col().key("vp").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(
                col().key("list").w_full().children((0..96u32).map(|i| {
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .fill(if i == *tick % 96 { hi } else { lo })
                        .child(text(format!("row-{i:02}")).grow(1.0).truncate())
                        .child(text(format!("slot-{i} #{tick}")))
                })),
            ),
        )
    }

    let mut culled = Runtime::new(0u32, view, (600.0, 240.0), Env::new(true, 1.0));
    let mut unculled = Runtime::new(0u32, view, (600.0, 240.0), Env::new(true, 1.0));
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    culled.frame(0.0);
    unculled.frame(0.0);
    assert!(culled.core().tree.iter_present_nodes().any(|n| n.deferred_offscreen()));

    let mut culled_hits = 0u64;
    for step in 1u32..=3 {
        culled.update(|t, _| *t = step);
        unculled.update(|t, _| *t = step);
        incremental::reset_place_incremental_hits();
        culled.frame(f64::from(step) / 60.0);
        culled_hits += incremental::place_incremental_hits();
        unculled.frame(f64::from(step) / 60.0);
    }
    assert_eq!(culled_hits, 3, "each deferred eager list rebuild must hit incremental place");
    for ((ci, cn), (ui, un)) in culled.core().tree.walk_nodes().zip(unculled.core().tree.walk_nodes()) {
        if !cn.deferred_offscreen() {
            assert_eq!(culled.node_target(ci).map(f32::to_bits), unculled.node_target(ui).map(f32::to_bits));
            assert_eq!(cn.geom_flags, un.geom_flags);
        }
    }
}

#[test]
fn finalize_dirty_epochs_clean_scales_past_quadratic_cap() {
    use crate::Color;

    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let a = Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 };
        let b = Color { r: 0.4, g: 0.5, b: 0.6, a: 1.0 };
        col().key("root").size(400.0, 400.0).children((0..64u32).map(|i| {
            let flip = i < 48 && (*tick & 1) == 1;
            el().key(format!("n{i}")).size(20.0, 4.0).fill(if flip { b } else { a })
        }))
    }

    let mut rt = Runtime::new(0u32, view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().paint.dirty_epochs_clean);
    // 48 updated nodes -> 48 * 48 = 2304 > 1024; `dirty_epochs_clean` must stay true.
    rt.update(|t, _| *t = 1);
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert!(measured.delta.updated.len() >= 48);
    assert!(measured.undo.updated_nodes.len() >= 48);
    rt.apply(measured, &tx);
    assert!(rt.core().paint.dirty_epochs_clean, "dirty_epochs_clean must stay true above 32 updated nodes");

    // An untracked epoch bump recorded in `undo.updated_nodes` (absent from `delta.updated`)
    // must still clear `dirty_epochs_clean` on the `O(U + D)` path.
    rt.frame(1.0 / 60.0);
    assert!(rt.core().paint.dirty_epochs_clean);
    let clean_slot = find_key(&rt.core().tree, "n60");
    rt.update(|t, _| *t = 2);
    let tx2 = rt.transaction();
    let mut measured2 = rt.measure(&tx2);
    assert!(!measured2.delta.updated.contains(&clean_slot));
    let mut stale = rt.core().tree.node(clean_slot).clone();
    stale.epoch = stale.epoch.wrapping_add(1);
    measured2.undo.updated_nodes.push((clean_slot, stale));
    rt.apply(measured2, &tx2);
    assert!(!rt.core().paint.dirty_epochs_clean, "untracked epoch drift must clear dirty_epochs_clean");
}
