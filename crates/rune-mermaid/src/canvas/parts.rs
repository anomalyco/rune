//! A diagram's drawing split into the things it shows (each node, edge and frame), so the
//! finished scene keys each by what it is: a diagram streaming in brings each new node, edge and
//! frame in on its own while the ones already there glide to their new places, and a finished
//! diagram draws the same pieces at once.

use std::collections::HashMap;
use std::fmt::Write;

use rune::{Shape, Transition, canvas};

use super::{Canvas, Op};
use crate::layout::draw::Edge;

/// What a run of drawing is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A node, a participant, a note: fades and grows in.
    Node,
    /// A connector or message: draws on from its source to its target.
    Edge,
    /// A subgraph, a frame, a band, lifelines: fades in.
    Frame,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Kind::Node => "n:",
            Kind::Edge => "e:",
            Kind::Frame => "g:",
        }
    }

    /// How a piece of this kind enters while its diagram streams in.
    pub(crate) fn enter(self) -> Transition {
        match self {
            Kind::Node => Transition::scale(0.96),
            Kind::Edge => Transition::draw(),
            Kind::Frame => Transition::opacity(),
        }
    }

    /// How a label of this kind enters: an edge's after its line is under way.
    pub(crate) fn label_enter(self) -> (Transition, f32) {
        match self {
            Kind::Node => (Transition::scale(0.96), 0.0),
            Kind::Edge => (Transition::opacity(), 0.12),
            Kind::Frame => (Transition::opacity(), 0.0),
        }
    }
}

/// Which thing a run of drawing belongs to: the `i`th of its kind (named by [`Names`], so a
/// flowchart node keeps its key when nodes before it come and go), or one named outright.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Index(Kind, usize),
    Key(Kind, String),
}

/// What the `i`th node, edge and frame are called (its Mermaid id). Unnamed ones go by index.
#[derive(Clone, Default)]
pub(crate) struct Names {
    pub nodes: Vec<String>,
    pub edges: Vec<String>,
    pub frames: Vec<String>,
}

impl Names {
    /// Nodes and frames named as given, edges by their ends' names (`A>B`, then `A>B~1` for a
    /// second edge between the same two).
    pub(crate) fn new(nodes: Vec<String>, edges: &[Edge], frames: Vec<String>) -> Names {
        let mut seen: HashMap<(usize, usize), usize> = HashMap::with_capacity(edges.len());
        let edges = edges
            .iter()
            .map(|e| {
                let n = seen.entry((e.from, e.to)).or_insert(0);
                *n += 1;
                // Known ends copy their names; an unknown end writes `#<index>` (rarely more than 8).
                let end_len = |i: usize| nodes.get(i).map_or(8, String::len);
                let mut name = String::with_capacity(end_len(e.from) + 1 + end_len(e.to) + if *n > 1 { 4 } else { 0 });
                match nodes.get(e.from) {
                    Some(s) => name.push_str(s),
                    None => {
                        write!(name, "#{}", e.from).ok();
                    }
                }
                name.push('>');
                match nodes.get(e.to) {
                    Some(s) => name.push_str(s),
                    None => {
                        write!(name, "#{}", e.to).ok();
                    }
                }
                if *n > 1 {
                    write!(name, "~{}", *n - 1).ok();
                }
                name
            })
            .collect();
        Names { nodes, edges, frames }
    }

    fn key(&self, part: &Part) -> (String, Kind) {
        match part {
            Part::Index(k, i) => {
                let list = match k {
                    Kind::Node => &self.nodes,
                    Kind::Edge => &self.edges,
                    Kind::Frame => &self.frames,
                };
                let prefix = k.prefix();
                let found = list.get(*i);
                let mut key = String::with_capacity(prefix.len() + found.map_or(8, String::len));
                key.push_str(prefix);
                match found {
                    Some(name) => key.push_str(name),
                    None => {
                        write!(key, "#{i}").ok();
                    }
                }
                (key, *k)
            }
            Part::Key(k, s) => {
                let prefix = k.prefix();
                let mut key = String::with_capacity(prefix.len() + s.len());
                key.push_str(prefix);
                key.push_str(s);
                (key, *k)
            }
        }
    }
}

/// Where a part starts: the first op and label drawn for it (`None`: drawing that is no part).
pub(crate) type Mark = (usize, usize, Option<Part>);

impl Canvas {
    /// What is drawn from here on belongs to `part`, until the next call (`None` ends it).
    pub(crate) fn part(&mut self, part: Option<Part>) {
        self.marks.push((self.ops.len(), self.labels.len(), part));
    }

    /// What `part` is keyed by, in its pieces and its hover groups alike.
    pub(crate) fn part_key(&self, part: &Part) -> (String, Kind) {
        let (mut key, kind) = self.names.key(part);
        // Turned on its side, every edge takes a new route: a diagram streaming in glides its
        // nodes to their new places and draws its edges on afresh, rather than bending the old
        // lines into the new ones.
        if self.turned && kind == Kind::Edge {
            key.push_str("|v");
        }
        (key, kind)
    }

    /// The part drawn now: the one the last [`Canvas::part`] named.
    pub(crate) fn current_part(&self) -> Option<Part> {
        self.marks.last().and_then(|m| m.2.clone())
    }

    /// The runs of drawing, in order: each run's part, its ops and its labels.
    pub(crate) fn runs(&self) -> Vec<(Option<&Part>, std::ops::Range<usize>, std::ops::Range<usize>)> {
        let mut out = Vec::with_capacity(self.marks.len() + 1);
        let mut at = (0, 0, None);
        for (o, l, p) in self.marks.iter().map(|(o, l, p)| (*o, *l, p.as_ref())).chain([(self.ops.len(), self.labels.len(), None)]) {
            if o > at.0 || l > at.1 {
                out.push((at.2, at.0..o, at.1..l));
            }
            at = (o, l, p);
        }
        out
    }
}

/// One keyed piece of a finished scene: its own shape, placed at `at` and `size` big, in the
/// diagram's finished points.
pub(crate) struct Piece {
    pub key: String,
    pub kind: Option<Kind>,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub shape: Shape,
    /// True when `shape` carries at least one opt-in `Op::FillDiagram` (scaled uniformly via
    /// `El::scale` instead of stretched through `view_box` so rounded layout pixels never skew
    /// the uniform scale test).
    pub analytic: bool,
}

/// Each label's key and kind, beside [`super::Scene::labels`].
pub(crate) type LabelKey = (String, Option<Kind>);

/// Splits `c`'s finished ops (already moved by `map`) into keyed pieces, and keys its labels by
/// the part each belongs to.
pub(crate) fn pieces(
    c: &Canvas,
    map: impl Fn([f32; 2]) -> [f32; 2],
    analytic: Option<rune::shape::PathBudget>,
) -> (Vec<Piece>, Vec<LabelKey>) {
    let runs = c.runs();
    let mut pieces = Vec::with_capacity(runs.len());
    let mut label_keys = vec![(String::new(), None); c.labels.len()];
    let mut seen: HashMap<String, usize> = HashMap::with_capacity(runs.len());
    let mut rest_labels = 0;
    let mut rest_runs = 0;
    for (part, ops, labels) in runs {
        let (mut run_key, kind) = match part {
            Some(p) => {
                let (key, kind) = c.part_key(p);
                (key, Some(kind))
            }
            None => {
                rest_runs += 1;
                (if rest_runs == 1 { "shape".to_owned() } else { format!("shape{rest_runs}") }, None)
            }
        };
        let n = if let Some(n) = seen.get_mut(&run_key) {
            let prev = *n;
            *n += 1;
            prev
        } else {
            seen.insert(run_key.clone(), 1);
            0
        };
        if n > 0 {
            write!(run_key, "~{n}").ok();
        }
        for (j, i) in labels.enumerate() {
            label_keys[i] = match kind {
                Some(k) => (format!("{run_key}.t{j}"), Some(k)),
                None => {
                    rest_labels += 1;
                    (format!("t{}", rest_labels - 1), None)
                }
            };
        }
        if let Some(piece) = piece(c, ops, run_key, kind, &map, analytic) {
            pieces.push(piece);
        }
    }
    (pieces, label_keys)
}

fn piece(
    c: &Canvas,
    op_range: std::ops::Range<usize>,
    key: String,
    kind: Option<Kind>,
    map: &impl Fn([f32; 2]) -> [f32; 2],
    analytic: Option<rune::shape::PathBudget>,
) -> Option<Piece> {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut add = |p: [f32; 2], r: f32| b = [b[0].min(p[0] - r), b[1].min(p[1] - r), b[2].max(p[0] + r), b[3].max(p[1] + r)];
    for idx in op_range.clone() {
        match &c.ops[idx] {
            Op::Fill(points, _) => {
                points.iter().for_each(|&p| add(map(p), 0.0));
                if analytic.is_some()
                    && let Some((origin, spec)) = c.op_path(idx)
                    && let Some([bx0, by0, bx1, by1]) = spec.bounds()
                {
                    add(map([origin[0] + bx0, origin[1] + by0]), 0.0);
                    add(map([origin[0] + bx1, origin[1] + by1]), 0.0);
                }
            }
            // A point beyond the stroke's half width for its round caps and antialiasing.
            Op::Stroke { points, width, .. } => points.iter().for_each(|&p| add(map(p), width / 2.0 + 1.0)),
        }
    }
    if b[0] > b[2] {
        return None;
    }
    let local = |p: [f32; 2]| {
        let q = map(p);
        [q[0] - b[0], q[1] - b[1]]
    };
    let mut has_analytic = false;
    let mut shape = Shape::new();
    for idx in op_range {
        shape = match &c.ops[idx] {
            Op::Fill(points, color) => {
                if let Some(budget) = analytic
                    && let Some((origin, spec)) = c.op_path(idx)
                {
                    has_analytic = true;
                    shape.fill_diagram_path_at(spec.clone(), local(origin), *color, budget)
                } else {
                    shape.fill(points.iter().map(|&p| local(p)).collect::<Vec<_>>(), *color)
                }
            }
            Op::Stroke { points, closed, width, cap, color } => {
                shape.stroke_with(points.iter().map(|&p| local(p)).collect::<Vec<_>>(), *closed, *width, *cap, *color)
            }
        };
    }
    let size = [(b[2] - b[0]).max(1.0), (b[3] - b[1]).max(1.0)];
    // Non-analytic pieces stretch with view_box so frames/lifelines glide when growing. Analytic
    // pieces omit view_box and apply uniform `El::scale` in `Piece::el` so pixel rounding never
    // introduces tiny non-uniform aspect skew against their curves.
    let shape = if has_analytic { shape } else { shape.view_box(size[0], size[1]) };
    Some(Piece { key, kind, at: [b[0], b[1]], size, shape, analytic: has_analytic })
}

impl Piece {
    /// Placed by offset, not layout: a reply's growth row snaps the layout of what it holds,
    /// but an offset still springs, so a piece glides to its new place there too.
    pub(crate) fn el(&self, streaming: bool, scale: f32) -> rune::El {
        let enter = match self.kind {
            Some(k) if streaming => k.enter(),
            None if streaming => Transition::opacity(),
            _ => Transition::none(),
        };
        if self.analytic {
            let mut shape = self.shape.clone();
            let scaled = scale.is_finite() && scale > 1.0e-4 && (scale - 1.0).abs() > 1.0e-6;
            if scaled {
                // Non-analytic `view_box` pieces keep stroke widths in points (`sc == 1.0`); divide
                // out `scale` here so node borders match edge widths at fit shrink while still
                // scaling proportionally under any outer viewer zoom.
                let inv = 1.0 / scale;
                for op in &mut shape.ops {
                    if let rune::shape::Op::Stroke { width, .. } = op {
                        *width *= inv;
                    }
                }
            }
            let mut node = canvas(shape)
                .key(self.key.clone())
                .absolute(0.0, 0.0)
                .offset(self.at[0] * scale, self.at[1] * scale)
                .size(self.size[0], self.size[1])
                .origin(0.0, 0.0)
                .transition(enter);
            if scaled {
                node = node.scale(scale);
            }
            return node;
        }
        canvas(self.shape.clone()).key(self.key.clone()).absolute(0.0, 0.0).offset(self.at[0] * scale, self.at[1] * scale).size(self.size[0] * scale, self.size[1] * scale).transition(enter)
    }
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
