//! One material coordinate along each routed span. Bends are offsets from its chord;
//! cuts and dashes are intervals on it. Only the moving pose needs to rebuild ink.
use std::f32::consts::TAU;

use super::{Op, Piece, Rect, Shape};
use crate::canvas::model::RouteInk;
use crate::canvas::model::cut::{RunScratch, dist, lerp};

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
#[derive(PartialEq)]
struct Rail {
    knots: Vec<(f32, Pt)>,
    size: Pt,
}

impl Rail {
    fn new(node: &Piece, tip: Pt) -> Option<(Self, f32)> {
        let mut best = None;
        let mut perimeter = 0.0;
        let bounds = [0.0, 0.0, node.size[0], node.size[1]];
        for op in &node.shape.ops {
            let Op::Stroke { points, closed: true, .. } = op else { continue };
            let Some(first) = points.first() else { continue };
            let mut knots = Vec::with_capacity(points.len() + 1);
            knots.push((0.0, local(*first, bounds)));
            let mut len = 0.0;
            let mut a = *first;
            for &b in points.iter().skip(1).chain([first]) {
                let d = dist(a, b);
                if d > 1e-5 {
                    len += d;
                    knots.push((len, local(b, bounds)));
                    a = b;
                }
            }
            // A cylinder lid can coincide with the port more precisely
            // than the coarser outside arc. Of the strokes touching that
            // port, keep the longest; stacked sheets paint the front last.
            if len == 0.0 || len < perimeter - 1e-4 { continue; }
            for (s, _) in &mut knots { *s /= len; }
            let rail = Self { knots, size: node.size };
            let (miss, at) = rail.nearest(local(tip, bounds));
            if miss < 0.1 {
                perimeter = len;
                best = Some((rail, at));
            }
        }
        best
    }

    fn nearest(&self, p: Pt) -> (f32, f32) {
        let points = |[x, y]: Pt| [x * self.size[0], y * self.size[1]];
        let mut best = (f32::INFINITY, 0.0);
        for w in self.knots.windows(2) {
            let [(s, a), (t, b)] = [w[0], w[1]];
            let [x, y] = points(sub(b, a));
            let [u, v] = points(sub(p, a));
            let f = ((u * x + v * y) / (x * x + y * y).max(1e-10)).clamp(0.0, 1.0);
            let d = dist([u, v], [x * f, y * f]);
            if d < best.0 { best = (d, blend(s, t, f)); }
        }
        best
    }

    fn point(&self, at: f32) -> Pt { sample(&self.knots, at.rem_euclid(1.0)) }
}

#[derive(PartialEq)]
struct Port {
    rail: std::rc::Rc<Rail>,
    at: f32,
}

impl Port {
    fn mix(&self, goal: &Self, t: f32) -> Self {
        // Wrapping a node changes the fraction of its perimeter occupied by
        // each side. Rebase the current point before sliding on the new rail.
        let start = if self.rail == goal.rail {
            self.at
        } else {
            goal.rail.nearest(self.rail.point(self.at)).1
        };
        Self { rail: goal.rail.clone(), at: around(start, goal.at, 1.0, t) }
    }

    fn point(&self, frame: Rect) -> Pt { place(self.rail.point(self.at), frame) }
}

fn sample(knots: &[(f32, Pt)], s: f32) -> Pt {
    let i = knots.partition_point(|k| k.0 < s).clamp(1, knots.len() - 1);
    let (a, p) = knots[i - 1];
    let (b, q) = knots[i];
    lerp(p, q, ((s - a) / (b - a).max(1e-7)).clamp(0.0, 1.0))
}

const STEPS: usize = 64;

#[derive(PartialEq)]
struct Span {
    bend: [Pt; STEPS + 1],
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
        // Keep material positions in a fixed basis. Mixing a retargeted
        // span never needs the union of all its ancestors' bend locations.
        let chord = sub(b, a);
        let bend = std::array::from_fn(|i| {
            if i == 0 || i == STEPS { return [0.0; 2]; }
            let t = i as f32 / STEPS as f32;
            sub(sample(&bend, t * length), lerp(a, b, t))
        });
        for span in &mut ink {
            // Division, not multiplication by a reciprocal: the final
            // solid run must end at exactly 1, including after a retarget.
            *span = span.map(|s| s / length);
        }
        Self { bend, ink, length, chord, slopes: dirs.map(|d| mul(d, length)) }
    }

    /// Match different run counts by splitting existing ink, not by
    /// growing a zero-length stroke at the arrow. The new gap opens
    /// inside a run and both ports keep a substantial terminal segment.
    fn run(&self, i: usize, count: usize) -> Pt {
        let n = self.ink.len();
        if n == count { return self.ink[i]; }
        if n == 0 { return [1.0; 2]; }
        let j = i * n / count;
        let start = (j * count).div_ceil(n);
        let end = ((j + 1) * count).div_ceil(n);
        let [lo, hi] = self.ink[j];
        let at = |k| {
            if k == start { lo }
            else if k == end { hi }
            else { blend(lo, hi, (k - start) as f32 / (end - start) as f32) }
        };
        [at(i), at(i + 1)]
    }

    fn mix(a: &Self, b: &Self, t: f32) -> Self {
        let bend = std::array::from_fn(|i| lerp(a.bend[i], b.bend[i], t));
        let count = a.ink.len().max(b.ink.len());
        let ink = (0..count).map(|i| lerp(a.run(i, count), b.run(i, count), t)).collect();
        Self {
            bend,
            ink,
            length: blend(a.length, b.length, t),
            chord: lerp(a.chord, b.chord, t),
            slopes: [0, 1].map(|i| lerp(a.slopes[i], b.slopes[i], t)),
        }
    }

    #[cfg(test)]
    fn draw(&self, out: &mut Shape, pen: &Op, [a, b]: [Pt; 2], dirs: [Pt; 2], scale: f32, cut: Option<(Rect, bool)>) {
        let mut scratch = RunScratch::default();
        self.draw_into(out, pen, [a, b], dirs, scale, cut.map(|(rect, near)| (rect, near, &mut scratch)));
    }

    fn draw_into(
        &self,
        out: &mut Shape,
        pen: &Op,
        [a, b]: [Pt; 2],
        dirs: [Pt; 2],
        scale: f32,
        mut cut: Option<(Rect, bool, &mut RunScratch)>,
    ) {
        let ports = cut.as_ref().map_or([true; 2], |c| [c.1, !c.1]);
        let Op::Stroke { width, cap, color, .. } = pen else { return };
        // Hermite endpoint correction. Zero at either settled layout. A two-point
        // stroke also bends into the port instead of approaching it backwards.
        let shift = sub(mul(self.chord, scale), sub(b, a));
        let [v, w] = [0, 1].map(|i| add(shift, mul(sub(mul(dirs[i], self.length), self.slopes[i]), scale)));
        let point = |u: f32| {
            if u <= 0.0 { return a; }
            if u >= 1.0 { return b; }
            let at = u * STEPS as f32;
            let i = at as usize;
            let bend = lerp(self.bend[i], self.bend[i + 1], at - i as f32);
            let delta = add(mul(bend, scale), mul(lerp(v, mul(w, -1.0), u), u * (1.0 - u)));
            add(lerp(a, b, u), delta)
        };
        let mut buf = [[0.0; 2]; STEPS + 1];
        for &[lo, hi] in &self.ink {
            if hi <= lo {
                continue;
            }
            // Subdivide inside each run. A knot adjacent to its end must
            // never leave a microscopic final segment for tangent locking.
            let start_port = ports[0] && lo == 0.0;
            let end_port = ports[1] && hi == 1.0;
            let min = 1 + usize::from(start_port) + usize::from(end_port);
            let steps = (((hi - lo) * STEPS as f32).ceil() as usize).clamp(min, STEPS);
            let points = &mut buf[..=steps];
            points[0] = point(lo);
            for i in 1..steps {
                points[i] = point(blend(lo, hi, i as f32 / steps as f32));
            }
            points[steps] = point(hi);
            // The renderer uses the terminal segment, not the derivative.
            if start_port {
                points[1] = add(a, mul(dirs[0], dist(points[1], a)));
            }
            if end_port {
                points[steps - 1] = sub(b, mul(dirs[1], dist(points[steps - 1], b)));
            }
            let mut stroke =
                |points| out.ops.push(Op::Stroke { points, closed: false, width: *width, cap: *cap, color: *color });
            if let Some((rect, _, scratch)) = &mut cut {
                let rect = *rect;
                let safe_bound = f32::MAX * 0.25;
                let mut bounds = [points[0][0], points[0][1], points[0][0], points[0][1]];
                let mut safe = rect.iter().all(|v| v.abs() <= safe_bound);
                for &[x, y] in points.iter() {
                    safe &= x.abs() <= safe_bound && y.abs() <= safe_bound;
                    bounds[0] = bounds[0].min(x);
                    bounds[1] = bounds[1].min(y);
                    bounds[2] = bounds[2].max(x);
                    bounds[3] = bounds[3].max(y);
                }
                let miss = bounds[2] < rect[0] || bounds[0] > rect[2] || bounds[3] < rect[1] || bounds[1] > rect[3];
                if safe && miss {
                    stroke(points.to_vec());
                } else {
                    scratch.cut_single(points, rect);
                    let cut_pts = scratch.pts();
                    for range in scratch.ranges() {
                        stroke(cut_pts[range.clone()].to_vec());
                    }
                }
            } else {
                stroke(points.to_vec());
            }
        }
    }
}

#[derive(PartialEq)]
pub(super) struct Pose {
    ports: [Port; 2],
    angles: Pt,
    inset: Pt,
    cuts: Pt,
    spans: Vec<Span>,
}

pub(super) fn label_box([x, y, w, h]: Rect, scale: f32) -> Rect {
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
            ports: [0, 1].map(|i| a.ports[i].mix(&b.ports[i], t)),
            angles: [0, 1].map(|i| around(a.angles[i], b.angles[i], TAU, t)),
            inset: lerp(a.inset, b.inset, t),
            cuts: [0, 1].map(|i| around(a.cuts[i], b.cuts[i], 4.0, t)),
            spans: a.spans.iter().zip(&b.spans).map(|(a, b)| Span::mix(a, b, t)).collect(),
        }
    }
}

pub(super) struct Presenter {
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
            ports: [Port { rail: start.into(), at: u }, Port { rail: end.into(), at: v }],
            angles: [angle(d), angle(e)],
            inset: [dist(a, p), dist(b, q)],
            cuts,
            spans,
        };
        Some((Self { route: route.clone() }, pose))
    }

    pub(super) fn draw(
        &self,
        pose: &Pose,
        shape: &Shape,
        out: &mut Shape,
        frames: [Rect; 2],
        fit: f32,
        tag: Option<Rect>,
    ) {
        let tips = [0, 1].map(|i| pose.ports[i].point(frames[i]));
        let dirs = pose.angles.map(unit);
        let [p, q] = [0, 1].map(|i| sub(tips[i], mul(dirs[i], pose.inset[i] * fit)));
        let (d, e) = (mul(dirs[0], -1.0), dirs[1]);
        let pen = &shape.ops[0];
        if let Some(frame) = tag {
            let gap = label_box(frame, fit);
            let [l, r] = pose.cuts.map(|s| cut_point(s, gap));
            let [x, y, w, h] = gap;
            let clip = [x, y, x + w, y + h];
            let mut scratch = RunScratch::default();
            pose.spans[0].draw_into(out, pen, [p, l], [d; 2], fit, Some((clip, true, &mut scratch)));
            pose.spans[1].draw_into(out, pen, [r, q], [e; 2], fit, Some((clip, false, &mut scratch)));
        } else {
            pose.spans[0].draw_into(out, pen, [p, q], [d, e], fit, None);
        }
        let heads = self.route.end_head.clone();
        for (i, range) in [(1, heads.clone()), (0, heads.end..shape.ops.len())] {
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
    }
}

#[cfg(test)]
#[path = "turn_tests.rs"]
mod tests;
