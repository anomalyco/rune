//! Bit-exact parity, culling, and TLS scratch-lifecycle tests for `node_graph` sync.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::shape::{Op, Subpath};
use rune::{Color, LineCap, LineJoin, Path, Shape, StrokeStyle, Tx};

use super::geometry::{edge_extents, edge_path, extract_path_subpaths, path_extents, projected_edge_path, rects_intersect};
use super::layers::{compute_edge_pad, path_intersects_vis};
use super::markers::{MAX_MARKER_OVERHANG_FACTOR, paint_marker_core, paint_marker_halo, resolve_edge_markers, trim_open_polyline};
use super::ports::resolve_port_radius;
use super::routing::{
    EdgeSlot, MultigraphBounds, compute_edge_slots_into, multigraph_bounds_outside_vis,
    routed_multigraph_bounds, routed_multigraph_path,
};
use super::scratch::{
    ACTIVE_TRIM_BUCKET_CAP, ACTIVE_TRIM_CAP, HOOKS_REGISTERED, MAX_RETAINED_BUCKET_CAP,
    MAX_RETAINED_CAP, NODE_GRAPH_SCRATCH, NodeGraphScratchGuard, NodeIndex, REST_EPOCH,
    release_node_graph_scratch, resolve_edge_endpoints_into, trim_node_graph_scratch,
};
use super::*;

fn next_u64(s: &mut u64) -> u64 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

fn rand_f32(s: &mut u64, lo: f32, hi: f32) -> f32 {
    lo + ((next_u64(s) >> 40) as f32 / ((1u32 << 24) as f32)) * (hi - lo)
}

fn pair_key<'a>(a: &'a GraphNodeId, b: &'a GraphNodeId) -> (&'a GraphNodeId, &'a GraphNodeId) {
    if a <= b { (a, b) } else { (b, a) }
}

fn ref_compute_edge_slots(edges: &[GraphEdge]) -> Vec<EdgeSlot> {
    let mut pairs: HashMap<(&GraphNodeId, &GraphNodeId), (usize, usize)> = HashMap::new();
    for e in edges {
        if e.from.node != e.to.node { pairs.entry(pair_key(&e.from.node, &e.to.node)).or_insert((0, 0)).1 += 1; }
    }
    let mut loops: HashMap<&GraphNodeId, usize> = HashMap::new();
    edges.iter().map(|e| if e.from.node == e.to.node {
        let c = loops.entry(&e.from.node).or_insert(0);
        let idx = *c; *c += 1; EdgeSlot::SelfLoop { index: idx }
    } else {
        let entry = pairs.entry(pair_key(&e.from.node, &e.to.node)).or_insert((0, 0));
        let idx = entry.0; entry.0 += 1; EdgeSlot::Parallel { index: idx, count: entry.1 }
    }).collect()
}

fn assert_pts_bits_eq(a: &[[f32; 2]], b: &[[f32; 2]]) {
    assert_eq!(a.len(), b.len(), "point count mismatch");
    for (pa, pb) in a.iter().zip(b) {
        assert_eq!((pa[0].to_bits(), pa[1].to_bits()), (pb[0].to_bits(), pb[1].to_bits()), "{pa:?} vs {pb:?}");
    }
}

fn assert_color_bits_eq(a: Color, b: Color) {
    assert_eq!([a.r.to_bits(), a.g.to_bits(), a.b.to_bits(), a.a.to_bits()], [b.r.to_bits(), b.g.to_bits(), b.b.to_bits(), b.a.to_bits()]);
}

fn assert_shapes_bits_eq(got: &Shape, want: &Shape) {
    assert_eq!(got.ops.len(), want.ops.len(), "op count mismatch");
    for (a, b) in got.ops.iter().zip(&want.ops) {
        match (a, b) {
            (Op::Stroke { points: pa, closed: ca, width: wa, cap: ka, color: cla }, Op::Stroke { points: pb, closed: cb, width: wb, cap: kb, color: clb }) => {
                assert_pts_bits_eq(pa, pb); assert_eq!((ca, wa.to_bits(), ka), (cb, wb.to_bits(), kb)); assert_color_bits_eq(*cla, *clb);
            }
            (Op::StrokeStyled(sa), Op::StrokeStyled(sb)) => {
                assert_pts_bits_eq(&sa.points, &sb.points);
                assert_eq!((sa.closed, sa.width.to_bits(), sa.style.cap(), sa.style.join(), sa.style.miter_limit().to_bits(), sa.style.dash_offset().to_bits()),
                           (sb.closed, sb.width.to_bits(), sb.style.cap(), sb.style.join(), sb.style.miter_limit().to_bits(), sb.style.dash_offset().to_bits()));
                assert_eq!(sa.style.dash_array().iter().map(|v| v.to_bits()).collect::<Vec<_>>(), sb.style.dash_array().iter().map(|v| v.to_bits()).collect::<Vec<_>>());
                assert_color_bits_eq(sa.color, sb.color);
            }
            (Op::Fill { points: pa, color: cla, anti_alias: aa }, Op::Fill { points: pb, color: clb, anti_alias: ab }) => { assert_pts_bits_eq(pa, pb); assert_eq!(aa, ab); assert_color_bits_eq(*cla, *clb); }
            _ => assert_eq!(a, b),
        }
    }
}

fn ref_build_edges_shape(g: &NodeGraphState) -> Shape {
    let (geom, (scale, pan)) = (g.camera.geom(), g.camera.resolved());
    let (vis, look) = (g.visible_world_rect(geom.viewport, g.cached_overscan.get()), g.cached_look.get());
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let rects = g.compute_effective_rects();
    let mut index: HashMap<&GraphNodeId, usize> = HashMap::new();
    for (i, n) in g.nodes.iter().enumerate() { index.entry(&n.id).or_insert(i); }
    let (slots, psf, w2s) = (g.edge_routing.is_multigraph().then(|| ref_compute_edge_slots(&g.edges)), g.cached_port_style_for.borrow().clone(), |p: [f32; 2]| geom.world_to_screen(scale, pan, p));
    let mut buf = Shape::new();
    for pass in 0..3u8 {
        for (i, edge) in g.edges.iter().enumerate() {
            let (Some(&fi), Some(&ti)) = (index.get(&edge.from.node), index.get(&edge.to.node)) else { continue };
            let (Some((fw, fs)), Some((tw, ts))) = (g.port_world_pos_with_rects(&index, &rects, &edge.from), g.port_world_pos_with_rects(&index, &rects, &edge.to)) else { continue };
            let (sel, hov) = (g.selected_edges.contains(&edge.id), g.hovered_edge.as_ref() == Some(&edge.id));
            if (if sel { 2 } else if hov { 1 } else { 0 }) != pass { continue; }
            let stroke = g.edge_strokes.get(&edge.id);
            let ew = stroke.and_then(EdgeStroke::width).unwrap_or(look.edge_width);
            let bw = (ew * scale).clamp(1.25_f32.min(ew), 4.0_f32.max(ew * 2.0));
            let (color, width) = if sel { (look.edge_selected, bw + look.edge_selected_extra) } else if hov { (look.edge_hover, bw + look.edge_hover_extra) } else { (edge.color.unwrap_or_else(|| look.edge_tone(edge.tone)), bw) };
            let op = stroke.map_or(1.0, EdgeStroke::opacity);
            let (sc, hc) = (color.alpha((color.a * op).clamp(0.0, 1.0)), color.alpha((color.a * 0.22 * op).clamp(0.0, 1.0)));
            let dash = stroke.and_then(|s| {
                let d = s.dash();
                if d.is_empty() || !safe_scale.is_finite() || safe_scale <= 0.0 { return None; }
                let scaled: Option<Vec<f32>> = d.iter().map(|&l| { let v = l * safe_scale; (v.is_finite() && v > 0.0).then_some(v) }).collect();
                let st = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round).with_dash_array(scaled?);
                let per: f32 = st.dash_array().iter().copied().sum();
                (st.is_dashed() && per.is_finite() && per >= 1.0).then_some(st)
            });
            let markers = g.resolved_edge_markers(&edge.id);
            let pad = 24.0_f64.max(f64::from(if sel { width + 3.0 } else { width }) * 0.5 / f64::from(safe_scale)) + f64::from(markers.max_size()) * f64::from(MAX_MARKER_OVERHANG_FACTOR);
            let box_hits = |x0: f64, y0: f64, x1: f64, y1: f64| !pad.is_finite() || pad < 0.0
                || !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
                || !vis.into_iter().all(f32::is_finite)
                || (x0 - pad <= f64::from(vis[0]) + f64::from(vis[2]) && x1 + pad >= f64::from(vis[0])
                    && y0 - pad <= f64::from(vis[1]) + f64::from(vis[3]) && y1 + pad >= f64::from(vis[1]));
            let custom = g.routed_edge_path_with_slot(edge, fw, fs, rects[fi], tw, ts, rects[ti], slots.as_ref().map(|s| s[i]));
            let paint_world = |mut b: Shape, wp: &Path| {
                let pr = |idx: usize, ep: &PortEndpoint| resolve_port_radius(g.port_style(ep), || Some(psf.as_ref()?(&g.nodes[idx], g.nodes[idx].find_port(&ep.port)?)), look);
                let fr = if markers.start().is_some_and(|m| m.inset().is_none()) { pr(fi, &edge.from) } else { look.port_radius };
                let tr = if markers.end().is_some_and(|m| m.inset().is_none()) { pr(ti, &edge.to) } else { look.port_radius };
                let plan = resolve_edge_markers(wp, markers, fr, tr);
                let mut subs = extract_path_subpaths(wp);
                if let Some(p) = &plan && subs.len() == 1 && !subs[0].1 {
                    let mut t = Vec::new(); trim_open_polyline(&subs[0].0, p.trim_start, p.trim_end, &mut t); subs[0].0 = t;
                }
                let cap = if plan.is_some_and(|p| p.has_filled_triangle()) { LineCap::Butt } else { LineCap::Round };
                let ed = dash.as_ref().map(|s| if cap == LineCap::Round { s.clone() } else { s.clone().with_cap(cap) });
                let proj: Vec<(Vec<[f32; 2]>, bool)> = subs.into_iter().filter(|(p, _)| p.len() >= 2).map(|(p, c)| (p.into_iter().map(w2s).collect(), c)).collect();
                if sel {
                    for (p, c) in &proj { b = match &ed { Some(s) => b.stroke_styled(p.clone(), *c, width + 3.0, s.clone(), hc), None => b.stroke_with(p.clone(), *c, width + 3.0, cap, hc) }; }
                    if let Some(p) = plan { for m in [p.start, p.end].into_iter().flatten() { b = paint_marker_halo(b, m, width, hc, &w2s); } }
                }
                for (p, c) in proj { b = match &ed { Some(s) => b.stroke_styled(p, c, width, s.clone(), sc), None => b.stroke_with(p, c, width, cap, sc) }; }
                if let Some(p) = plan { for m in [p.start, p.end].into_iter().flatten() { b = paint_marker_core(b, m, width, sc, &w2s); } }
                b
            };
            let [ex0, ey0, ex1, ey1] = edge_extents(edge.style, fw, fs, tw, ts);
            if let Some(cp) = custom {
                if let Some([cx0, cy0, cx1, cy1]) = path_extents(&cp) && ((!markers.is_empty() && cp.subpaths.len() > 1) || box_hits(f64::from(cx0), f64::from(cy0), f64::from(cx1), f64::from(cy1))) { buf = paint_world(buf, &cp); }
            } else if box_hits(f64::from(ex0), f64::from(ey0), f64::from(ex1), f64::from(ey1)) {
                if !markers.is_empty() {
                    buf = paint_world(buf, &edge_path(edge.style, fw, fs, tw, ts));
                } else {
                    let p = projected_edge_path(edge.style, fw, fs, tw, ts, w2s);
                    match &dash {
                        Some(s) => { if sel { buf = buf.stroke_path_styled(&p, width + 3.0, s, hc); } buf = buf.stroke_path_styled(&p, width, s, sc); }
                        None => { if sel { buf = buf.stroke_path(&p, width + 3.0, LineCap::Round, hc); } buf = buf.stroke_path(&p, width, LineCap::Round, sc); }
                    }
                }
            }
        }
    }
    buf
}

fn make_node(id: &str, pos: [f32; 2], size: [f32; 2]) -> GraphNode {
    GraphNode::new(id, id, pos).size(size[0], size[1])
        .port(PortSpec::output("r", "R").side(PortSide::Right).offset(0.5))
        .port(PortSpec::input("l", "L").side(PortSide::Left).offset(0.5))
        .port(PortSpec::output("t", "T").side(PortSide::Top).offset(0.5))
        .port(PortSpec::input("b", "B").side(PortSide::Bottom).offset(0.5))
}

#[derive(Clone, Copy, Debug)]
struct ScratchStats { vecs: [(usize, usize); 20], buckets: (usize, usize), buckets_ptr: usize, rects_ptr: usize }

fn scratch_stats() -> Option<ScratchStats> {
    NODE_GRAPH_SCRATCH.try_with(|cell| {
        let slot = cell.try_borrow().ok()?;
        let s = slot.as_ref()?;
        let (l, e) = (&s.layout, &s.edge);
        Some(ScratchStats {
            vecs: [
                (l.parent_idx.len(), l.parent_idx.capacity()), (l.child_head.len(), l.child_head.capacity()),
                (l.child_next.len(), l.child_next.capacity()), (l.visit_state.len(), l.visit_state.capacity()),
                (l.in_cycle.len(), l.in_cycle.capacity()), (l.chain.len(), l.chain.capacity()),
                (l.remaining_children.len(), l.remaining_children.capacity()), (l.acyclic_bottom_up.len(), l.acyclic_bottom_up.capacity()),
                (l.is_detached.len(), l.is_detached.capacity()), (l.is_moving.len(), l.is_moving.capacity()),
                (l.world_pos.len(), l.world_pos.capacity()), (l.rects.len(), l.rects.capacity()),
                (e.endpoints.len(), e.endpoints.capacity()), (e.slot_keys.len(), e.slot_keys.capacity()),
                (e.slots.len(), e.slots.capacity()), (e.visible_edges.len(), e.visible_edges.capacity()),
                (e.dash_scaled.len(), e.dash_scaled.capacity()), (e.trim_pts.len(), e.trim_pts.capacity()),
                (e.projected.len(), e.projected.capacity()), (e.path.subpaths.len(), e.path.subpaths.capacity()),
            ],
            buckets: (s.index.buckets.len(), s.index.buckets.capacity()),
            buckets_ptr: s.index.buckets.as_ptr().addr(),
            rects_ptr: l.rects.as_ptr().addr(),
        })
    }).ok().flatten()
}

fn assert_clean_and_capped(st: ScratchStats, vec_cap: usize, bucket_cap: usize) {
    assert!(st.vecs.iter().all(|&(len, _)| len == 0) && st.buckets.0 == 0, "dirty parked scratch");
    assert!(st.vecs.iter().all(|&(_, cap)| cap <= vec_cap), "vec cap exceeded {vec_cap}");
    assert!(st.buckets.1 <= bucket_cap, "bucket cap {} > {bucket_cap}", st.buckets.1);
}

fn run_isolated(f: impl FnOnce() + Send + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(f).join().unwrap();
    #[cfg(target_arch = "wasm32")]
    { f(); release_node_graph_scratch(); }
}

#[test]
fn indexed_slot_counting_matches_hashmap_reference() {
    let mut rng = 0x5EED_1234_u64;
    let mut index = NodeIndex::default();
    let (mut eps, mut keys, mut slots) = (Vec::new(), Vec::new(), Vec::new());
    for n in [0usize, 1, 2, 3, 6, 12] {
        for _ in 0..40 {
            let mut nodes: Vec<GraphNode> = (0..n).map(|i| make_node(&format!("n{i}"), [0.0, 0.0], [80.0, 40.0])).collect();
            if n >= 2 && next_u64(&mut rng) % 4 == 0 { nodes.push(make_node("n0", [10.0, 10.0], [80.0, 40.0])); }
            let e_cnt = (next_u64(&mut rng) as usize) % 24;
            let edges: Vec<GraphEdge> = (0..e_cnt).map(|ei| {
                let pick = |r: &mut u64| { let v = (next_u64(r) as usize) % (n + 2); if v < n { format!("n{v}") } else { format!("m{v}") } };
                let (u, v) = (pick(&mut rng), pick(&mut rng));
                let fp = if next_u64(&mut rng) % 5 == 0 { "nope" } else { "r" };
                GraphEdge::new(format!("e{ei}"), PortEndpoint::new(u, fp), PortEndpoint::new(v, "l"))
            }).collect();
            index.build(&nodes); resolve_edge_endpoints_into(&edges, &nodes, &index, &mut eps); compute_edge_slots_into(&eps, &mut keys, &mut slots);
            let want = ref_compute_edge_slots(&edges);
            assert_eq!(slots.len(), want.len());
            for (i, e) in edges.iter().enumerate() {
                if index.get(&nodes, &e.from.node).is_some() && index.get(&nodes, &e.to.node).is_some() { assert_eq!(slots[i], want[i], "slot mismatch at edge {i}"); }
            }
        }
    }
}

#[test]
fn sync_parity_borders_multigraph_nonfinite_and_random() {
    run_isolated(|| {
        let styles = [EdgeStyle::Bezier, EdgeStyle::Straight, EdgeStyle::Step];
        let mut g = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
        g.sync_live_shapes();
        assert_shapes_bits_eq(&g.edges_shape().get(), &ref_build_edges_shape(&g));
        g.add_node(make_node("a", [-200.0, -40.0], [100.0, 80.0]));
        assert_shapes_bits_eq(&g.edges_shape().get(), &ref_build_edges_shape(&g));
        g.add_node(make_node("b", [200.0, -40.0], [100.0, 80.0]));
        for i in 0..16usize {
            let (f, t) = if i % 2 == 0 { (PortEndpoint::new("a", "r"), PortEndpoint::new("b", "l")) } else { (PortEndpoint::new("b", "l"), PortEndpoint::new("a", "r")) };
            g.add_edge(GraphEdge::new(format!("p{i}"), f, t).style(styles[i % 3]));
        }
        for (i, (fp, tp)) in [("r", "r"), ("r", "t"), ("r", "l"), ("t", "b")].into_iter().enumerate() {
            g.add_edge(GraphEdge::new(format!("s{i}"), PortEndpoint::new("a", fp), PortEndpoint::new("a", tp)).style(styles[i % 3]));
        }
        g.set_edge_stroke("p0", EdgeStroke::new().with_dash([6.0, 4.0]).with_width(6.0).with_opacity(0.6));
        g.set_edge_stroke("p1", EdgeStroke::new().with_dash([1.0, 1.0]).with_width(0.5)); g.set_edge_stroke("p2", EdgeStroke::new().with_width(80.0));
        g.set_default_edge_markers(EdgeMarkers::bidirectional().with_start(EdgeMarker::chevron()));
        g.set_cached_port_style_for(Some(Rc::new(|_, p| if p.id.as_str() == "l" { PortStyle::new().with_radius(11.0) } else { PortStyle::new() })));
        g.select_edge(&"p0".into(), false); g.hovered_edge = Some("s1".into());
        for (vp, ov) in [([0.0, 0.0], 0.0), ([0.0, 0.0], 120.0), ([800.0, 600.0], 0.0), ([200.0, 20.0], 0.0)] {
            g.measure_viewport(vp, 0.0, 0.25, 8.0); g.prepare_build(NodeGraphLook::dark(), GridStyle::None, ov);
            assert_shapes_bits_eq(&g.edges_shape().get(), &ref_build_edges_shape(&g));
        }
        // Single-valid subpath after a 1-point subpath (trims) + multi-subpath custom path.
        for multi in [false, true] {
            let mut cg = NodeGraphState::new().with_default_edge_markers(EdgeMarkers::directed()); cg.add_node(make_node("u", [0.0, 0.0], [40.0, 40.0])); cg.add_node(make_node("v", [200.0, 0.0], [40.0, 40.0])); cg.add_edge(GraphEdge::new("m", PortEndpoint::new("u", "r"), PortEndpoint::new("v", "l")));
            cg.set_edge_stroke("m", EdgeStroke::new().with_dash([5.0, 3.0]));
            cg.set_edge_router(move |_, _, _, _, _| {
                let mut subs = vec![Subpath { points: vec![[0.0, 0.0]], closed: false }, Subpath { points: vec![[10.0, 10.0], [90.0, 10.0]], closed: false }];
                if multi { subs.push(Subpath { points: vec![[10.0, 30.0], [90.0, 30.0]], closed: false }); }
                Some(Path { subpaths: subs })
            });
            cg.select_edge(&"m".into(), false); cg.measure_viewport([400.0, 400.0], 0.0, 0.25, 8.0);
            cg.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0); assert_shapes_bits_eq(&cg.edges_shape().get(), &ref_build_edges_shape(&cg));
        }
        // Non-finite coords, extreme values, and all 4 viewport borders (touching/outside).
        let dummy = GraphEdge::new("d", PortEndpoint::new("a", "r"), PortEndpoint::new("b", "l"));
        let (r_ok, vis) = ([0.0, 0.0, 50.0, 50.0], [-100.0, -100.0, 200.0, 200.0]);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(routed_multigraph_bounds(EdgeRouting::multigraph(), &dummy, EdgeSlot::SelfLoop { index: 0 }, [bad, 0.0], PortSide::Right, r_ok, [0.0, 0.0], PortSide::Left, r_ok), MultigraphBounds::Unknown);
            assert!(!multigraph_bounds_outside_vis([bad, 0.0, 10.0, 10.0], 24.0, vis));
            assert!(!multigraph_bounds_outside_vis([5000.0, 0.0, 5010.0, 10.0], f64::from(bad), vis));
            assert!(!multigraph_bounds_outside_vis([5000.0, 0.0, 5010.0, 10.0], 24.0, [bad, 0.0, 10.0, 10.0]));
        }
        assert!(!multigraph_bounds_outside_vis([f32::MAX, 0.0, f32::MAX, 10.0], 24.0, vis));
        for (raw, want) in [([-124.0, 0.0, -124.0, 10.0], false), ([-125.0, 0.0, -125.0, 10.0], true), ([124.0, 0.0, 124.0, 10.0], false), ([125.0, 0.0, 125.0, 10.0], true), ([0.0, -124.0, 10.0, -124.0], false), ([0.0, -125.0, 10.0, -125.0], true), ([0.0, 124.0, 10.0, 124.0], false), ([0.0, 125.0, 10.0, 125.0], true)] {
            assert_eq!(multigraph_bounds_outside_vis(raw, 24.0, vis), want);
        }
        let mut ng = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph()); ng.add_node(make_node("a", [0.0, 0.0], [40.0, 40.0])); ng.add_node(make_node("b", [80.0, 0.0], [40.0, 40.0])); ng.add_edge(GraphEdge::new("e", PortEndpoint::new("a", "r"), PortEndpoint::new("b", "l")));
        ng.nodes[0].position = [f32::NAN, f32::INFINITY]; ng.measure_viewport([400.0, 400.0], 0.0, 0.25, 8.0);
        ng.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0); assert_shapes_bits_eq(&ng.edges_shape().get(), &ref_build_edges_shape(&ng));
        // Nested group + parent cycle + randomized parity + zero-false-cull sweep + hit_test_edge.
        let mut rng = 0xC0FF_EE42_u64;
        let sides = [PortSide::Left, PortSide::Right, PortSide::Top, PortSide::Bottom];
        let ports = ["r", "l", "t", "b"];
        for case in 0..80usize {
            let mut rg = NodeGraphState::new().with_edge_routing(if case % 2 == 0 { EdgeRouting::multigraph() } else { EdgeRouting::standard() });
            let n = 1 + (next_u64(&mut rng) as usize % 8);
            for i in 0..n { rg.add_node(make_node(&format!("n{i}"), [rand_f32(&mut rng, -900.0, 900.0), rand_f32(&mut rng, -700.0, 700.0)], [rand_f32(&mut rng, 40.0, 160.0), rand_f32(&mut rng, 30.0, 120.0)])); }
            if n >= 3 && case % 5 == 0 { rg.nodes[1].parent = Some("n0".into()); rg.nodes[2].parent = Some("n2".into()); }
            let e_cnt = next_u64(&mut rng) as usize % 18;
            for ei in 0..e_cnt {
                let (u, v) = (next_u64(&mut rng) as usize % n, next_u64(&mut rng) as usize % n);
                let id = format!("e{ei}");
                rg.add_edge(GraphEdge::new(id.clone(), PortEndpoint::new(format!("n{u}"), ports[next_u64(&mut rng) as usize % 4]), PortEndpoint::new(format!("n{v}"), ports[next_u64(&mut rng) as usize % 4])).style(styles[next_u64(&mut rng) as usize % 3]));
                if next_u64(&mut rng) % 5 == 0 { rg.set_edge_stroke(id.clone(), EdgeStroke::new().with_dash([rand_f32(&mut rng, 1.0, 10.0), rand_f32(&mut rng, 1.0, 10.0)]).with_width(rand_f32(&mut rng, 0.5, 40.0))); }
                if next_u64(&mut rng) % 4 == 0 { rg.set_edge_markers(id.clone(), EdgeMarkers::none().with_end(EdgeMarker::filled_triangle().with_size(rand_f32(&mut rng, 4.0, 40.0)))); }
                if next_u64(&mut rng) % 6 == 0 { rg.select_edge(&GraphEdgeId::from(id), true); }
            }
            rg.measure_viewport([rand_f32(&mut rng, 80.0, 900.0), rand_f32(&mut rng, 80.0, 700.0)], 0.0, 0.25, 8.0); rg.prepare_build(NodeGraphLook::dark(), GridStyle::None, rand_f32(&mut rng, 0.0, 40.0));
            assert_shapes_bits_eq(&rg.edges_shape().get(), &ref_build_edges_shape(&rg));
            if let Some(fe) = rg.edges().first() && let Some(mid) = rg.resolve_edge_midpoint(fe) { assert!(rg.hit_test_edge(mid).is_some()); }
            let (fs, ts) = (sides[next_u64(&mut rng) as usize % 4], sides[next_u64(&mut rng) as usize % 4]);
            let (fr, tr) = ([rand_f32(&mut rng, -500.0, 500.0), rand_f32(&mut rng, -500.0, 500.0), 80.0, 60.0], [rand_f32(&mut rng, -500.0, 500.0), rand_f32(&mut rng, -500.0, 500.0), 80.0, 60.0]);
            let slot = if case % 3 == 0 { EdgeSlot::SelfLoop { index: case % 4 } } else { let c = 2 + case % 6; EdgeSlot::Parallel { index: next_u64(&mut rng) as usize % c, count: c } };
            let de = GraphEdge::new("k", PortEndpoint::new("a", "r"), PortEndpoint::new("b", "l")).style(styles[case % 3]);
            if let MultigraphBounds::Conservative(raw) = routed_multigraph_bounds(EdgeRouting::multigraph(), &de, slot, [fr[0], fr[1]], fs, fr, [tr[0], tr[1]], ts, tr)
                && multigraph_bounds_outside_vis(raw, 24.0, vis)
                && let Some(path) = routed_multigraph_path(EdgeRouting::multigraph(), &de, slot, [fr[0], fr[1]], fs, fr, [tr[0], tr[1]], ts, tr)
                && let Some(eb) = path_extents(&path)
            {
                assert!(!rects_intersect([eb[0] - 24.0, eb[1] - 24.0, (eb[2] - eb[0]) + 48.0, (eb[3] - eb[1]) + 48.0], vis), "false cull");
            }
        }
    });
}

#[test]
fn chevron_overhang_not_culled_and_port_style_for_order_preserved() {
    // Same-port right-facing step self-loop at (0, 0), radius 10, spacing 600, start chevron
    // size 614.2, inset 0, scale 1: wing lands near (666.1735, 0.0007) inside [650, -5, 20, 10].
    let routing = EdgeRouting::multigraph().with_self_loop_radius(10.0).with_parallel_spacing(600.0);
    let mut cg = NodeGraphState::new().with_edge_routing(routing).with_allow_self_loops(true);
    cg.add_node(GraphNode::new("a", "A", [-100.0, -50.0]).size(100.0, 100.0).port(PortSpec::output("p", "P").side(PortSide::Right).offset(0.5)));
    let edge = GraphEdge::new("loop", PortEndpoint::new("a", "p"), PortEndpoint::new("a", "p")).style(EdgeStyle::Step);
    cg.add_edge_with_markers(edge.clone(), EdgeMarkers::none().with_start(EdgeMarker::chevron().with_size(614.2).with_inset(0.0)));
    let mut tx = Tx::default();
    cg.measure_viewport([20.0, 10.0], 0.0, 0.25, 8.0);
    cg.camera_mut().fit_rect([650.0, -5.0, 20.0, 10.0], &mut tx);
    cg.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    let shape = cg.edges_shape().get();
    assert!(!shape.is_empty(), "chevron wing inside [650, -5, 20, 10] must not be culled");
    let has_visible_wing = shape.ops.iter().any(|op| match op {
        Op::Stroke { points, .. } => points.iter().any(|p| p[0] >= 15.0 && p[0] <= 17.0 && p[1] >= 4.0 && p[1] <= 6.0),
        _ => false,
    });
    assert!(has_visible_wing, "expected projected chevron wing near (16.1735, 5.0007)");
    let vis = cg.visible_world_rect([20.0, 10.0], 0.0);
    let MultigraphBounds::Conservative(raw) = routed_multigraph_bounds(routing, &edge, EdgeSlot::SelfLoop { index: 0 }, [0.0, 0.0], PortSide::Right, [-100.0, -50.0, 100.0, 100.0], [0.0, 0.0], PortSide::Right, [-100.0, -50.0, 100.0, 100.0]) else { panic!("expected conservative bounds") };
    assert!(MAX_MARKER_OVERHANG_FACTOR > 1.0_f32.hypot(0.42));
    assert!(multigraph_bounds_outside_vis(raw, 24.0 + 614.2, vis));
    assert!(!multigraph_bounds_outside_vis(raw, 24.0 + 614.2 * f64::from(MAX_MARKER_OVERHANG_FACTOR), vis));

    // `port_style_for` (and its `Cell` counter) runs in edge order even when earlier edges are culled.
    let mut pg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph()).with_default_edge_markers(EdgeMarkers::directed());
    pg.add_node(make_node("oa", [10_000.0, 0.0], [40.0, 40.0])); pg.add_node(make_node("ob", [10_200.0, 0.0], [40.0, 40.0]));
    pg.add_node(make_node("va", [0.0, 0.0], [40.0, 40.0])); pg.add_node(make_node("vb", [200.0, 0.0], [40.0, 40.0]));
    pg.add_edge(GraphEdge::new("off0", PortEndpoint::new("oa", "r"), PortEndpoint::new("ob", "l")));
    pg.add_edge(GraphEdge::new("off1", PortEndpoint::new("oa", "r"), PortEndpoint::new("ob", "l")));
    pg.add_edge(GraphEdge::new("vis", PortEndpoint::new("va", "r"), PortEndpoint::new("vb", "l")).style(EdgeStyle::Straight));
    let calls = Rc::new(Cell::new(0usize));
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let (c2, l2) = (Rc::clone(&calls), Rc::clone(&log));
    pg.set_cached_port_style_for(Some(Rc::new(move |n, p| {
        let next = c2.get() + 1; c2.set(next);
        l2.borrow_mut().push(format!("{}:{}", n.id.as_str(), p.id.as_str()));
        PortStyle::new().with_radius(2.0 + next as f32 * 3.0)
    })));
    pg.measure_viewport([400.0, 200.0], 0.0, 0.25, 8.0);
    pg.camera_mut().fit_rect([-50.0, -50.0, 400.0, 200.0], &mut tx);
    pg.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert_eq!(calls.get(), 3);
    assert_eq!(log.borrow().as_slice(), ["ob:l", "ob:l", "vb:l"]);
    let tip_world_x = pg.edges_shape().get().ops.iter().find_map(|op| match op {
        Op::Fill { points, .. } => Some(pg.screen_to_world(points[1])[0]), _ => None,
    }).expect("visible marker fill");
    assert!((tip_world_x - (200.0 - 11.0)).abs() < 1e-2, "tip_world_x={tip_world_x}");

    // Disconnected multi-subpath custom path with marker bypasses cull (triangle chord crosses gap).
    let mut dg = NodeGraphState::new();
    dg.add_node(make_node("a", [0.0, 0.0], [40.0, 40.0])); dg.add_node(make_node("b", [100.0, 0.0], [40.0, 40.0]));
    dg.add_edge_with_markers(GraphEdge::new("disc", PortEndpoint::new("a", "r"), PortEndpoint::new("b", "l")), EdgeMarkers::none().with_start(EdgeMarker::filled_triangle().with_size(10.0).with_inset(0.0)));
    dg.set_edge_router(|_, _, _, _, _| Some(Path::new().move_to([0.0, 0.0]).line_to([1.0, 0.0]).move_to([1000.0, 0.0]).line_to([1010.0, 0.0])));
    dg.measure_viewport([20.0, 20.0], 0.0, 0.25, 8.0);
    dg.camera_mut().fit_rect([900.0, 90.0, 20.0, 20.0], &mut tx);
    dg.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(!dg.edges_shape().get().ops.is_empty(), "disconnected marked path must not be culled");

    // Finite f32 padding overflow (min_x - pad < -f32::MAX / pad * 2 > f32::MAX) evaluated in f64.
    let extreme = Path::new().move_to([-1.7e38, 0.0]).line_to([-1.7e38, 10.0]);
    let pad = compute_edge_pad(1.75, 1.0, EdgeMarkers::none().with_start(EdgeMarker::chevron().with_size(1.6e38)));
    assert!(pad.is_finite() && pad > 1.79e38);
    assert!(path_intersects_vis(&extreme, true, pad, [0.0, -10.0, 100.0, 100.0]));
    assert!(!path_intersects_vis(&extreme, false, pad, [2.0e37, 0.0, 10.0, 10.0]));
    assert!(path_intersects_vis(&extreme, false, pad, [f32::NAN, 0.0, 10.0, 10.0]));
    assert!(path_intersects_vis(&extreme, false, f64::INFINITY, [0.0, 0.0, 10.0, 10.0]));
    let wide = Path::new().move_to([-2.0e38, 0.0]).line_to([2.0e38, 0.0]);
    assert!(path_intersects_vis(&wide, false, 24.0, [0.0, 0.0, 10.0, 10.0]));

    // f32 `max - min` rounding (`[-536_870_912.0, 30.0]` -> width 536_870_912.0) must not lose right edge 54.0.
    let long_p = Path::new().move_to([-536_870_912.0, 0.0]).line_to([30.0, 0.0]);
    assert!(path_intersects_vis(&long_p, false, 24.0, [26.0, -5.0, 10.0, 10.0]));
    assert!(!path_intersects_vis(&long_p, false, 24.0, [55.0, -5.0, 10.0, 10.0]));
    assert!(!multigraph_bounds_outside_vis([-536_870_912.0, 0.0, 30.0, 0.0], 24.0, [26.0, -5.0, 10.0, 10.0]));
    let nan_p = Path::new().move_to([f32::NAN, 0.0]).line_to([1000.0, 0.0]);
    assert!(path_intersects_vis(&nan_p, false, 24.0, [0.0, 0.0, 10.0, 10.0]));
    assert_eq!(path_extents(&Path::new()), None);
    assert!(!path_intersects_vis(&Path::new(), false, 24.0, [0.0, 0.0, 10.0, 10.0]));
}

#[test]
fn tls_scratch_lifecycle_caps_epochs_reentrancy_and_contention() {
    run_isolated(|| {
        release_node_graph_scratch(); assert!(scratch_stats().is_none());
        let mut g = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
        for i in 0..8usize { g.add_node(make_node(&format!("n{i}"), [i as f32 * 40.0, 0.0], [30.0, 30.0])); }
        g.add_edge(GraphEdge::new("e0", PortEndpoint::new("n0", "r"), PortEndpoint::new("n1", "l"))); g.add_edge(GraphEdge::new("e1", PortEndpoint::new("n1", "l"), PortEndpoint::new("n0", "r")));
        g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0); g.sync_live_shapes();
        let first = scratch_stats().expect("warm scratch"); assert_clean_and_capped(first, MAX_RETAINED_CAP, MAX_RETAINED_BUCKET_CAP);
        g.sync_live_shapes();
        let second = scratch_stats().expect("reused scratch"); assert_clean_and_capped(second, MAX_RETAINED_CAP, MAX_RETAINED_BUCKET_CAP);
        assert!(second.buckets.1 >= first.buckets.1 && second.buckets_ptr == first.buckets_ptr && second.rects_ptr == first.rects_ptr);
        trim_node_graph_scratch();
        assert_clean_and_capped(scratch_stats().expect("small retained"), ACTIVE_TRIM_CAP, ACTIVE_TRIM_BUCKET_CAP);
        let mut big = NodeGraphScratchGuard::checkout();
        big.scratch.layout.rects.reserve(MAX_RETAINED_CAP + 256); big.scratch.index.buckets.reserve(MAX_RETAINED_BUCKET_CAP + 512); drop(big);
        if let Some(capped) = scratch_stats() { assert_clean_and_capped(capped, MAX_RETAINED_CAP, MAX_RETAINED_BUCKET_CAP); }
        let mut med = NodeGraphScratchGuard::checkout(); med.scratch.layout.rects.reserve(ACTIVE_TRIM_CAP + 64); drop(med);
        let ep = REST_EPOCH.try_with(Cell::get).unwrap_or(0); trim_node_graph_scratch(); assert!(REST_EPOCH.try_with(Cell::get).unwrap_or(0) > ep);
        if let Some(trimmed) = scratch_stats() { assert_clean_and_capped(trimmed, ACTIVE_TRIM_CAP, ACTIVE_TRIM_BUCKET_CAP); }
        release_node_graph_scratch(); assert!(scratch_stats().is_none());
        for drop_a_first in [true, false] {
            release_node_graph_scratch();
            let mut a = NodeGraphScratchGuard::checkout(); a.scratch.layout.rects.reserve(32);
            release_node_graph_scratch();
            let mut b = NodeGraphScratchGuard::checkout(); b.scratch.edge.slots.reserve(48);
            if drop_a_first { drop(a); assert!(scratch_stats().is_none()); drop(b); } else { drop(b); drop(a); }
            let kept = scratch_stats().expect("fresh guard B must park");
            assert!(kept.vecs[11].1 == 0 && kept.vecs[14].1 >= 48);
        }
        release_node_graph_scratch();
        let mut stale = NodeGraphScratchGuard::checkout(); stale.scratch.layout.rects.reserve(16); trim_node_graph_scratch(); drop(stale); assert!(scratch_stats().is_none());
        g.set_edge_router(|from, _, to, _, _| {
            let mut inner = NodeGraphState::new(); inner.add_node(make_node("x", [0.0, 0.0], [20.0, 20.0]));
            inner.add_edge(GraphEdge::new("ix", PortEndpoint::new("x", "r"), PortEndpoint::new("x", "l"))); inner.sync_live_shapes();
            Some(Path::new().move_to(from).line_to(to))
        });
        g.sync_live_shapes();
        NODE_GRAPH_SCRATCH.with(|cell| { let _held = cell.borrow_mut(); trim_node_graph_scratch(); release_node_graph_scratch(); g.sync_live_shapes(); });
    });
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_discards_checked_out_scratch() {
    run_isolated(|| {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        release_node_graph_scratch();
        let res = catch_unwind(AssertUnwindSafe(|| {
            let mut guard = NodeGraphScratchGuard::checkout(); guard.scratch.layout.rects.reserve(32); guard.scratch.layout.rects.push([0.0; 4]); panic!("unwind");
        }));
        assert!(res.is_err() && scratch_stats().is_none());
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn thread_isolation_and_runtime_rest_hooks() {
    run_isolated(|| {
        use std::sync::{Arc, Barrier};
        use rune::{Cx, Env, Runtime, col};
        let b1 = Arc::new(Barrier::new(2));
        let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
        let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
        let b2 = Arc::clone(&b1);
        rt_a.frame(0.0); rt_b.frame(0.0);
        let mut g = NodeGraphState::new(); g.add_node(make_node("a", [0.0, 0.0], [40.0, 40.0])); g.add_edge(GraphEdge::new("e", PortEndpoint::new("a", "r"), PortEndpoint::new("a", "l"))); g.sync_live_shapes();
        assert!(HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false));
        let other = std::thread::spawn(move || {
            let mut guard = NodeGraphScratchGuard::checkout(); guard.scratch.layout.rects.reserve(64); drop(guard);
            b2.wait(); b2.wait();
            assert!(scratch_stats().is_some(), "sibling thread scratch must stay intact");
        });
        b1.wait();
        let mut big = NodeGraphScratchGuard::checkout(); big.scratch.layout.rects.reserve(ACTIVE_TRIM_CAP + 80); drop(big);
        rt_b.rest();
        if let Some(trimmed) = scratch_stats() { assert_clean_and_capped(trimmed, ACTIVE_TRIM_CAP, ACTIVE_TRIM_BUCKET_CAP); }
        rt_a.rest();
        assert!(scratch_stats().is_none(), "full rest must release scratch");
        b1.wait();
        other.join().unwrap();
    });
}
