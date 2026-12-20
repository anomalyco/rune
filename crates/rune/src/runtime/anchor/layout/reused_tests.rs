use super::{NodeId, ReusedSpan, types};
use crate::el::{Align, Side};
use crate::{Cx, El, Env, Runtime, col, el, memo};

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
