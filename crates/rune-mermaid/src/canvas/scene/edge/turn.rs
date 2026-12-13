//! One material coordinate along each routed span. Bends are offsets from its chord;
//! cuts and dashes are intervals on it. Only the moving pose needs to rebuild ink.
use std::f32::consts::TAU;

use super::{Op, Piece, Rect, Shape};
use crate::canvas::model::RouteInk;
use crate::canvas::model::cut::{dist, lerp, outside};

type Pt = [f32; 2];

fn sub(a: Pt, b: Pt) -> Pt { [a[0] - b[0], a[1] - b[1]] }
fn add(a: Pt, b: Pt) -> Pt { [a[0] + b[0], a[1] + b[1]] }
fn mul(a: Pt, t: f32) -> Pt { [a[0] * t, a[1] * t] }
fn angle([x, y]: Pt) -> f32 { y.atan2(x) }
fn unit(a: f32) -> Pt { [a.cos(), a.sin()] }
fn blend(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }
fn around(a: f32, b: f32, period: f32, t: f32) -> f32 {
    let d = b - a;
    a + (d - (d / period).round() * period) * t
}
fn place(p: Pt, [x, y, w, h]: Rect) -> Pt { [x + w * p[0], y + h * p[1]] }
fn local(p: Pt, [x, y, w, h]: Rect) -> Pt { [(p[0] - x) / w.max(1e-5), (p[1] - y) / h.max(1e-5)] }

/// Normalized arclength on the node's actual stroked outline, including round corners.
struct Rail(Vec<(f32, Pt)>);

impl Rail {
    fn new(node: &Piece, tip: Pt) -> Option<(Self, f32)> {
        let mut best = None;
        let mut error = f32::INFINITY;
        let bounds = [0.0, 0.0, node.size[0], node.size[1]];
        for op in &node.shape.ops {
            let Op::Stroke { points, closed: true, .. } = op else { continue };
            let Some(first) = points.first() else { continue };
            let mut path = vec![(0.0, local(*first, bounds))];
            let (mut len, mut at, mut nearest) = (0.0, 0.0, error);
            let mut a = *first;
            for &b in points.iter().skip(1).chain([first]) {
                let delta = sub(b, a);
                let gap = sub(tip, a);
                let d = dist(a, b);
                if d < 1e-5 {
                    continue;
                }
                let u = ((delta[0] * gap[0] + delta[1] * gap[1]) / (d * d)).clamp(0.0, 1.0);
                let miss = dist(tip, lerp(a, b, u));
                if miss < nearest {
                    nearest = miss;
                    at = len + d * u;
                }
                len += d;
                path.push((len, local(b, bounds)));
                a = b;
            }
            if nearest < error && len > 0.0 {
                error = nearest;
                for (s, _) in &mut path {
                    *s /= len;
                }
                best = Some((Self(path), at / len));
            }
        }
        best.filter(|_| error < 0.1)
    }

    fn point(&self, at: f32, frame: Rect) -> Pt { place(sample(&self.0, at.rem_euclid(1.0)), frame) }
}

fn sample(knots: &[(f32, Pt)], s: f32) -> Pt {
    let i = knots.partition_point(|k| k.0 < s).clamp(1, knots.len() - 1);
    let (a, p) = knots[i - 1];
    let (b, q) = knots[i];
    lerp(p, q, ((s - a) / (b - a).max(1e-7)).clamp(0.0, 1.0))
}

#[derive(PartialEq)]
struct Span {
    bend: Vec<(f32, Pt)>,
    ink: Vec<Pt>,
    length: f32,
    chord: Pt,
    slopes: [Pt; 2],
}

impl Span {
    fn new(ops: &[Op], a: Pt, b: Pt, dirs: [Pt; 2]) -> Self {
        let mut bend = vec![(0.0, a)];
        let mut ink = Vec::new();
        let mut length = 0.0;
        let mut push = |p: Pt| {
            let d = dist(bend.last().unwrap().1, p);
            if d > 1e-5 {
                length += d;
                bend.push((length, p));
            }
            length
        };
        for op in ops {
            if let Op::Stroke { points, .. } = op
                && let Some((&p, rest)) = points.split_first()
            {
                let start = push(p);
                let mut end = start;
                for &q in rest {
                    end = push(q);
                }
                ink.push([start, end]);
            }
        }
        push(b);
        if bend.len() == 1 {
            bend.push((1.0, b));
            length = 1.0;
        }
        let chord = sub(b, a);
        for (s, p) in &mut bend {
            *s /= length;
            *p = sub(*p, lerp(a, b, *s));
        }
        for span in &mut ink {
            *span = mul(*span, length.recip());
        }
        Self { bend, ink, length, chord, slopes: dirs.map(|d| mul(d, length)) }
    }

    fn mix(a: &Self, b: &Self, t: f32) -> Self {
        // The union retains every corner even for a straight → multi-bend route.
        let mut knots: Vec<_> = a.bend.iter().chain(&b.bend).map(|k| k.0).collect();
        knots.sort_unstable_by(f32::total_cmp);
        knots.dedup();
        let bend = knots.into_iter().map(|s| (s, lerp(sample(&a.bend, s), sample(&b.bend, s), t))).collect();
        let ink = (0..a.ink.len().max(b.ink.len()))
            .map(|i| {
                let range = |p: &Self| p.ink.get(i).copied().unwrap_or([1.0; 2]);
                lerp(range(a), range(b), t)
            })
            .collect();
        Self {
            bend,
            ink,
            length: blend(a.length, b.length, t),
            chord: lerp(a.chord, b.chord, t),
            slopes: [0, 1].map(|i| lerp(a.slopes[i], b.slopes[i], t)),
        }
    }

    fn draw(&self, out: &mut Shape, pen: &Op, [a, b]: [Pt; 2], dirs: [Pt; 2], scale: f32, cut: Option<(Rect, bool)>) {
        let ports = cut.map_or([true; 2], |(_, near)| [near, !near]);
        let Op::Stroke { width, cap, color, .. } = pen else { return };
        // Hermite endpoint correction. Zero at either settled layout. A two-point
        // stroke also bends into the port instead of approaching it backwards.
        let shift = sub(mul(self.chord, scale), sub(b, a));
        let [v, w] = [0, 1].map(|i| add(shift, mul(sub(mul(dirs[i], self.length), self.slopes[i]), scale)));
        let point = |u: f32| {
            let delta = add(mul(sample(&self.bend, u), scale), mul(lerp(v, mul(w, -1.0), u), u * (1.0 - u)));
            add(lerp(a, b, u), delta)
        };
        for &[lo, hi] in &self.ink {
            if hi <= lo {
                continue;
            }
            let mut points = vec![point(lo)];
            let first = self.bend.partition_point(|k| k.0 <= lo);
            let mut start = lo;
            for &(end, _) in self.bend[first..].iter().take_while(|k| k.0 < hi).chain([(hi, b)].iter()) {
                let n = ((end - start) * 16.0).ceil().clamp(1.0, 16.0) as usize;
                for i in 1..=n {
                    points.push(point(blend(start, end, i as f32 / n as f32)));
                }
                start = end;
            }
            // The renderer uses segments, not analytic derivatives. Keep the
            // terminal segment on the exact tangent inside the arrowhead.
            if points.len() > 2 {
                if ports[0] && lo == 0.0 {
                    points[1] = add(a, mul(dirs[0], dist(points[1], a)));
                }
                if ports[1] && hi == 1.0 {
                    let i = points.len() - 2;
                    points[i] = sub(b, mul(dirs[1], dist(points[i], b)));
                }
            }
            let mut stroke =
                |points| out.ops.push(Op::Stroke { points, closed: false, width: *width, cap: *cap, color: *color });
            if let Some((rect, _)) = cut {
                for run in outside(&points, rect) {
                    stroke(run);
                }
            } else {
                stroke(points);
            }
        }
    }
}

#[derive(PartialEq)]
pub(super) struct Pose {
    ports: Pt,
    angles: Pt,
    inset: Pt,
    cuts: Pt,
    spans: Vec<Span>,
    moving: bool,
}

fn label_box([x, y, w, h]: Rect, scale: f32) -> Rect {
    [x - 5.0 * scale, y - 3.0 * scale, w + 10.0 * scale, h + 6.0 * scale]
}

/// Carry the two cuts around the chip instead of through its text. Coordinates
/// increase clockwise from the top left, one unit per side.
fn cut_at([x, y]: Pt) -> f32 {
    if y.abs() < 1e-4 {
        x
    } else if x >= 1.0 - 1e-4 {
        1.0 + y
    } else if y >= 1.0 - 1e-4 {
        3.0 - x
    } else {
        4.0 - y
    }
}

fn cut_point(at: f32, gap: Rect) -> Pt {
    let s = at.rem_euclid(4.0);
    let p = if s < 1.0 {
        [s, 0.0]
    } else if s < 2.0 {
        [1.0, s - 1.0]
    } else if s < 3.0 {
        [3.0 - s, 1.0]
    } else {
        [0.0, 4.0 - s]
    };
    place(p, gap)
}

impl Pose {
    pub(super) fn mix(a: &Self, b: &Self, t: f32) -> Self {
        Self {
            ports: [0, 1].map(|i| around(a.ports[i], b.ports[i], 1.0, t)),
            angles: [0, 1].map(|i| around(a.angles[i], b.angles[i], TAU, t)),
            inset: lerp(a.inset, b.inset, t),
            cuts: [0, 1].map(|i| around(a.cuts[i], b.cuts[i], 4.0, t)),
            spans: a.spans.iter().zip(&b.spans).map(|(a, b)| Span::mix(a, b, t)).collect(),
            moving: true,
        }
    }
}

pub(super) struct Presenter {
    rails: [Rail; 2],
    route: RouteInk,
}

impl Presenter {
    pub(super) fn new(edge: &Piece, nodes: [&Piece; 2], ports: [Rect; 2], text: Option<Rect>) -> Option<(Self, Pose)> {
        let route = edge.route.as_deref()?;
        let [(a, d), (b, e)] = route.tips;
        let [start, end] = [0, 1].map(|i| {
            let p = ports[i];
            Rail::new(nodes[i], sub(route.tips[i].0, [p[0], p[1]]))
        });
        let (start, u) = start?;
        let (end, v) = end?;
        let [p, l, r, q] = route.joins;
        let ops = edge.shape.ops.get(..route.end_head.start)?;
        if !matches!(ops.first(), Some(Op::Stroke { .. })) {
            return None;
        }
        let (spans, cuts) = if let Some(tag) = text {
            let split = edge.far.as_ref()?.start;
            let gap = label_box(tag, 1.0);
            (
                vec![Span::new(&ops[..split], p, l, [mul(d, -1.0); 2]), Span::new(&ops[split..], r, q, [e; 2])],
                [l, r].map(|p| cut_at(local(p, gap))),
            )
        } else {
            (vec![Span::new(ops, p, q, [mul(d, -1.0), e])], [0.0; 2])
        };
        let pose = Pose {
            ports: [u, v],
            angles: [angle(d), angle(e)],
            inset: [dist(a, p), dist(b, q)],
            cuts,
            spans,
            moving: false,
        };
        Some((Self { rails: [start, end], route: route.clone() }, pose))
    }

    pub(super) fn draw(
        &self,
        pose: &Pose,
        shape: &Shape,
        out: &mut Shape,
        frames: [Rect; 2],
        fit: f32,
        tag: Option<(Rect, Rect)>,
    ) -> bool {
        if !pose.moving {
            return false;
        }
        let tips = [0, 1].map(|i| self.rails[i].point(pose.ports[i], frames[i]));
        let dirs = pose.angles.map(unit);
        let [p, q] = [0, 1].map(|i| sub(tips[i], mul(dirs[i], pose.inset[i] * fit)));
        let (d, e) = (mul(dirs[0], -1.0), dirs[1]);
        let pen = &shape.ops[0];
        if let Some((_, frame)) = tag {
            let gap = label_box(frame, fit);
            let [l, r] = pose.cuts.map(|s| cut_point(s, gap));
            let [x, y, w, h] = gap;
            let clip = [x, y, x + w, y + h];
            pose.spans[0].draw(out, pen, [p, l], [d; 2], fit, Some((clip, true)));
            pose.spans[1].draw(out, pen, [r, q], [e; 2], fit, Some((clip, false)));
        } else {
            pose.spans[0].draw(out, pen, [p, q], [d, e], fit, None);
        }
        let heads = self.route.end_head.clone();
        let stop = shape.ops.len() - usize::from(tag.is_some());
        for (i, range) in [(1, heads.clone()), (0, heads.end..stop)] {
            let (tip, dir) = self.route.tips[i];
            let (sin, cos) = (pose.angles[i] - angle(dir)).sin_cos();
            for op in &shape.ops[range] {
                let mut op = op.clone();
                let (Op::Fill { points, .. } | Op::Stroke { points, .. }) = &mut op else { continue };
                for p in points {
                    let [x, y] = sub(*p, tip);
                    *p = add(tips[i], mul([cos * x - sin * y, sin * x + cos * y], fit));
                }
                out.ops.push(op);
            }
        }
        if let Some((text, frame)) = tag {
            let mut chip = shape.ops.last().unwrap().clone();
            super::project(std::slice::from_mut(&mut chip), [text; 2], [frame; 2]);
            out.ops.push(chip);
        }
        true
    }
}
