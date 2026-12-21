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
