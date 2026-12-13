//! Keep the routed path, including each arrowhead, attached to moving node ports.
use std::collections::HashMap;

use rune::{El, Shape, shape::Op};

use super::Piece;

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

fn resolve_ends<'a>(edge_key: &str, nodes: &HashMap<&str, &'a Piece>) -> Option<[&'a Piece; 2]> {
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

pub(super) fn linked(el: El, edge: &Piece, nodes: &HashMap<&str, &Piece>, scale: f32) -> El {
    let Some([from, to]) = resolve_ends(&edge.key, nodes) else { return el };
    let targets = [from, to].map(|n| [
        n.at[0] - edge.at[0], n.at[1] - edge.at[1], n.size[0], n.size[1],
    ]);
    let shape = edge.shape.clone();
    el.shape_between([from.key.clone(), to.key.clone()], move |frames, mut out| {
        out.clone_from(&shape);
        let frames = frames.unwrap_or_else(|| targets.map(|r| r.map(|v| v * scale)));
        project(&mut out, targets, frames);
        out
    })
}

type Rect = [f32; 4];

fn project(shape: &mut Shape, targets: [Rect; 2], frames: [Rect; 2]) {
    // The path is local to the target edge. Map each end rigidly with its
    // node, blending only in the free span between the two boxes. In
    // particular, a new bend can't drag a tip away from its port.
    shape.view_box = None;
    let distance = |[x, y]: [f32; 2], [l, t, w, h]: Rect| {
        let dx = (l - x).max(x - l - w).max(0.0);
        let dy = (t - y).max(y - t - h).max(0.0);
        (dx * dx + dy * dy).sqrt()
    };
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
    for op in &mut shape.ops {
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