//! Keep the routed path, including each arrowhead, attached to moving node ports.
use std::collections::HashMap;

use rune::{El, Shape, shape::Op};

use super::Piece;

mod turn;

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

pub(super) fn resolve_ends<'a>(edge_key: &str, nodes: &HashMap<&str, &'a Piece>) -> Option<[&'a Piece; 2]> {
    // Names::new gives parallel edges a `~N` suffix, Canvas::part_key adds `|v` on turned
    // horizontal flowcharts, and pieces() adds `~N` to extra runs. Prefer a literal destination
    // id before stripping trailing numeric `~N` suffixes so a node id containing `~` still resolves.
    let (rest, turned) = strip_turned(edge_key.strip_prefix("e:")?);
    let (a, mut b) = rest.split_once('>')?;
    let node = |id: &str| {
        nodes.get(format!("n:{id}").as_str()).copied().or_else(|| {
            turned.then(|| nodes.get(format!("n:{id}|v").as_str()).copied()).flatten()
        })
    };
    let from = node(a)?;
    let to = loop {
        if let Some(n) = node(b) {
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

fn distance([x, y]: [f32; 2], [l, t, w, h]: Rect) -> f32 {
    let dx = (l - x).max(x - l - w).max(0.0);
    let dy = (t - y).max(y - t - h).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// The router leaves a chip at the end of each labelled connector for
/// static drawing and export. Streaming paints those chips in a separate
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

    pub(super) fn paper(self, key: &str, scale: f32) -> Option<El> {
        let (local, chip) = self.chip?;
        // Only the text springs. Like the cut, the chip reads its presented
        // frame, including the lane offset and scale, without rounding again.
        let (enter, delay) = super::Kind::Edge.label_enter();
        Some(rune::el().key(format!("{key}.chip"))
            .absolute(0.0, 0.0).w_full().h_full()
            .pixel_snap(false).a11y_hidden()
            .transition(enter).enter_delay(delay)
            .shape_between([key.to_owned()], move |frames, mut out| {
                let [label] = frames.unwrap_or_else(|| [self.frame.map(|v| v * scale)]);
                out.clone_from(&chip);
                project(&mut out.ops, [local; 2], [label; 2]);
                out
            }))
    }
}

/// Each route is one ordered draw. Sample its two ports and, when the router cut a
/// gap, its text box in the same frame, all relative to the full edge canvas.
pub(super) fn linked(
    el: El,
    edge: &Piece,
    nodes: &HashMap<&str, &Piece>,
    label: Option<&mut Tag>,
    scale: f32,
) -> El {
    let ends = resolve_ends(&edge.key, nodes);
    // The router emits a chip for a labelled path even if the line missed
    // the gap. Self loops and sequence messages have no such trailing fill.
    let tagged = edge.far.is_some() || ends.is_some_and(|[a, b]| a.key != b.key);
    if ends.is_none() && !tagged { return el; }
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
        let canvas = el.pixel_snap(false)
            .offset((edge.at[0] + lo[0]) * scale, (edge.at[1] + lo[1]) * scale)
            .size((hi[0] - lo[0]) * scale, (hi[1] - lo[1]) * scale);
        (canvas, lo)
    } else {
        (el, [0.0; 2])
    };
    let fallback = move |[x, y, w, h]: Rect| [(x - origin[0]) * scale, (y - origin[1]) * scale, w * scale, h * scale];
    let Some((text, far)) = text else {
        return bind(el, keys, presenter, move |frames, pose, mut out| {
            let frames = frames.unwrap_or_else(|| ports.map(fallback));
            let fit = frames[1][3] / ports[1][3].max(1e-5);
            if !pose.is_some_and(|(p, s)| p.draw(s, &shape, &mut out, frames, fit, None)) {
                out.clone_from(&shape);
                project(&mut out.ops, ports, frames);
            }
            out
        });
    };
    let [a, b] = keys;
    let targets = [ports[0], ports[1], text];
    bind(el, [a, b, format!("{}.t0", edge.key)], presenter, move |frames, pose, mut out| {
        let frames = frames.unwrap_or_else(|| targets.map(fallback));
        let [a, b, label] = frames;
        let fit = label[2] / text[2];
        if !pose.is_some_and(|(p, s)| p.draw(s, &shape, &mut out, [a, b], fit, Some(label))) {
            out.clone_from(&shape);
            project_route(&mut out.ops, targets, frames, far.clone());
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
        Some((p, goal)) => el.shape_between_morph(keys, goal, super::FIT, turn::Pose::mix, move |f, s, o| draw(f, Some((&p, s)), o)),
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
    project(start_head, [from; 2], [a; 2]);
}

fn project(ops: &mut [Op], targets: [Rect; 2], frames: [Rect; 2]) {
    // The path is local to the target edge. Map each end rigidly with its
    // node, blending only in the free span between the two boxes. In
    // particular, a new bend can't drag a tip away from its port.
    let map = |p: &mut [f32; 2]| {
        let [a, b] = targets.map(|r| (distance(*p, r) - 12.0).max(0.0));
        let t = if a + b > 0.0 { a / (a + b) } else {
            let [da, db] = targets.map(|r| distance(*p, r));
            da / (da + db).max(1e-4)
        };
        let t = t * t * (3.0 - 2.0 * t);
        for axis in 0..2 {
            let [start, end] = [0, 1].map(|i| {
                let (r, f) = (targets[i], frames[i]);
                let k = if r[axis + 2] > 0.0 { f[axis + 2] / r[axis + 2] } else { 1.0 };
                f[axis] + (p[axis] - r[axis]) * k
            });
            p[axis] = start + (end - start) * t;
        }
    };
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