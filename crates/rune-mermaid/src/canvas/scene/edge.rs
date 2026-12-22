//! Keep the routed path, including each arrowhead, attached to moving node ports.
use std::collections::HashMap;

use rune::{El, Shape, shape::Op};

use super::Piece;

mod turn;

/// Borrowed node-map key avoiding per-probe `format!("n:{id}")` allocations while preserving
/// `std::collections::HashMap` (SipHash) over user-authored Mermaid IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum NodeLookupKey<'a> {
    /// A `"n:<base>"` (`false`) or `"n:<base>|v"` (`true`) node piece key.
    Node(&'a str, bool),
    /// Any node-piece key without the `"n:"` prefix (for example, wire-decoded scenes).
    Raw(&'a str),
}

/// Splits `"n:<base>[|v]"` into its base slice and whether it ended with `"|v"`.
#[inline]
pub(super) fn parse_node_key(key: &str) -> Option<(&str, bool)> {
    let rest = key.strip_prefix("n:")?;
    Some(match rest.strip_suffix("|v") {
        Some(base) => (base, true),
        None => (rest, false),
    })
}

/// Converts a full node-piece key into a lossless [`NodeLookupKey`].
#[inline]
pub(super) fn node_lookup_key(key: &str) -> NodeLookupKey<'_> {
    match parse_node_key(key) {
        Some((base, turned)) => NodeLookupKey::Node(base, turned),
        None => NodeLookupKey::Raw(key),
    }
}

#[inline]
fn get_node<'a, 'q>(
    nodes: &HashMap<NodeLookupKey<'q>, &'a Piece>,
    key: NodeLookupKey<'q>,
) -> Option<&'a Piece> {
    nodes.get(&key).copied()
}

/// Looks up `"n:{id}"`, falling back to `"n:{id}|v"` when `turned` is true, without allocating.
#[inline]
pub(super) fn lookup_node<'a>(
    nodes: &HashMap<NodeLookupKey<'_>, &'a Piece>,
    id: &str,
    turned: bool,
) -> Option<&'a Piece> {
    // A literal ID ending in `"|v"` is stored as `Node(base, true)` under `"n:{base}|v"`,
    // while its turned key `"n:{id}|v"` strips one `"|v"` to `Node(id, true)`.
    let plain = match id.strip_suffix("|v") {
        Some(base) => NodeLookupKey::Node(base, true),
        None => NodeLookupKey::Node(id, false),
    };
    if let Some(piece) = get_node(nodes, plain) {
        return Some(piece);
    }
    if turned {
        return get_node(nodes, NodeLookupKey::Node(id, true));
    }
    None
}

/// Formats `"{key}.chip"` into a 32-byte stack buffer when `key` is at most 27 UTF-8 bytes.
#[inline]
pub(super) fn fmt_chip_key<'a>(key: &str, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    const SUFFIX: &[u8] = b".chip";
    if key.len() > buf.len() - SUFFIX.len() {
        return None;
    }
    let n = key.len() + SUFFIX.len();
    buf[..key.len()].copy_from_slice(key.as_bytes());
    buf[key.len()..n].copy_from_slice(SUFFIX);
    core::str::from_utf8(&buf[..n]).ok()
}

fn strip_turned(key: &str) -> (&str, bool) {
    if let Some(base) = key.strip_suffix("|v") {
        return (base, true);
    }
    if let Some((prefix, run)) = key.rsplit_once('~')
        && run.parse::<usize>().is_ok()
        && let Some(base) = prefix.strip_suffix("|v")
    {
        return (base, true);
    }
    (key, false)
}

pub(super) fn resolve_ends<'a>(
    edge_key: &str,
    nodes: &HashMap<NodeLookupKey<'_>, &'a Piece>,
) -> Option<[&'a Piece; 2]> {
    // Names::new gives parallel edges a `~N` suffix, Canvas::part_key adds `|v` on turned
    // horizontal flowcharts, and pieces() adds `~N` to extra runs. Prefer a literal destination
    // id before stripping trailing numeric `~N` suffixes so a node id containing `~` still resolves.
    let (rest, turned) = strip_turned(edge_key.strip_prefix("e:")?);
    let (a, mut b) = rest.split_once('>')?;
    let from = lookup_node(nodes, a, turned)?;
    let to = loop {
        if let Some(n) = lookup_node(nodes, b, turned) {
            break Some(n);
        }
        let Some((id, n)) = b.rsplit_once('~') else { break None };
        if n.parse::<usize>().is_err() {
            break None;
        }
        b = id;
    }?;
    Some([from, to])
}

type Rect = [f32; 4];

pub(super) const UNIT: &str = "fit-unit";

fn distance([x, y]: [f32; 2], [l, t, w, h]: Rect) -> f32 {
    let dx = (l - x).max(x - l - w).max(0.0);
    let dy = (t - y).max(y - t - h).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// The router leaves a chip at the end of each labelled connector for
/// static drawing and export. Cards paint those chips in a separate
/// pass: above every route, below every word (even a neighbouring label).
pub(super) struct Tag {
    frame: Rect,
    chip: Option<(Rect, Shape)>,
}

impl Tag {
    pub(super) fn new(l: &super::Label) -> Self {
        // Include the text element's one point of slack on either side.
        Self { frame: [l.at[0] - 1.0, l.at[1], l.size[0] + 2.0, l.size[1]], chip: None }
    }

    fn take_chip(&mut self, shape: &mut Shape, at: [f32; 2]) -> Rect {
        let [x, y, w, h] = self.frame;
        let local = [x - at[0], y - at[1], w, h];
        if matches!(shape.ops.last(), Some(Op::Fill { .. })) {
            let mut chip = Shape::new();
            chip.ops.push(shape.ops.pop().unwrap());
            self.chip = Some((local, chip));
        }
        local
    }

    pub(super) fn paper(self, key: &str, scale: f32, size: [f32; 2]) -> Option<El> {
        let (local, chip) = self.chip?;
        // Only the text springs. Like the cut, the chip reads its presented
        // frame, including the lane offset and scale, without rounding again.
        let mut buf = [0u8; 32];
        let chip_el = match fmt_chip_key(key, &mut buf) {
            Some(chip_key) => rune::el().key(chip_key),
            None => rune::el().key(format!("{key}.chip")),
        };
        Some(chip_el
            .absolute(0.0, 0.0).size(size[0], size[1])
            .pixel_snap(false).a11y_hidden()
            .shape_between([key.to_owned(), UNIT.into()], move |frames, mut out| {
                let [label, unit] = frames.unwrap_or_else(|| [self.frame.map(|v| v * scale), [scale; 4]]);
                let paper = |[x, y, w, h]: Rect, k: f32| [x - 4.0 * k, y - 2.0 * k, w + 8.0 * k, h + 4.0 * k];
                out.clone_from(&chip);
                map_points(&mut out.ops, box_map(paper(local, 1.0), paper(label, unit[2])));
                out
            }))
    }
}

/// Each route is one ordered draw. Sample its two ports and, when the router cut a
/// gap, its text box in the same frame, all relative to the full edge canvas.
pub(super) fn linked(
    el: El,
    edge: &Piece,
    nodes: &HashMap<NodeLookupKey<'_>, &Piece>,
    label: Option<&mut Tag>,
    scale: f32,
) -> El {
    let ends = resolve_ends(&edge.key, nodes);
    // The router emits a chip for a labelled path even if the line missed
    // the gap. Self loops and sequence messages have no such trailing fill.
    let tagged = edge.far.is_some() || ends.is_some_and(|[a, b]| a.key != b.key);
    if ends.is_none() && !tagged { return el; }
    let el = el.pixel_snap(false);
    let mut shape = edge.shape.clone();
    let text = label.filter(|_| tagged).map(|t| t.take_chip(&mut shape, edge.at)).zip(edge.far.clone());
    let Some([from, to]) = ends else { return el.shape(shape) };
    shape.view_box = None;
    let ports = [from, to].map(|n| [
        n.at[0] - edge.at[0], n.at[1] - edge.at[1], n.size[0], n.size[1],
    ]);
    let keys = [from.key.clone(), to.key.clone()];
    let presenter = turn::Presenter::new(edge, [from, to], ports, text.as_ref().map(|t| t.0));
    // The canvas must include either corner of each node and the full detour,
    // even when the label is already in its new lane but the nodes are not.
    let (el, origin) = if presenter.is_some() {
        let mut lo = [0.0_f32; 2];
        let mut hi = edge.size;
        for i in 0..2 {
            let mid = |p: Rect| p[i] + p[i + 2] * 0.5;
            let lane = text.as_ref().map_or(0.0, |(tag, _)| {
                (mid(*tag) - (mid(ports[0]) + mid(ports[1])) * 0.5).abs()
            });
            for p in ports {
                lo[i] = lo[i].min(p[i] - 12.0);
                hi[i] = hi[i].max(p[i] + p[i + 2] + 12.0);
            }
            lo[i] -= lane;
            hi[i] += lane;
        }
        // The sibling frames already subtract the canvas origin. Rounding the
        // opposite translation again would move all the ink on a reversal.
        let canvas = el
            .offset((edge.at[0] + lo[0]) * scale, (edge.at[1] + lo[1]) * scale)
            .size((hi[0] - lo[0]) * scale, (hi[1] - lo[1]) * scale);
        (canvas, lo)
    } else {
        (el, [0.0; 2])
    };
    let fallback = move |[x, y, w, h]: Rect| [(x - origin[0]) * scale, (y - origin[1]) * scale, w * scale, h * scale];
    let Some((text, far)) = text else {
        let [a, b] = keys;
        return bind(el, [a, b, UNIT.into()], presenter, move |frames, pose, mut out| {
            let [a, b] = ports.map(fallback);
            let [a, b, unit] = frames.unwrap_or([a, b, [scale; 4]]);
            if let Some((p, s)) = pose {
                p.draw(s, &shape, &mut out, [a, b], unit[2], None);
            } else {
                out.clone_from(&shape);
                project(&mut out.ops, ports, [a, b]);
            }
            out
        });
    };
    let [a, b] = keys;
    let targets = [ports[0], ports[1], text];
    let keys = [a, b, format!("{}.t0", edge.key), UNIT.into()];
    bind(el, keys, presenter, move |frames, pose, mut out| {
        let [a, b, l] = targets.map(fallback);
        let [a, b, label, unit] = frames.unwrap_or([a, b, l, [scale; 4]]);
        if let Some((p, s)) = pose {
            p.draw(s, &shape, &mut out, [a, b], unit[2], Some(label));
        } else {
            out.clone_from(&shape);
            let gap = turn::label_box(text, 1.0);
            let live = turn::label_box(label, unit[2]);
            project_route(&mut out.ops, [ports[0], ports[1], gap], [a, b, live], far.clone());
        }
        out
    })
}

fn bind<const N: usize>(
    el: El,
    keys: [String; N],
    presenter: Option<(turn::Presenter, turn::Pose)>,
    draw: impl Fn(Option<[Rect; N]>, Option<(&turn::Presenter, &turn::Pose)>, Shape) -> Shape + 'static,
) -> El {
    match presenter {
        Some((p, goal)) => el.shape_between_morph(keys, goal, super::FIT, turn::Pose::mix, move |f, s, o| {
            draw(f, s.map(|pose| (&p, pose)), o)
        }),
        None => el.shape_between(keys, move |f, o| draw(f, None, o)),
    }
}

fn project_route(ops: &mut [Op], [from, to, tag]: [Rect; 3], [a, b, label]: [Rect; 3], far: std::ops::Range<usize>) {
    // The cut is recorded before the path is dashed or broken around other labels.
    // The destination head follows the last run, then the source head.
    let (near, rest) = ops.split_at_mut(far.start);
    let (tail, start_head) = rest.split_at_mut(far.len());
    project(near, [from, tag], [a, label]);
    project(tail, [tag, to], [label, b]);
    map_points(start_head, box_map(from, a));
}

/// Precompute the two axis scales once. A zero-sized wire box translates.
fn box_map([x, y, w, h]: Rect, [u, v, s, t]: Rect) -> impl Fn([f32; 2]) -> [f32; 2] {
    let kx = if w > 0.0 { s / w } else { 1.0 };
    let ky = if h > 0.0 { t / h } else { 1.0 };
    move |[a, b]| [u + (a - x) * kx, v + (b - y) * ky]
}

fn project(ops: &mut [Op], targets: [Rect; 2], frames: [Rect; 2]) {
    // Rigid at the two ends; blend only in the free span between them.
    let [from, to] = [0, 1].map(|i| box_map(targets[i], frames[i]));
    map_points(ops, |p| {
        let [da, db] = targets.map(|r| distance(p, r));
        let [a, b] = [da, db].map(|d| (d - 12.0).max(0.0));
        let t = if a + b > 0.0 { a / (a + b) } else { da / (da + db).max(1e-4) };
        crate::canvas::model::cut::lerp(from(p), to(p), t * t * (3.0 - 2.0 * t))
    });
}

fn map_points(ops: &mut [Op], transform: impl Fn([f32; 2]) -> [f32; 2]) {
    let map = |p: &mut [f32; 2]| *p = transform(*p);
    for op in ops {
        match op {
            Op::Fill { points, .. } | Op::Stroke { points, .. } => points.iter_mut().for_each(map),
            Op::Segment { a, b, .. } => { map(a); map(b); }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "edge_tests.rs"]
mod tests;