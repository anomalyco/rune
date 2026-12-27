//! What hovering a flowchart or state diagram lights up. Each node keeps its outline as a region
//! and each edge a copy of its drawing in the hover colour, its label's index and a backing for
//! it. The finished scene puts a hover group over every node that shows its edges and their
//! labels (and with [`Hover::Neighbours`] the outlines they reach), and a chain of hover groups
//! along every edge and over its label that show that edge and its label. Hover groups light by
//! their rectangles alone, so an edge's rectangles are cut back from every node's box and a node
//! under the pointer always wins.

use std::collections::HashMap;
use std::fmt::Write;

use crate::compat::{Color, LineCap, Shape};

use super::parts::{Kind, Names, Part};
use super::{Canvas, Op, dist, lerp, rounded_rect};
use crate::layout::grid::Grid;
use crate::layout::layered::Csr;

pub(crate) use super::model::{Hover, Spot};

/// How far either side of an edge's line the pointer lights it, in points.
pub(crate) const EDGE_SLOP: f32 = 8.0;
/// The most rectangles one edge's line is split into, and in a whole diagram.
const EDGE_HITS: usize = 16;
const ALL_EDGE_HITS: usize = 1200;
/// Node-box count at or below which [`BoxIndex`] scans linearly without heap allocations.
const BOX_SPATIAL_THRESHOLD: usize = 16;
/// Minimum trace count with non-empty lines before building a [`Grid`] pays off over scanning.
const MIN_INDEXED_TRACES: usize = 4;
const EMPTY_BOUNDS: ([f32; 2], [f32; 2]) = ([f32::MAX; 2], [f32::MIN; 2]);

#[derive(Clone, Copy)]
struct RegionSlot {
    start: u32,
    len: u32,
    bounds: ([f32; 2], [f32; 2]),
}

impl Default for RegionSlot {
    fn default() -> Self {
        Self {
            start: 0,
            len: 0,
            bounds: EMPTY_BOUNDS,
        }
    }
}

/// Flat CSR store of per-node hover outlines indexed by node id, caching each outline's pre-map
/// bounding box so [`Canvas::hovers`] reads it without rescanning the outline points.
#[derive(Default)]
pub(crate) struct Regions {
    pts: Vec<[f32; 2]>,
    slots: Vec<RegionSlot>,
}

impl Regions {
    fn set(&mut self, i: usize, outline: Vec<[f32; 2]>) {
        if self.slots.len() <= i {
            self.slots.resize(i + 1, RegionSlot::default());
        }
        if outline.is_empty() {
            self.slots[i] = RegionSlot::default();
            return;
        }
        let start = u32::try_from(self.pts.len()).expect("canvas region points exceed u32::MAX");
        let len = u32::try_from(outline.len()).expect("canvas region outline exceeds u32::MAX");
        let box_bounds = bounds(&outline);
        if self.pts.is_empty() {
            self.pts = outline;
        } else {
            self.pts.extend_from_slice(&outline);
        }
        self.slots[i] = RegionSlot {
            start,
            len,
            bounds: box_bounds,
        };
    }

    #[inline]
    fn slice(&self, slot: RegionSlot) -> &[[f32; 2]] {
        let start = slot.start as usize;
        &self.pts[start..start + slot.len as usize]
    }

    #[inline]
    fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    fn get(&self, i: usize) -> Option<&[[f32; 2]]> {
        self.slots.get(i).map(|&slot| self.slice(slot))
    }

    #[inline]
    fn bounds(&self, i: usize) -> ([f32; 2], [f32; 2]) {
        self.slots[i].bounds
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &[[f32; 2]]> {
        self.slots.iter().map(move |&slot| self.slice(slot))
    }
}

impl std::ops::Index<usize> for Regions {
    type Output = [[f32; 2]];

    #[inline]
    fn index(&self, i: usize) -> &Self::Output {
        self.slice(self.slots[i])
    }
}

pub(crate) struct Trace {
    pub ends: (usize, usize),
    /// The edge it is, as its piece is keyed.
    pub part: Option<Part>,
    pub ops: Vec<Op>,
    /// The line as drawn, for its hit rectangles.
    pub line: Vec<[f32; 2]>,
    /// Its label's index in [`Canvas::labels`] and its box, `[x0, y0, x1, y1]`.
    pub label: Option<(usize, [f32; 4])>,
}

impl Canvas {
    /// Node `i` drawn as `outline`: hovering it lights up its traces.
    pub(crate) fn region(&mut self, i: usize, outline: Vec<[f32; 2]>) {
        if self.hover.is_none() {
            return;
        }
        self.regions.set(i, outline);
    }

    /// The ops drawn since `start` are the edge `from` → `to`: keeps a copy with every `line`
    /// colour turned to the hover colour, a little heavier, for hovering either end or the edge.
    /// `label` is the label drawn with it (its index in [`Canvas::labels`] and box) and the colour
    /// behind it, which its lit backing covers before tinting.
    pub(crate) fn trace(
        &mut self,
        from: usize,
        to: usize,
        start: usize,
        line: Color,
        label: Option<(usize, [f32; 4], Color)>,
    ) {
        let Some((_, lit)) = self.hover else { return };
        let mut path = Vec::new();
        let mut ops: Vec<Op> = self.ops[start..]
            .iter()
            .map(|op| match op {
                Op::Fill(p, c) if *c == line => Op::Fill(p.clone(), lit),
                Op::Stroke {
                    points,
                    closed,
                    width,
                    cap,
                    color,
                    dash,
                } if *color == line => {
                    if !closed {
                        path.extend_from_slice(points);
                    }
                    Op::Stroke {
                        points: points.clone(),
                        closed: *closed,
                        width: width + 0.5,
                        cap: *cap,
                        color: lit,
                        dash: *dash,
                    }
                }
                op => op.clone(),
            })
            .collect();
        if let Some((_, g, back)) = label {
            let pill = rounded_rect(g[0], g[1], g[2], g[3], 4.0);
            ops.push(Op::Fill(pill.clone(), back));
            ops.push(Op::Fill(
                pill.clone(),
                Color {
                    a: lit.a * 0.14,
                    ..lit
                },
            ));
            ops.push(Op::Stroke {
                points: pill,
                closed: true,
                width: 1.0,
                cap: LineCap::Round,
                color: lit,
                dash: None,
            });
        }
        let part = self.current_part();
        self.traces.push(Trace {
            ends: (from, to),
            part,
            ops,
            line: path,
            label: label.map(|(i, g, _)| (i, g)),
        });
    }

    /// Every hover group, edges first so a node's lit drawing lands over theirs.
    pub(crate) fn hovers(
        &self,
        map: impl Fn([f32; 2]) -> [f32; 2],
        paint: impl Fn(Shape, &Op) -> Shape,
    ) -> Vec<Spot> {
        let Some((reach, lit)) = self.hover else {
            return Vec::new();
        };
        let drawn = |v: usize| self.regions.get(v).is_some_and(|r| r.len() >= 3);
        let rect = |lo: [f32; 2], hi: [f32; 2]| {
            let (a, z) = (map(lo), map(hi));
            [a[0], a[1], z[0] - a[0], z[1] - a[1]]
        };
        let boxes: Vec<[f32; 4]> = if self.traces.is_empty() {
            Vec::new()
        } else {
            (0..self.regions.len())
                .filter(|&v| drawn(v))
                .map(|v| {
                    let (lo, hi) = self.regions.bounds(v);
                    rect(lo, hi)
                })
                .collect()
        };
        let mut spots = Vec::with_capacity(self.traces.len() * 2 + self.regions.len());
        // Keep SipHash because hover keys embed user-authored Mermaid IDs. Format into a reused
        // buffer so duplicates never clone, and move each unique node key into `spots` at the end.
        let mut seen: HashMap<String, (usize, Option<usize>)> =
            HashMap::with_capacity(self.traces.len() + self.regions.len());
        let mut key_buf = String::new();
        let mut line: Vec<[f32; 2]> = Vec::new();
        let mut pts: Vec<[f32; 2]> = Vec::new();
        let mut hits: Vec<[f32; 4]> = Vec::new();
        let index_boxes = boxes.len() > BOX_SPATIAL_THRESHOLD
            && self
                .traces
                .iter()
                .filter(|t| !t.line.is_empty())
                .take(MIN_INDEXED_TRACES)
                .count()
                == MIN_INDEXED_TRACES;
        let mut box_index = BoxIndex::new(&boxes, index_boxes);
        let mut near_boxes: Vec<[f32; 4]> = Vec::new();
        let mut budget = ALL_EDGE_HITS;
        for (k, t) in self.traces.iter().enumerate() {
            let fallback = Part::Index(Kind::Edge, k);
            intern_hover_key(
                &self.names,
                &mut seen,
                t.part.as_ref().unwrap_or(&fallback),
                &mut key_buf,
                None,
            );
            if budget == 0 && t.label.is_none() {
                continue;
            }
            let shape = t.ops.iter().fold(Shape::new(), &paint);
            let labels: Vec<usize> = t.label.iter().map(|l| l.0).collect();
            if budget > 0 {
                line.clear();
                line.extend(t.line.iter().map(|&p| map(p)));
                line_hits_into(&line, EDGE_SLOP, &mut pts, &mut hits);
                if !hits.is_empty() && !boxes.is_empty() {
                    let candidates = match hits_bounds(&hits, boxes.len()) {
                        Some(aabb) => {
                            box_index.collect(aabb, &mut near_boxes);
                            near_boxes.as_slice()
                        }
                        None => boxes.as_slice(),
                    };
                    if !candidates.is_empty() {
                        hits = cut_away(hits, candidates);
                    }
                }
                hits.truncate(budget);
                budget -= hits.len();
                for (j, &r) in hits.iter().enumerate() {
                    spots.push(Spot {
                        key: format!("{key_buf}.{j}"),
                        rect: r,
                        lit: shape.clone(),
                        labels: labels.clone(),
                    });
                }
            }
            if let Some((_, g)) = t.label {
                spots.push(Spot {
                    key: format!("{key_buf}.t"),
                    rect: rect([g[0], g[1]], [g[2], g[3]]),
                    lit: shape,
                    labels,
                });
            }
        }
        let regions = self.regions.len();
        let by_node: Csr<usize> = Csr::build(regions, |w| {
            for (ti, t) in self.traces.iter().enumerate() {
                if t.ends.0 < regions {
                    w.push(t.ends.0, ti);
                }
                if t.ends.1 != t.ends.0 && t.ends.1 < regions {
                    w.push(t.ends.1, ti);
                }
            }
        });
        let mut near: Vec<usize> = Vec::new();
        let mut ring = Op::Stroke {
            points: Vec::new(),
            closed: true,
            width: 1.0,
            cap: LineCap::Round,
            color: lit,
            dash: None,
        };
        for v in (0..regions).filter(|&v| drawn(v)) {
            let trace_indices = &by_node[v];
            if trace_indices.is_empty() {
                continue;
            }
            let mut shape = trace_indices
                .iter()
                .flat_map(|&ti| &self.traces[ti].ops)
                .fold(Shape::new(), &paint);
            if reach == Hover::Neighbours {
                near.clear();
                for &ti in trace_indices {
                    let (a, b) = self.traces[ti].ends;
                    if drawn(a) {
                        near.push(a);
                    }
                    if drawn(b) {
                        near.push(b);
                    }
                }
                crate::sort::sort_usize(&mut near);
                near.dedup();
                for &u in &near {
                    if let Op::Stroke { points, .. } = &mut ring {
                        points.clear();
                        points.extend_from_slice(&self.regions[u]);
                    }
                    shape = paint(shape, &ring);
                }
            }
            let (lo, hi) = self.regions.bounds(v);
            let labels = trace_indices
                .iter()
                .filter_map(|&ti| self.traces[ti].label.map(|l| l.0))
                .collect();
            let unique = intern_hover_key(
                &self.names,
                &mut seen,
                &Part::Index(Kind::Node, v),
                &mut key_buf,
                Some(spots.len()),
            );
            let key = if unique { String::new() } else { key_buf.clone() };
            spots.push(Spot {
                key,
                rect: rect(lo, hi),
                lit: shape,
                labels,
            });
        }
        for (key, (_, slot)) in seen {
            if let Some(idx) = slot {
                spots[idx].key = key;
            }
        }
        spots
    }
}

fn kind_prefix(kind: Kind) -> &'static str {
    match kind {
        Kind::Node => "n:",
        Kind::Edge => "e:",
        Kind::Frame => "g:",
    }
}

/// Formats `hover:<part_key>` directly into `buf`, matching [`Canvas::part_key`] without
/// allocating an intermediate key `String`.
fn write_hover_key(names: &Names, part: &Part, buf: &mut String) {
    buf.clear();
    buf.push_str("hover:");
    match part {
        Part::Index(k, i) => {
            buf.push_str(kind_prefix(*k));
            let list = match k {
                Kind::Node => &names.nodes,
                Kind::Edge => &names.edges,
                Kind::Frame => &names.frames,
            };
            match list.get(*i) {
                Some(name) => buf.push_str(name),
                None => {
                    write!(buf, "#{i}").ok();
                }
            }
        }
        Part::Key(k, s) => {
            buf.push_str(kind_prefix(*k));
            buf.push_str(s);
        }
    }
}

/// Deduplicates `part`'s hover key inside `buf`, returning `true` when the base key was newly
/// inserted into `seen` (with optional output `slot` for later transfer into `spots`).
fn intern_hover_key(
    names: &Names,
    seen: &mut HashMap<String, (usize, Option<usize>)>,
    part: &Part,
    buf: &mut String,
    slot: Option<usize>,
) -> bool {
    write_hover_key(names, part, buf);
    if let Some((n, _)) = seen.get_mut(buf.as_str()) {
        *n += 1;
        write!(buf, "~{}", *n - 1).ok();
        return false;
    }
    seen.insert(buf.clone(), (1, slot));
    true
}

fn bounds(pts: &[[f32; 2]]) -> ([f32; 2], [f32; 2]) {
    pts.iter().fold(EMPTY_BOUNDS, |(lo, hi), p| {
        (
            [lo[0].min(p[0]), lo[1].min(p[1])],
            [hi[0].max(p[0]), hi[1].max(p[1])],
        )
    })
}

/// Conservative `[x0, y0, x1, y1]` envelope covering every rectangle in `hits` across up to
/// `node_count` sequential cuts in [`cut_away`]. Returns `None` when any edge is non-finite,
/// a rectangle is inverted, or the rounding margin cannot stay within `f32` range so the caller
/// skips culling and tests every node box.
fn hits_bounds(hits: &[[f32; 4]], node_count: usize) -> Option<[f32; 4]> {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for r in hits {
        let (rx0, ry0, rx1, ry1) = (r[0], r[1], r[0] + r[2], r[1] + r[3]);
        if !rx0.is_finite()
            || !ry0.is_finite()
            || !rx1.is_finite()
            || !ry1.is_finite()
            || rx1 < rx0
            || ry1 < ry0
        {
            return None;
        }
        x0 = x0.min(rx0);
        y0 = y0.min(ry0);
        x1 = x1.max(rx1);
        y1 = y1.max(ry1);
    }
    if x0 > x1 || y0 > y1 {
        return None;
    }
    let span_x = f64::from(x1) - f64::from(x0);
    let span_y = f64::from(y1) - f64::from(y0);
    let factor = 2.0 * (node_count as f64 + 1.0) * f64::from(f32::EPSILON);
    if factor >= 0.25 {
        return None;
    }
    // Lower edges (`x0`, `y0`) only move upward during cuts, and left/top cuts cannot raise `x1`
    // or `y1` past `rx0 + rw`. Right/bottom cuts compute `nx1 + (x1 - nx1)` in `f32`, which can
    // round above `x1` by up to `~f32::EPSILON * scale` per cut; pad `x1`/`y1` in `f64` so no
    // downstream node box can be falsely culled.
    let scale_x = span_x.max(f64::from(x0).abs()).max(f64::from(x1).abs());
    let scale_y = span_y.max(f64::from(y0).abs()).max(f64::from(y1).abs());
    let hi_x = ((f64::from(x1) + factor * scale_x + f64::from(f32::MIN_POSITIVE)) as f32).next_up();
    let hi_y = ((f64::from(y1) + factor * scale_y + f64::from(f32::MIN_POSITIVE)) as f32).next_up();
    if !hi_x.is_finite()
        || !hi_y.is_finite()
        || (f64::from(hi_x) - f64::from(x0)) > f64::from(f32::MAX)
        || (f64::from(hi_y) - f64::from(y0)) > f64::from(f32::MAX)
    {
        return None;
    }
    Some([x0, y0, hi_x, hi_y])
}

/// Spatial index over rendered node boxes (`[x, y, w, h]`), preserving exact ascending box order
/// for sequential non-commutative cuts in [`cut_away`].
struct BoxIndex<'a> {
    boxes: &'a [[f32; 4]],
    grid: Option<Grid>,
    seen: Vec<u32>,
    stamp: u32,
    hits: Vec<usize>,
}

impl<'a> BoxIndex<'a> {
    fn new(boxes: &'a [[f32; 4]], enable: bool) -> Self {
        let grid = if enable && boxes.len() > BOX_SPATIAL_THRESHOLD {
            Grid::try_new_indexed(boxes.len(), |idx| {
                let n = boxes[idx];
                [n[0], n[1], n[0] + n[2], n[1] + n[3]]
            })
        } else {
            None
        };
        let seen = if grid.is_some() {
            vec![0; boxes.len()]
        } else {
            Vec::new()
        };
        Self {
            boxes,
            grid,
            seen,
            stamp: 0,
            hits: Vec::new(),
        }
    }

    /// Fills `out` with the exact same boxes in the exact same order as [`collect_overlapping`].
    fn collect(&mut self, aabb: [f32; 4], out: &mut Vec<[f32; 4]>) {
        let valid = aabb[0].is_finite()
            && aabb[1].is_finite()
            && aabb[2].is_finite()
            && aabb[3].is_finite()
            && aabb[0] <= aabb[2]
            && aabb[1] <= aabb[3];
        if valid && let Some(grid) = &self.grid {
            let span = grid.query_span(aabb);
            if span.entries == 0 {
                out.clear();
                return;
            }
            if span.rows.saturating_add(span.entries) < self.boxes.len() {
                self.hits.clear();
                self.stamp = self.stamp.wrapping_add(1);
                if self.stamp == 0 {
                    self.seen.fill(0);
                    self.stamp = 1;
                }
                let [x0, y0, x1, y1] = aabb;
                let stamp = self.stamp;
                let boxes = self.boxes;
                let seen = &mut self.seen;
                let hits = &mut self.hits;
                grid.query(aabb, |idx| {
                    if seen[idx] == stamp {
                        return;
                    }
                    seen[idx] = stamp;
                    let n = boxes[idx];
                    let (nx0, ny0, nx1, ny1) = (n[0], n[1], n[0] + n[2], n[1] + n[3]);
                    if nx0 < x1 && nx1 > x0 && ny0 < y1 && ny1 > y0 {
                        hits.push(idx);
                    }
                });
                if hits.len() > 1 {
                    crate::sort::sort_usize(hits);
                }
                out.clear();
                out.extend(self.hits.iter().map(|&idx| boxes[idx]));
                return;
            }
        }
        collect_overlapping(self.boxes, aabb, out);
    }
}

/// Fills `out` with every box in `boxes` (preserving order) that is not guaranteed disjoint from
/// `aabb` (`[x0, y0, x1, y1]`). Boxes with any non-finite edge are kept so `NaN`/infinite
/// coordinates follow [`cut_away`]'s exact comparison semantics.
fn collect_overlapping(boxes: &[[f32; 4]], aabb: [f32; 4], out: &mut Vec<[f32; 4]>) {
    out.clear();
    let [x0, y0, x1, y1] = aabb;
    for &n in boxes {
        let (nx0, ny0, nx1, ny1) = (n[0], n[1], n[0] + n[2], n[1] + n[3]);
        let disjoint = nx0.is_finite()
            && ny0.is_finite()
            && nx1.is_finite()
            && ny1.is_finite()
            && (nx0 >= x1 || nx1 <= x0 || ny0 >= y1 || ny1 <= y0);
        if !disjoint {
            out.push(n);
        }
    }
}

/// Reuses `pts` and `out` to emit rectangles (`[x, y, w, h]`) covering `line` to `slop` either
/// side: a run along it grows while its box stays thin, so straight runs take one rectangle and
/// curves a few; at most [`EDGE_HITS`].
fn line_hits_into(
    line: &[[f32; 2]],
    slop: f32,
    pts: &mut Vec<[f32; 2]>,
    out: &mut Vec<[f32; 4]>,
) {
    pts.clear();
    out.clear();
    // Points at most a few points apart, so a long diagonal splits too.
    for w in line.windows(2) {
        let n = (dist(w[0], w[1]) / 4.0).ceil().clamp(1.0, 200.0) as usize;
        pts.reserve(n);
        pts.extend((0..n).map(|i| lerp(w[0], w[1], i as f32 / n as f32)));
    }
    pts.extend(line.last());
    pts.retain(|p| p[0].is_finite() && p[1].is_finite());
    if pts.is_empty() {
        return;
    }
    let mut thin = slop;
    out.reserve(EDGE_HITS + 1);
    loop {
        out.clear();
        let (mut lo, mut hi) = (pts[0], pts[0]);
        for w in pts.windows(2) {
            let p = w[1];
            let (nlo, nhi) = (
                [lo[0].min(p[0]), lo[1].min(p[1])],
                [hi[0].max(p[0]), hi[1].max(p[1])],
            );
            if (nhi[0] - nlo[0]).min(nhi[1] - nlo[1]) > thin {
                out.push([
                    lo[0] - slop,
                    lo[1] - slop,
                    hi[0] - lo[0] + 2.0 * slop,
                    hi[1] - lo[1] + 2.0 * slop,
                ]);
                (lo, hi) = (
                    [w[0][0].min(p[0]), w[0][1].min(p[1])],
                    [w[0][0].max(p[0]), w[0][1].max(p[1])],
                );
            } else {
                (lo, hi) = (nlo, nhi);
            }
        }
        out.push([
            lo[0] - slop,
            lo[1] - slop,
            hi[0] - lo[0] + 2.0 * slop,
            hi[1] - lo[1] + 2.0 * slop,
        ]);
        if out.len() <= EDGE_HITS || thin > 4096.0 {
            return;
        }
        thin *= 2.0;
    }
}

#[cfg(test)]
/// Rectangles (`[x, y, w, h]`) covering `line` to `slop` either side: a run along it grows while
/// its box stays thin, so straight runs take one rectangle and curves a few; at most [`EDGE_HITS`].
pub(crate) fn line_hits(line: &[[f32; 2]], slop: f32) -> Vec<[f32; 4]> {
    let mut pts = Vec::new();
    let mut out = Vec::new();
    line_hits_into(line, slop, &mut pts, &mut out);
    out
}

/// `hits` with every part over one of `nodes` cut away in place, keeping the biggest side left of
/// each cut and dropping what gets too small to aim at.
pub(crate) fn cut_away(mut hits: Vec<[f32; 4]>, nodes: &[[f32; 4]]) -> Vec<[f32; 4]> {
    hits.retain_mut(|r| {
        let Some(kept) = nodes.iter().try_fold(*r, |r, n| {
            let (x0, y0, x1, y1) = (r[0], r[1], r[0] + r[2], r[1] + r[3]);
            let (nx0, ny0, nx1, ny1) = (n[0], n[1], n[0] + n[2], n[1] + n[3]);
            if nx0 >= x1 || nx1 <= x0 || ny0 >= y1 || ny1 <= y0 {
                return Some(r);
            }
            let sides = [
                [x0, y0, nx0 - x0, r[3]],
                [nx1, y0, x1 - nx1, r[3]],
                [x0, y0, r[2], ny0 - y0],
                [x0, ny1, r[2], y1 - ny1],
            ];
            sides
                .into_iter()
                .filter(|s| s[2] >= 4.0 && s[3] >= 4.0)
                .max_by(|a, b| (a[2] * a[3]).total_cmp(&(b[2] * b[3])))
        }) else {
            return false;
        };
        *r = kept;
        true
    });
    hits
}

#[cfg(all(test, feature = "ui"))]
#[path = "hover_tests.rs"]
mod tests;
