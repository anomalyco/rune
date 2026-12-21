use super::{Node, NodeId, ReusedSpan, deferred, types};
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
    let base = rt.core().tree.nodes.clone();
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
    let span = ReusedSpan {
        new_start: card_i,
        old_start: card_i,
        len: card_end - card_i,
        same_path: true,
        moved: true,
    };

    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, false);
    let mut taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    taffy.clear_box_written();
    assert!(m.prev_overrides.is_empty());
    assert!(taffy.boxes_clean_since_apply() && !taffy.has_any_box_written());
    assert!(m.node_index.is_synced_len(base.len()));

    // Clean moved span with preserved `geom_flags` and unmemoized `NodeId(0)` siblings:
    // reuses `NodeIndex` via the path fast path and bulk-appends exact `next_origins`.
    let mut bulk_nodes = base.clone();
    for (i, n) in bulk_nodes.iter_mut().enumerate() {
        if i < card_i || i >= card_end {
            n.id = NodeId(0);
        }
    }
    m.next_origins = vec![[999.0, -999.0]; base.len() + 5];
    let _ = m.place_with_reused_for_solve(&taffy, &mut bulk_nodes, &[span], 0, 1.0_f32.to_bits());
    assert_eq!(m.node_index.rebuilds(), rebuilds0);
    assert_eq!(bits(&m.next_origins), orig0_bits);
    for (got, want) in bulk_nodes.iter().zip(&base) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }

    // Moved span whose interior `geom_flags` were cleared to `ZERO` (as in plain/sibling/remount
    // reuse) must still restore `old.geom_flags` while taking the bulk-append path.
    let mut zeroed_nodes = base.clone();
    for n in &mut zeroed_nodes[(card_i + 1)..card_end] {
        n.geom_flags = types::NodeGeomFlags::ZERO;
    }
    m.next_origins = vec![[-1.0, 2.0]; 1];
    let _ = m.place_with_reused_for_solve(&taffy, &mut zeroed_nodes, &[span], 0, 1.0_f32.to_bits());
    assert_eq!(m.node_index.rebuilds(), rebuilds0);
    assert_eq!(bits(&m.next_origins), orig0_bits);
    for (got, want) in zeroed_nodes.iter().zip(&base) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }

    // Full placement without reused spans matches bit-for-bit and never leaves stale entries.
    let mut full_nodes = base.clone();
    for n in &mut full_nodes {
        n.id = NodeId(0);
    }
    m.next_origins = vec![[42.0, 42.0]; base.len() + 3];
    m.place(&taffy, &mut full_nodes);
    assert_eq!(bits(&m.next_origins), orig0_bits);
    for (got, want) in full_nodes.iter().zip(&base) {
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
    let pop0 = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("pop")).expect("pop");
    let target0 = rt.node_target(pop0);
    assert_eq!(rt.tree.root_origins.len(), rt.tree.nodes.len());

    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    let pop1 = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("pop")).expect("pop");
    assert_eq!(rt.tree.root_origins.len(), rt.tree.nodes.len());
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
        let cn_all = &culled.core().tree.nodes;
        let un_all = &unculled.core().tree.nodes;
        assert_eq!(cn_all.len(), un_all.len());
        for (i, (cn, un)) in cn_all.iter().zip(un_all).enumerate() {
            if cn.deferred_offscreen() {
                assert_eq!(cn.geom_flags, types::NodeGeomFlags::ZERO);
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                let p = cn.parent().unwrap();
                assert_eq!(
                    culled.core().tree.root_origins[i].map(f32::to_bits),
                    culled.core().tree.root_origins[p].map(f32::to_bits)
                );
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un));
                assert_eq!(culled.node_target(i).map(f32::to_bits), unculled.node_target(i).map(f32::to_bits));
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
        // Direct check: `no_above_or_span_y = false` stops after one row (k = 3); `true` coalesces
        // all consecutive offscreen rows in one call for both already-ZERO and dirty `geom_flags`.
        let base = culled.core().tree.nodes.clone();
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
        let span = ReusedSpan {
            new_start: first_row,
            old_start: first_row,
            len: end_row - first_row,
            same_path: true,
            moved: true,
        };
        assert!(span.len >= 30 && span.len % 3 == 0);

        let (core, app) = culled.split_mut();
        let (mut m, _text) = core.measurement(&app, false);
        let taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));

        let mut single_nodes = base.clone();
        let mut clean = Vec::new();
        m.no_above_or_span_y = false;
        m.next_origins.clear();
        m.next_origins.extend_from_slice(&orig0[..=first_row]);
        assert_eq!(m.copy_deferred_span_children(&taffy, &mut single_nodes, span, first_row, true, true, &mut clean), 3);

        let mut zero_nodes = base.clone();
        clean.clear();
        m.no_above_or_span_y = true;
        m.next_origins.clear();
        m.next_origins.extend_from_slice(&orig0[..=first_row]);
        deferred::reset_deferred_span_fast_copies();
        assert_eq!(m.copy_deferred_span_children(&taffy, &mut zero_nodes, span, first_row, true, true, &mut clean), span.len);
        assert_eq!(deferred::deferred_span_fast_copies(), ((span.len / 3) * 2) as u64);
        assert_eq!(clean, vec![(first_row, end_row)]);
        assert_eq!(bits(&m.next_origins[..end_row]), bits(&orig0[..end_row]));

        let mut dirty_nodes = base.clone();
        clean.clear();
        m.next_overrides.clear();
        let ov_id = dirty_nodes[first_row + 1].id;
        m.next_overrides.insert(ov_id, MRect::new(1.0, 2.0, 3.0, 4.0));
        dirty_nodes[first_row + 1].geom_flags = types::NodeGeomFlags(types::NodeGeomFlags::HAS_LOCAL_OVERRIDE);
        dirty_nodes[first_row + 3].geom_flags = types::NodeGeomFlags::ZERO;
        dirty_nodes[first_row + 4].geom_flags = types::NodeGeomFlags::EMPTY;
        m.next_origins.clear();
        m.next_origins.extend_from_slice(&orig0[..=first_row]);
        assert_eq!(m.copy_deferred_span_children(&taffy, &mut dirty_nodes, span, first_row, true, true, &mut clean), span.len);
        assert!(!m.next_overrides.contains_key(&ov_id));
        for n in &dirty_nodes[first_row..end_row] {
            let want = if n.deferred_offscreen() { types::NodeGeomFlags::ZERO } else { types::NodeGeomFlags::EMPTY };
            assert_eq!(n.geom_flags, want);
        }
        assert_eq!(bits(&m.next_origins[..end_row]), bits(&orig0[..end_row]));
        *m.layout = taffy;
    }
}

fn find_key(nodes: &[Node], key: &str) -> usize {
    match nodes.iter().position(|n| n.key.as_deref() == Some(key)) {
        Some(idx) => idx,
        None => panic!("missing node keyed {key:?}"),
    }
}

fn subtree_end(nodes: &[Node], root: usize) -> usize {
    let mut end = root + 1;
    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= root) {
        end += 1;
    }
    end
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
    let early_i = find_key(&culled.core().tree.nodes, "early-pop");
    let late_i = find_key(&culled.core().tree.nodes, "late-trig");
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
        let cn_all = &culled.core().tree.nodes;
        let un_all = &unculled.core().tree.nodes;
        assert_eq!(cn_all.len(), un_all.len());
        for (i, (cn, un)) in cn_all.iter().zip(un_all).enumerate() {
            if cn.deferred_offscreen() {
                assert_eq!(cn.geom_flags, types::NodeGeomFlags::ZERO);
                assert_eq!(culled.node_local_of(cn), MRect::ZERO);
                let Some(p) = cn.parent() else { panic!("deferred node {i} missing parent") };
                assert_eq!(
                    culled.core().tree.root_origins[i].map(f32::to_bits),
                    culled.core().tree.root_origins[p].map(f32::to_bits),
                );
            } else {
                assert_eq!(culled.node_local_of(cn), unculled.node_local_of(un));
                assert_eq!(
                    culled.node_target(i).map(f32::to_bits),
                    unculled.node_target(i).map(f32::to_bits),
                );
            }
        }
    }
}

#[test]
fn deferred_anchor_isolation_reused_span_chain_and_live_check_parity() {
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        col()
            .key(format!("root-{}", tick * 0))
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
    let base = rt.core().tree.nodes.clone();
    let early_i = find_key(&base, "early-pop");
    let inner_i = find_key(&base, "inner-card");
    let inner_end = subtree_end(&base, inner_i);
    let card_i = find_key(&base, "card");
    let card_end = subtree_end(&base, card_i);
    assert!(early_i < inner_i && inner_end <= card_i && card_end - card_i >= 3);

    assert_eq!(rt.node_target(early_i), [200.0, 124.0, 280.0, 164.0]);
    assert_eq!(rt.node_target(find_key(&base, "early-child")), [210.0, 134.0, 230.0, 144.0]);
    assert_eq!(rt.node_target(find_key(&base, "nested-pop")), [84.0, 20.0, 124.0, 40.0]);
    assert_eq!(rt.node_target(find_key(&base, "dep-on-early")), [210.0, 148.0, 250.0, 164.0]);
    assert_eq!(rt.node_target(find_key(&base, "sib-pop")), [20.0, 44.0, 70.0, 60.0]);
    assert_eq!(rt.node_target(find_key(&base, "chain-c")), [264.0, 100.0, 304.0, 116.0]);
    assert_eq!(rt.node_target(find_key(&base, "chain-b")), [264.0, 120.0, 304.0, 136.0]);
    assert_eq!(rt.node_target(find_key(&base, "chain-a")), [264.0, 140.0, 304.0, 156.0]);
    assert_eq!(rt.node_target(find_key(&base, "cyc-a")), [0.0; 4]);
    assert_eq!(rt.node_target(find_key(&base, "cyc-b")), [0.0; 4]);

    #[cfg(debug_assertions)]
    {
        let before = rt.core().view_print();
        rt.update(|tick, _| *tick = 1);
        rt.frame(1.0 / 60.0);
        rt.core_mut().compare_live_check(Some(("anchor_parity".to_owned(), before)));
        assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
    }

    let base = rt.core().tree.nodes.clone();
    let orig0 = rt.core().tree.root_origins.clone();
    let bits = |v: &[[f32; 2]]| -> Vec<[u32; 2]> { v.iter().map(|p| p.map(f32::to_bits)).collect() };
    let (core, app) = rt.split_mut();
    let (mut m, _text) = core.measurement(&app, false);
    let mut taffy = std::mem::replace(m.layout, crate::runtime::LayoutEngine::with_capacity(0));
    taffy.clear_box_written();

    let inner_span = ReusedSpan {
        new_start: inner_i,
        old_start: inner_i,
        len: inner_end - inner_i,
        same_path: true,
        moved: true,
    };
    let card_span = ReusedSpan {
        new_start: card_i,
        old_start: card_i,
        len: card_end - card_i,
        same_path: true,
        moved: true,
    };
    let mut reused_nodes = base.clone();
    let summary = m.place_with_reused_for_solve(
        &taffy,
        &mut reused_nodes,
        &[inner_span, card_span],
        0,
        1.0_f32.to_bits(),
    );
    assert_eq!(summary.clean_text_spans, vec![(card_i, card_end)]);
    let reused_origins = bits(&m.next_origins);
    let mut full_nodes = base.clone();
    for n in &mut full_nodes {
        n.id = NodeId(0);
    }
    m.place(&taffy, &mut full_nodes);
    assert_eq!(reused_origins, bits(&m.next_origins));
    assert_eq!(reused_origins, bits(&orig0));
    for (got, want) in reused_nodes.iter().zip(&full_nodes) {
        assert_eq!((got.id, got.geom_flags), (want.id, want.geom_flags));
    }
    *m.layout = taffy;
}
