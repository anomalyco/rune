//! A mount has no old frame. Join shared edges once, then let the ordinary
//! frame springs carry them through subsequent changes.
use super::*;

fn compatible(node: &Node, peer: &Node) -> bool {
    peer.in_flow() && peer.vis.reflow_motion && peer.frame_motion == node.frame_motion
}

fn same_span(nodes: &[Node], geom: types::NodeGeom<'_>, a: &Node, b: &Node) -> bool {
    let (la, lb) = (geom.local_of(nodes, a), geom.local_of(nodes, b));
    (la.x - lb.x).abs() <= 1e-3 && (la.w - lb.w).abs() <= 1e-3
}

fn above(nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) -> Option<usize> {
    let parent = nodes[i].parent()?;
    if i == parent + 1 { return None; }
    // Preorder: the previous node is the preceding sibling's last descendant.
    let mut j = i - 1;
    while let Some(p) = nodes[j].parent().filter(|&p| p > parent) {
        j = p;
    }
    (compatible(&nodes[i], &nodes[j]) && (geom.local(nodes, j).bottom() - geom.local(nodes, i).y).abs() <= 1e-3).then_some(j)
}

// A shared edge may itself have joined earlier in this commit, before the
// first tick publishes its inherited velocity.
fn sample(scene: &Scene, peer: &Node) -> Option<(MRect, MRect)> {
    let store = scene.store();
    if !store.is_animating(peer.id, prop::FRAME) { return None; }
    Some((store.sample(peer.id, prop::FRAME)?, store.sample_velocity(peer.id, prop::FRAME)?))
}

impl RuntimeCore {
    /// Look up the matching child in the row above, including gaps. Using the
    /// commit's path index makes nested rows and missing keys independent.
    fn column_peer(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, node: &Node, mut row: usize) -> Option<usize> {
        let key = node.key.as_deref()?;
        if !compatible(node, &nodes[row]) { return None; }
        // The first row may be inside one or more flush body wrappers.
        while let Some(p) = nodes[row].parent() && row == p + 1 {
            let r = geom.local(nodes, row);
            if !compatible(node, &nodes[p]) || r.x.abs() > 1e-3 || r.y.abs() > 1e-3
                || (r.w - geom.w(&nodes[p])).abs() > 1e-3
            {
                return None;
            }
            row = p;
        }
        let aligned = |i| above(nodes, geom, i).filter(|&j| same_span(nodes, geom, &nodes[j], &nodes[i]));
        let mut source = aligned(row)?;
        // A full-width rule can sit between adjacent rows.
        if source + 1 == row && !nodes[source].has_text() { source = aligned(source)?; }

        let path = &mut self.commit.memo_reuse.path_scratch;
        path.clear();
        path.push_str(nodes[source].path.as_str());
        element_path::push_segment(path, Some(key), 0);
        let id = self.tree.id_of_path(path);
        path.clear();
        let j = self.tree.index_of_id(id?)?;
        let peer = nodes.get(j)?;
        (peer.parent() == Some(source) && peer.key == node.key && compatible(node, peer) && same_span(nodes, geom, peer, node)).then_some(j)
    }

    #[doc(hidden)] pub fn join_reflow_edge(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, i: usize) {
        let node = &nodes[i];
        let Some(&anim) = node.frame_motion.as_deref() else { return };
        let Some(parent) = node.parent() else { return };
        let node_local = geom.local(nodes, i);
        let mut start = node_local;
        let mut velocity = MRect::ZERO;

        let mut span = None;
        if !node.in_flow() {
            // A pinned backdrop spans a descendant vertically, but shares
            // its horizontal edges with the viewport directly in front of
            // it. That sibling has yet to be retargeted in this commit.
            if !node.cold.get().is_some_and(|c| c.span_y_of.is_some()) { return; }
            let Some(front) = nodes.get(i + 1) else { return };
            if front.parent() != Some(parent) || !front.in_flow() || front.frame_motion != node.frame_motion
                || !same_span(nodes, geom, node, front) { return; }
            span = sample(&self.scene, front)
                .or_else(|| self.scene.get(front.id, prop::FRAME).map(|f| (f, MRect::ZERO)));
            if span.is_none() { return; }
        } else if let Some(j) = above(nodes, geom, i) && let Some((f, v)) = sample(&self.scene, &nodes[j]) {
            start.y += f.bottom() - geom.local(nodes, j).bottom();
            velocity.y = v.bottom();
            if same_span(nodes, geom, &nodes[j], node) { span = Some((f, v)); }
        }

        if span.is_none() && let Some(j) = self.column_peer(nodes, geom, node, parent) {
            // A matching column at rest also wins over a resizing parent.
            span = sample(&self.scene, &nodes[j]);
        } else if span.is_none() && compatible(node, &nodes[parent]) {
            // A full-width child keeps its own insets. The parent's leading
            // edge already moves it; only the change of width is local.
            let p = &nodes[parent];
            let [l, _, r, _] = geom.inset(p);
            let pw = geom.w(p);
            if (node_local.x - l).abs() <= 1e-3 && (node_local.right() + r - pw).abs() <= 1e-3
                && let Some((f, v)) = sample(&self.scene, p)
            {
                start.w = (node_local.w + (f.w - pw)).max(0.0);
                velocity.w = v.w;
            }
        }
        if let Some((f, v)) = span {
            (start.x, start.w) = (f.x, f.w);
            (velocity.x, velocity.w) = (v.x, v.w);
        }

        if start == node_local && velocity == MRect::ZERO { return; }
        self.scene.set(node.id, prop::FRAME, start);
        self.scene.animate_with_velocity(node.id, prop::FRAME, node_local, velocity, anim);
        self.scene.store_mut().mark_reflow(node.id, prop::FRAME);
    }

    #[doc(hidden)] pub fn track_reflow_text(&mut self, nodes: &[Node], new_geom: types::NodeGeom<'_>, old_h: f32, i: usize, old: Option<usize>, reflowing: bool, was: Option<MRect>, departing_glides: &tracks::DepartingGlides) {
        let n = &nodes[i];
        let Some(spec) = n.text_spec().filter(|s| s.wrap) else { return };
        if !self.scene.store().is_animating(n.id, prop::FRAME) { return; }
        let old = old.map(|j| &self.tree.nodes[j]);
        let new_size = new_geom.size(n);
        let label = n.in_flow() && n.input.is_none() && new_geom.has_zero_inset(n);
        let joined = label && reflowing && !self.motion.reflow_widths.contains_key(&n.id);
        let prefix = joined && self.motion.wrap_glides.contains_key(&n.id);
        let Some(frame) = self.scene.get(n.id, prop::FRAME) else { return };
        // A token arriving with the width change has no departing line.
        // Keep its measured break even when the prefix is already gliding.
        let incoming = prefix || (label && frame.w < new_size.0 && spec.reveal >= 0.0
            && n.parent().is_some_and(|p| nodes[p].vis.clip.is_some() && compatible(n, &nodes[p]))
            && spec.cold.live.is_none() && spec.cold.links.is_empty() && !text_layout::needs_inline_placement(spec)
            && old.filter(|o| o.input.is_none()).and_then(Node::text_spec).is_some_and(|s| s.content_str() != spec.content_str()));
        if joined && !incoming && (!n.vis.glide_wrap || was.is_some_and(|r| r.w == new_size.0)) { return; }
        let live = spec.cold.live.is_some() && n.cold.get().is_some_and(|c| c.live_text_seen.is_some());
        let state = tracks::ReflowState { width: new_size.0, live };
        if incoming {
            self.motion.reflow_widths.remove(&n.id);
        } else if !joined {
            self.motion.reflow_widths.insert(n.id, state);
        }
        if n.vis.glide_wrap || incoming {
            self.motion.track_wrap(n, new_size, old, old_h, frame, self.env.scale, incoming, departing_glides);
            if joined && !incoming && self.motion.wrap_glides.contains_key(&n.id) {
                self.motion.reflow_widths.insert(n.id, state);
            }
        }
    }
}
