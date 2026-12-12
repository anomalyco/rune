//! Keep the routed path, including each arrowhead, attached to moving node ports.
use std::collections::HashMap;

use rune::{El, Shape, shape::Op};

use super::Piece;

pub(super) fn linked(el: El, edge: &Piece, nodes: &HashMap<&str, &Piece>, scale: f32) -> El {
    // Names::new gives parallel edges a numeric suffix. Prefer the literal
    // destination name so a node id containing '~' still resolves.
    let Some((a, b)) = edge.key.strip_prefix("e:").and_then(|key| key.split_once('>')) else { return el };
    let node = |id: &str| nodes.get(format!("n:{id}").as_str()).copied();
    let Some(from) = node(a) else { return el };
    let Some(to) = node(b).or_else(|| {
        let (id, n) = b.rsplit_once('~')?;
        n.parse::<usize>().ok()?;
        node(id)
    }) else { return el };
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
                f[axis] + (p[axis] - r[axis]) * (f[axis + 2] / r[axis + 2])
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
