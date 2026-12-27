//! Edges on layered diagrams: each routed through [`Ctx`], broken where its label sits, with its
//! heads at both ends and a hover trace.

use std::ops::Range;

use crate::compat::{Align, Color, TextStyle};

use super::draw::{Edge, Head, Line};
use super::grid::{Grid, overlaps};
use super::layered::{LoopSide, LoopSlot, label_center, loop_span};
use super::route::{Ctx, Route};
use crate::canvas::model::cut::RunScratch;
use crate::canvas::parts::{Kind, Part};
use crate::canvas::{Canvas, Measured, arrowhead, bezier, diamond_head, dist, ellipse, over_color, rounded_rect, smooth, unit};
use crate::{DiagramStyle, adapt_stroke};

/// An arrowhead's length past its line's width, about Mermaid's 8 px marker.
const ARROW: f32 = 7.0;
/// Combined title and label-gap count at or below which [`edges`] scans linearly.
const CUT_SPATIAL_THRESHOLD: usize = 32;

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
    edges_mapped(c, ctx, edges, labels, backs, titles, flip, font, paint, None);
}

/// [`edges`], optionally mapping each local edge `i` to its original `(edge, from, to)` indices
/// for piece keys and hover traces when drawing an isolated subgraph scope.
#[allow(clippy::too_many_arguments)]
pub(crate) fn edges_mapped(c: &mut Canvas, ctx: &Ctx, edges: &[Edge], labels: &[Option<Measured>], backs: &[Color], titles: &[[f32; 4]], flip: bool, font: TextStyle, paint: &DiagramStyle, orig: Option<&[(usize, usize, usize)]>) {
    enum EdgePlan {
        Route(Route, Option<[f32; 4]>),
        SelfLoop(Option<([f32; 2], [f32; 4])>),
    }
    let plans: Vec<EdgePlan> = (0..edges.len())
        .map(|i| {
            let e = &edges[i];
            if ctx.placed.paths[i].len() > 1 {
                let r = ctx.route(i, flip, [inset(e.start), inset(e.end)]);
                let gap = labels[i].as_ref().zip(r.label).map(|(m, at)| {
                    let s = label_box(m);
                    [at[0] - s[0] / 2.0, at[1] - s[1] / 2.0, at[0] + s[0] / 2.0, at[1] + s[1] / 2.0]
                });
                EdgePlan::Route(r, gap)
            } else {
                let label = (e.line != Line::Invisible)
                    .then(|| ctx.placed.loops.get(i).copied().flatten().zip(labels[i].as_ref()))
                    .flatten()
                    .map(|(slot, m)| {
                        let b = label_box(m);
                        let at = label_center(ctx.screen(ctx.placed.centers[e.from]), ctx.sizes[e.from], slot, b);
                        (at, [at[0] - b[0] / 2.0, at[1] - b[1] / 2.0, at[0] + b[0] / 2.0, at[1] + b[1] / 2.0])
                    });
                EdgePlan::SelfLoop(label)
            }
        })
        .collect();
    let all_gaps: Vec<(usize, [f32; 4])> = plans
        .iter()
        .enumerate()
        .filter_map(|(j, p)| match p {
            EdgePlan::Route(_, gap) => gap.map(|g| (j, g)),
            EdgePlan::SelfLoop(label) => label.map(|(_, g)| (j, g)),
        })
        .collect();
    let has_routed = plans.iter().any(|p| matches!(p, EdgePlan::Route(..)));
    let mut cuts = CutIndex::new(titles, &all_gaps, has_routed);
    let mut scratch = RunScratch::default();
    for (i, (e, plan)) in edges.iter().zip(plans).enumerate() {
        let (part_idx, trace_from, trace_to) = orig.map_or((i, e.from, e.to), |m| m[i]);
        c.part(Some(Part::Index(Kind::Edge, part_idx)));
        let start = c.ops.len();
        let (color, _) = pen(e, paint);
        let back = backs.get(i).copied().unwrap_or(paint.surface);
        let mut lit_label = None;
        match plan {
            EdgePlan::SelfLoop(label) => {
                if e.line != Line::Invisible
                    && let Some(slot) = ctx.placed.loops.get(i).copied().flatten()
                {
                    let ctr = ctx.screen(ctx.placed.centers[e.from]);
                    let size = ctx.sizes[e.from];
                    let span = loop_span(slot.side, size);
                    let cross_ax = usize::from(matches!(slot.side, LoopSide::Right | LoopSide::Left));
                    let anchor = [
                        ctx.outline_at(e.from, slot.side, ctr[cross_ax] - span),
                        ctx.outline_at(e.from, slot.side, ctr[cross_ax] + span),
                    ];
                    self_loop(c, e, ctr, size, slot, span, anchor, paint);
                    if let (Some(m), Some((at, g))) = (&labels[i], label) {
                        lit_label = Some((c.labels.len(), g, back));
                        c.label(m, at, font, label_ink(paint), Align::Center);
                    }
                }
            }
            EdgePlan::Route(r, gap) => {
                let curve_box = r.curve.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
                    [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
                });
                // Cut the edge's own label first. Further cuts (titles and other labels)
                // and dash expansion must preserve which side of this gap owns each op.
                // When no obstacle hits `curve_box`, skip `RunScratch` and pass `r.curve` directly.
                let mut in_scratch = false;
                let (joins, mut split) = match gap {
                    Some(g) if overlaps(curve_box, g) => {
                        scratch.cut_single(&r.curve, g);
                        in_scratch = true;
                        let ranges = scratch.ranges();
                        let pts = scratch.pts();
                        // Keep the material joins before any other cuts or dashing.
                        let joins = match ranges {
                            [left, right] => {
                                let a = &pts[left.clone()];
                                let b = &pts[right.clone()];
                                Some([a[0], *a.last().unwrap(), b[0], *b.last().unwrap()])
                            }
                            _ => None,
                        };
                        (joins, (ranges.len() == 2).then_some(1))
                    }
                    _ => {
                        let joins = (gap.is_none() && !r.curve.is_empty()).then(|| {
                            let (a, b) = (r.curve[0], *r.curve.last().unwrap());
                            [a, a, b, b]
                        });
                        (joins, None)
                    }
                };
                cuts.for_each_hit(i, curve_box, |rect| {
                    if in_scratch {
                        scratch.cut_all(rect, &mut split);
                    } else {
                        scratch.cut_single(&r.curve, rect);
                        in_scratch = true;
                    }
                });
                let tips = [(r.tip_start, r.dir_start), (r.tip_end, r.dir_end)];
                let runs = if in_scratch {
                    Runs::Flat { pts: scratch.pts(), ranges: scratch.ranges() }
                } else {
                    Runs::OwnedOne(r.curve)
                };
                let (far, end_head) = draw_connector(c, runs, tips, e, paint, split);
                if let Some(joins) = joins && end_head.start > 0 {
                    let ink = crate::canvas::model::RouteInk { tips, end_head, joins };
                    c.routes.push((start, far, ink));
                }
                if let (Some(m), Some(at), Some(g)) = (&labels[i], r.label, gap) {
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
        c.trace(trace_from, trace_to, start, color, lit_label);
    }
    c.part(None);
}

/// Spatial index over subgraph `titles` (`0..titles.len()`) followed by edge label `gaps`
/// (`titles.len()..`), preserving exact ascending index order for sequential polyline cuts.
struct CutIndex<'a> {
    titles: &'a [[f32; 4]],
    gaps: &'a [(usize, [f32; 4])],
    grid: Option<Grid>,
    seen: Vec<u32>,
    stamp: u32,
    hits: Vec<usize>,
}

impl<'a> CutIndex<'a> {
    fn new(titles: &'a [[f32; 4]], gaps: &'a [(usize, [f32; 4])], has_routed: bool) -> Self {
        let len = titles.len() + gaps.len();
        let grid = if has_routed && len > CUT_SPATIAL_THRESHOLD {
            Grid::try_new_indexed(len, |idx| {
                if idx < titles.len() { titles[idx] } else { gaps[idx - titles.len()].1 }
            })
        } else {
            None
        };
        let seen = if grid.is_some() { vec![0; len] } else { Vec::new() };
        Self { titles, gaps, grid, seen, stamp: 0, hits: Vec::new() }
    }

    fn for_each_hit(&mut self, edge: usize, curve_box: [f32; 4], mut visit: impl FnMut([f32; 4])) {
        let valid_box = curve_box[0].is_finite()
            && curve_box[1].is_finite()
            && curve_box[2].is_finite()
            && curve_box[3].is_finite()
            && curve_box[0] <= curve_box[2]
            && curve_box[1] <= curve_box[3];
        if valid_box && let Some(grid) = &self.grid {
            let span = grid.query_span(curve_box);
            if span.entries == 0 {
                return;
            }
            if span.rows.saturating_add(span.entries) < self.seen.len() {
                self.hits.clear();
                self.stamp = self.stamp.wrapping_add(1);
                if self.stamp == 0 {
                    self.seen.fill(0);
                    self.stamp = 1;
                }
                let stamp = self.stamp;
                let title_len = self.titles.len();
                let titles = self.titles;
                let gaps = self.gaps;
                let seen = &mut self.seen;
                let hits = &mut self.hits;
                grid.query(curve_box, |idx| {
                    if seen[idx] == stamp {
                        return;
                    }
                    seen[idx] = stamp;
                    let rect = if idx < title_len {
                        titles[idx]
                    } else {
                        let (owner, r) = gaps[idx - title_len];
                        if owner == edge {
                            return;
                        }
                        r
                    };
                    if overlaps(curve_box, rect) {
                        hits.push(idx);
                    }
                });
                if hits.len() > 1 {
                    crate::sort::sort_usize(hits);
                }
                for &idx in &self.hits {
                    visit(if idx < title_len { titles[idx] } else { gaps[idx - title_len].1 });
                }
                return;
            }
        }
        for &rect in self.titles {
            if overlaps(curve_box, rect) {
                visit(rect);
            }
        }
        for &(owner, rect) in self.gaps {
            if owner != edge && overlaps(curve_box, rect) {
                visit(rect);
            }
        }
    }
}

#[cfg(test)]
pub(crate) use crate::canvas::model::cut::outside;

/// Draws `e` along `runs` (its curve, broken where a label sits) with its heads at `tips`
/// (`[start, end]`, each a tip and the unit direction it points).
pub(crate) fn connector(c: &mut Canvas, runs: &[Vec<[f32; 2]>], tips: [([f32; 2], [f32; 2]); 2], e: &Edge, paint: &DiagramStyle) {
    draw_connector(c, Runs::Vecs(runs), tips, e, paint, None);
}

/// Draws `e` along a single borrowed polyline `run` with its heads at `tips`, avoiding an extra
/// `Vec` wrapper when the caller already has a stack or flat slice.
pub(crate) fn connector_run(c: &mut Canvas, run: &[[f32; 2]], tips: [([f32; 2], [f32; 2]); 2], e: &Edge, paint: &DiagramStyle) {
    draw_connector(c, Runs::One(run), tips, e, paint, None);
}

enum Runs<'a> {
    One(&'a [[f32; 2]]),
    OwnedOne(Vec<[f32; 2]>),
    Flat { pts: &'a [[f32; 2]], ranges: &'a [Range<usize>] },
    Vecs(&'a [Vec<[f32; 2]>]),
}

fn push_run_slice(c: &mut Canvas, run: &[[f32; 2]], line: Line, width: f32, color: Color) {
    if line == Line::Dotted {
        c.dashed(run, width, color, 3.0, 3.0);
    } else if run.len() >= 2 {
        c.stroke(run.to_vec(), false, width, color);
    }
}

fn draw_connector(
    c: &mut Canvas, runs: Runs<'_>, tips: [([f32; 2], [f32; 2]); 2],
    e: &Edge, paint: &DiagramStyle, split: Option<usize>,
) -> (Option<Range<usize>>, Range<usize>) {
    if e.line == Line::Invisible { return (None, 0..0); }
    let start = c.ops.len();
    let (color, width) = pen(e, paint);
    let mut far = None;
    let count = match runs {
        Runs::One(run) => {
            if split == Some(0) {
                far = Some(0);
            }
            push_run_slice(c, run, e.line, width, color);
            1
        }
        Runs::OwnedOne(run) => {
            if split == Some(0) {
                far = Some(0);
            }
            if e.line == Line::Dotted {
                c.dashed(&run, width, color, 3.0, 3.0);
            } else {
                c.stroke(run, false, width, color);
            }
            1
        }
        Runs::Flat { pts, ranges } => {
            for (i, range) in ranges.iter().enumerate() {
                if split == Some(i) {
                    far = Some(c.ops.len() - start);
                }
                push_run_slice(c, &pts[range.clone()], e.line, width, color);
            }
            ranges.len()
        }
        Runs::Vecs(list) => {
            for (i, run) in list.iter().enumerate() {
                if split == Some(i) {
                    far = Some(c.ops.len() - start);
                }
                push_run_slice(c, run, e.line, width, color);
            }
            list.len()
        }
    };
    if split == Some(count) {
        far = Some(c.ops.len() - start);
    }
    let shaft = c.ops.len() - start;
    head(c, e.end, tips[1].0, tips[1].1, width, color, paint);
    let end = c.ops.len() - start;
    head(c, e.start, tips[0].0, tips[0].1, width, color, paint);
    (far.map(|first| first..end), shaft..end)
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

fn push_cubic(out: &mut Vec<[f32; 2]>, a: [f32; 2], c1: [f32; 2], c2: [f32; 2], b: [f32; 2]) {
    let len = dist(a, c1) + dist(c1, c2) + dist(c2, b);
    let steps = (len / 4.0).ceil().clamp(2.0, 48.0) as usize;
    for s in 1..=steps {
        out.push(bezier(a, c1, c2, b, s as f32 / steps as f32));
    }
}

/// A loop off `slot.side` of its node; unstacked loops (`offset == 0.0`) keep the 5-point smoothed
/// profile, while stacked loops (`offset > 0.0`) arch cleanly around inner loops along `slot.rail`.
fn self_loop(
    c: &mut Canvas,
    e: &Edge,
    ctr: [f32; 2],
    size: [f32; 2],
    slot: LoopSlot,
    span: f32,
    anchor: [f32; 2],
    paint: &DiagramStyle,
) {
    let (a, b, edge, horiz, sign) = match slot.side {
        LoopSide::Right => ([anchor[0], ctr[1] - span], [anchor[1], ctr[1] + span], ctr[0] + size[0] / 2.0, true, 1.0),
        LoopSide::Left => ([anchor[0], ctr[1] - span], [anchor[1], ctr[1] + span], ctr[0] - size[0] / 2.0, true, -1.0),
        LoopSide::Bottom => ([ctr[0] - span, anchor[0]], [ctr[0] + span, anchor[1]], ctr[1] + size[1] / 2.0, false, 1.0),
        LoopSide::Top => ([ctr[0] - span, anchor[0]], [ctr[0] + span, anchor[1]], ctr[1] - size[1] / 2.0, false, -1.0),
    };
    let pt = |out: f32, cross: f32| {
        if horiz { [edge + sign * out, ctr[1] + cross] } else { [ctr[0] + cross, edge + sign * out] }
    };
    let (curve, tips) = if slot.offset == 0.0 {
        let mut path = [a, pt(18.0, -span - 4.0), pt(26.0, 0.0), pt(18.0, span + 4.0), b];
        let (dir_start, dir_end) = (unit(path[1], path[0]), unit(path[3], path[4]));
        let (tip_start, tip_end) = (path[0], path[4]);
        path[0] = [tip_start[0] - dir_start[0] * inset(e.start), tip_start[1] - dir_start[1] * inset(e.start)];
        path[4] = [tip_end[0] - dir_end[0] * inset(e.end), tip_end[1] - dir_end[1] * inset(e.end)];
        (smooth(&path), [(tip_start, dir_start), (tip_end, dir_end)])
    } else {
        let tip = slot.offset + 26.0;
        let knee = 14.0_f32;
        let r = slot.rail.min(12.0).min((tip - knee).max(0.0));
        let flat = 22.0_f32.min(tip - r);
        let (k0, k1) = (pt(knee, -slot.rail), pt(knee, slot.rail));
        let (f0, f1) = (pt(flat, -slot.rail), pt(flat, slot.rail));
        let (dir_start, dir_end) = (unit(k0, a), unit(k1, b));
        let start = [a[0] - dir_start[0] * inset(e.start), a[1] - dir_start[1] * inset(e.start)];
        let end = [b[0] - dir_end[0] * inset(e.end), b[1] - dir_end[1] * inset(e.end)];
        let (t0, apex, t1) = (pt(tip - r, -slot.rail), pt(tip, 0.0), pt(tip - r, slot.rail));
        let mut curve = vec![start];
        push_cubic(&mut curve, start, k0, k0, f0);
        if tip - r > flat {
            curve.push(t0);
        }
        push_cubic(&mut curve, t0, pt(tip, -slot.rail), pt(tip, -r), apex);
        push_cubic(&mut curve, apex, pt(tip, r), pt(tip, slot.rail), t1);
        if tip - r > flat {
            curve.push(f1);
        }
        push_cubic(&mut curve, f1, k1, k1, end);
        (curve, [(a, dir_start), (b, dir_end)])
    };
    connector(c, &[curve], tips, e, paint);
}
