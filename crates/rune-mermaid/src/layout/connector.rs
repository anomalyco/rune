//! Edges on layered diagrams: each routed through [`Ctx`], broken where its label sits, with its
//! heads at both ends and a hover trace.

use rune::{Align, Color, TextStyle};

use super::draw::{Edge, Head, Line};
use super::route::{Ctx, Route};
use crate::canvas::parts::{Kind, Part};
use crate::canvas::{Canvas, Measured, arrowhead, diamond_head, ellipse, lerp, over_color, rounded_rect, smooth, unit};
use crate::{DiagramStyle, adapt_stroke};

/// An arrowhead's length past its line's width, about Mermaid's 8 px marker.
const ARROW: f32 = 7.0;

/// The room a label takes on its edge: its text with a little air, where the line breaks off.
pub(crate) fn label_box(m: &Measured) -> [f32; 2] {
    [m.size[0] + 12.0, m.size[1] + 6.0]
}

/// A subgraph's title drawn from `at`, with a little air.
pub(crate) fn title_box(m: &Measured, at: [f32; 2]) -> [f32; 4] {
    [at[0] - 4.0, at[1] - 4.0, at[0] + m.size[0] + 4.0, at[1] + m.size[1] + 4.0]
}

/// How far a head of kind `h` takes its end of the line back.
pub(crate) fn inset(h: Head) -> f32 {
    match h {
        Head::None => 0.0,
        Head::Arrow => ARROW * 0.7,
        Head::Circle => 8.0,
        Head::Contains => 12.0,
        Head::Cross => 4.0,
        Head::OpenTriangle => 10.0,
        Head::DiamondFilled | Head::DiamondOpen => 12.0,
        Head::OnlyOne | Head::ZeroOrOne | Head::OneOrMore | Head::ZeroOrMore => 0.0,
    }
}

/// An edge label's text: the diagram's text, a little quieter than a node's.
fn label_ink(paint: &DiagramStyle) -> Color {
    paint.text.alpha(paint.text.a * 0.86)
}

/// The chip under an edge label: `back` (what it sits on) lifted a shade toward the text.
fn label_chip(back: Color, paint: &DiagramStyle) -> Color {
    over_color(paint.text.alpha(0.05), back)
}

/// The colour and width `e` draws in.
fn pen(e: &Edge, paint: &DiagramStyle) -> (Color, f32) {
    let width = e.style.width.unwrap_or(match e.line {
        Line::Thick => 2.75,
        _ => 1.5,
    });
    let color = e.style.stroke.map_or(paint.line, |col| adapt_stroke(paint.line, col, paint.node_fill.to_oklab()[0] < 0.5));
    (color, width)
}

/// Every edge routed through `ctx`, with its label in a gap in the line (on a pill of `backs[i]`
/// where it would cover a subgraph's border); each edge's drawing and label are kept as a trace
/// so hovering either node, the edge or its label lights them up. Where an edge still has to
/// cross text, another edge's label or a subgraph's title (`titles`), the line breaks around it
/// the way it does around its own label.
#[allow(clippy::too_many_arguments)]
pub(crate) fn edges(c: &mut Canvas, ctx: &Ctx, edges: &[Edge], labels: &[Option<Measured>], backs: &[Color], titles: &[[f32; 4]], flip: bool, font: TextStyle, paint: &DiagramStyle) {
    let routes: Vec<Option<(Route, Option<[f32; 4]>)>> = (0..edges.len())
        .map(|i| {
            let e = &edges[i];
            (ctx.placed.paths[i].len() > 1).then(|| {
                let r = ctx.route(i, flip, [inset(e.start), inset(e.end)]);
                let gap = labels[i].as_ref().zip(r.label).map(|(m, at)| {
                    let s = label_box(m);
                    [at[0] - s[0] / 2.0, at[1] - s[1] / 2.0, at[0] + s[0] / 2.0, at[1] + s[1] / 2.0]
                });
                (r, gap)
            })
        })
        .collect();
    let all_gaps: Vec<(usize, [f32; 4])> = routes
        .iter()
        .enumerate()
        .filter_map(|(j, o)| o.as_ref().and_then(|o| o.1).map(|g| (j, g)))
        .collect();
    for (i, e) in edges.iter().enumerate() {
        c.part(Some(Part::Index(Kind::Edge, i)));
        let start = c.ops.len();
        let (color, _) = pen(e, paint);
        let back = backs.get(i).copied().unwrap_or(paint.surface);
        let mut lit_label = None;
        match &routes[i] {
            None => {
                let s = labels[i].as_ref().map_or(0.0, |m| label_box(m)[0]);
                let ctr = ctx.screen(ctx.placed.centers[e.from]);
                let size = ctx.sizes[e.from];
                let anchor_x = [
                    ctx.right_outline_x(e.from, ctr[1] - size[1] / 4.0),
                    ctx.right_outline_x(e.from, ctr[1] + size[1] / 4.0),
                ];
                let at = self_loop(c, e, ctr, size, anchor_x, paint);
                if let Some(m) = &labels[i] {
                    let b = label_box(m);
                    lit_label = Some((c.labels.len(), [at[0], at[1] - b[1] / 2.0, at[0] + b[0], at[1] + b[1] / 2.0], back));
                    c.label(m, [at[0] + s / 2.0, at[1]], font, label_ink(paint), Align::Center);
                }
            }
            Some((r, gap)) => {
                let curve_box = r.curve.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                    [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
                });
                let hits_curve = |rect: [f32; 4]| {
                    curve_box[2] >= rect[0] && curve_box[0] <= rect[2] && curve_box[3] >= rect[1] && curve_box[1] <= rect[3]
                };
                let others = all_gaps.iter().filter(|&&(j, _)| j != i).map(|&(_, g)| g);
                // Cut the edge's own label first. Further cuts (titles and other labels)
                // and dash expansion must preserve which side of this gap owns each op.
                let mut runs = match *gap {
                    Some(g) if hits_curve(g) => outside(&r.curve, g),
                    _ => vec![r.curve.clone()],
                };
                let mut split = (runs.len() == 2).then_some(1);
                let mut cut = Vec::new();
                for rect in titles.iter().copied().chain(others).filter(|&r| hits_curve(r)) {
                    let mut before = 0;
                    for (j, run) in runs.iter().enumerate() {
                        cut.extend(outside(run, rect));
                        if split.is_some_and(|n| j < n) {
                            before = cut.len();
                        }
                    }
                    split = split.map(|_| before);
                    std::mem::swap(&mut runs, &mut cut);
                    cut.clear();
                }
                let tips = [(r.tip_start, r.dir_start), (r.tip_end, r.dir_end)];
                draw_connector(c, &runs, tips, e, paint, split);
                if let (Some(m), Some(at), Some(g)) = (&labels[i], r.label, *gap) {
                    // Every label sits on a chip a shade off what's behind it, so it reads as the
                    // edge's tag (and hides a subgraph's border it lands on, as the line does).
                    let chip = [g[0] + 1.0, g[1] + 1.0, g[2] - 1.0, g[3] - 1.0];
                    c.fill(rounded_rect(chip[0], chip[1], chip[2], chip[3], 4.0), label_chip(back, paint));
                    lit_label = Some((c.labels.len(), g, back));
                    c.label(m, at, font, label_ink(paint), Align::Center);
                }
            }
        }
        // A label with no text draws nothing, so nothing lights.
        let lit_label = lit_label.filter(|l| l.0 < c.labels.len());
        c.trace(e.from, e.to, start, color, lit_label);
    }
    c.part(None);
}

/// The runs of `curve` outside `rect` (`[x0, y0, x1, y1]`), cut where they cross its edge.
pub(crate) fn outside(curve: &[[f32; 2]], rect: [f32; 4]) -> Vec<Vec<[f32; 2]>> {
    let mut runs: Vec<Vec<[f32; 2]>> = vec![Vec::new()];
    for w in curve.windows(2) {
        let (a, b) = (w[0], w[1]);
        let run = runs.last_mut().unwrap();
        if run.is_empty() {
            run.push(a);
        }
        match inside_span(a, b, rect) {
            None => run.push(b),
            Some((t0, t1)) => {
                if t0 > 0.0 {
                    run.push(lerp(a, b, t0));
                }
                let mut next = Vec::new();
                if t1 < 1.0 {
                    next.extend([lerp(a, b, t1), b]);
                }
                runs.push(next);
            }
        }
    }
    runs.retain(|r| r.len() >= 2);
    runs
}

/// The part of `a`→`b` inside `rect`, as a range of `t` (Liang–Barsky).
fn inside_span(a: [f32; 2], b: [f32; 2], rect: [f32; 4]) -> Option<(f32, f32)> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [(-d[0], a[0] - rect[0]), (d[0], rect[2] - a[0]), (-d[1], a[1] - rect[1]), (d[1], rect[3] - a[1])] {
        if p.abs() < 1e-9 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 { t0 = t0.max(r) } else { t1 = t1.min(r) }
        }
    }
    (t0 < t1).then_some((t0, t1))
}

/// Draws `e` along `runs` (its curve, broken where a label sits) with its heads at `tips`
/// (`[start, end]`, each a tip and the unit direction it points).
pub(crate) fn connector(c: &mut Canvas, runs: &[Vec<[f32; 2]>], tips: [([f32; 2], [f32; 2]); 2], e: &Edge, paint: &DiagramStyle) {
    draw_connector(c, runs, tips, e, paint, None);
}

fn draw_connector(c: &mut Canvas, runs: &[Vec<[f32; 2]>], tips: [([f32; 2], [f32; 2]); 2], e: &Edge, paint: &DiagramStyle, split: Option<usize>) {
    if e.line == Line::Invisible { return; }
    let start = c.ops.len();
    let (color, width) = pen(e, paint);
    let mut far = None;
    for (i, run) in runs.iter().enumerate() {
        if split == Some(i) {
            far = Some(c.ops.len() - start);
        }
        if e.line == Line::Dotted {
            c.dashed(run, width, color, 3.0, 3.0);
        } else {
            c.stroke(run.clone(), false, width, color);
        }
    }
    if split == Some(runs.len()) {
        far = Some(c.ops.len() - start);
    }
    head(c, e.end, tips[1].0, tips[1].1, width, color, paint);
    if let Some(first) = far {
        c.route_cuts.push((start, first..c.ops.len() - start));
    }
    head(c, e.start, tips[0].0, tips[0].1, width, color, paint);
}

fn head(c: &mut Canvas, h: Head, tip: [f32; 2], d: [f32; 2], width: f32, color: Color, paint: &DiagramStyle) {
    let back = |by: f32| [tip[0] - d[0] * by, tip[1] - d[1] * by];
    match h {
        Head::None => {}
        Head::Arrow => c.fill(arrowhead(tip, d, ARROW + width, 5.0 + width * 1.6), color),
        Head::OpenTriangle => c.shape(arrowhead(tip, d, 10.0, 9.0), paint.node_fill, color, width),
        Head::DiamondFilled => c.fill(diamond_head(tip, d, 12.0, 8.0), color),
        Head::DiamondOpen => c.shape(diamond_head(tip, d, 12.0, 8.0), paint.node_fill, color, width),
        Head::Circle => c.shape(ellipse(back(4.0), 4.0, 4.0), paint.node_fill, color, width),
        Head::Contains => {
            let (m, n) = (back(6.0), [-d[1], d[0]]);
            c.shape(ellipse(m, 6.0, 6.0), paint.node_fill, color, width);
            c.stroke(vec![back(0.0), back(12.0)], false, width, color);
            c.stroke(vec![[m[0] + n[0] * 6.0, m[1] + n[1] * 6.0], [m[0] - n[0] * 6.0, m[1] - n[1] * 6.0]], false, width, color);
        }
        Head::Cross => {
            let m = back(4.0);
            let (a, b) = ([d[0] + d[1], d[1] - d[0]], [d[0] - d[1], d[1] + d[0]]);
            let k = 3.5 / std::f32::consts::SQRT_2;
            c.stroke(vec![[m[0] - a[0] * k, m[1] - a[1] * k], [m[0] + a[0] * k, m[1] + a[1] * k]], false, width, color);
            c.stroke(vec![[m[0] - b[0] * k, m[1] - b[1] * k], [m[0] + b[0] * k, m[1] + b[1] * k]], false, width, color);
        }
        Head::OnlyOne | Head::ZeroOrOne | Head::OneOrMore | Head::ZeroOrMore => crow(c, h, tip, d, width, color, paint),
    }
}

/// A crow's-foot cardinality at `tip`: a foot for many, a bar for one, a ring for zero, with the
/// inner mark (minimum) furthest from the entity.
fn crow(c: &mut Canvas, h: Head, tip: [f32; 2], d: [f32; 2], width: f32, color: Color, paint: &DiagramStyle) {
    let back = |by: f32| [tip[0] - d[0] * by, tip[1] - d[1] * by];
    let n = [-d[1], d[0]];
    let bar = |c: &mut Canvas, at: [f32; 2]| c.stroke(vec![[at[0] + n[0] * 6.0, at[1] + n[1] * 6.0], [at[0] - n[0] * 6.0, at[1] - n[1] * 6.0]], false, width, color);
    let many = matches!(h, Head::OneOrMore | Head::ZeroOrMore);
    if many {
        let heel = back(12.0);
        for side in [1.0, -1.0] {
            c.stroke(vec![heel, [tip[0] + n[0] * 6.5 * side, tip[1] + n[1] * 6.5 * side]], false, width, color);
        }
    } else {
        bar(c, back(5.0));
    }
    let inner = if many { 16.0 } else { 10.0 };
    match h {
        Head::OnlyOne | Head::OneOrMore => bar(c, back(inner)),
        _ => c.shape(ellipse(back(inner + 4.0), 4.0, 4.0), paint.surface, color, width),
    }
}

/// A loop off the node's right side; returns the left middle of where its label goes.
fn self_loop(
    c: &mut Canvas,
    e: &Edge,
    ctr: [f32; 2],
    size: [f32; 2],
    anchor_x: [f32; 2],
    paint: &DiagramStyle,
) -> [f32; 2] {
    let x = ctr[0] + size[0] / 2.0;
    let (a, b) = ([anchor_x[0], ctr[1] - size[1] / 4.0], [anchor_x[1], ctr[1] + size[1] / 4.0]);
    let mut path = [a, [x + 18.0, a[1] - 4.0], [x + 26.0, ctr[1]], [x + 18.0, b[1] + 4.0], b];
    let n = path.len();
    let (dir_end, dir_start) = (unit(path[n - 2], path[n - 1]), unit(path[1], path[0]));
    let (tip_end, tip_start) = (path[n - 1], path[0]);
    path[n - 1] = [tip_end[0] - dir_end[0] * inset(e.end), tip_end[1] - dir_end[1] * inset(e.end)];
    path[0] = [tip_start[0] - dir_start[0] * inset(e.start), tip_start[1] - dir_start[1] * inset(e.start)];
    connector(c, &[smooth(&path)], [(tip_start, dir_start), (tip_end, dir_end)], e, paint);
    [x + 30.0, ctr[1]]
}
