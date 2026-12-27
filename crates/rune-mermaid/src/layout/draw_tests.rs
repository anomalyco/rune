use crate::DiagramStyle;
use crate::canvas::{Canvas, Label, Op, measure_balanced};

/// A subgraph with a long title, a link to the subgraph itself and two labelled exits.
const CHAT: &str = "flowchart LR\n  subgraph Thing[\"The chat (task): has a history\"]\n    H1[your point] --> H2[result 1] --> H3[your reply] --> H4[result 2]\n  end\n  H4 -->|\"newest turn is a question\"| N[Needs you]\n  H4 -->|\"newest turn is a result you haven't read\"| R[Ready]\n  Note[(Note: lasts, has versions)] -.linked.- Thing";

fn paint_at(dark: bool, max_width: f32) -> DiagramStyle {
    DiagramStyle { max_width, ..DiagramStyle::neutral(dark) }
}

fn canvas(src: &str, paint: &DiagramStyle) -> Canvas {
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!("parses: {src}") };
    crate::graph::flowchart::draw_canvas(&f, paint, Some((crate::Hover::Edges, paint.text))).expect("draws")
}

fn label<'a>(c: &'a Canvas, text: &str) -> &'a Label {
    c.labels.iter().find(|l| l.text == text).unwrap_or_else(|| panic!("no label {text:?}"))
}

fn rect(l: &Label) -> [f32; 4] {
    [l.at[0], l.at[1], l.at[0] + l.size[0], l.at[1] + l.size[1]]
}

/// The first cluster's box: clusters draw first.
fn cluster(c: &Canvas) -> [f32; 4] {
    let Some(Op::Fill(pts, _)) = c.ops.first() else { panic!("a cluster first") };
    pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])
}

/// Every open stroke: edges, never outlines.
fn lines(c: &Canvas) -> impl Iterator<Item = &Vec<[f32; 2]>> {
    c.ops.iter().filter_map(|op| match op {
        Op::Stroke { points, closed: false, .. } => Some(points),
        _ => None,
    })
}

fn hits(w: &[[f32; 2]], r: [f32; 4]) -> bool {
    (0..=16).any(|k| {
        let p = crate::canvas::lerp(w[0], w[1], k as f32 / 16.0);
        p[0] > r[0] && p[0] < r[2] && p[1] > r[1] && p[1] < r[3]
    })
}

#[test]
fn no_edge_crosses_a_subgraph_title() {
    for dark in [false, true] {
        for width in [680.0, 420.0, 2000.0] {
            let paint = paint_at(dark, width);
            let c = canvas(CHAT, &paint);
            let title = rect(label(&c, "The chat (task): has a history"));
            for l in lines(&c) {
                assert!(!l.windows(2).any(|w| hits(w, title)), "an edge crosses the title {title:?} at width {width}: {l:?}");
            }
        }
    }
}

/// Each subgraph's title has the top of its box to itself: one line, at the top left (or past
/// the edges that enter there), and no node or edge inside its band.
#[test]
fn subgraph_titles_keep_a_band_of_their_own() {
    let plan = include_str!("../../fixtures/plan.mmd");
    let titles = ["Prep, done", "Stage 2: first pass on the new parser (the pilot)", "AST track: the new parser reads the old tool's syntax trees", "Stage 3: formatter on the new parser", "Key"];
    for dir in ["LR", "TD"] {
        let src = plan.replacen("flowchart LR", &format!("flowchart {dir}"), 1);
        for width in [680.0, 4000.0] {
            let c = canvas(&src, &paint_at(true, width));
            let boxes: Vec<[f32; 4]> = c.ops.iter().filter_map(|op| match op {
                Op::Fill(pts, _) if pts.len() > 8 => Some(pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])),
                _ => None,
            }).collect();
            for t in titles {
                let l = label(&c, t);
                let r = rect(l);
                let what = format!("{t:?} {dir} at width {width}: {r:?}");
                assert!(!l.wrap, "one line: {what}");
                let b = boxes.iter().filter(|b| b[0] <= r[0] && b[2] >= r[2] && b[1] <= r[1] && b[3] >= r[3]).min_by(|a, b| (a[2] - a[0]).total_cmp(&(b[2] - b[0]))).unwrap_or_else(|| panic!("in a box: {what}"));
                assert!(r[0] >= b[0] + 11.5 && r[1] <= b[1] + 8.0, "at the top left of {b:?}: {what}");
                let band = [b[0], b[1], b[2], r[3]];
                for n in c.labels.iter().filter(|n| !titles.contains(&n.text.as_str())) {
                    let o = rect(n);
                    assert!(o[0] >= band[2] || o[2] <= band[0] || o[1] >= band[3] || o[3] <= band[1], "{:?} is in the band of {what}", n.text);
                }
                for l in lines(&c) {
                    assert!(!l.windows(2).any(|w| hits(w, r)), "an edge crosses {what}: {l:?}");
                }
            }
        }
    }
}

/// Edges that share a node meet it side by side, in the order they come from, never on one point.
#[test]
fn edges_sharing_an_end_fan_out() {
    let plan = include_str!("../../fixtures/plan.mmd");
    for dir in ["LR", "TD"] {
        let fan = format!("flowchart {dir}\n  A[one source] --> C[where they meet]\n  B[another source] --> C\n  X[far] --> C\n  C --> D[next]\n  C --> E[and next]");
        let srcs = [plan.replacen("flowchart LR", &format!("flowchart {dir}"), 1), fan];
        for (src, width) in srcs.iter().flat_map(|s| [(s, 680.0), (s, 4000.0)]) {
            let paint = paint_at(true, width);
            let c = canvas(src, &paint);
            let tips: Vec<[f32; 2]> = c.ops.iter().filter_map(|op| match op {
                Op::Fill(p, col) if *col == paint.line && p.len() == 3 => Some(p[0]),
                _ => None,
            }).collect();
            let starts: Vec<[f32; 2]> = lines(&c).map(|l| l[0]).collect();
            for (what, pts, gap) in [("arrowheads", &tips, 11.5), ("edges leaving", &starts, 6.0)] {
                for (a, p) in pts.iter().enumerate() {
                    for q in &pts[a + 1..] {
                        let d = crate::canvas::dist(*p, *q);
                        assert!(d >= gap, "{what} {p:?} and {q:?} are {d} apart in {dir} at width {width}: {}", src.lines().next().unwrap_or(""));
                    }
                }
            }
        }
    }
}

/// Edges whose ends both lie outside a subgraph go around its box, as dagre routes them, never
/// through it.
#[test]
fn edges_route_around_subgraphs_they_do_not_belong_to() {
    let plan = include_str!("../../fixtures/plan.mmd");
    let past = "flowchart TD\n  A[start] --> B[finish]\n  subgraph S[In between]\n    M1[one] --> M2[two] --> M3[three]\n  end\n  A --> M1\n  M3 --> B\n  A --> C[aside] --> B";
    for dir in ["LR", "TD"] {
        let srcs = [plan.replacen("flowchart LR", &format!("flowchart {dir}"), 1), past.replacen("flowchart TD", &format!("flowchart {dir}"), 1)];
        for (src, width) in srcs.iter().flat_map(|s| [(s, 680.0), (s, 4000.0)]) {
            let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
            let c = canvas(src, &paint_at(true, width));
            let bounds = |pts: &[[f32; 2]]| pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]);
            let within = |v: usize, k: usize| std::iter::successors(f.nodes[v].cluster, |&s| f.subgraphs[s].parent).any(|s| s == k);
            let boxes: Vec<[f32; 4]> = c.ops.iter().filter_map(|op| match op {
                Op::Fill(pts, _) if pts.len() > 8 => Some(bounds(pts)),
                _ => None,
            }).collect();
            for k in 0..f.subgraphs.len() {
                let members: Vec<[f32; 4]> = (0..f.nodes.len()).filter(|&v| within(v, k)).map(|v| bounds(&c.regions[v])).collect();
                let Some(b) = boxes.iter().filter(|b| members.iter().all(|m| b[0] < m[0] - 4.0 && b[1] < m[1] - 4.0 && b[2] > m[2] + 4.0 && b[3] > m[3] + 4.0)).min_by(|a, b| ((a[2] - a[0]) * (a[3] - a[1])).total_cmp(&((b[2] - b[0]) * (b[3] - b[1])))) else { continue };
                let inner = [b[0] + 1.5, b[1] + 1.5, b[2] - 1.5, b[3] - 1.5];
                for t in &c.traces {
                    if within(t.ends.0, k) || within(t.ends.1, k) {
                        continue;
                    }
                    let into = t.line.iter().find(|p| p[0] > inner[0] && p[0] < inner[2] && p[1] > inner[1] && p[1] < inner[3]);
                    assert!(into.is_none(), "{} → {} runs through {:?} at {into:?}, {dir} at width {width}", f.nodes[t.ends.0].id, f.nodes[t.ends.1].id, f.subgraphs[k].title);
                }
            }
        }
    }
}

#[test]
fn an_edge_to_a_subgraph_stops_on_its_border() {
    let paint = DiagramStyle::neutral(false);
    let c = canvas(CHAT, &paint);
    let b = cluster(&c);
    let dashes: Vec<&Vec<[f32; 2]>> = c.ops.iter().filter_map(|op| match op {
        Op::Stroke { points, cap: rune::LineCap::Butt, .. } => Some(points),
        _ => None,
    }).collect();
    assert!(!dashes.is_empty(), "the dotted link draws");
    let inner = [b[0] + 0.5, b[1] + 0.5, b[2] - 0.5, b[3] - 0.5];
    for d in &dashes {
        assert!(!d.iter().any(|p| p[0] > inner[0] && p[0] < inner[2] && p[1] > inner[1] && p[1] < inner[3]), "the link reaches inside the subgraph {b:?}: {d:?}");
    }
    let near = dashes.iter().flat_map(|d| d.iter()).map(|p| {
        let dx = (b[0] - p[0]).max(p[0] - b[2]).max(0.0);
        let dy = (b[1] - p[1]).max(p[1] - b[3]).max(0.0);
        dx.max(dy)
    });
    assert!(near.fold(f32::MAX, f32::min) < 1.5, "the link ends on the border {b:?}");
}

/// How far below its title a subgraph's first node sits, for `dir`.
fn title_gap(dir: &str) -> f32 {
    let paint = paint_at(false, 4000.0);
    let c = canvas(&format!("flowchart {dir}\n  subgraph S[A title]\n    A[One] --> B[Two]\n  end"), &paint);
    let t = rect(label(&c, "A title"));
    let top = c.regions.iter().flatten().map(|p| p[1]).fold(f32::MAX, f32::min);
    top - t[3]
}

#[test]
fn a_subgraph_title_keeps_the_same_gap_above_its_nodes_either_way() {
    let (down, right) = (title_gap("TD"), title_gap("LR"));
    assert!((down - right).abs() < 0.5, "TD {down} vs LR {right}");
    assert!((down - 14.0).abs() < 0.5, "the gap {down} is the flowchart's subgraph padding");
}

#[test]
fn edges_leave_a_subgraph_steeply() {
    for width in [680.0, 2000.0] {
        let paint = paint_at(false, width);
        let c = canvas(CHAT, &paint);
        let b = cluster(&c);
        let turned = b[3] - b[1] > b[2] - b[0];
        let mut crossings = 0;
        for l in lines(&c) {
            for w in l.windows(2) {
                let (a, z) = (w[0], w[1]);
                // The far border along the rank axis: the bottom when turned, else the right.
                let (along, across, edge) = if turned { (1, 0, b[3]) } else { (0, 1, b[2]) };
                if (a[along] - edge) * (z[along] - edge) < 0.0 && a[across] > b[across] && a[across] < b[across + 2] {
                    crossings += 1;
                    let slope = (z[across] - a[across]).abs() / (z[along] - a[along]).abs();
                    assert!(slope < 0.6, "an edge leaves the subgraph at slope {slope} (width {width})");
                }
            }
        }
        assert_eq!(crossings, 2, "both exits cross the border once (width {width})");
    }
}

#[test]
fn wrapped_labels_balance_their_lines() {
    let paint = DiagramStyle::neutral(false);
    let m = measure_balanced("newest turn is a result you haven't read", paint.font);
    let one = measure_balanced("newest", paint.font).size[1];
    assert!(m.wrap && m.size[1] < one * 2.5, "two lines: {:?}", m.size);
    assert!(m.size[0] < 160.0, "balanced, not one long line and a lone word: {}", m.size[0]);
}

#[test]
fn a_chart_that_fits_its_card_keeps_its_direction() {
    let narrow = paint_at(false, 300.0);
    let wide = paint_at(false, 2000.0);
    let tall = |c: &Canvas| {
        let b = cluster(c);
        b[3] - b[1] > b[2] - b[0]
    };
    assert!(!tall(&canvas(CHAT, &wide)), "LR stays LR with room");
    assert!(tall(&canvas(CHAT, &narrow)), "LR turns down when it can't fit");
}

#[test]
fn an_edge_runs_straight_through_its_label() {
    for width in [420.0, 680.0, 2000.0] {
        let c = canvas(CHAT, &paint_at(false, width));
        for text in ["newest turn is a question", "newest turn is a result you haven't read"] {
            let r = rect(label(&c, text));
            let off = |p: [f32; 2]| (r[0] - p[0]).max(p[0] - r[2]).max(r[1] - p[1]).max(p[1] - r[3]);
            let ends: Vec<[f32; 2]> = lines(&c).flat_map(|l| [l[0], l[l.len() - 1]]).filter(|&p| off(p) > -0.5 && off(p) < 10.0).collect();
            assert_eq!(ends.len(), 2, "the line stops either side of {text:?} (width {width}): {ends:?}");
            let (a, b) = (ends[0], ends[1]);
            assert!((a[0] - b[0]).abs() < 1.0 || (a[1] - b[1]).abs() < 1.0, "the line jogs through {text:?} (width {width}): {a:?} to {b:?}");
        }
    }
}

/// Three subgraphs, each feeding the next, with members nothing leads into (Kit's
/// `packages/server` → `environment` → `core` map).
const PACKAGES: &str = "flowchart LR\n  subgraph Server[\"packages/server\"]\n    WD[\"workerd.ts\"]\n  end\n  subgraph Env[\"packages/core/src/environment\"]\n    EH[\"host.ts ★\"]\n    EV[\"environment.ts (available)\"]\n    EL[\"local.ts + files.ts (stream, realpath)\"]\n  end\n  subgraph Consumers[\"packages/core/src\"]\n    FS[\"filesystem.ts (unified read)\"]\n    LP[\"location + project + worktree\"]\n    VM[\"vcs + mcp/pool\"]\n  end\n  WD -->|\"unavailableLayer\"| EH\n  EH --> LP\n  EH --> VM\n  EV --> FS\n  EL --> FS";

/// Subgraphs downstream of one another sit one after the next along the flow, each in a band of
/// its own: a member nothing leads into ranks with where its subgraph is entered, so no subgraph
/// straddles another and none is pushed aside into a void.
#[test]
fn chained_subgraphs_sit_one_after_another() {
    for width in [680.0, 4000.0] {
        let paint = paint_at(true, width);
        let c = canvas(PACKAGES, &paint);
        let boxes: Vec<[f32; 4]> = c.ops.iter().filter_map(|op| match op {
            Op::Fill(pts, col) if *col == paint.cluster_fill => Some(pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])])),
            _ => None,
        }).collect();
        assert_eq!(boxes.len(), 3);
        let flow = if c.turned { 1 } else { 0 };
        for w in boxes.windows(2) {
            assert!(w[0][flow + 2] < w[1][flow], "{:?} ends before {:?} begins at width {width}", w[0], w[1]);
        }
        let centre = |t: &str| { let r = rect(label(&c, t)); [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0][flow] };
        let env = ["host.ts ★", "environment.ts (available)", "local.ts + files.ts\n(stream, realpath)"].map(|t| c.labels.iter().find(|l| l.text.replace('\n', " ") == t.replace('\n', " ")).map(|l| (l.at[flow] * 2.0 + l.size[flow]) / 2.0).unwrap_or_else(|| centre(t)));
        assert!(env.iter().all(|x| (x - env[0]).abs() < 1.0), "the environment's members share a rank at width {width}: {env:?}");
        for t in ["packages/server", "packages/core/src/environment", "packages/core/src"] {
            let r = rect(label(&c, t));
            for l in lines(&c) {
                assert!(!l.windows(2).any(|w| hits(w, r)), "an edge crosses {t:?} at width {width}: {l:?}");
            }
        }
    }
}

fn region_box(pts: &[[f32; 2]]) -> [f32; 4] {
    pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
        [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
    })
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] - 1e-2 && a[2] > b[0] + 1e-2 && a[1] < b[3] - 1e-2 && a[3] > b[1] + 1e-2
}

fn seg_crosses(a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]) -> bool {
    let cross = |u: [f32; 2], v: [f32; 2], w: [f32; 2]| (v[0] - u[0]) * (w[1] - u[1]) - (v[1] - u[1]) * (w[0] - u[0]);
    let (d1, d2, d3, d4) = (cross(c, d, a), cross(c, d, b), cross(a, b, c), cross(a, b, d));
    ((d1 > 1e-3 && d2 < -1e-3) || (d1 < -1e-3 && d2 > 1e-3))
        && ((d3 > 1e-3 && d4 < -1e-3) || (d3 < -1e-3 && d4 > 1e-3))
}

fn trace_strokes<'a>(t: &'a crate::canvas::hover::Trace) -> impl Iterator<Item = &'a [[f32; 2]]> {
    t.ops.iter().filter_map(|op| match op {
        Op::Stroke { points, closed: false, .. } => Some(points.as_slice()),
        _ => None,
    })
}

fn seg_hits_rect(a: [f32; 2], b: [f32; 2], r: [f32; 4]) -> bool {
    let inside = |p: [f32; 2]| p[0] > r[0] + 1e-3 && p[0] < r[2] - 1e-3 && p[1] > r[1] + 1e-3 && p[1] < r[3] - 1e-3;
    if inside(a) || inside(b) {
        return true;
    }
    let edges = [
        ([r[0], r[1]], [r[2], r[1]]),
        ([r[2], r[1]], [r[2], r[3]]),
        ([r[2], r[3]], [r[0], r[3]]),
        ([r[0], r[3]], [r[0], r[1]]),
    ];
    edges.iter().any(|&(c, d)| seg_crosses(a, b, c, d))
}

fn stroke_hits_rect(t: &crate::canvas::hover::Trace, r: [f32; 4]) -> bool {
    trace_strokes(t).any(|pts| pts.windows(2).any(|w| seg_hits_rect(w[0], w[1], r)))
}

fn strokes_cross(a: &crate::canvas::hover::Trace, b: &crate::canvas::hover::Trace) -> bool {
    trace_strokes(a).any(|sa| {
        sa.windows(2).any(|wa| {
            trace_strokes(b).any(|sb| sb.windows(2).any(|wb| seg_crosses(wa[0], wa[1], wb[0], wb[1])))
        })
    })
}

fn assert_no_label_overlaps(c: &Canvas, what: &str) {
    for (i, a) in c.labels.iter().enumerate() {
        let ra = rect(a);
        for b in &c.labels[i + 1..] {
            let rb = rect(b);
            assert!(!rects_overlap(ra, rb), "{what}: labels {:?} {ra:?} and {:?} {rb:?} overlap", a.text, b.text);
        }
    }
}

#[test]
fn lr_two_node_self_loops_use_exterior_sides_without_collision() {
    let src = "flowchart LR\n  \
        high((\"high (高电量)\"))\n  \
        low((\"low (低电量)\"))\n  \
        high -->|\"search: α, `r_search`<br/>/ wait: 1, `r_wait`\"| high\n  \
        low -->|\"search: β, `r_search`<br/>/ wait: 1, `r_wait`\"| low\n  \
        high -->|\"search: 1 - α, `r_search`\"| low\n  \
        low -->|\"recharge: 1, 0\"| high\n  \
        low -->|\"search (耗尽救援): 1 - β, -3\"| high";
    let paint = paint_at(false, 4000.0);
    let c = canvas(src, &paint);
    assert!(!c.turned, "wide canvas keeps LR orientation");
    let (hb, lb) = (region_box(&c.regions[0]), region_box(&c.regions[1]));
    let (hx, lx) = ((hb[0] + hb[2]) / 2.0, (lb[0] + lb[2]) / 2.0);
    assert!(hb[2] < lb[0], "high left of low: {hb:?} vs {lb:?}");

    let high_loop = &c.traces[0];
    let low_loop = &c.traces[1];
    let high_pts = region_box(&high_loop.line);
    let low_pts = region_box(&low_loop.line);
    assert!(high_pts[0] < hb[0] && high_pts[2] < hx, "high self-loop stays on left of high: {high_pts:?} vs {hb:?}");
    assert!(low_pts[2] > lb[2] && low_pts[0] > lx, "low self-loop stays on right of low: {low_pts:?} vs {lb:?}");

    let high_lbl = high_loop.label.expect("high self-loop has label").1;
    let low_lbl = low_loop.label.expect("low self-loop has label").1;
    assert!(high_lbl[2] < hb[0], "high self-loop label strictly left of high: {high_lbl:?} vs {hb:?}");
    assert!(low_lbl[0] > lb[2], "low self-loop label strictly right of low: {low_lbl:?} vs {lb:?}");

    // Self-loops must not append a trailing rounded-rect label chip Op::Fill (only arrowhead fills).
    let Some(crate::Parsed { diagram: crate::Diagram::Flowchart(f), .. }) = crate::parse(src) else { panic!() };
    let scene = crate::graph::flowchart::draw_canvas(&f, &paint, None).unwrap().finish_fit(&paint).unwrap();
    let mut checked = 0usize;
    for p in scene.pieces.iter().filter(|p| matches!(p.key.as_str(), "e:high>high" | "e:low>low")) {
        checked += 1;
        assert!(p.far.is_none(), "self-loop piece {} must have far == None", p.key);
        let fills: Vec<usize> = p.shape.ops.iter().filter_map(|op| match op {
            rune::shape::Op::Fill { points, .. } => Some(points.len()),
            _ => None,
        }).collect();
        assert_eq!(fills, [3], "self-loop {} has only its arrowhead fill, no chip: {fills:?}", p.key);
    }
    assert_eq!(checked, 2);

    assert_no_label_overlaps(&c, "lr_two_node");
    for sl in [high_loop, low_loop] {
        for other in &c.traces[2..] {
            assert!(!strokes_cross(sl, other), "self-loop {:?} crosses inter-node edge {:?}", sl.ends, other.ends);
        }
    }
}

#[test]
fn three_node_chain_lr_and_rl_pick_clear_self_loop_sides() {
    let paint = paint_at(true, 4000.0);
    for (dir, expected) in [
        ("LR", [(0, 'L'), (1, 'T'), (2, 'R')]),
        ("RL", [(2, 'L'), (1, 'T'), (0, 'R')]),
    ] {
        let src = format!(
            "flowchart {dir}\n  A <--> B\n  B <--> C\n  A -->|la| A\n  B -->|lb| B\n  C -->|lc| C"
        );
        let c = canvas(&src, &paint);
        assert!(!c.turned, "{dir} stays horizontal");
        let boxes = [region_box(&c.regions[0]), region_box(&c.regions[1]), region_box(&c.regions[2])];
        for (node, side) in expected {
            let lbl = c.traces[2 + node].label.expect("self-loop label").1;
            let b = boxes[node];
            match side {
                'L' => assert!(lbl[2] < b[0], "{dir} node {node} label {lbl:?} expected left of {b:?}"),
                'T' => assert!(lbl[3] < b[1], "{dir} node {node} label {lbl:?} expected above {b:?}"),
                'R' => assert!(lbl[0] > b[2], "{dir} node {node} label {lbl:?} expected right of {b:?}"),
                _ => unreachable!(),
            }
        }
        assert_no_label_overlaps(&c, dir);
    }
}

#[test]
fn multiple_self_loops_spread_and_stack_without_overlap() {
    let paint = paint_at(false, 4000.0);
    for count in [2usize, 3, 5] {
        let mut src = String::from("flowchart LR\n  A[Node]\n");
        for k in 0..count {
            src.push_str(&format!("  A -->|loop{k}| A\n"));
        }
        let c = canvas(&src, &paint);
        assert_eq!(c.traces.len(), count);
        assert_no_label_overlaps(&c, &format!("{count} self-loops"));
        for i in 0..count {
            for j in i + 1..count {
                assert_ne!(c.traces[i].line, c.traces[j].line, "loops {i} and {j} must not stack identically");
                assert!(!strokes_cross(&c.traces[i], &c.traces[j]), "{count}-loop: {i} crosses {j}");
                let li = c.traces[i].label.unwrap().1;
                let lj = c.traces[j].label.unwrap().1;
                assert!(!stroke_hits_rect(&c.traces[i], lj), "{count}-loop: stroke {i} hits label {j} {lj:?}");
                assert!(!stroke_hits_rect(&c.traces[j], li), "{count}-loop: stroke {j} hits label {i} {li:?}");
            }
        }
        if count == 5 {
            let first = c.traces[0].label.unwrap().1;
            let fifth = c.traces[4].label.unwrap().1;
            assert!(fifth[0] > first[2], "5th loop stacks concentrically outside 1st: {fifth:?} vs {first:?}");
        }
    }
    // Stress case: tall multi-line right label + wide top label + 5th stacked right loop.
    let stress = "flowchart TD\n  A[Node]\n  \
        A -->|\"r1<br/>r2<br/>r3<br/>r4<br/>r5<br/>r6<br/>r7<br/>r8\"| A\n  \
        A -->|\"left\"| A\n  \
        A -->|\"a very wide top self-loop label that reaches far past both sides\"| A\n  \
        A -->|\"bottom\"| A\n  \
        A -->|\"outer\"| A";
    let sc = canvas(stress, &paint);
    assert_eq!(sc.traces.len(), 5);
    assert_no_label_overlaps(&sc, "stress 5 self-loops");
    for i in 0..5 {
        for j in 0..5 {
            if i != j {
                let lj = sc.traces[j].label.unwrap().1;
                assert!(!stroke_hits_rect(&sc.traces[i], lj), "stress: stroke {i} hits label {j} {lj:?}");
            }
        }
    }
}

#[test]
fn lr_subgraph_contains_self_loops_below_title_band() {
    let src = "flowchart LR\n  subgraph S[\"Worker loop\"]\n    \
        A[Start] --> B[Run] --> C[End]\n    \
        A -->|prep| A\n    \
        B -->|poll| B\n    \
        B -->|retry| B\n    \
        C -->|hold| C\n  end";
    let c = canvas(src, &paint_at(true, 4000.0));
    assert!(!c.turned);
    let frame = cluster(&c);
    let title = rect(label(&c, "Worker loop"));
    let b_box = region_box(&c.regions[1]);
    let poll = c.traces[3].label.unwrap().1;
    let retry = c.traces[4].label.unwrap().1;
    assert!(poll[1] > b_box[3], "first middle self-loop avoids titled top and goes bottom: {poll:?} vs {b_box:?}");
    assert!(retry[3] < b_box[1], "second middle self-loop goes top: {retry:?} vs {b_box:?}");
    for t in &c.traces[2..] {
        for pts in trace_strokes(t) {
            for &p in pts {
                assert!(
                    p[0] > frame[0] && p[0] < frame[2] && p[1] > frame[1] && p[1] < frame[3],
                    "self-loop stroke {p:?} escapes subgraph {frame:?}"
                );
                assert!(p[1] > title[3], "self-loop stroke {p:?} enters title band {title:?}");
            }
        }
        let g = t.label.unwrap().1;
        assert!(
            g[0] > frame[0] && g[2] < frame[2] && g[1] > frame[1] && g[3] < frame[3],
            "self-loop label {g:?} escapes subgraph {frame:?}"
        );
        assert!(g[1] > title[3], "self-loop label {g:?} enters title band {title:?}");
    }
    assert_no_label_overlaps(&c, "lr_subgraph_self_loops");
}

#[test]
fn crossings_index_matches_linear_across_sizes_and_edge_cases() {
    use super::{CROSSING_SEG_THRESHOLD, CrossingsIndex, crossings};

    let mut seed = 0x243f_6a88_85a3_08d3u64;
    let mut next_u32 = || -> u32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32
    };
    let mut next_f32 = |lo: f32, hi: f32| lo + (hi - lo) * (next_u32() as f32 / u32::MAX as f32);

    let mut got = Vec::new();
    let mut want = Vec::new();
    for n in [0usize, 1, 16, 32, 33, 64, 160] {
        for across in [false, true] {
            let mut paths = Vec::with_capacity(n);
            let mut non_horiz = 0usize;
            for i in 0..n {
                let x = next_f32(-400.0, 2_800.0);
                let y = next_f32(-200.0, 1_800.0);
                let (ax, ay, bx, by) = if i % 11 == 0 {
                    (x, y, x + 120.0, y)
                } else if i % 17 == 0 {
                    (x, y, x + 420.0, y + 360.0)
                } else {
                    (x, y, x + next_f32(-180.0, 180.0), y + next_f32(20.0, 240.0))
                };
                if (ay - by).abs() > 1e-3 {
                    non_horiz += 1;
                }
                let p = if across { vec![[ay, ax], [by, bx]] } else { vec![[ax, ay], [bx, by]] };
                paths.push(p);
            }
            let disabled = CrossingsIndex::new(&paths, across, false);
            assert!(disabled.grid.is_none() && disabled.segs.is_empty() && disabled.seen.is_empty());

            let mut index = CrossingsIndex::new(&paths, across, true);
            if non_horiz <= CROSSING_SEG_THRESHOLD {
                assert!(index.grid.is_none() && index.segs.is_empty() && index.seen.is_empty());
            } else {
                assert!(index.grid.is_some());
            }

            let mut queries = vec![
                (-9_000.0, 0.0, 100.0),
                (50.0, 200.0, 10.0),
                (f32::NAN, 0.0, 100.0),
                (50.0, f32::NEG_INFINITY, f32::INFINITY),
                (400.0, -5_000.0, 5_000.0),
            ];
            for _ in 0..32 {
                let qx = next_f32(-500.0, 3_000.0);
                queries.push((next_f32(-300.0, 2_100.0), qx, qx + next_f32(0.0, 700.0)));
            }
            for &(y, x0, x1) in &queries {
                index.query(y, x0, x1, &mut got);
                crossings(&paths, across, y, x0, x1, &mut want);
                let gb: Vec<u32> = got.iter().copied().map(f32::to_bits).collect();
                let wb: Vec<u32> = want.iter().copied().map(f32::to_bits).collect();
                assert_eq!(gb, wb, "n={n} across={across} q=({y},{x0},{x1})");
            }
            index.stamp = u32::MAX - 1;
            for &(y, x0, x1) in queries.iter().take(4) {
                index.query(y, x0, x1, &mut got);
                crossings(&paths, across, y, x0, x1, &mut want);
                let gb: Vec<u32> = got.iter().copied().map(f32::to_bits).collect();
                let wb: Vec<u32> = want.iter().copied().map(f32::to_bits).collect();
                assert_eq!(gb, wb, "wrap n={n} across={across}");
            }
        }
    }

    // Rounding overshoot near large `ax` and subnormal `(ay - y) * (by - y)` underflow to zero.
    let mut edge_paths: Vec<Vec<[f32; 2]>> = (0..40)
        .map(|i| vec![[i as f32 * 50.0, 100.0], [i as f32 * 50.0 + 10.0, 200.0]])
        .collect();
    edge_paths.push(vec![[1.0e7, 0.0], [0.3, 10.0]]);
    edge_paths.push(vec![[5.0, 1.0e-43], [5.0, 2.0e-3]]);
    let mut edge_idx = CrossingsIndex::new(&edge_paths, false, true);
    assert!(edge_idx.grid.is_some());
    for (y, x0, x1) in [(10.0, 0.0, 0.1), (0.0, 0.0, 10.0)] {
        edge_idx.query(y, x0, x1, &mut got);
        crossings(&edge_paths, false, y, x0, x1, &mut want);
        assert_eq!(got.iter().copied().map(f32::to_bits).collect::<Vec<_>>(), want.iter().copied().map(f32::to_bits).collect::<Vec<_>>());
    }

    // Non-finite, overflowing span, and dense all-spanning segments fall back cleanly.
    let mut bad_nan = edge_paths[..40].to_vec();
    bad_nan[5] = vec![[f32::NAN, 0.0], [10.0, 20.0]];
    let bad_span: Vec<Vec<[f32; 2]>> = (0..40)
        .map(|i| vec![[if i % 2 == 0 { -3.0e38 } else { 3.0e38 }, 0.0], [0.0, 20.0]])
        .collect();
    let bad_dense = vec![vec![[0.0, 0.0], [10_000.0, 10_000.0]]; 40];
    for case in [&bad_nan, &bad_span, &bad_dense] {
        let mut ci = CrossingsIndex::new(case, false, true);
        assert!(ci.grid.is_none());
        ci.query(10.0, -100.0, 10_000.0, &mut got);
        crossings(case, false, 10.0, -100.0, 10_000.0, &mut want);
        assert_eq!(got.iter().copied().map(f32::to_bits).collect::<Vec<_>>(), want.iter().copied().map(f32::to_bits).collect::<Vec<_>>());
    }

    // End-to-end TD and LR diagrams with 12 titled subgraphs (> threshold) and 38 edges.
    for dir in ["TD", "LR"] {
        let mut src = format!("flowchart {dir}\n");
        for g in 0..12 {
            src.push_str(&format!("  subgraph G{g}[\"Group {g}\"]\n    A{g} --> B{g}\n  end\n"));
        }
        for g in 0..11 {
            src.push_str(&format!("  B{g} --> A{}\n  A{g} --> B{}\n", g + 1, g + 1));
        }
        src.push_str("  A0 --> B11\n  B0 --> A11\n  A2 --> B9\n  A3 --> B8\n");
        let c = canvas(&src, &paint_at(false, 4000.0));
        for g in 0..12 {
            assert!(c.labels.iter().any(|l| l.text == format!("Group {g}")), "{dir} missing Group {g}");
        }
    }
}

#[test]
fn subgraph_direction_lays_out_members_in_its_own_direction() {
    let paint = paint_at(false, 1200.0);
    let src = "flowchart TD\n\
      U[Client] --> API\n\
      subgraph API[Service]\n\
        direction LR\n\
        A[Gateway] --> B[Router]\n\
        B --> C[Users]\n\
        B --> D[Orders]\n\
        B --> E[Billing]\n\
      end\n\
      API --> DB[(Database)]";
    assert!(crate::skipped(src).is_empty(), "inner direction is not reported as skipped");
    let c = canvas(src, &paint);
    let (u, a, b, users, orders, billing, db) = (
        label(&c, "Client"),
        label(&c, "Gateway"),
        label(&c, "Router"),
        label(&c, "Users"),
        label(&c, "Orders"),
        label(&c, "Billing"),
        label(&c, "Database"),
    );
    // Outer chart stays top-down.
    assert!(u.at[1] < a.at[1] && u.at[1] < b.at[1], "Client above Service");
    assert!(db.at[1] > users.at[1] && db.at[1] > orders.at[1] && db.at[1] > billing.at[1], "Database below Service");
    // Service runs left-to-right.
    assert!(a.at[0] < b.at[0], "Gateway left of Router: {a:?} vs {b:?}");
    for leaf in [users, orders, billing] {
        assert!(b.at[0] < leaf.at[0], "Router left of {}: {b:?} vs {leaf:?}", leaf.text);
    }
    let mut ys = [users.at[1], orders.at[1], billing.at[1]];
    ys.sort_by(f32::total_cmp);
    assert!(ys[1] - ys[0] > 10.0 && ys[2] - ys[1] > 10.0, "leaves stack vertically: {ys:?}");

    // RL and BT inside TD, plus TB inside LR.
    let rl = canvas("flowchart TD\n  subgraph S\n    direction RL\n    A[First] --> B[Second]\n  end", &paint);
    assert!(label(&rl, "First").at[0] > label(&rl, "Second").at[0], "RL puts First right of Second");

    let bt = canvas("flowchart TD\n  subgraph S\n    direction BT\n    A[First] --> B[Second]\n  end", &paint);
    assert!(label(&bt, "First").at[1] > label(&bt, "Second").at[1], "BT puts First below Second");

    let tb = canvas("flowchart LR\n  subgraph S\n    direction TB\n    A[First] --> B[Second]\n  end", &paint);
    assert!(label(&tb, "First").at[1] < label(&tb, "Second").at[1], "TB puts First above Second");
}

#[test]
fn nested_subgraph_directions_apply_independently() {
    let paint = paint_at(false, 1200.0);
    let src = "flowchart TD\n\
      Top[Top] --> Outer\n\
      subgraph Outer\n\
        direction LR\n\
        P[Left] --> Inner\n\
        subgraph Inner\n\
          direction TD\n\
          X[Upper] --> Y[Lower]\n\
        end\n\
        Inner --> Q[Right]\n\
      end\n\
      Outer --> Bot[Bottom]";
    let c = canvas(src, &paint);
    let (top, p, x, y, q, bot) = (
        label(&c, "Top"),
        label(&c, "Left"),
        label(&c, "Upper"),
        label(&c, "Lower"),
        label(&c, "Right"),
        label(&c, "Bottom"),
    );
    assert!(top.at[1] < x.at[1] && y.at[1] < bot.at[1], "root stays TD");
    assert!(p.at[0] < x.at[0] && x.at[0] < q.at[0], "Outer runs LR");
    assert!(x.at[1] < y.at[1], "Inner runs TD");

    // A non-isolated outer subgraph linked from outside still wraps an isolated inner subgraph.
    let wrapped = "flowchart TD\n\
      U[Caller] --> Outer\n\
      subgraph Outer\n\
        subgraph Inner\n\
          direction LR\n\
          X[One] --> Y[Two]\n\
        end\n\
      end";
    let wc = canvas(wrapped, &paint);
    assert!(label(&wc, "Caller").at[1] < label(&wc, "One").at[1]);
    assert!(label(&wc, "One").at[0] < label(&wc, "Two").at[0]);
}

#[test]
fn subgraph_direction_is_ignored_when_a_member_links_outside() {
    let paint = paint_at(false, 1200.0);
    let with_dir = "flowchart TD\n\
      U[Client] --> A\n\
      subgraph API[Service]\n\
        direction LR\n\
        A[Gateway] --> B[Router]\n\
      end";
    let without_dir = "flowchart TD\n\
      U[Client] --> A\n\
      subgraph API[Service]\n\
        A[Gateway] --> B[Router]\n\
      end";
    let (a, b) = (canvas(with_dir, &paint), canvas(without_dir, &paint));
    assert_eq!(a.ops, b.ops, "leaking subgraph ignores its own direction");
    assert_eq!(a.labels, b.labels);

    // A leaking outer subgraph falls back while its self-contained inner subgraph keeps its own direction.
    let partial = "flowchart TD\n\
      U[Client] --> M[Entry]\n\
      subgraph Outer\n\
        direction LR\n\
        M --> N[Exit]\n\
        subgraph Inner\n\
          direction LR\n\
          X[One] --> Y[Two]\n\
        end\n\
      end";
    let pc = canvas(partial, &paint);
    assert!(label(&pc, "Entry").at[1] < label(&pc, "Exit").at[1], "Outer falls back to TD");
    assert!(label(&pc, "One").at[0] < label(&pc, "Two").at[0], "Inner stays LR");

    // A direction matching the enclosing graph also draws identically to omitting it.
    let same = canvas("flowchart TD\n  subgraph S\n    direction TD\n    A --> B\n  end", &paint);
    let plain = canvas("flowchart TD\n  subgraph S\n    A --> B\n  end", &paint);
    assert_eq!(same.ops, plain.ops);
    assert_eq!(same.labels, plain.labels);
}

#[test]
fn subgraph_direction_preserves_piece_keys_and_hover() {
    let paint = paint_at(false, 1200.0);
    let src = "flowchart TD\n\
      U[Client] --> API\n\
      subgraph API[Service]\n\
        direction LR\n\
        A[Gateway] -->|ok| B[Router]\n\
        A --> A\n\
      end\n\
      API --> DB[(Database)]";
    let s = crate::scene(src, &paint, Some((crate::Hover::Edges, paint.text))).expect("scene");
    let keys: Vec<&str> = s.pieces.iter().map(|p| p.key.as_str()).collect();
    for want in ["n:U", "n:A", "n:B", "n:DB", "g:API", "e:A>B"] {
        assert!(keys.contains(&want), "missing piece {want} in {keys:?}");
    }
    assert!(keys.iter().all(|k| !k.contains('\x01')), "no proxy key leaks: {keys:?}");
    assert!(!s.hovers.is_empty(), "hover spots stay populated");
}
