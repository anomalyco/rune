//! A diagram's drawing split into the things it shows (each node, edge and frame), so the
//! finished scene keys each by what it is: a diagram streaming in brings each new node, edge and
//! frame in on its own while the ones already there glide to their new places, and a finished
//! diagram draws the same pieces at once.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{BuildHasherDefault, Hasher};

use crate::compat::Shape;

pub(crate) use super::model::{Kind, LabelKey, Piece};
use super::{Canvas, Op};
use crate::layout::draw::Edge;

const FX_MUL: u64 = 0xf135_7aea_2e62_a9c5;

/// Fast non-cryptographic hasher for internal `(from, to)` edge endpoint index pairs. Kept local
/// so `tools/mermaid-wasm` can compile `canvas/parts.rs` directly without depending on
/// `rune-core`.
#[derive(Default)]
struct PairHasher(u64);

impl Hasher for PairHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_add(u64::from(b)).wrapping_mul(FX_MUL);
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = self.0.wrapping_add(i as u64).wrapping_mul(FX_MUL);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

fn kind_prefix(kind: Kind) -> &'static str {
    match kind {
        Kind::Node => "n:",
        Kind::Edge => "e:",
        Kind::Frame => "g:",
    }
}

/// Number of base-10 ASCII digits required to format `value`.
#[inline]
fn decimal_len(value: usize) -> usize {
    (value.checked_ilog10().unwrap_or(0) + 1) as usize
}

/// Appends `value` formatted as base-10 ASCII digits via a stack buffer.
#[inline]
pub(super) fn push_usize(out: &mut String, mut value: usize) {
    const _: () = assert!(usize::BITS <= 64);
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.push_str(core::str::from_utf8(&buf[pos..]).unwrap_or(""));
}

#[inline]
fn joined_usize(head: &str, sep: &str, value: usize) -> String {
    let mut out = String::with_capacity(head.len() + sep.len() + decimal_len(value));
    out.push_str(head);
    out.push_str(sep);
    push_usize(&mut out, value);
    out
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
        let mut seen: HashMap<(usize, usize), usize, BuildHasherDefault<PairHasher>> =
            HashMap::with_capacity_and_hasher(edges.len(), BuildHasherDefault::default());
        let edges = edges
            .iter()
            .map(|e| {
                let n = seen.entry((e.from, e.to)).or_insert(0);
                *n += 1;
                let from = nodes.get(e.from);
                let to = nodes.get(e.to);
                let dup = *n - 1;
                let mut name = String::with_capacity(
                    from.map_or_else(|| 1 + decimal_len(e.from), String::len)
                        + 1
                        + to.map_or_else(|| 1 + decimal_len(e.to), String::len)
                        + if dup > 0 { 1 + decimal_len(dup) } else { 0 },
                );
                match from {
                    Some(s) => name.push_str(s),
                    None => {
                        name.push('#');
                        push_usize(&mut name, e.from);
                    }
                }
                name.push('>');
                match to {
                    Some(s) => name.push_str(s),
                    None => {
                        name.push('#');
                        push_usize(&mut name, e.to);
                    }
                }
                if dup > 0 {
                    name.push('~');
                    push_usize(&mut name, dup);
                }
                name
            })
            .collect();
        Names {
            nodes,
            edges,
            frames,
        }
    }

    fn key(&self, part: &Part) -> (String, Kind) {
        match part {
            Part::Index(k, i) => {
                let list = match k {
                    Kind::Node => &self.nodes,
                    Kind::Edge => &self.edges,
                    Kind::Frame => &self.frames,
                };
                let prefix = kind_prefix(*k);
                match list.get(*i) {
                    Some(name) => {
                        let mut key = String::with_capacity(prefix.len() + name.len());
                        key.push_str(prefix);
                        key.push_str(name);
                        (key, *k)
                    }
                    None => (joined_usize(prefix, "#", *i), *k),
                }
            }
            Part::Key(k, s) => {
                let prefix = kind_prefix(*k);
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
        self.names.key(part)
    }

    /// The part drawn now: the one the last [`Canvas::part`] named.
    pub(crate) fn current_part(&self) -> Option<Part> {
        self.marks.last().and_then(|m| m.2.clone())
    }

    /// The runs of drawing, in order: each run's part, its ops and its labels.
    pub(crate) fn runs(
        &self,
    ) -> Vec<(
        Option<&Part>,
        std::ops::Range<usize>,
        std::ops::Range<usize>,
    )> {
        let mut out = Vec::with_capacity(self.marks.len() + 1);
        let mut at = (0, 0, None);
        for (o, l, p) in self
            .marks
            .iter()
            .map(|(o, l, p)| (*o, *l, p.as_ref()))
            .chain([(self.ops.len(), self.labels.len(), None)])
        {
            if o > at.0 || l > at.1 {
                out.push((at.2, at.0..o, at.1..l));
            }
            at = (o, l, p);
        }
        out
    }
}

/// Splits `c`'s finished ops (already moved by `map`) into keyed pieces, and keys its labels by
/// the part each belongs to.
#[inline]
pub(crate) fn pieces(
    c: &Canvas,
    map: impl Fn([f32; 2]) -> [f32; 2],
    analytic: Option<crate::compat::shape::PathBudget>,
) -> (Vec<Piece>, Vec<LabelKey>) {
    pieces_inner(c, &map, analytic)
}

#[inline(never)]
fn pieces_inner(
    c: &Canvas,
    map: &dyn Fn([f32; 2]) -> [f32; 2],
    analytic: Option<crate::compat::shape::PathBudget>,
) -> (Vec<Piece>, Vec<LabelKey>) {
    let runs = c.runs();
    let mut pieces = Vec::with_capacity(runs.len());
    let mut label_keys = vec![(String::new(), None); c.labels.len()];
    // Keep SipHash because `run_key` embeds user-authored Mermaid IDs. Move each unique key into
    // `seen` once with its output piece slot (avoiding `clone()` and a second probe on unique
    // runs), then transfer it into `Piece::key` after the loop.
    let mut seen: HashMap<String, (usize, Option<usize>)> = HashMap::with_capacity(runs.len());
    let mut rest_labels = 0usize;
    let mut rest_runs = 0usize;
    let mut dash_budget = super::builder::MAX_SCENE_DASH_STEPS;
    let mut fill_labels = |labels: std::ops::Range<usize>, key: &str, kind: Option<Kind>| {
        for (j, i) in labels.enumerate() {
            label_keys[i] = match kind {
                Some(k) => (joined_usize(key, ".t", j), Some(k)),
                None => {
                    let idx = rest_labels;
                    rest_labels += 1;
                    (joined_usize("t", "", idx), None)
                }
            };
        }
    };
    for (part, ops, labels) in runs {
        let (run_key, kind) = match part {
            Some(p) => {
                let (key, kind) = c.part_key(p);
                (key, Some(kind))
            }
            None => {
                rest_runs += 1;
                let key = if rest_runs == 1 {
                    "shape".to_owned()
                } else {
                    joined_usize("shape", "", rest_runs)
                };
                (key, None)
            }
        };
        match seen.entry(run_key) {
            Entry::Occupied(mut entry) => {
                let n = entry.get().0;
                entry.get_mut().0 += 1;
                let key = joined_usize(entry.key(), "~", n);
                fill_labels(labels, &key, kind);
                if let Some(built) = piece(c, ops, key, kind, map, analytic, &mut dash_budget) {
                    pieces.push(built);
                }
            }
            Entry::Vacant(entry) => {
                fill_labels(labels, entry.key(), kind);
                let slot = piece(c, ops, String::new(), kind, map, analytic, &mut dash_budget).map(|built| {
                    let idx = pieces.len();
                    pieces.push(built);
                    idx
                });
                entry.insert((1, slot));
            }
        }
    }
    for (key, (_, slot)) in seen {
        if let Some(idx) = slot {
            pieces[idx].key = key;
        }
    }
    (pieces, label_keys)
}

fn piece(
    c: &Canvas,
    op_range: std::ops::Range<usize>,
    key: String,
    kind: Option<Kind>,
    map: &dyn Fn([f32; 2]) -> [f32; 2],
    analytic: Option<crate::compat::shape::PathBudget>,
    dash_budget: &mut usize,
) -> Option<Piece> {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut add = |p: [f32; 2], r: f32| {
        b = [
            b[0].min(p[0] - r),
            b[1].min(p[1] - r),
            b[2].max(p[0] + r),
            b[3].max(p[1] + r),
        ]
    };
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
            Op::Stroke { points, width, .. } => {
                points.iter().for_each(|&p| add(map(p), width / 2.0 + 1.0))
            }
        }
    }
    if b[0] > b[2] {
        return None;
    }
    let local = |p: [f32; 2]| {
        let q = map(p);
        [q[0] - b[0], q[1] - b[1]]
    };
    let (mut far, mut route) = c.routes.binary_search_by_key(&op_range.start, |(i, _, _)| *i)
        .ok().map(|i| {
            let (_, far, route) = &c.routes[i];
            let mut r = route.clone();
            r.tips = r.tips.map(|(p, d)| (local(p), d));
            r.joins = r.joins.map(local);
            (far.clone(), Some(Box::new(r)))
        }).unwrap_or_default();
    // Dashed strokes are stored as one `Canvas` op and expanded into multiple `Shape` ops below,
    // so remap route op-index ranges from `c.ops` offsets into `shape.ops` offsets.
    let track_ops = far.is_some() || route.is_some();
    let mut op_starts = if track_ops { Vec::with_capacity(op_range.len() + 1) } else { Vec::new() };
    let mut has_analytic = false;
    let mut shape = Shape::new();
    for idx in op_range {
        if track_ops {
            op_starts.push(shape.ops.len());
        }
        shape = match &c.ops[idx] {
            Op::Fill(points, color) => {
                if let Some(budget) = analytic
                    && let Some((origin, spec)) = c.op_path(idx)
                {
                    has_analytic = true;
                    shape.fill_diagram_path_at(spec.clone(), local(origin), *color, budget)
                } else if points.len() >= 3 {
                    shape.fill(points.iter().map(|&p| local(p)).collect::<Vec<_>>(), *color)
                } else {
                    shape
                }
            }
            op @ Op::Stroke { points, width, .. } => {
                if points.len() >= 2 && *width > 0.0 {
                    super::builder::push_stroke(shape, op, &local, dash_budget)
                } else {
                    shape
                }
            }
        };
    }
    if track_ops {
        op_starts.push(shape.ops.len());
        let last = op_starts.len() - 1;
        let remap = |r: std::ops::Range<usize>| op_starts[r.start.min(last)]..op_starts[r.end.min(last)];
        far = far.map(remap);
        if let Some(r) = route.as_mut() {
            r.end_head = remap(r.end_head.clone());
        }
    }
    let size = [(b[2] - b[0]).max(1.0), (b[3] - b[1]).max(1.0)];
    // Non-analytic pieces stretch with view_box so frames/lifelines glide when growing. Analytic
    // pieces omit view_box and apply uniform `El::scale` in `Piece::el` so pixel rounding never
    // introduces tiny non-uniform aspect skew against their curves.
    let shape = if has_analytic {
        shape
    } else {
        shape.view_box(size[0], size[1])
    };
    Some(Piece {
        key,
        kind,
        at: [b[0], b[1]],
        size,
        shape,
        far,
        route,
        analytic: has_analytic,
    })
}

#[cfg(all(test, feature = "ui"))]
#[path = "parts_tests.rs"]
mod tests;
