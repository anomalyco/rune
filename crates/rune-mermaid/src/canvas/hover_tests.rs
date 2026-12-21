use rune::{Color, Cx, El, Env, Runtime, col};

use super::*;
use crate::canvas::Scene;
use crate::{DiagramStyle, scene};

const LIT: Color = Color { r: 0.9, g: 0.2, b: 0.5, a: 1.0 };

fn lit_scene(src: &str) -> Scene {
    scene(src, &DiagramStyle::neutral(false), Some((Hover::Edges, LIT))).expect("draws")
}

/// The index of the label reading `text`.
fn label(s: &Scene, text: &str) -> usize {
    s.labels.iter().position(|l| l.text == text).unwrap_or_else(|| panic!("no label {text:?}"))
}

fn spots<'a>(s: &'a Scene, prefix: &'a str) -> impl Iterator<Item = &'a Spot> + 'a {
    s.hovers.iter().filter(move |h| h.key.starts_with(prefix))
}

fn inside(r: [f32; 4], p: [f32; 2]) -> bool {
    p[0] >= r[0] && p[0] <= r[0] + r[2] && p[1] >= r[1] && p[1] <= r[1] + r[3]
}

fn centre(s: &Scene, i: usize) -> [f32; 2] {
    let l = &s.labels[i];
    [l.at[0] + l.size[0] / 2.0, l.at[1] + l.size[1] / 2.0]
}

#[test]
fn a_node_lights_its_edges_labels() {
    let s = lit_scene("flowchart TD\n  A -->|go| B");
    let go = label(&s, "go");
    for node in ["hover:n:A", "hover:n:B"] {
        let spot = spots(&s, node).next().unwrap_or_else(|| panic!("{node} has a hover group"));
        assert_eq!(spot.labels, [go], "{node} lights the label of the edge it lights");
    }
    let st = lit_scene("stateDiagram-v2\n  Idle --> Busy : start");
    let start = label(&st, "start");
    assert!(spots(&st, "hover:n:").all(|h| h.labels == [start]));
}

#[test]
fn an_edge_lights_itself_and_its_label_and_nodes_win() {
    let s = lit_scene("stateDiagram-v2\n  Idle --> Busy : start\n  Busy --> Done");
    let start = label(&s, "start");
    let first: Vec<&Spot> = spots(&s, "hover:e:Idle>Busy.").collect();
    assert!(first.len() >= 2, "the line and the label are both hover targets: {}", first.len());
    assert!(first.iter().all(|h| h.labels == [start]), "hovering the edge lights its label");
    let nodes: Vec<[f32; 4]> = spots(&s, "hover:n:").map(|h| h.rect).collect();
    let overlap = |a: [f32; 4], b: [f32; 4]| a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3];
    for h in spots(&s, "hover:e:") {
        assert!(h.rect[2] >= 4.0 && h.rect[3] >= 4.0, "{} is big enough to aim at: {:?}", h.key, h.rect);
        assert!(!nodes.iter().any(|&n| overlap(n, h.rect)), "{} stays off every node so the node wins: {:?}", h.key, h.rect);
        assert!(h.rect.iter().all(|v| v.is_finite()));
    }
    let thin = first.iter().map(|h| h.rect[2].min(h.rect[3])).fold(f32::MAX, f32::min);
    assert!(thin >= 2.0 * EDGE_SLOP - 0.5, "the line's slop reaches both sides: {thin}");
    let second: Vec<&Spot> = spots(&s, "hover:e:Busy>Done.").collect();
    assert!(!second.is_empty() && second.iter().all(|h| h.labels.is_empty()), "an edge without a label lights no label");
}

#[test]
fn a_label_lights_itself_and_its_edge() {
    let s = lit_scene("flowchart LR\n  A -->|go on| B\n  B --> C");
    let go = label(&s, "go on");
    let over: Vec<&Spot> = s.hovers.iter().filter(|h| inside(h.rect, centre(&s, go))).collect();
    assert!(!over.is_empty(), "the label is a hover target");
    assert!(over.iter().all(|h| h.key.starts_with("hover:e:A>B.") && h.labels == [go]), "it lights the label and its own edge only");
}

#[test]
fn an_unlit_edges_label_stays_unlit() {
    let s = lit_scene("flowchart TD\n  A -->|go| B\n  C -->|stay| D");
    let (go, stay) = (label(&s, "go"), label(&s, "stay"));
    for h in spots(&s, "hover:n:A").chain(spots(&s, "hover:n:B")).chain(spots(&s, "hover:e:A>B.")) {
        assert_eq!(h.labels, [go], "{} lights only its own edge's label", h.key);
        assert!(!h.labels.contains(&stay));
    }
    assert!(!s.hovers.iter().any(|h| h.labels.contains(&go) && h.labels.contains(&stay)));
}

#[test]
fn off_draws_no_hover_groups() {
    let s = scene("flowchart TD\n  A -->|go| B", &DiagramStyle::neutral(false), None).unwrap();
    assert!(s.hovers.is_empty());
}

#[test]
fn line_hits_cover_a_bend_and_stay_bounded() {
    let hits = line_hits(&[[0.0, 0.0], [0.0, 100.0], [100.0, 100.0]], EDGE_SLOP);
    assert_eq!(hits.len(), 2, "two straight runs, one rectangle each: {hits:?}");
    let wiggle: Vec<[f32; 2]> = (0..400).map(|i| [i as f32 * 3.0, if i % 2 == 0 { 0.0 } else { 30.0 }]).collect();
    assert!(line_hits(&wiggle, EDGE_SLOP).len() <= 16);
    assert_eq!(cut_away(vec![[0.0, 0.0, 16.0, 100.0]], &[[-10.0, 80.0, 40.0, 40.0]]), [[0.0, 0.0, 16.0, 80.0]]);
    assert!(cut_away(vec![[0.0, 0.0, 16.0, 16.0]], &[[-10.0, -10.0, 40.0, 40.0]]).is_empty());
}

#[test]
fn hovering_an_edge_lights_it_instantly_and_leaving_drops_it() {
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        let paint = DiagramStyle::neutral(false);
        let s = scene("stateDiagram-v2\n  Idle --> Busy : start", &paint, Some((Hover::Edges, LIT))).unwrap();
        col().w_full().child(s.el(&paint, false))
    }
    let mut rt = Runtime::new(0u32, view, (400.0, 400.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let find = |rt: &Runtime<u32>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));
    let label_spot = find(&rt, "hover:e:Idle>Busy.t");
    let key = label_spot.key.clone().unwrap();
    let r = label_spot.rect;
    rt.pointer_move(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(find(&rt, &key).hover, 1.0, "on in the first frame, like a node");
    assert_eq!(find(&rt, "hover:n:Idle").hover, 0.0);
    rt.pointer_move(1.0, 399.0);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(find(&rt, &key).hover, 0.0, "and off as the pointer leaves");
}

#[test]
fn hover_groups_are_keyed_by_the_piece_they_light() {
    let s = lit_scene("flowchart TD\n  A -->|go| B\n  B --> C\n");
    let pieces: Vec<&str> = s.pieces.iter().map(|p| p.key.as_str()).collect();
    for h in &s.hovers {
        let piece = h.key.strip_prefix("hover:").unwrap_or_else(|| panic!("{} names no piece", h.key));
        let piece = if piece.starts_with("e:") { piece.rsplit_once('.').map_or(piece, |p| p.0) } else { piece };
        assert!(pieces.contains(&piece), "{} lights {piece}, a piece the diagram draws: {pieces:?}", h.key);
        if piece.starts_with("e:") && !h.labels.is_empty() {
            assert_eq!(s.label_keys[h.labels[0]].0, format!("{piece}.t0"), "{} lights its own edge's label", h.key);
        }
    }
    assert!(s.hovers.iter().any(|h| h.key == "hover:e:A>B.t"), "the label's group is its own, apart from the line's");
}

#[test]
fn a_still_pointer_keeps_what_it_hovers_or_lets_go_as_a_streaming_diagram_moves() {
    #[allow(clippy::ptr_arg)] // The runtime's view takes its state type, which is a String here.
    fn view(s: &String, _: &mut Cx<String>) -> El {
        let paint = DiagramStyle::neutral(false);
        col().w_full().children(crate::render_streaming(s, &paint, Hover::Edges, LIT))
    }
    // What each hovered group lights, by the labels it shows lit.
    fn lit(rt: &Runtime<String>) -> Vec<Vec<String>> {
        let all = rt.elements();
        all.iter()
            .filter(|g| g.hover > 0.0 && g.key.is_some())
            .map(|g| {
                let inside = format!("{}/", g.path);
                let mut t: Vec<String> = all.iter().filter(|e| e.path.starts_with(&inside)).filter_map(|e| e.text.clone()).collect();
                t.sort_unstable();
                t
            })
            .collect()
    }
    let src = "graph TD\n  X -->|in| S\n  S --> W\n  W -->|out| Y\n";
    // The subgraph turns the placeholder node `S` into a frame around `D`: every node after it
    // shifts down an index, and the frame pushes `W` and `Y` down.
    let grown = format!("{src}  subgraph S\n    D\n  end\n");
    let rect = |rt: &Runtime<String>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).map(|e| e.rect);
    // Over the label of an edge that stays, and over the node that goes.
    for (over, before) in [("hover:e:W>Y.t", vec!["out".to_owned()]), ("hover:n:S", vec!["in".to_owned()])] {
        let mut rt = Runtime::new(src.to_owned(), view, (600.0, 600.0), Env::new(false, 1.0));
        rt.frame(0.0);
        let at = rect(&rt, over).unwrap_or_else(|| panic!("no {over}"));
        let y = rect(&rt, "n:Y").expect("Y");
        rt.pointer_move(at[0] + at[2] / 2.0, at[1] + at[3] / 2.0);
        rt.frame(1.0 / 60.0);
        let now = lit(&rt);
        assert!(!now.is_empty() && now.iter().all(|l| *l == before), "{over} lights {before:?}: {now:?}");
        rt.update(|s, _| *s = grown.clone());
        for _ in 0..240 {
            rt.frame(1.0 / 60.0);
            if !rt.elements().iter().any(|e| e.moving) {
                break;
            }
            for l in lit(&rt) {
                assert_eq!(l, before, "{over}: a still pointer keeps lighting what it was over, or lets go");
            }
        }
        let y2 = rect(&rt, "n:Y").expect("Y");
        assert!((y2[1] - y[1]).abs() > 8.0, "{over}: the diagram moved under the pointer: {y:?} → {y2:?}");
    }
}

fn rect_bits(r: [f32; 4]) -> [u32; 4] {
    r.map(f32::to_bits)
}

#[test]
fn box_index_matches_linear_across_sizes_and_edge_cases() {
    let mut seed = 0x517c_c1b7_2722_0a95u64;
    let mut next_u32 = || -> u32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32
    };
    let mut next_f32 = |lo: f32, hi: f32| lo + (hi - lo) * (next_u32() as f32 / u32::MAX as f32);

    let mut got = Vec::new();
    let mut want = Vec::new();
    for n in [0usize, 1, 16, 17, 32, 33, 64, 128] {
        let boxes: Vec<[f32; 4]> = (0..n)
            .map(|i| {
                let x = next_f32(-400.0, 2_800.0);
                let y = next_f32(-200.0, 1_600.0);
                let (w, h) = if i % 19 == 0 {
                    (0.0, 0.0)
                } else if i % 17 == 0 {
                    (320.0, 240.0)
                } else if i % 13 == 0 {
                    (0.0, 60.0)
                } else if i % 11 == 0 {
                    (60.0, 0.0)
                } else {
                    (next_f32(8.0, 140.0), next_f32(8.0, 90.0))
                };
                [x, y, w, h]
            })
            .collect();
        let disabled = BoxIndex::new(&boxes, false);
        assert!(disabled.grid.is_none() && disabled.seen.is_empty());

        let mut index = BoxIndex::new(&boxes, true);
        if n <= BOX_SPATIAL_THRESHOLD {
            assert!(index.grid.is_none() && index.seen.is_empty(), "n={n} skips grid");
        } else {
            assert!(index.grid.is_some(), "n={n} builds grid");
        }

        let mut queries = vec![
            [-9_000.0, -9_000.0, -8_000.0, -8_000.0],
            [50.0, 50.0, 10.0, 10.0],
            [-1_000.0, -1_000.0, 4_000.0, 4_000.0],
            [f32::NAN, 0.0, 10.0, 10.0],
            [0.0, f32::NEG_INFINITY, 10.0, f32::INFINITY],
        ];
        if let Some(&b) = boxes.first() {
            queries.push([b[0], b[1], b[0], b[1]]);
            queries.push([b[0] + b[2], b[1], b[0] + b[2] + 20.0, b[1] + 20.0]);
        }
        for _ in 0..32 {
            let x = next_f32(-600.0, 3_000.0);
            let y = next_f32(-400.0, 1_800.0);
            queries.push([x, y, x + next_f32(0.0, 600.0), y + next_f32(0.0, 400.0)]);
        }
        for q in &queries {
            index.collect(*q, &mut got);
            collect_overlapping(&boxes, *q, &mut want);
            let gb: Vec<[u32; 4]> = got.iter().copied().map(rect_bits).collect();
            let wb: Vec<[u32; 4]> = want.iter().copied().map(rect_bits).collect();
            assert_eq!(gb, wb, "n={n} q={q:?}");
        }
        index.stamp = u32::MAX - 1;
        for q in queries.iter().take(4) {
            index.collect(*q, &mut got);
            collect_overlapping(&boxes, *q, &mut want);
            let gb: Vec<[u32; 4]> = got.iter().copied().map(rect_bits).collect();
            let wb: Vec<[u32; 4]> = want.iter().copied().map(rect_bits).collect();
            assert_eq!(gb, wb, "wrap n={n} q={q:?}");
        }
    }

    // Non-commutative cut order: index 2 (`b`) sits right of index 18 (`a`) in a higher cell.
    let a = [100.0, 0.0, 10.0, 20.0];
    let b = [145.0, 0.0, 10.0, 20.0];
    let hit = [55.0, 0.0, 100.0, 20.0];
    assert_ne!(
        cut_away(vec![hit], &[b, a]).into_iter().map(rect_bits).collect::<Vec<_>>(),
        cut_away(vec![hit], &[a, b]).into_iter().map(rect_bits).collect::<Vec<_>>(),
    );
    let mut ordered: Vec<[f32; 4]> = (0..24).map(|i| [1_000.0 + i as f32 * 160.0, 0.0, 40.0, 20.0]).collect();
    ordered[0] = [0.0, 0.0, 20.0, 20.0];
    ordered[2] = b;
    ordered[18] = a;
    let mut ord_index = BoxIndex::new(&ordered, true);
    assert!(ord_index.grid.is_some());
    let aabb = hits_bounds(&[hit], ordered.len()).expect("finite bounds");
    ord_index.collect(aabb, &mut got);
    collect_overlapping(&ordered, aabb, &mut want);
    assert_eq!(got.iter().copied().map(rect_bits).collect::<Vec<_>>(), want.iter().copied().map(rect_bits).collect::<Vec<_>>());
    assert_eq!(
        cut_away(vec![hit], &got).into_iter().map(rect_bits).collect::<Vec<_>>(),
        cut_away(vec![hit], &ordered).into_iter().map(rect_bits).collect::<Vec<_>>(),
    );

    // Non-finite, overflowing, inverted, and dense all-overlapping inputs fall back cleanly.
    let mut bad_nan: Vec<[f32; 4]> = (0..20).map(|i| [i as f32 * 80.0, 0.0, 40.0, 20.0]).collect();
    bad_nan[7][0] = f32::NAN;
    let mut bad_inf = bad_nan.clone();
    bad_inf[7] = [0.0, 0.0, f32::INFINITY, 20.0];
    let mut bad_ovf = bad_nan.clone();
    bad_ovf[7] = [f32::MAX, 0.0, 1.0e32, 20.0];
    let mut bad_inv = bad_nan.clone();
    bad_inv[7] = [100.0, 0.0, -10.0, 20.0];
    let bad_span: Vec<[f32; 4]> = (0..20)
        .map(|i| [if i % 2 == 0 { -3.0e38 } else { 3.0e38 }, 0.0, 1.0, 1.0])
        .collect();
    let bad_dense = vec![[0.0, 0.0, 10_000.0, 10_000.0]; 40];
    for case in [&bad_nan, &bad_inf, &bad_ovf, &bad_inv, &bad_span, &bad_dense] {
        let mut bi = BoxIndex::new(case, true);
        assert!(bi.grid.is_none());
        let q = [0.0, 0.0, 500.0, 100.0];
        bi.collect(q, &mut got);
        collect_overlapping(case, q, &mut want);
        assert_eq!(got.iter().copied().map(rect_bits).collect::<Vec<_>>(), want.iter().copied().map(rect_bits).collect::<Vec<_>>());
    }
}

#[test]
fn large_diagram_hovers_match_linear_cut_away() {
    let mut c = Canvas { hover: Some((Hover::Edges, LIT)), ..Canvas::default() };
    let mut node_boxes = Vec::with_capacity(64);
    for i in 0..64 {
        let (x, y) = ((i % 8) as f32 * 160.0, (i / 8) as f32 * 130.0);
        let (w, h) = (if i % 15 == 0 { 260.0 } else { 90.0 }, if i % 15 == 0 { 180.0 } else { 36.0 });
        c.region(i, vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
        node_boxes.push([x, y, w, h]);
    }
    let mut want = Vec::new();
    let mut budget = ALL_EDGE_HITS;
    for k in 0..80 {
        let (a, b) = (k % 64, (k * 7 + 3) % 64);
        let ba = node_boxes[a];
        let bb = node_boxes[b];
        let line = vec![
            [ba[0] + ba[2] / 2.0, ba[1] + ba[3] / 2.0],
            [ba[0] + ba[2] / 2.0, bb[1] + bb[3] / 2.0],
            [bb[0] + bb[2] / 2.0, bb[1] + bb[3] / 2.0],
        ];
        if budget > 0 {
            let mut hits = cut_away(line_hits(&line, EDGE_SLOP), &node_boxes);
            hits.truncate(budget);
            budget -= hits.len();
            want.extend(hits.into_iter().map(rect_bits));
        }
        c.traces.push(Trace { ends: (a, b), part: None, ops: Vec::new(), line, label: None });
    }
    let got: Vec<[u32; 4]> = c
        .hovers(|p| p, |s, _| s)
        .into_iter()
        .filter(|h| h.key.starts_with("hover:e:"))
        .map(|h| rect_bits(h.rect))
        .collect();
    assert_eq!(got, want);
    assert!(!got.is_empty() && got.len() <= ALL_EDGE_HITS);

    let mut src = String::from("flowchart TD\n");
    for i in 0..63 {
        src.push_str(&format!("  N{i} --> N{}\n", i + 1));
    }
    for i in 0..20 {
        src.push_str(&format!("  N{i} --> N{}\n", i + 17));
    }
    let s = lit_scene(&src);
    let nodes: Vec<[f32; 4]> = spots(&s, "hover:n:").map(|h| h.rect).collect();
    assert_eq!(nodes.len(), 64);
    let edge_spots: Vec<&Spot> = spots(&s, "hover:e:").collect();
    assert!(!edge_spots.is_empty() && edge_spots.len() <= ALL_EDGE_HITS);
    let overlap = |u: [f32; 4], v: [f32; 4]| u[0] < v[0] + v[2] && v[0] < u[0] + u[2] && u[1] < v[1] + v[3] && v[1] < u[1] + u[3];
    for h in edge_spots {
        assert!(h.rect.iter().all(|v| v.is_finite()) && h.rect[2] >= 4.0 && h.rect[3] >= 4.0);
        assert!(!nodes.iter().any(|&n| overlap(n, h.rect)), "{} overlaps a node: {:?}", h.key, h.rect);
    }
}
