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


// Key the line and its label by the same endpoints through a change of axis. With the
// label centre as the canvas origin its spring supplies a third, rigid anchor, in addition
// to the two moving ports supplied by shape_between.
pub(super) fn linked(
    el: El,
    edge: &Piece,
    nodes: &HashMap<&str, &Piece>,
    label: Option<&super::Label>,
    scale: f32,
) -> El {
    let Some([from, to]) = resolve_ends(&edge.key, nodes) else { return el };
    let mut shape = edge.shape.clone();
    let mut at = edge.at;
    let mut el = el;
    let chip = label.map(|l| {
        at = [l.at[0] + l.size[0] * 0.5, l.at[1] + l.size[1] * 0.5];
        let half = [l.size[0] * 0.5 + 6.0, l.size[1] * 0.5 + 3.0];
        [-half[0], -half[1], half[0] * 2.0, half[1] * 2.0]
    });
    if chip.is_some() {
        el = el.offset(at[0] * scale, at[1] * scale);
        map_points(&mut shape, |p| {
            p[0] += edge.at[0] - at[0];
            p[1] += edge.at[1] - at[1];
        });
    }
    let targets = [from, to].map(|n| [
        n.at[0] - at[0], n.at[1] - at[1], n.size[0], n.size[1],
    ]);
    el.shape_between([from.key.clone(), to.key.clone()], move |frames, mut out| {
        out.clone_from(&shape);
        let frames = frames.unwrap_or_else(|| targets.map(|r| r.map(|v| v * scale)));
        project(&mut out, targets, frames, chip);
        out
    })
}

type Rect = [f32; 4];

fn project(shape: &mut Shape, targets: [Rect; 2], frames: [Rect; 2], chip: Option<Rect>) {
    // The path is local to the target edge. Map each end rigidly with its
    // node, blending only in the free span between the two boxes. In
    // particular, a new bend can't drag a tip away from its port.
    shape.view_box = None;
    let distance = |[x, y]: [f32; 2], [l, t, w, h]: Rect| {
        let dx = (l - x).max(x - l - w).max(0.0);
        let dy = (t - y).max(y - t - h).max(0.0);
        (dx * dx + dy * dy).sqrt()
    };
    let scale = (frames[0][2] + frames[1][2]) / (targets[0][2] + targets[1][2]).max(1e-4);
    map_points(shape, |p| {
        let [a, b] = targets.map(|r| (distance(*p, r) - 12.0).max(0.0));
        let t = if a + b > 0.0 { a / (a + b) } else {
            let [da, db] = targets.map(|r| distance(*p, r));
            da / (da + db).max(1e-4)
        };
        let t = t * t * (3.0 - 2.0 * t);
        // Ease the line into its gap. Never stretch a chip or move an arrowhead off a port.
        let weight = chip.map_or(0.0, |r| {
            let gap = distance(*p, r);
            let free = a.min(b);
            if gap < 0.01 { 1.0 } else { free / (free + gap) }
        });
        for axis in 0..2 {
            let [start, end] = [0, 1].map(|i| {
                let (r, f) = (targets[i], frames[i]);
                let k = if r[axis + 2] > 0.0 { f[axis + 2] / r[axis + 2] } else { 1.0 };
                f[axis] + (p[axis] - r[axis]) * k
            });
            let projected = start + (end - start) * t;
            p[axis] = projected + (p[axis] * scale - projected) * weight;
        }
    });
}

fn map_points(shape: &mut Shape, map: impl Fn(&mut [f32; 2]) + Copy) {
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