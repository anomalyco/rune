//! An inserted row has no previous frame. Join its neighbours once, at mount;
//! the ordinary frame springs then carry it through later column changes.
use super::*;

fn preceding(nodes: &[Node], i: usize) -> Option<usize> {
    let parent = nodes[i].parent()?;
    if i == parent + 1 { return None; }
    // Preorder: the previous node is the preceding sibling's last descendant.
    let mut j = i - 1;
    while let Some(p) = nodes[j].parent().filter(|&p| p > parent) {
        j = p;
    }
    Some(j)
}

fn same_span(a: &Node, b: &Node) -> bool {
    (a.local.x - b.local.x).abs() <= 1e-3 && (a.local.w - b.local.w).abs() <= 1e-3
}

/// Walk the reference row's cells just once as the new row mounts in preorder.
pub(super) struct Columns {
    row: usize,
    source: usize,
    next: usize,
}

impl Columns {
    fn for_row(nodes: &[Node], row: usize, mut above: Option<usize>) -> Option<Self> {
        // The first row of an inset body shares columns with the header outside the card.
        let mut group = row;
        while above.is_none() {
            group = nodes[group].parent()?;
            if nodes[group].vis.growth_card.is_none() || nodes[group].role() == "table" { return None; }
            above = preceding(nodes, group);
        }
        let mut source = above?;
        if nodes[source].role() == "separator" && nodes[source].vis.reflow_motion {
            source = preceding(nodes, source)?;
        }
        let peer = &nodes[source];
        (peer.role() == "row" && peer.in_flow() && peer.vis.reflow_motion && same_span(peer, &nodes[group])
            && peer.frame_motion == nodes[row].frame_motion)
            .then_some(Self { row, source, next: source + 1 })
    }

    fn cell(&mut self, nodes: &[Node], cell: &Node) -> Option<usize> {
        if cell.parent() != Some(self.row) || cell.key.is_none() { return None; }
        while self.next < self.row {
            let j = self.next;
            self.next += 1;
            let peer = &nodes[j];
            if peer.parent() != Some(self.source) || !matches!(peer.role(), "cell" | "columnheader") { continue; }
            return (peer.key == cell.key && same_span(peer, cell)).then_some(j);
        }
        None
    }
}

// A separator or a cell can itself have joined earlier in this commit, before
// the first tick publishes its inherited velocity.
fn sample(scene: &Scene, peer: &Node, node: &Node) -> Option<(MRect, MRect)> {
    if !peer.in_flow() || !peer.vis.reflow_motion || peer.frame_motion != node.frame_motion
        || !scene.store().is_animating(peer.id, prop::FRAME)
    {
        return None;
    }
    let store = scene.store();
    Some((store.sample(peer.id, prop::FRAME)?, store.sample_velocity(peer.id, prop::FRAME)?))
}

pub(super) fn join(nodes: &[Node], i: usize, scene: &mut Scene, columns: &mut Option<Columns>) {
    let node = &nodes[i];
    let Some(&anim) = node.frame_motion.as_deref() else { return };
    let Some(parent) = node.parent() else { return };
    let above = preceding(nodes, i);
    let mut start = node.local;
    let mut velocity = MRect::ZERO;

    // Follow the preceding bottom with both vertical edges, keeping this row's own height.
    if let Some(j) = above
        && (nodes[j].local.bottom() - node.local.y).abs() <= 1e-3
        && let Some((frame, speed)) = sample(scene, &nodes[j], node)
    {
        start.y += frame.bottom() - nodes[j].local.bottom();
        velocity.y = speed.bottom();
    }

    let table = nodes[parent].vis.growth_card.is_some() || nodes[parent].role() == "table";
    let peer = match node.role() {
        "row" if table => {
            *columns = Columns::for_row(nodes, i, above);
            columns.as_ref().map(|c| c.source)
        }
        "separator" if table => above.filter(|&j| nodes[j].role() == "row" && same_span(&nodes[j], node)),
        "cell" => columns.as_mut().and_then(|c| c.cell(nodes, node)),
        _ => None,
    };
    if let Some(j) = peer && let Some((frame, speed)) = sample(scene, &nodes[j], node) {
        start.x += frame.x - nodes[j].local.x;
        start.w = frame.w;
        velocity.x = speed.x;
        velocity.w = speed.w;
    } else if node.text().is_some_and(|t| t.wrap) && nodes[parent].role() == "cell"
        && columns.as_ref().is_some_and(|c| nodes[parent].parent() == Some(c.row))
        && let Some((frame, speed)) = sample(scene, &nodes[parent], node)
    {
        // The full-width label keeps its own padding and canonical line layout.
        // Only its presented right edge follows the cell, not the old row's text.
        start.w = (start.w + (frame.w - nodes[parent].local.w)).max(0.0);
        velocity.w = speed.w;
    }
    if start == node.local && velocity == MRect::ZERO { return; }
    scene.set(node.id, prop::FRAME, start);
    scene.animate_with_velocity(node.id, prop::FRAME, node.local, velocity, anim);
    scene.store_mut().mark_reflow(node.id, prop::FRAME);
}
