use super::*;
use crate::canvas::Op;
use crate::{DiagramStyle, scene};

fn cubic(a: [f32; 2], b: [f32; 2]) -> Vec<[f32; 2]> {
    curve_with_slopes(&[a, b], &[0.0, 0.0])
}

fn curve(anchors: &[[f32; 2]]) -> Vec<[f32; 2]> {
    curve_with_slopes(anchors, &anchor_slopes(anchors))
}

/// The largest turn between consecutive segments of `pts`, in degrees.
fn sharpest_turn(pts: &[[f32; 2]]) -> f32 {
    let dirs: Vec<f32> = pts.windows(2).filter(|w| crate::canvas::dist(w[0], w[1]) > 1e-3).map(|w| (w[1][1] - w[0][1]).atan2(w[1][0] - w[0][0])).collect();
    dirs.windows(2)
        .map(|d| {
            let mut a = (d[1] - d[0]).to_degrees().abs();
            if a > 180.0 {
                a = 360.0 - a;
            }
            a
        })
        .fold(0.0, f32::max)
}

#[test]
fn curves_leave_and_arrive_along_the_rank_axis() {
    let pts = curve(&[[0.0, 0.0], [40.0, 100.0], [40.0, 200.0]]);
    assert_eq!(pts.first(), Some(&[0.0, 0.0]));
    assert_eq!(pts.last(), Some(&[40.0, 200.0]));
    let (a, b) = (pts[0], pts[1]);
    assert!((b[0] - a[0]).abs() < (b[1] - a[1]).abs() * 0.05, "leaves straight down: {a:?} → {b:?}");
    assert!(sharpest_turn(&pts) < 6.0, "no kink where the segments meet: {}", sharpest_turn(&pts));
    assert_eq!(cubic([5.0, 0.0], [5.0, 90.0]).len(), 2, "an aligned pair is one straight segment");
}

#[test]
fn flowchart_edges_draw_without_kinks() {
    let src = "flowchart TD\n  A[Audio] --> B[Parakeet writes text<br/>'went to the capuchin']\n  B --> C{Any word that looks<br/>or sounds like a term?}\n  C -- no --> F[Paste as is]\n  C -- \"capuchin ≈ Cappuccino\" --> D[Score the same audio twice:<br/>as 'capuchin' and as 'Cappuccino']\n  D --> E{Cappuccino score + boost<br/>≥ capuchin score?}\n  E -- yes --> G[Write Cappuccino]\n  E -- no --> F";
    let paint = DiagramStyle::neutral(true);
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
    let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
    let lines: Vec<&Vec<[f32; 2]>> = c.ops.iter().filter_map(|op| match op {
        Op::Stroke { points, closed: false, color, .. } if *color == paint.line => Some(points),
        _ => None,
    }).collect();
    assert_eq!(lines.len(), 11, "one stroke per edge, broken around its label");
    for l in lines {
        assert!(sharpest_turn(l) < 12.0, "edge turns {}° at once: {l:?}", sharpest_turn(l));
    }
    assert_eq!(c.traces.len(), 7, "every edge keeps a trace for hover");
    assert!(scene(src, &paint, None).is_some());
}

#[test]
fn arrows_point_into_the_node_they_reach() {
    let paint = DiagramStyle::neutral(true);
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse("flowchart TD\n  A[Audio] --> B[Parakeet]") else { panic!() };
    let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
    let head = c.ops.iter().find_map(|op| match op {
        Op::Fill(p, col) if *col == paint.line && p.len() == 3 => Some(p.clone()),
        _ => None,
    });
    let tip = head.expect("an arrowhead")[0];
    let b_top = c.regions[1].iter().map(|p| p[1]).fold(f32::MAX, f32::min);
    assert!((tip[1] - b_top).abs() < 0.5, "tip {tip:?} on B's top {b_top}");
}

#[test]
fn long_edges_stay_clear_of_the_nodes_they_pass() {
    let paint = DiagramStyle::neutral(true);
    let src = "flowchart TD\n  A[Audio] --> B[Parakeet writes text]\n  B --> C{Any word that looks<br/>or sounds like a term?}\n  C -- no --> F[Paste as is]\n  C -- \"capuchin ≈ Cappuccino\" --> D[Score the same audio twice:<br/>as 'capuchin' and as 'Cappuccino']\n  D --> E{Cappuccino score + boost<br/>≥ capuchin score?}\n  E -- yes --> G[Write Cappuccino]\n  E -- no --> F";
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
    let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
    let (d, e) = (&c.regions[4], &c.regions[5]);
    let lines: Vec<&Vec<[f32; 2]>> = c.ops.iter().filter_map(|op| match op {
        Op::Stroke { points, closed: false, color, .. } if *color == paint.line => Some(points),
        _ => None,
    }).collect();
    // The long "no" edge, C to F, in two runs around its label.
    for w in lines[2..4].iter().flat_map(|l| l.windows(2)) {
        for k in 0..=8 {
            let p = crate::canvas::lerp(w[0], w[1], k as f32 / 8.0);
            assert!(!inside(d, p) && !inside(e, p), "the long \"no\" edge crosses a node at {p:?}");
        }
    }
}

#[test]
fn labels_break_the_line_instead_of_covering_it() {
    let rect = [10.0, 40.0, 30.0, 60.0];
    let runs = crate::layout::connector::outside(&[[20.0, 0.0], [20.0, 50.0], [20.0, 100.0]], rect);
    assert_eq!(runs.len(), 2);
    assert!((runs[0].last().unwrap()[1] - 40.0).abs() < 0.1 && (runs[1][0][1] - 60.0).abs() < 0.1, "{runs:?}");
    assert_eq!(crate::layout::connector::outside(&[[0.0, 0.0], [0.0, 9.0]], rect).len(), 1, "a curve that misses the label is whole");
}

#[test]
fn every_direction_draws_smooth_edges_that_reach_their_nodes() {
    let paint = DiagramStyle::neutral(true);
    for dir in ["TD", "BT", "LR", "RL"] {
        let src = format!("flowchart {dir}\n  A[Start] --> B[Left]\n  A --> C[Right]\n  B --> D[End]\n  C -- label --> D\n  A --> D");
        let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(&src) else { panic!() };
        let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
        let mut lines = 0;
        for op in &c.ops {
            if let Op::Stroke { points, closed: false, color, .. } = op
                && *color == paint.line
            {
                lines += 1;
                assert!(sharpest_turn(points) < 12.0, "{dir}: edge turns {}° at once", sharpest_turn(points));
            }
        }
        assert!(lines >= 5, "{dir}: {lines} strokes");
        let tips: Vec<[f32; 2]> = c.ops.iter().filter_map(|op| match op {
            Op::Fill(p, col) if *col == paint.line && p.len() == 3 => Some(p[0]),
            _ => None,
        }).collect();
        assert_eq!(tips.len(), 5, "{dir}: one arrowhead per edge");
        for t in tips {
            let touching = c.regions.iter().any(|r| (0..r.len()).any(|k| seg_dist(t, r[k], r[(k + 1) % r.len()]) < 1.0));
            assert!(touching, "{dir}: arrow tip {t:?} doesn't touch a node");
        }
    }
}

#[test]
fn lr_single_incoming_arrows_center_vertically_on_target_nodes() {
    let paint = DiagramStyle::neutral(true);
    let src = "flowchart LR\n  subgraph S1[\"Backend\"]\n    D[diff] --> I[core]\n    I --> O[ops]\n    O --> M[tools]\n  end\n  subgraph S2[\"Admin\"]\n    E[drawer]\n    R[models]\n  end\n  I --> E\n  I --> R";
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
    let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
    let tips: Vec<[f32; 2]> = c.ops.iter().filter_map(|op| match op {
        Op::Fill(p, col) if *col == paint.line && p.len() == 3 => Some(p[0]),
        _ => None,
    }).collect();
    assert_eq!(tips.len(), 5, "one arrowhead per edge");
    // Every target node receives a single arrow, so every arrowhead tip should land at the
    // vertical centre of the node it touches instead of its top or bottom corner.
    for tip in tips {
        let region = c.regions.iter().find(|r| (0..r.len()).any(|k| seg_dist(tip, r[k], r[(k + 1) % r.len()]) < 1.0)).expect("tip touches a node");
        let min_y = region.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
        let max_y = region.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
        let mid_y = (min_y + max_y) / 2.0;
        assert!((tip[1] - mid_y).abs() < 0.5, "arrow tip {tip:?} off vertical centre {mid_y} of [{min_y}..{max_y}]");
    }
}

#[test]
fn multi_bend_curve_flows_through_monotonic_bends_without_flat_shelves() {
    // Monotonic descent p0 -> p1 -> p2, then monotonic ascent p2 -> p3 -> p4: interior pass-through
    // bends (p1, p3) keep non-zero Hermite slope instead of flattening into horizontal shelves.
    let anchors = [[0.0, 0.0], [20.0, 40.0], [50.0, 100.0], [25.0, 160.0], [0.0, 200.0]];
    let slopes = anchor_slopes(&anchors);
    assert_eq!(slopes[0], 0.0, "leaves square along rank axis");
    assert_eq!(slopes[4], 0.0, "arrives square along rank axis");
    assert_eq!(slopes[2], 0.0, "local extremum flattens cleanly");
    assert!(slopes[1] > 0.3, "descending bend keeps forward slope: {}", slopes[1]);
    assert!(slopes[3] < -0.3, "ascending bend keeps return slope: {}", slopes[3]);
    let pts = curve(&anchors);
    assert!(sharpest_turn(&pts) < 12.0, "smooth without kinks: {}", sharpest_turn(&pts));
}

#[test]
fn bypass_edges_glide_along_one_level_lane_without_wobble() {
    let paint = DiagramStyle { max_width: 1600.0, ..DiagramStyle::neutral(true) };
    for (dir, across) in [("LR", true), ("RL", true), ("TD", false), ("BT", false)] {
        let src = format!("flowchart {dir}\n  A[Start] --> B[Left]\n  A --> C[Right]\n  B --> D[End]\n  C -- label --> D\n  A --> D");
        let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(&src) else { panic!() };
        let c = crate::graph::flowchart::draw_canvas(&f, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
        // Edge 4 (`A --> D`) bypasses `Right` via one level lane: its cross-axis coordinate
        // moves monotonically out to the bypass lane, holds level, and moves monotonically back.
        let bypass = &c.traces[4].line;
        assert!(sharpest_turn(bypass) < 10.0, "{dir}: bypass turns {}° at once", sharpest_turn(bypass));
        let cross = usize::from(across);
        let max_c = bypass.iter().map(|p| p[cross]).fold(f32::MIN, f32::max);
        let flat_span = bypass
            .windows(2)
            .filter(|w| (w[0][cross] - max_c).abs() < 0.1 && (w[1][cross] - max_c).abs() < 0.1)
            .map(|w| crate::canvas::dist(w[0], w[1]))
            .sum::<f32>();
        assert!(flat_span > if across { 20.0 } else { 4.0 }, "{dir}: bypass holds a clean level lane ({flat_span} pt)");
        // Unimodal detour: descends smoothly to `max_c`, holds level, then ascends smoothly back
        // without any intermediate dip or reversal.
        let mut peaked = false;
        for w in bypass.windows(2) {
            let dc = w[1][cross] - w[0][cross];
            if dc < -1e-3 {
                peaked = true;
            } else if dc > 1e-3 {
                assert!(!peaked, "{dir}: bypass wobbles after reaching lane: {w:?}");
            }
        }

        // Subgraph bypasses (`start --> finish` and `aside --> finish`) also enter/exit their
        // lanes smoothly instead of kinking at adjacent half-ranks.
        let sub = format!("flowchart {dir}\n  A[start] --> B[finish]\n  subgraph S[In between]\n    M1[one] --> M2[two] --> M3[three]\n  end\n  A --> M1\n  M3 --> B\n  A --> C[aside] --> B");
        let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(sf), .. }) = crate::parse(&sub) else { panic!() };
        let sc = crate::graph::flowchart::draw_canvas(&sf, &paint, Some((crate::Hover::Edges, paint.text))).expect("draws");
        for t in &sc.traces {
            assert!(sharpest_turn(&t.line) < 9.0, "{dir}: subgraph edge {:?} turns {}°", t.ends, sharpest_turn(&t.line));
        }
    }
}

fn segments_cross(a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]) -> Option<[f32; 2]> {
    let r = [b[0] - a[0], b[1] - a[1]];
    let s = [d[0] - c[0], d[1] - c[1]];
    let denom = r[0] * s[1] - r[1] * s[0];
    if denom.abs() < 1e-6 {
        return None;
    }
    let qp = [c[0] - a[0], c[1] - a[1]];
    let t = (qp[0] * s[1] - qp[1] * s[0]) / denom;
    let u = (qp[0] * r[1] - qp[1] * r[0]) / denom;
    let eps = 1e-4;
    (t > eps && t < 1.0 - eps && u > eps && u < 1.0 - eps).then_some([a[0] + t * r[0], a[1] + t * r[1]])
}

fn polyline_crossings(p: &[[f32; 2]], q: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut hits = Vec::new();
    for a in p.windows(2) {
        for b in q.windows(2) {
            if let Some(pt) = segments_cross(a[0], a[1], b[0], b[1]) {
                hits.push(pt);
            }
        }
    }
    hits
}

fn svg_open_stroke_polylines(svg: &str) -> Vec<Vec<[f32; 2]>> {
    let mut out = Vec::new();
    for line in svg.lines() {
        if !line.contains("<path ") || !line.contains(r#"fill="none""#) || !line.contains(r#"stroke-width="1.5""#) {
            continue;
        }
        let Some(start) = line.find(r#"d=""#).map(|i| i + 3) else { continue };
        let Some(end) = line[start..].find('"').map(|i| start + i) else { continue };
        let d = &line[start..end];
        if d.contains('Z') || d.contains('z') {
            continue;
        }
        let mut pts = Vec::new();
        let bytes = d.as_bytes();
        let (mut i, mut cur) = (0usize, [0.0f32; 2]);
        let next_num = |i: &mut usize| -> Option<f32> {
            while *i < bytes.len() && matches!(bytes[*i], b' ' | b',') {
                *i += 1;
            }
            let start = *i;
            while *i < bytes.len() && !matches!(bytes[*i], b' ' | b',' | b'M' | b'L' | b'H' | b'V') {
                *i += 1;
            }
            d.get(start..*i)?.parse::<f32>().ok()
        };
        while i < bytes.len() {
            let cmd = bytes[i];
            i += 1;
            match cmd {
                b'M' | b'L' => {
                    if let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) {
                        cur = [x, y];
                        pts.push(cur);
                    }
                }
                b'H' => {
                    if let Some(x) = next_num(&mut i) {
                        cur[0] = x;
                        pts.push(cur);
                    }
                }
                b'V' => {
                    if let Some(y) = next_num(&mut i) {
                        cur[1] = y;
                        pts.push(cur);
                    }
                }
                _ => {}
            }
        }
        if pts.len() >= 2 {
            out.push(pts);
        }
    }
    out
}

#[cfg(feature = "ui")]
#[test]
fn flowchart_retry_edge_stays_separate_from_incoming_edge_issue_4324() {
    let src = "flowchart LR\n    A[Request] --> B{Status?}\n    B -->|2xx| C([Done])\n    B -->|503| D[Wait backoff]\n    D --> A\n";

    // Exact Runtime + try_render_drawing + to_svg repro from #4324 at scale 1 with 12 pt / 16 pt lh.
    struct State {
        src: &'static str,
        svg: std::cell::RefCell<String>,
    }
    fn view(s: &State, _: &mut rune::Cx<State>) -> rune::El {
        let mut style = DiagramStyle::neutral(false);
        style.font = rune::TextStyle::new(12.0, 400.0).lh(16.0);
        let diagram = crate::try_render_drawing(s.src, &style, crate::Hover::Edges, style.text).expect("renders");
        *s.svg.borrow_mut() = diagram.to_svg();
        rune::el()
    }
    let mut rt = rune::Runtime::new(
        State { src, svg: std::cell::RefCell::new(String::new()) },
        view,
        (800.0, 600.0),
        rune::Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let svg = rt.state.svg.borrow().clone();
    let svg_strokes = svg_open_stroke_polylines(&svg);
    assert!(svg_strokes.len() >= 4, "expected open edge strokes in SVG, got {}", svg_strokes.len());
    for i in 0..svg_strokes.len() {
        for j in (i + 1)..svg_strokes.len() {
            let hits = polyline_crossings(&svg_strokes[i], &svg_strokes[j]);
            assert!(hits.is_empty(), "SVG edge strokes {i} and {j} cross at {hits:?}");
        }
    }

    // Check traces across font sizes (including 10..=16 pt) and reversed edge declaration order.
    let rev = "flowchart LR\n    A[Request] --> B{Status?}\n    D[Wait backoff] --> A\n    B -->|2xx| C([Done])\n    B -->|503| D\n";
    for (label, diagram_src, incoming_idx, retry_idx) in [("reported", src, 2, 3), ("reversed", rev, 3, 1)] {
        for pt in [10.0f32, 11.0, 12.0, 13.0, 14.0, 16.0] {
            let mut style = DiagramStyle::neutral(false);
            style.font = rune::TextStyle::new(pt, 400.0).lh(pt + 4.0);
            let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(diagram_src) else { panic!() };
            let c = crate::graph::flowchart::draw_canvas(&f, &style, Some((crate::Hover::Edges, style.text))).expect("draws");
            for i in 0..c.traces.len() {
                for j in (i + 1)..c.traces.len() {
                    let hits = polyline_crossings(&c.traces[i].line, &c.traces[j].line);
                    assert!(hits.is_empty(), "{label} {pt}pt: edges {i} and {j} cross at {hits:?}");
                }
            }
            let incoming_end_y = c.traces[incoming_idx].line.last().unwrap()[1];
            let retry_start_y = c.traces[retry_idx].line.first().unwrap()[1];
            assert!(
                retry_start_y - incoming_end_y >= PORT_GAP - 0.5,
                "{label} {pt}pt: 503 ({incoming_end_y}) should enter above retry ({retry_start_y}) by ~PORT_GAP"
            );
            let req_out_y = c.traces[0].line.first().unwrap()[1];
            let retry_end_y = c.traces[retry_idx].line.last().unwrap()[1];
            assert!(
                retry_end_y - req_out_y >= PORT_GAP - 0.5,
                "{label} {pt}pt: A-->B ({req_out_y}) should leave above retry ({retry_end_y}) by ~PORT_GAP"
            );
        }
    }

    // All four flowchart orientations remain crossing-free at 12 pt / 16 pt lh.
    let mut s12 = DiagramStyle::neutral(false);
    s12.font = rune::TextStyle::new(12.0, 400.0).lh(16.0);
    for dir in ["LR", "RL", "TD", "BT"] {
        let oriented = src.replace("LR", dir);
        let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(&oriented) else { panic!() };
        let c = crate::graph::flowchart::draw_canvas(&f, &s12, Some((crate::Hover::Edges, s12.text))).expect("draws");
        for i in 0..c.traces.len() {
            for j in (i + 1)..c.traces.len() {
                let hits = polyline_crossings(&c.traces[i].line, &c.traces[j].line);
                assert!(hits.is_empty(), "{dir} 12pt: edges {i} and {j} cross at {hits:?}");
            }
        }
    }
}

#[test]
fn multi_branch_and_bypass_reordered_retry_edges_do_not_cross_at_shared_node() {
    let cases = [
        (
            "3branch",
            "flowchart LR\n  A[Request] --> B{Status?}\n  B -->|200| C1[OK]\n  B -->|400| C2[Bad]\n  B -->|503| D[Wait backoff]\n  D --> A\n",
            3usize,
            4usize,
            &[10.0f32, 12.0, 13.0, 16.0][..],
        ),
        (
            "5branch",
            "flowchart LR\n  A[Request] --> B{Status?}\n  B -->|200| C1[OK]\n  B -->|201| C2[Created]\n  B -->|204| C3[No Content]\n  B -->|400| C4[Bad Request]\n  B -->|503| D[Wait backoff]\n  D --> A\n",
            5usize,
            6usize,
            &[10.0f32, 12.0, 13.0, 16.0][..],
        ),
        (
            "twin_plus_retry_bypass",
            "flowchart LR\n  Idle --> Running\n  Running -->|ok| Done\n  Running -->|timeout| Backoff\n  Running -->|503| Backoff\n  Backoff --> Idle\n",
            3usize,
            4usize,
            &[12.0f32, 13.0, 15.0][..],
        ),
    ];
    for (name, src, incoming, retry, sizes) in cases {
        for &pt in sizes {
            let mut style = DiagramStyle::neutral(false);
            style.font = rune::TextStyle::new(pt, 400.0).lh(pt + 4.0);
            let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
            let c = crate::graph::flowchart::draw_canvas(&f, &style, Some((crate::Hover::Edges, style.text))).expect("draws");
            let hits = polyline_crossings(&c.traces[incoming].line, &c.traces[retry].line);
            assert!(hits.is_empty(), "{name} {pt}pt: incoming {incoming} crosses retry {retry} at {hits:?}");
        }
    }
}

#[test]
fn fan_departure_and_spread_order_by_slope_and_skip_collinear_bends() {
    // Straight lead-in bends are skipped so departure reflects the actual turning anchor.
    assert_eq!(departure(&[[90.0, 334.0], [90.0, 305.0], [90.0, 273.0], [48.0, 216.0]], true), [48.0, 118.0]);
    assert_eq!(departure(&[[48.0, 216.0], [90.0, 273.0], [90.0, 305.0], [90.0, 334.0]], false), [48.0, 118.0]);
    // Purely collinear edge uses its farthest anchor instead of an arbitrary label splice.
    assert_eq!(departure(&[[90.0, 300.0], [90.0, 280.0], [90.0, 100.0]], true), [90.0, 200.0]);

    // Short edge to x=75.5 (dy=29, slope=-0.50) sorts before long edge to x=74.1 (dy=260, slope=-0.06).
    let group = [
        (3, -1, 90.0, [75.5, 29.0], 2, 1),
        (3, -1, 90.0, [74.1, 260.0], 3, 0),
    ];
    let slots = spread(&group, 90.0, 20.0);
    assert!(slots[0] < slots[1], "short steeper edge must get upper/left slot: {slots:?}");

    // Close parallel natural ports (TD-style) preserve left-to-right order regardless of edge index.
    let parallel = [
        (0, 1, 96.0, [96.0, 100.0], 9, 0),
        (0, 1, 104.0, [104.0, 100.0], 1, 0),
    ];
    let p_slots = spread(&parallel, 100.0, 40.0);
    assert!(p_slots[0] < p_slots[1], "parallel left port must stay left of right port: {p_slots:?}");
}

#[test]
fn grid_matches_bruteforce_across_flat_indexed_and_edge_cases() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u32 = || -> u32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32
    };
    let mut next_f32 = |lo: f32, hi: f32| lo + (hi - lo) * (next_u32() as f32 / u32::MAX as f32);

    for n in [0usize, 1, 16, 17, 32, 33, 80, 128] {
        let boxes: Vec<[f32; 4]> = (0..n)
            .map(|i| {
                let x = next_f32(-400.0, 2_800.0);
                let y = next_f32(-200.0, 1_600.0);
                let (w, h) = if i % 19 == 0 {
                    (0.0, 0.0)
                } else if i % 17 == 0 {
                    (320.0, 240.0)
                } else {
                    (next_f32(1.0, 140.0), next_f32(1.0, 90.0))
                };
                [x, y, x + w, y + h]
            })
            .collect();
        let grid = Grid::new(&boxes);
        let strict = Grid::try_new_indexed(boxes.len(), |idx| boxes[idx]).expect("valid boxes");
        let mut queries = vec![
            [-9_000.0, -9_000.0, -8_000.0, -8_000.0],
            [50.0, 50.0, 10.0, 10.0],
            [-1_000.0, -1_000.0, 4_000.0, 4_000.0],
        ];
        if let Some(&b) = boxes.first() {
            queries.push([b[0], b[1], b[0], b[1]]);
            queries.push([b[2], b[3], b[2], b[3]]);
        }
        for _ in 0..48 {
            let x = next_f32(-600.0, 3_000.0);
            let y = next_f32(-400.0, 1_800.0);
            queries.push([x, y, x + next_f32(0.0, 600.0), y + next_f32(0.0, 400.0)]);
        }
        for q in queries {
            let expected: Vec<usize> = boxes.iter().enumerate().filter(|&(_, &b)| overlaps(b, q)).map(|(i, _)| i).collect();
            for (tag, g) in [("lenient", &grid), ("strict", &strict)] {
                let mut seen = Vec::new();
                let mut callbacks = 0usize;
                g.query(q, |idx| {
                    callbacks += 1;
                    if overlaps(boxes[idx], q) {
                        seen.push(idx);
                    }
                });
                seen.sort_unstable();
                seen.dedup();
                assert_eq!(seen, expected, "{tag} n={n} q={q:?}");
                assert_eq!(g.query_span(q).entries, callbacks, "{tag} span n={n} q={q:?}");
                assert_eq!(g.query_any(q, |idx| overlaps(boxes[idx], q)), !expected.is_empty(), "{tag} any n={n}");
            }
        }
    }

    assert!(Grid::try_new_indexed(1, |_| [f32::NAN, 0.0, 1.0, 1.0]).is_none());
    assert!(Grid::try_new_indexed(1, |_| [f32::NEG_INFINITY, 0.0, 1.0, 1.0]).is_none());
    assert!(Grid::try_new_indexed(1, |_| [10.0, 0.0, 5.0, 1.0]).is_none());
    assert!(Grid::try_new_indexed(20, |i| if i % 2 == 0 { [-3.0e38, 0.0, -3.0e38, 1.0] } else { [3.0e38, 0.0, 3.0e38, 1.0] }).is_none());
    assert!(Grid::try_new_indexed(40, |_| [0.0, 0.0, 10_000.0, 10_000.0]).is_none());

    for n in [6usize, 24] {
        let mixed: Vec<[f32; 4]> = (0..n)
            .map(|i| match i {
                1 => [f32::NAN, 0.0, 10.0, 10.0],
                3 => [0.0, f32::INFINITY, 10.0, f32::INFINITY],
                _ => [i as f32 * 20.0, 0.0, i as f32 * 20.0 + 10.0, 10.0],
            })
            .collect();
        let g = Grid::new(&mixed);
        let q = [0.0, 0.0, 1_000.0, 20.0];
        let mut got = Vec::new();
        g.query(q, |idx| got.push(idx));
        got.sort_unstable();
        got.dedup();
        let want: Vec<usize> = (0..n).filter(|&i| i != 1 && i != 3).collect();
        assert_eq!(got, want, "mixed non-finite n={n}");
    }

    let mut wide_boxes = vec![[-3.0e38_f32, 0.0, -3.0e38, 1.0]; 10];
    wide_boxes.resize(20, [3.0e38, 0.0, 3.0e38, 1.0]);
    let wide = Grid::new(&wide_boxes);
    let mut wide_hits = Vec::new();
    wide.query([-3.0e38, 0.0, 3.0e38, 1.0], |idx| wide_hits.push(idx));
    wide_hits.sort_unstable();
    wide_hits.dedup();
    assert_eq!(wide_hits, (0..20).collect::<Vec<_>>());
}

#[test]
fn clear_segment_streaming_and_connector_spatial_cuts_match_bruteforce() {
    use crate::canvas::{Canvas, measure_balanced};
    use crate::layout::connector::{self, label_box, outside};
    use crate::layout::draw::{Edge, Head, Line};
    use crate::layout::layered::{LoopSlot, label_center};

    // Dense 96-node, 48-label, 40-cluster layout forcing per-sample streaming across all 3 grids.
    let mut centers = Vec::with_capacity(96);
    for row in 0..3 {
        for col in 0..32 {
            centers.push([col as f32 * 100.0, row as f32 * 180.0]);
        }
    }
    let paths: Vec<Vec<[f32; 2]>> = (0..48)
        .map(|k| vec![[k as f32 * 60.0, 0.0], [50.0 + k as f32 * 60.0, if k % 2 == 0 { 90.0 } else { 270.0 }], [k as f32 * 60.0, 360.0]])
        .collect();
    let label_pos: Vec<Option<[f32; 2]>> = paths.iter().map(|p| Some(p[1])).collect();
    let label_sizes: Vec<Option<[f32; 2]>> = vec![Some([36.0, 16.0]); 48];
    let clusters: Vec<[f32; 4]> = (0..40).map(|k| [30.0 + k as f32 * 75.0, 140.0, 58.0 + k as f32 * 75.0, 162.0]).collect();
    let placed = Placed { centers, paths, labels: label_pos, loops: Vec::new(), clusters };
    let ends: Vec<(usize, usize)> = (0..48).map(|k| (k % 32, 64 + (k % 32))).collect();
    let ctx = Ctx::new(&placed, &[[40.0, 24.0]; 96], vec![NodeShape::Rect; 96], label_sizes, false, ends, 0.0);

    let wide_q = [0.0, 0.0, 3_100.0, 360.0];
    assert!(ctx.node_grid.query_span(wide_q).cells > 4 && ctx.node_grid.query_span(wide_q).entries > STREAM_THRESHOLD);
    assert!(ctx.label_grid.query_span(wide_q).cells > 4 && ctx.label_grid.query_span(wide_q).entries > STREAM_THRESHOLD);
    assert!(ctx.cluster_grid.query_span(wide_q).cells > 4 && ctx.cluster_grid.query_span(wide_q).entries > STREAM_THRESHOLD);

    let brute_clear = |ctx: &Ctx, edge: usize, a: [f32; 2], b: [f32; 2], m0: f32, m1: f32, skip: (usize, usize)| {
        let q = [a[0].min(b[0]) - 1e-3, a[1].min(b[1]) - 1e-3, a[0].max(b[0]) + 1e-3, a[1].max(b[1]) + 1e-3];
        let (from, to) = ctx.ends[edge];
        samples_ok(a, b, m0, m1, |p| {
            let n_ok = (0..ctx.node_boxes.len()).all(|v| {
                v == skip.0 || v == skip.1 || !overlaps(ctx.node_boxes[v], q) || ctx.clear_of(v, p, NODE_GAP)
            });
            let l_ok = ctx.label_rects.iter().all(|&(j, r)| {
                j == edge || !overlaps(r, q) || p[0] < r[0] || p[0] > r[2] || p[1] < r[1] || p[1] > r[3]
            });
            let c_ok = ctx.cluster_rects.iter().all(|&(c, r)| {
                !overlaps(r, q) || ctx.in_home(from, c) || ctx.in_home(to, c) || p[0] < r[0] || p[0] > r[2] || p[1] < r[1] || p[1] > r[3]
            });
            n_ok && l_ok && c_ok
        })
    };
    let probes = [
        (0, [0.0, 0.0], [100.0, 0.0], 0.0, 0.0, (0, 1)),
        (0, [-500.0, -500.0], [-400.0, -400.0], 0.0, 0.0, (0, 1)),
        (0, [0.0, 0.0], [3_100.0, 360.0], 0.0, 0.0, (0, 95)),
        (3, [0.0, 0.0], [3_100.0, 360.0], 1.5, -0.8, (0, 95)),
        (1, [0.0, 50.0], [3_100.0, 52.0], 0.0, 0.0, (0, 95)),
        (1, [0.0, 90.0], [3_100.0, 90.0], 0.0, 0.0, (0, 95)),
        (1, [0.0, 150.0], [3_100.0, 150.0], 0.0, 0.0, (0, 95)),
        (1, [0.0, 220.0], [3_100.0, 222.0], 0.0, 0.0, (0, 95)),
        (2, [0.0, 17.0], [3_100.0, 17.0], 0.0, 0.0, (0, 95)),
        (2, [0.0, 17.5], [3_100.0, 17.5], 0.0, 0.0, (0, 95)),
    ];
    for &(edge, a, b, m0, m1, skip) in &probes {
        assert_eq!(ctx.clear_segment(edge, a, b, m0, m1, skip), brute_clear(&ctx, edge, a, b, m0, m1, skip), "probe {a:?}->{b:?}");
    }

    // Small 4-node layout exercising the zero-alloc flat grid path.
    let small = Placed {
        centers: vec![[0.0, 0.0], [120.0, 0.0], [0.0, 120.0], [120.0, 120.0]],
        paths: vec![vec![[0.0, 0.0], [120.0, 120.0]]],
        labels: vec![None],
        loops: Vec::new(),
        clusters: Vec::new(),
    };
    let sctx = Ctx::new(&small, &[[40.0, 24.0]; 4], vec![NodeShape::Rect; 4], vec![None], false, vec![(0, 3)], 0.0);
    for &(a, b) in &[([0.0, 0.0], [120.0, 120.0]), ([0.0, 60.0], [120.0, 60.0]), ([0.0, 0.0], [120.0, 0.0])] {
        assert_eq!(sctx.clear_segment(0, a, b, 0.0, 0.0, (0, 3)), brute_clear(&sctx, 0, a, b, 0.0, 0.0, (0, 3)));
    }

    // `connector::edges` spatial cuts vs brute-force sequential `outside` across 0, small, and >64 edges.
    let paint = DiagramStyle::neutral(false);
    let font = paint.font;
    let measured = measure_balanced("L", font);
    let lbox = label_box(&measured);
    let make_edge = |from: usize, to: usize, width: f32| Edge {
        from,
        to,
        label: Some("L".to_owned()),
        line: Line::Solid,
        start: Head::None,
        end: Head::None,
        minlen: 1,
        style: crate::EdgeStyle { stroke: None, width: Some(width) },
        on_cluster: [None, None],
    };
    let base_titles = [
        [40.0, 120.0, 180.0, 150.0],
        [40.0, 120.0, 180.0, 150.0],
        [120.0, 140.0, 420.0, 175.0],
        [500.0, 200.0, 760.0, 230.0],
    ];
    let inf_titles = [[f32::NEG_INFINITY, 120.0, 200.0, 150.0], [500.0, 200.0, 760.0, 230.0]];
    for (count, titles) in [
        (0usize, &[][..]),
        (1, &base_titles[..1]),
        (16, &base_titles[..]),
        (32, &base_titles[..]),
        (33, &base_titles[..]),
        (72, &base_titles[..]),
        (72, &inf_titles[..]),
    ] {
        let mut centers = Vec::with_capacity(count * 2);
        let mut paths = Vec::with_capacity(count + 1);
        let mut labels = Vec::with_capacity(count + 1);
        let mut ends = Vec::with_capacity(count + 1);
        let mut edge_list = Vec::with_capacity(count + 1);
        let mut edge_labels = Vec::with_capacity(count + 1);
        let mut loops = vec![None; count];
        for i in 0..count {
            let x0 = i as f32 * 40.0;
            let x1 = ((i + 11) % count) as f32 * 40.0;
            let xm = ((count - 1 - i) as f32) * 40.0;
            centers.push([x0, 0.0]);
            centers.push([x1, 300.0]);
            paths.push(vec![[x0, 0.0], [xm, 150.0], [x1, 300.0]]);
            labels.push(Some([xm, 150.0]));
            ends.push((i * 2, i * 2 + 1));
            edge_list.push(make_edge(i * 2, i * 2 + 1, 1.5));
            edge_labels.push(Some(measured.clone()));
        }
        if count > 0 {
            paths.push(vec![centers[0]]);
            let slot = LoopSlot { side: LoopSide::Right, offset: 0.0, rail: 10.0 };
            labels.push(Some(label_center(centers[0], [20.0, 10.0], slot, lbox)));
            loops.push(Some(slot));
            ends.push((0, 0));
            edge_list.push(make_edge(0, 0, 3.0));
            edge_labels.push(Some(measured.clone()));
        }
        let placed = Placed { centers, paths, labels, loops, clusters: Vec::new() };
        let sizes = vec![[20.0, 10.0]; count * 2];
        let ctx_labels: Vec<Option<[f32; 2]>> = vec![Some(lbox); edge_list.len()];
        let ctx = Ctx::new(&placed, &sizes, vec![NodeShape::Rect; count * 2], ctx_labels, false, ends, 0.0);
        let mut canvas = Canvas::default();
        connector::edges(&mut canvas, &ctx, &edge_list, &edge_labels, &[], titles, false, font, &paint);
        let got: Vec<Vec<[f32; 2]>> = canvas
            .ops
            .into_iter()
            .filter_map(|op| match op {
                Op::Stroke { points, closed: false, width, .. } if (width - 1.5).abs() < 0.1 => Some(points),
                _ => None,
            })
            .collect();
        let all_gaps: Vec<(usize, [f32; 4])> = (0..edge_list.len())
            .filter_map(|j| {
                let at = if j < count { ctx.route(j, false, [0.0, 0.0]).label? } else { placed.labels[j]? };
                Some((j, [at[0] - lbox[0] / 2.0, at[1] - lbox[1] / 2.0, at[0] + lbox[0] / 2.0, at[1] + lbox[1] / 2.0]))
            })
            .collect();
        let mut want = Vec::new();
        for i in 0..count {
            let r = ctx.route(i, false, [0.0, 0.0]);
            let mut runs = match r.label {
                Some(at) => outside(&r.curve, [at[0] - lbox[0] / 2.0, at[1] - lbox[1] / 2.0, at[0] + lbox[0] / 2.0, at[1] + lbox[1] / 2.0]),
                None => vec![r.curve],
            };
            for &rect in titles.iter().chain(all_gaps.iter().filter(|&&(j, _)| j != i).map(|(_, g)| g)) {
                runs = runs.into_iter().flat_map(|run| outside(&run, rect)).collect();
            }
            want.extend(runs);
        }
        assert_eq!(got, want, "connector cuts mismatch count={count} titles={}", titles.len());
    }

    // End-to-end 72-edge labelled flowchart crossing past the spatial cut threshold.
    let mut src = String::from("flowchart TD\n");
    for i in 0..72 {
        src.push_str(&format!("  A{} -->|e{}| B{}\n", i % 18, i, (i * 5 + i / 18) % 18));
    }
    let rendered = scene(&src, &paint, None).expect("72-edge flowchart renders");
    assert_eq!(rendered.pieces.iter().filter(|p| p.kind == Some(crate::canvas::parts::Kind::Edge)).count(), 72);
}

#[test]
fn clear_segment_preflight_matches_bruteforce_on_empty_corridors() {
    use crate::layout::draw::NodeShape;

    let mut centers = Vec::with_capacity(96);
    for row in 0..3 {
        for col in 0..32 {
            centers.push([col as f32 * 100.0, row as f32 * 180.0]);
        }
    }
    let paths: Vec<Vec<[f32; 2]>> = (0..48)
        .map(|k| vec![[k as f32 * 80.0, if k < 40 { 0.0 } else { 200.0 }], [k as f32 * 80.0, 360.0]])
        .collect();
    let label_pos: Vec<Option<[f32; 2]>> = (0..48).map(|k| Some([k as f32 * 80.0, if k < 40 { 0.0 } else { 200.0 }])).collect();
    let label_sizes: Vec<Option<[f32; 2]>> = vec![Some([36.0, 16.0]); 48];
    let clusters: Vec<[f32; 4]> = (0..48)
        .map(|k| {
            let y = if k < 40 { 0.0 } else { 200.0 };
            [k as f32 * 80.0, y, k as f32 * 80.0 + 30.0, y + 10.0]
        })
        .collect();
    let placed = Placed { centers, paths, labels: label_pos, loops: Vec::new(), clusters };
    let ends: Vec<(usize, usize)> = (0..48).map(|k| (k % 32, 64 + (k % 32))).collect();
    let ctx = Ctx::new(&placed, &[[40.0, 24.0]; 96], vec![NodeShape::Rect; 96], label_sizes, false, ends, 0.0);

    let q = [-1e-3, 50.0 - 1e-3, 3_120.0 + 1e-3, 52.0 + 1e-3];
    assert!(ctx.node_grid.query_span(q).cells > 4 && ctx.node_grid.query_span(q).entries > STREAM_THRESHOLD);
    assert!(ctx.label_grid.query_span(q).cells > 4 && ctx.label_grid.query_span(q).entries > STREAM_THRESHOLD);
    assert!(ctx.cluster_grid.query_span(q).cells > 4 && ctx.cluster_grid.query_span(q).entries > STREAM_THRESHOLD);
    assert!(!ctx.node_boxes.iter().any(|&b| overlaps(b, q)));
    assert!(!ctx.label_rects.iter().any(|&(_, r)| overlaps(r, q)));
    assert!(!ctx.cluster_rects.iter().any(|&(_, r)| overlaps(r, q)));
    assert!(ctx.clear_segment(0, [0.0, 50.0], [3_120.0, 52.0], 0.0, 0.0, (0, 95)));
    assert!(!ctx.clear_segment(0, [0.0, 5.0], [3_120.0, 5.0], 0.0, 0.0, (0, 95)));
}
