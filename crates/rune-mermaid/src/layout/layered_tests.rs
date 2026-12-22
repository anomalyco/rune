use super::*;

fn graph(n: usize, edges: &[(usize, usize)]) -> Graph {
    Graph {
        sizes: vec![[60.0, 30.0]; n],
        edges: edges
            .iter()
            .map(|&(from, to)| GEdge { from, to, label: None, minlen: 1, invisible: false, on_cluster: [false; 2] })
            .collect(),
        node_cluster: vec![None; n],
        clusters: Vec::new(),
        ids: Vec::new(),
        across: false,
        flip: false,
        turned: false,
    }
}
const SP: Spacing = Spacing { node: 30.0, rank: 40.0, cluster: 10.0 };

#[test]
fn a_chain_goes_down_in_a_straight_line() {
    let p = layout(&graph(3, &[(0, 1), (1, 2)]), &SP).unwrap();
    assert!(p.centers[0][1] < p.centers[1][1] && p.centers[1][1] < p.centers[2][1]);
    assert!((p.centers[0][0] - p.centers[2][0]).abs() < 0.5, "{:?}", p.centers);
    assert_eq!(p.centers[1][1] - p.centers[0][1], 30.0 + 40.0, "one rank is a node plus the rank gap");
}

#[test]
fn a_fork_spreads_children_without_overlap_and_centres_the_parent() {
    let p = layout(&graph(3, &[(0, 1), (0, 2)]), &SP).unwrap();
    let (a, b) = (p.centers[1], p.centers[2]);
    assert_eq!(a[1], b[1]);
    assert!((a[0] - b[0]).abs() >= 90.0 - 0.01, "{a:?} {b:?}");
    assert!((p.centers[0][0] - (a[0] + b[0]) / 2.0).abs() < 1.0);
}

#[test]
fn cycles_and_self_loops_lay_out() {
    let p = layout(&graph(3, &[(0, 1), (1, 2), (2, 0), (1, 1)]), &SP).unwrap();
    assert_eq!(p.paths.len(), 4);
    let back = &p.paths[2];
    assert_eq!(back.first(), Some(&p.centers[2]), "a reversed edge still runs from its source");
    assert_eq!(back.last(), Some(&p.centers[0]));
    assert!(p.centers.iter().all(|c| c[0].is_finite() && c[1].is_finite()));
}

#[test]
fn sibling_clusters_never_overlap_across_layers() {
    let mut g = graph(7, &[(0, 1), (2, 3), (2, 4), (0, 2), (3, 5), (4, 5), (4, 6)]);
    g.clusters = vec![
        GCluster { parent: None, lead: [0.0, 16.0], min_span: [0.0, 0.0] },
        GCluster { parent: None, lead: [0.0, 16.0], min_span: [0.0, 0.0] },
    ];
    g.node_cluster = vec![Some(0), Some(0), Some(1), Some(1), Some(1), None, None];
    let p = layout(&g, &SP).unwrap();
    let (a, b) = (p.clusters[0], p.clusters[1]);
    let apart = a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1];
    assert!(apart, "{a:?} {b:?}");
    for v in [5, 6] {
        let c = p.centers[v];
        for bx in [a, b] {
            let inside = c[0] > bx[0] && c[0] < bx[2] && c[1] > bx[1] && c[1] < bx[3];
            assert!(!inside, "node {v} at {c:?} inside {bx:?}");
        }
    }
}

/// The shape of `fixtures/plan.mmd`: five subgraphs whose ranks interleave, with edges from
/// one into the next. Sweeps alone ordered the subgraphs differently on different ranks.
#[test]
fn interleaved_subgraphs_keep_one_order_and_never_overlap() {
    let edges = [
        (2, 3), (3, 6), (8, 9), (9, 10), (9, 6), (6, 7), (5, 7), (4, 7), (10, 11), (6, 11), (10, 12), (10, 13),
        (12, 14), (13, 14), (14, 15), (14, 16), (15, 17), (16, 17), (6, 17), (5, 17), (17, 18), (18, 19),
    ];
    let mut g = graph(24, &edges);
    let free = GCluster { parent: None, lead: [0.0, 16.0], min_span: [0.0, 0.0] };
    g.clusters = (0..5).map(|_| GCluster { ..free }).collect();
    g.node_cluster = (0..24).map(|v| Some(match v { 0..=1 => 0, 2..=7 => 1, 8..=11 => 2, 12..=19 => 3, _ => 4 })).collect();
    let p = layout(&g, &SP).unwrap();
    for a in 0..5 {
        for b in a + 1..5 {
            let (x, y) = (p.clusters[a], p.clusters[b]);
            let apart = x[2] <= y[0] || y[2] <= x[0] || x[3] <= y[1] || y[3] <= x[1];
            assert!(apart, "subgraphs {a} and {b} overlap: {x:?} {y:?}");
        }
    }
}

#[test]
fn isotonic_keeps_separation_and_hits_free_targets() {
    let mut solver = along::Solver::default();
    let free = [(0.0, 1.0, None), (100.0, 1.0, None)];
    assert_eq!(solver.solve(free.into_iter(), &[10.0]), &[0.0, 100.0]);
    let tied = [(50.0, 1.0, None); 2];
    assert_eq!(solver.solve(tied.into_iter(), &[20.0]), &[40.0, 60.0]);
}

#[test]
fn consecutive_ranks_reset_streaming_floors_and_weights() {
    let mut solver = along::Solver::default();
    let pinned = [(0.0, 1.0, Some(25.0)), (0.0, 1.0, None), (31.0, 2.0, None)];
    let free = [(50.0, 1.0, None), (10.0, 3.0, None)];
    for _ in 0..2 {
        let a = solver.solve(pinned.into_iter(), &[10.0, 15.0]);
        assert_eq!(a, &[25.0, 35.0, 50.0]);
        assert!(solver.solve(std::iter::empty(), &[]).is_empty());
        let b = solver.solve(free.into_iter(), &[8.0]);
        assert_eq!(b, &[14.0, 22.0]);
    }
}

#[test]
fn clusters_stay_contiguous_and_contain_their_members() {
    let mut g = graph(4, &[(0, 1), (0, 2), (0, 3)]);
    g.clusters.push(GCluster { parent: None, lead: [0.0, 16.0], min_span: [0.0, 0.0] });
    g.node_cluster[1] = Some(0);
    g.node_cluster[3] = Some(0);
    let p = layout(&g, &SP).unwrap();
    let b = p.clusters[0];
    for v in [1, 3] {
        let c = p.centers[v];
        assert!(c[0] - 30.0 >= b[0] && c[0] + 30.0 <= b[2] && c[1] - 15.0 >= b[1] + 16.0, "{c:?} in {b:?}");
    }
    let c2 = p.centers[2];
    assert!(c2[0] + 30.0 <= b[0] || c2[0] - 30.0 >= b[2], "a non-member sits outside: {c2:?} {b:?}");
}

#[test]
fn fenwick_crossings_matches_pairwise_on_dense_layer_with_parallel_edges() {
    // 10 nodes on rank 0, 10 nodes on rank 1, 64 edges (above the 32-edge Fenwick threshold),
    // including duplicate/parallel edges and shared endpoints.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..64 {
        let u = (i * 3 + 1) % 10;
        let v = (i * 7 + 2) % 10;
        pairs.push((u, v));
    }
    let succs = Csr::build(20, |w| {
        for &(u, v) in &pairs {
            w.push(u, 10 + v);
        }
    });
    let layers = crate::layout::order::FlatLayers { nodes: (0..20).collect(), offs: vec![0, 10, 20] };
    let mut naive = 0usize;
    for (i, a) in pairs.iter().enumerate() {
        for b in &pairs[i + 1..] {
            if (a.0 < b.0 && a.1 > b.1) || (a.0 > b.0 && a.1 < b.1) {
                naive += 1;
            }
        }
    }
    assert!(naive > 0);
    assert_eq!(crate::layout::order::crossings(&layers, &succs), naive);
}

#[test]
fn ranking_csr_preserves_edge_order_across_dummies_and_self_loops() {
    let mut g = graph(3, &[(0, 1), (0, 0), (0, 2), (1, 2)]);
    let r = ranking::build(&g, &[], None).unwrap();
    assert_eq!(r.rank, vec![0, 2, 4]);
    assert!(r.edge_chain[1].is_empty());
    for e in [0, 2, 3] {
        let chain = &r.edge_chain[e];
        assert!(chain.len() >= 3, "edge {e} spans at least one dummy: {chain:?}");
        assert_eq!(chain[0], g.edges[e].from);
        assert_eq!(*chain.last().unwrap(), g.edges[e].to);
    }
    assert_eq!(&r.succs[0], &[r.edge_chain[0][1], r.edge_chain[2][1]]);
    assert!(r.preds[0].is_empty());
    let last2 = r.edge_chain[2][r.edge_chain[2].len() - 2];
    let last3 = r.edge_chain[3][r.edge_chain[3].len() - 2];
    assert_eq!(&r.preds[2], &[last2, last3]);
    for e in [0, 2, 3] {
        for w in r.edge_chain[e].windows(3) {
            assert_eq!(&r.preds[w[1]], &[w[0]]);
            assert_eq!(&r.succs[w[1]], &[w[2]]);
        }
    }
    g.sizes.clear();
    g.edges.clear();
    g.node_cluster.clear();
    let empty = layout(&g, &SP).unwrap();
    assert!(empty.centers.is_empty() && empty.paths.is_empty());
}

#[test]
fn flat_layers_handles_empty_graph_and_sparse_ranks() {
    let empty_csr = Csr::new();
    let empty = LGraph { nodes: &[], preds: &empty_csr, succs: &empty_csr };
    let none = order_layers(empty, 0, 0, &[], &[], false, None);
    assert_eq!(none.len(), 0);
    assert_eq!(none.iter().count(), 0);

    let nodes = [
        LNode { kind: Kind::Real(0), rank: 0, size: [10.0, 10.0], cluster: None },
        LNode { kind: Kind::Real(1), rank: 2, size: [10.0, 10.0], cluster: None },
    ];
    let adj = Csr::build(2, |_| {});
    let chains: [&[usize]; 2] = [&[], &[]];
    let lg = LGraph { nodes: &nodes, preds: &adj, succs: &adj };
    let layers = order_layers(lg, 2, 3, &chains, &[], false, None);
    assert_eq!(layers.len(), 3);
    assert_eq!(&layers[0], &[0]);
    assert!(layers[1].is_empty());
    assert_eq!(&layers[2], &[1]);
}

#[test]
fn self_loop_side_selection_and_stacking() {
    // Isolated TD node keeps Right; isolated RL node prefers Left.
    let td = layout(&graph(1, &[(0, 0)]), &SP).unwrap();
    assert_eq!(td.loops[0].map(|s| (s.side, s.offset)), Some((LoopSide::Right, 0.0)));
    assert_eq!(td.paths[0].len(), 1);

    let mut rl = graph(1, &[(0, 0)]);
    rl.across = true;
    rl.flip = true;
    let p_rl = layout(&rl, &SP).unwrap();
    assert_eq!(p_rl.loops[0].map(|s| (s.side, s.offset)), Some((LoopSide::Left, 0.0)));

    // LR 2-node bidirectional: left node exits Left, right node exits Right.
    let mut lr2 = graph(2, &[(0, 0), (1, 1), (0, 1), (1, 0), (1, 0)]);
    lr2.across = true;
    lr2.edges[0].label = Some([20.0, 80.0]);
    lr2.edges[1].label = Some([20.0, 80.0]);
    let p_lr2 = layout(&lr2, &SP).unwrap();
    assert_eq!(p_lr2.loops[0].map(|s| s.side), Some(LoopSide::Left));
    assert_eq!(p_lr2.loops[1].map(|s| s.side), Some(LoopSide::Right));
    assert!(p_lr2.loops[2].is_none());
    let l0 = p_lr2.labels[0].expect("labeled self-loop emits layout label center");
    let l1 = p_lr2.labels[1].expect("labeled self-loop emits layout label center");
    // In layout axes with across=true, axis 1 is screen x (node width = size[1] = 30.0, half = 15.0).
    assert!(l0[1] < p_lr2.centers[0][1] - 45.0, "left loop label {l0:?} left of node {:?}", p_lr2.centers[0]);
    assert!(l1[1] > p_lr2.centers[1][1] + 45.0, "right loop label {l1:?} right of node {:?}", p_lr2.centers[1]);
    assert!(p_lr2.centers[0][1] >= 15.0 + 30.0 + 80.0 - 0.01, "origin leaves room for left self-loop");

    // Invisible self-loops get no slot or label; invisible and cluster-stop inter-node edges do
    // not count as occupied ports (so a 4th self-loop takes crowded Right instead of stacking).
    let mut inv = graph(2, &[(0, 0), (0, 0), (0, 0), (0, 0), (0, 1), (0, 1)]);
    inv.across = true;
    inv.edges[0].label = Some([20.0, 60.0]);
    inv.edges[0].invisible = true;
    inv.edges[4].invisible = true;
    inv.edges[5].on_cluster = [true, false];
    let p_inv = layout(&inv, &SP).unwrap();
    assert!(p_inv.loops[0].is_none());
    assert!(p_inv.labels[0].is_none());
    assert!((p_inv.centers[0][1] - 15.0 - 28.0).abs() < 0.01, "invisible loop adds no margin");

    let mut vis = inv;
    vis.edges[0].invisible = false;
    let p_vis = layout(&vis, &SP).unwrap();
    let vis_sides: Vec<LoopSide> = (0..4).map(|i| p_vis.loops[i].unwrap().side).collect();
    assert_eq!(vis_sides, [LoopSide::Left, LoopSide::Top, LoopSide::Bottom, LoopSide::Right]);

    // Five self-loops on one node fill all four sides before stacking concentrically on Right.
    let mut five = graph(1, &[(0, 0), (0, 0), (0, 0), (0, 0), (0, 0)]);
    for e in &mut five.edges {
        e.label = Some([40.0, 16.0]);
    }
    let p_five = layout(&five, &SP).unwrap();
    let sides: Vec<LoopSide> = p_five.loops.iter().map(|s| s.unwrap().side).collect();
    assert_eq!(sides, [LoopSide::Right, LoopSide::Left, LoopSide::Top, LoopSide::Bottom, LoopSide::Right]);
    assert_eq!(p_five.loops[0].unwrap().offset, 0.0);
    let fifth = p_five.loops[4].unwrap();
    assert!((fifth.offset - (30.0 + 40.0 + 10.0)).abs() < 0.01, "expected prior_extent + 10, got {}", fifth.offset);
    assert!(fifth.rail > p_five.loops[0].unwrap().rail, "stacked loop rail widens around inner loop");

    // Intra-rank spacing and rank depths expand to reserve self-loop margins.
    let mut siblings = graph(2, &[(0, 0)]);
    siblings.edges[0].label = Some([90.0, 16.0]);
    let p_sib = layout(&siblings, &SP).unwrap();
    // Both share rank 0 (pos 0 and pos 1); node 0 has PosX crowded and picks Left.
    assert_eq!(p_sib.loops[0].map(|s| s.side), Some(LoopSide::Left));
    // Four self-loops on node 0 take Left, Top, Bottom, then crowded Right facing node 1.
    let mut packed = graph(2, &[(0, 0), (0, 0), (0, 0), (0, 0)]);
    for e in &mut packed.edges {
        e.label = Some([90.0, 16.0]);
    }
    let p_pack = layout(&packed, &SP).unwrap();
    assert_eq!(p_pack.loops[3].unwrap().side, LoopSide::Right);
    assert!(
        p_pack.centers[1][0] - p_pack.centers[0][0] >= 60.0 + (30.0 + 90.0) + SP.node - 0.01,
        "intra-rank gap must reserve inward self-loop margin: {:?}",
        p_pack.centers
    );
}

#[test]
fn self_loop_empty_when_absent_and_span_preserves_tall_right_side() {
    let plain = layout(&graph(2, &[(0, 1)]), &SP).unwrap();
    assert!(plain.loops.is_empty(), "no-self-loop graph skips slot allocation");

    let mut only_inv = graph(1, &[(0, 0)]);
    only_inv.edges[0].invisible = true;
    only_inv.edges[0].label = Some([40.0, 16.0]);
    let p_inv = layout(&only_inv, &SP).unwrap();
    assert!(p_inv.loops.is_empty(), "invisible-only self-loop graph skips slot allocation");
    assert!(p_inv.labels[0].is_none());

    assert_eq!(loop_span(LoopSide::Right, [60.0, 120.0]), 30.0);
    assert_eq!(loop_span(LoopSide::Left, [60.0, 120.0]), 30.0);
    assert_eq!(loop_span(LoopSide::Top, [160.0, 120.0]), 18.0);
    assert_eq!(loop_span(LoopSide::Bottom, [160.0, 120.0]), 18.0);
}

#[test]
fn self_loop_cross_face_and_stacked_labels_do_not_overlap() {
    let overlap = |a: [f32; 4], b: [f32; 4]| {
        a[0] < b[2] - 1e-2 && a[2] > b[0] + 1e-2 && a[1] < b[3] - 1e-2 && a[3] > b[1] + 1e-2
    };
    let check_stress = |right0: [f32; 2], top0: [f32; 2], count: usize| {
        let mut g = graph(1, &vec![(0, 0); count]);
        g.sizes[0] = [60.0, 30.0];
        let labels = [right0, [40.0, 20.0], top0, [40.0, 20.0], [40.0, 20.0]];
        for i in 0..count {
            g.edges[i].label = Some(labels[i]);
        }
        let p = layout(&g, &SP).unwrap();
        let ctr = p.centers[0];
        let lrects: Vec<[f32; 4]> = (0..count)
            .map(|i| {
                let c = p.labels[i].unwrap();
                let b = labels[i];
                [c[0] - b[0] / 2.0, c[1] - b[1] / 2.0, c[0] + b[0] / 2.0, c[1] + b[1] / 2.0]
            })
            .collect();
        let crects: Vec<[f32; 4]> = (0..count)
            .map(|i| {
                let s = p.loops[i].unwrap();
                let out = s.offset + 26.0;
                match s.side {
                    LoopSide::Right => [ctr[0] + 30.0, ctr[1] - s.rail, ctr[0] + 30.0 + out, ctr[1] + s.rail],
                    LoopSide::Left => [ctr[0] - 30.0 - out, ctr[1] - s.rail, ctr[0] - 30.0, ctr[1] + s.rail],
                    LoopSide::Bottom => [ctr[0] - s.rail, ctr[1] + 15.0, ctr[0] + s.rail, ctr[1] + 15.0 + out],
                    LoopSide::Top => [ctr[0] - s.rail, ctr[1] - 15.0 - out, ctr[0] + s.rail, ctr[1] - 15.0],
                }
            })
            .collect();
        for i in 0..count {
            assert!(lrects[i][0] >= -1e-2 && lrects[i][1] >= -1e-2, "label {i} inside origin: {:?}", lrects[i]);
            for j in i + 1..count {
                assert!(!overlap(lrects[i], lrects[j]), "labels {i} {:?} and {j} {:?} overlap", lrects[i], lrects[j]);
                if p.loops[i].unwrap().side != p.loops[j].unwrap().side {
                    assert!(!overlap(crects[i], lrects[j]), "curve {i} {:?} hits label {j} {:?}", crects[i], lrects[j]);
                    assert!(!overlap(crects[j], lrects[i]), "curve {j} {:?} hits label {i} {:?}", crects[j], lrects[i]);
                }
            }
        }
    };
    // Tall 40x140 right label + wide 180x22 top label (3 loops: R, L, T).
    check_stress([40.0, 140.0], [180.0, 22.0], 3);
    // 5 loops with 40x84 first right label (50 px stacked rail) + wide 180x22 top label.
    check_stress([40.0, 84.0], [180.0, 22.0], 5);
    // 5 loops with 40x140 first right label + wide 180x22 top label.
    check_stress([40.0, 140.0], [180.0, 22.0], 5);
}

#[test]
fn flat_self_loops_match_sorted_and_unsorted_edges() {
    let nodes: Vec<LNode> = (0..5).map(|v| LNode { kind: Kind::Real(v), rank: 0, size: [60.0, 30.0], cluster: None }).collect();
    let layers = crate::layout::order::FlatLayers { nodes: (0..5).collect(), offs: vec![0, 5] };
    let chains: [&[usize]; 5] = [&[]; 5];
    let empty = graph(5, &[(0, 1), (2, 3)]);
    let (empty_slots, empty_pad) = loops::assign(&empty, &nodes, &[false, false], &layers, &chains);
    assert!(empty_slots.is_empty() && empty_slots.capacity() == 0);
    assert!(empty_pad.is_empty() && empty_pad.capacity() == 0);

    // 24 visible self-loops (> 20 insertion-sort threshold) + 1 invisible loop on node 4.
    let edge_for = |v: usize, k: usize| GEdge {
        from: v,
        to: v,
        label: Some([40.0 + k as f32 * 25.0, 16.0 + k as f32 * 18.0]),
        minlen: 1,
        invisible: false,
        on_cluster: [false; 2],
    };
    let mut sorted = graph(5, &[]);
    let mut unsorted = graph(5, &[]);
    for v in 0..4 {
        for k in 0..6 {
            sorted.edges.push(edge_for(v, k));
        }
    }
    for k in 0..6 {
        for v in (0..4).rev() {
            unsorted.edges.push(edge_for(v, k));
        }
    }
    let hidden = || GEdge { from: 4, to: 4, label: Some([50.0, 20.0]), minlen: 1, invisible: true, on_cluster: [false; 2] };
    sorted.edges.push(hidden());
    unsorted.edges.push(hidden());
    let rev = vec![false; sorted.edges.len()];
    let (s_slots, s_pad) = loops::assign(&sorted, &nodes, &rev, &layers, &chains);
    let (u_slots, u_pad) = loops::assign(&unsorted, &nodes, &rev, &layers, &chains);
    assert_eq!(s_pad, u_pad);
    assert_eq!(s_pad[4], [0.0; 4]);
    assert!(s_slots[24].is_none() && u_slots[24].is_none());
    for v in 0..4 {
        for k in 0..6 {
            let si = v * 6 + k;
            let ui = k * 4 + (3 - v);
            assert!(s_slots[si].is_some());
            assert_eq!(s_slots[si], u_slots[ui]);
        }
    }

    // Small unsorted batch (<= 20) via full layout.
    let small = layout(&graph(3, &[(2, 2), (0, 0), (2, 2), (0, 1)]), &SP).unwrap();
    assert_ne!(small.loops[0].unwrap().side, small.loops[2].unwrap().side);
    assert!(small.loops[1].is_some() && small.loops[3].is_none());
}

#[test]
fn cluster_ends_and_multi_cell_duplicate_labels_route_consistently() {
    use crate::layout::draw::NodeShape;
    use crate::layout::route::Ctx;

    let make_placed = |clusters: Vec<[f32; 4]>| Placed {
        centers: vec![[0.0, 0.0], [0.0, 600.0], [400.0, 0.0], [400.0, 600.0]],
        paths: vec![
            vec![[0.0, 0.0], [260.0, 300.0], [0.0, 600.0]],
            vec![[400.0, 0.0], [400.0, 600.0]],
            vec![[400.0, 600.0], [400.0, 0.0]],
        ],
        labels: vec![Some([0.0, 300.0]), None, None],
        loops: Vec::new(),
        clusters,
    };
    let sizes = [[60.0, 30.0]; 4];
    let ends = vec![(0, 1), (2, 1), (3, 2)];
    let labels = vec![Some([320.0, 160.0]), None, None];
    let block = [-160.0, 220.0, 160.0, 380.0];
    let open = make_placed(vec![[0.0; 4], [500.0, 560.0, 580.0, 640.0]]);

    // Empty and out-of-bounds cluster refs are ignored; repeated valid refs reuse first node index.
    let noop = Ctx::new(&open, &sizes, vec![NodeShape::Rect; 4], labels.clone(), false, ends.clone(), 0.0)
        .cluster_ends(&[[None, None], [Some(99), Some(0)], [None, None]]);
    assert_eq!(noop.ends, ends);
    assert_eq!(noop.sizes.len(), 4);

    let on = [[None, None], [None, Some(1)], [Some(1), Some(0)]];
    let own = Ctx::new(&open, &sizes, vec![NodeShape::Rect; 4], labels.clone(), false, ends.clone(), 0.0)
        .cluster_ends(&on);
    assert_eq!(own.ends, vec![(0, 1), (2, 4), (4, 2)]);
    assert_eq!(own.sizes.len(), 5);
    assert!(own.route(0, false, [0.0, 0.0]).curve.iter().all(|p| p[0].abs() < 1e-2));

    // Distinct multi-cell title rects identical to edge 0's own label still block edge 0 identically.
    let single = Ctx::new(&open, &sizes, vec![NodeShape::Rect; 4], labels.clone(), false, ends.clone(), 0.0)
        .titles([block])
        .cluster_ends(&on)
        .route(0, false, [0.0, 0.0]);
    let dups = Ctx::new(&open, &sizes, vec![NodeShape::Rect; 4], labels.clone(), false, ends.clone(), 0.0)
        .titles([block, block, block])
        .cluster_ends(&on)
        .route(0, false, [0.0, 0.0]);
    assert!(single.curve.iter().any(|p| p[0] > 160.0));
    assert_eq!(dups.curve, single.curve);
    assert_eq!(dups.label, single.label);

    // Multi-cell foreign cluster box forces detour while cluster-attached twins route cleanly.
    let blocked = make_placed(vec![[0.0; 4], [500.0, 560.0, 580.0, 640.0], [-180.0, 210.0, 180.0, 390.0]]);
    let ctx = Ctx::new(&blocked, &sizes, vec![NodeShape::Rect; 4], labels, false, ends, 0.0)
        .cluster_ends(&on)
        .fanned(false);
    let r0 = ctx.route(0, false, [0.0, 0.0]);
    assert!(r0.curve.iter().any(|p| p[0] > 180.0));
    assert!(r0.curve.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
    let r1 = ctx.route(1, false, [0.0, 0.0]);
    assert!(r1.curve.len() >= 2 && r1.curve.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
}

const NO_CHAIN: &[usize] = &[];

fn run_order_case(
    ranks_of: &[usize],
    edges: &[(usize, usize)],
    n_real: usize,
    ranks: usize,
    chains: &[&[usize]],
    parents: &[Option<usize>],
    turned: bool,
    held: Option<&Memo>,
) -> (crate::layout::order::FlatLayers, usize) {
    let nodes: Vec<LNode> = ranks_of
        .iter()
        .enumerate()
        .map(|(v, &rank)| LNode {
            kind: Kind::Real(v),
            rank,
            size: [60.0, 30.0],
            cluster: chains[v].last().copied(),
        })
        .collect();
    let preds = Csr::build(ranks_of.len(), |w| {
        for &(u, v) in edges {
            w.push(v, u);
        }
    });
    let succs = Csr::build(ranks_of.len(), |w| {
        for &(u, v) in edges {
            w.push(u, v);
        }
    });
    let lg = LGraph { nodes: &nodes, preds: &preds, succs: &succs };
    let layers = order_layers(lg, n_real, ranks, chains, parents, turned, held);
    let x = crate::layout::order::crossings(&layers, &succs);
    (layers, x)
}

#[test]
fn order_layers_converges_on_nonplanar_and_oscillating_graphs() {
    let k33_edges: Vec<(usize, usize)> = (0..3).flat_map(|u| (3..6).map(move |v| (u, v))).collect();
    let (k33, k33_x) = run_order_case(&[0, 0, 0, 1, 1, 1], &k33_edges, 6, 2, &[NO_CHAIN; 6], &[], false, None);
    assert_eq!(k33.offs, [0, 3, 6]);
    assert_eq!(k33.nodes, [0, 1, 2, 3, 4, 5]);
    assert_eq!(k33_x, 9);

    let mut k5_ranks = vec![0, 1, 2, 3, 4];
    let mut k5_edges = Vec::new();
    for u in 0usize..5 {
        for v in (u + 1)..5 {
            let mut cur = u;
            for r in (u + 1)..v {
                let d = k5_ranks.len();
                k5_ranks.push(r);
                k5_edges.push((cur, d));
                cur = d;
            }
            k5_edges.push((cur, v));
        }
    }
    let k5_chains = vec![NO_CHAIN; k5_ranks.len()];
    let (k5, k5_x) = run_order_case(&k5_ranks, &k5_edges, 5, 5, &k5_chains, &[], false, None);
    assert_eq!(k5.offs, [0, 1, 5, 10, 14, 15]);
    assert_eq!(k5.nodes, [0, 1, 6, 5, 8, 12, 11, 7, 2, 9, 13, 3, 14, 10, 4]);
    assert_eq!(k5_x, 1);

    // Period-2 oscillation across adjacent layers: S0 (5) -> S1 (3) -> S0 (5); must retain S1.
    let p2_edges = [(0, 3), (0, 4), (0, 5), (1, 3), (1, 4), (1, 5), (2, 4), (3, 6), (4, 6)];
    let (p2, p2_x) = run_order_case(&[0, 0, 0, 1, 1, 1, 2], &p2_edges, 7, 3, &[NO_CHAIN; 7], &[], false, None);
    assert_eq!(p2.offs, [0, 3, 6, 7]);
    assert_eq!(p2.nodes, [0, 1, 2, 3, 5, 4, 6]);
    assert_eq!(p2_x, 3);

    // Bipartite fixed point of the downward sweep (4 crossings) improved by the upward sweep (2).
    let up_edges = [(0, 3), (0, 4), (1, 4), (1, 5), (2, 3), (2, 4), (2, 5)];
    let (up, up_x) = run_order_case(&[0, 0, 0, 1, 1, 1], &up_edges, 6, 2, &[NO_CHAIN; 6], &[], false, None);
    assert_eq!(up.offs, [0, 3, 6]);
    assert_eq!(up.nodes, [0, 2, 1, 3, 4, 5]);
    assert_eq!(up_x, 2);
}

#[test]
fn order_layers_preserves_nested_clusters_turned_held_and_edge_shapes() {
    // Nested cluster 2 inside 0 with sibling 1; align_clusters restores cluster order mid-sweep.
    let cl_edges = [
        (0, 3), (0, 4), (0, 5), (1, 3), (1, 5), (2, 3), (2, 4), (2, 5),
        (3, 6), (3, 7), (3, 8), (4, 6), (5, 6),
    ];
    let cl_chains: [&[usize]; 9] = [&[0, 2], &[0], &[1], &[0, 2], &[1], &[], &[0], &[0, 2], &[1]];
    let parents = [None, None, Some(0)];
    let (cl, cl_x) = run_order_case(&[0, 0, 0, 1, 1, 1, 2, 2, 2], &cl_edges, 9, 3, &cl_chains, &parents, false, None);
    assert_eq!(cl.offs, [0, 3, 6, 9]);
    assert_eq!(cl.nodes, [0, 1, 2, 3, 4, 5, 7, 6, 8]);
    assert_eq!(cl_x, 9);

    let (cl_t, cl_tx) = run_order_case(&[0, 0, 0, 1, 1, 1, 2, 2, 2], &cl_edges, 9, 3, &cl_chains, &parents, true, None);
    assert_eq!(cl_t.nodes, [2, 1, 0, 5, 4, 3, 8, 6, 7]);
    assert_eq!(cl_tx, 9);

    let mut held_edges: Vec<(usize, usize)> = (0..3).flat_map(|u| (3..6).map(move |v| (u, v))).collect();
    held_edges.push((6, 3));
    let memo = Memo {
        along: vec![Some(30.0), Some(10.0), Some(20.0), None, Some(5.0), Some(1.0), Some(-999.0)],
        ..Memo::default()
    };
    let (held, held_x) = run_order_case(&[0, 0, 0, 1, 1, 1, 0], &held_edges, 6, 2, &[NO_CHAIN; 7], &[], false, Some(&memo));
    assert_eq!(held.offs, [0, 4, 7]);
    assert_eq!(held.nodes, [1, 2, 0, 6, 5, 4, 3]);
    assert_eq!(held_x, 9);

    let (empty, empty_x) = run_order_case(&[], &[], 0, 0, &[], &[], true, Some(&memo));
    assert!(empty.nodes.is_empty() && empty.offs.is_empty() && empty_x == 0);
    let (one, one_x) = run_order_case(&[0, 0, 0], &[], 3, 1, &[NO_CHAIN; 3], &[], false, None);
    assert_eq!((one.nodes.as_slice(), one.offs.as_slice(), one_x), (&[0, 1, 2][..], &[0, 3][..], 0));
    let (one_c, one_cx) = run_order_case(&[0, 0, 0, 0], &[(0, 1), (0, 3), (1, 2)], 4, 1, &[NO_CHAIN; 4], &[], false, None);
    assert_eq!((one_c.nodes.as_slice(), one_c.offs.as_slice(), one_cx), (&[0, 1, 2, 3][..], &[0, 4][..], 1));
}

#[test]
fn order_layers_wide_ties_and_packed_fenwick_match_pairwise() {
    let mut ranks = vec![0usize; 6];
    ranks.resize(42, 1);
    let mut edges = Vec::new();
    for j in 0usize..36 {
        edges.push((5 - (j % 6), 6 + j));
        if j.is_multiple_of(3) {
            edges.push((j % 6, 6 + j));
        }
    }
    let chains = vec![NO_CHAIN; 42];
    let (wide, wide_x) = run_order_case(&ranks, &edges, 42, 2, &chains, &[], false, None);
    assert_eq!(wide.offs, [0, 6, 42]);
    assert_eq!(
        wide.nodes,
        [
            0, 1, 5, 2, 3, 4,
            11, 17, 23, 29, 35, 41, 10, 16, 22, 28, 34, 40, 6, 12, 18, 24, 30, 36,
            9, 15, 21, 27, 33, 39, 8, 14, 20, 26, 32, 38, 7, 13, 19, 25, 31, 37,
        ]
    );
    assert_eq!(wide_x, 66);

    // Exact boundary across the 32-edge pairwise/Fenwick cutoff plus multi-layer permuted ranks.
    let perm: Vec<usize> = (0usize..24).map(|i| (i * 5 + 3) % 24).collect();
    let layers = crate::layout::order::FlatLayers { nodes: perm.clone(), offs: vec![0, 8, 16, 24] };
    let pos = positions(&layers, 24);
    for count in [32usize, 33, 48] {
        let mut pairs = Vec::new();
        for r in 0usize..2 {
            for i in 0..count {
                let u = perm[r * 8 + (i * 3 + r) % 8];
                let v = perm[(r + 1) * 8 + (i * 5 + r * 2 + 1) % 8];
                pairs.push((u, v));
            }
        }
        let succs = Csr::build(24, |w| {
            for &(u, v) in &pairs {
                w.push(u, v);
            }
        });
        let mut naive = 0usize;
        for chunk in pairs.chunks(count) {
            for (i, &(u0, v0)) in chunk.iter().enumerate() {
                let (au, av) = (pos[u0], pos[v0]);
                for &(u1, v1) in &chunk[(i + 1)..] {
                    let (bu, bv) = (pos[u1], pos[v1]);
                    if (au < bu && av > bv) || (au > bu && av < bv) {
                        naive += 1;
                    }
                }
            }
        }
        assert!(naive > 0);
        assert_eq!(crate::layout::order::crossings(&layers, &succs), naive);
    }
}