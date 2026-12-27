//! A mount has no old frame. Join shared edges once, then let the ordinary
//! frame springs carry them through subsequent changes.
use super::*;

fn compatible(node: &Node, peer: &Node) -> bool {
    peer.in_flow() && peer.vis.reflow_motion && peer.frame_motion() == node.frame_motion()
}

fn same_span(nodes: &[Node], geom: types::NodeGeom<'_>, a: &Node, b: &Node) -> bool {
    let (la, lb) = (geom.local_of(nodes, a), geom.local_of(nodes, b));
    (la.x - lb.x).abs() <= 1e-3 && (la.w - lb.w).abs() <= 1e-3
}

fn prev_present_sibling(tree: &types::TreeState, mut s: usize) -> Option<usize> {
    while let Some(ps) = tree.prev_sibling(s) {
        if tree.is_present(ps) { return Some(ps); }
        s = ps;
    }
    None
}

fn above(tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> Option<usize> {
    let j = prev_present_sibling(tree, i)?;
    let (ni, nj) = (tree.node(i), tree.node(j));
    (compatible(ni, nj) && (geom.local_tree(tree, j).bottom() - geom.local_tree(tree, i).y).abs() <= 1e-3).then_some(j)
}

// A shared edge may itself have joined earlier in this commit, before the
// first tick publishes its inherited velocity.
fn sample(scene: &Scene, peer: &Node) -> Option<(MRect, MRect)> {
    let store = scene.store();
    if !store.is_animating(peer.id, prop::FRAME) { return None; }
    Some((store.sample(peer.id, prop::FRAME)?, store.sample_velocity(peer.id, prop::FRAME)?))
}

/// Look up the matching child in the row above, including gaps. Using the
/// commit's path index makes nested rows and missing keys independent.
fn column_peer(
    tree: &types::TreeState,
    path: &mut String,
    geom: types::NodeGeom<'_>,
    node: &Node,
    mut row: usize,
) -> Option<usize> {
    let key = node.key.as_deref()?;
    let slots = tree.slots_slice();
    if !compatible(node, tree.node(row)) { return None; }
    // The first row may be inside one or more flush body wrappers.
    while let Some(p) = tree.parent_of(row) && tree.first_present_child(p) == Some(row) {
        let pn = tree.node(p);
        let r = geom.local_tree(tree, row);
        if !compatible(node, pn) || r.x.abs() > 1e-3 || r.y.abs() > 1e-3
            || (r.w - geom.w(pn)).abs() > 1e-3
        {
            return None;
        }
        row = p;
    }
    let aligned = |i| above(tree, geom, i).filter(|&j| same_span(slots, geom, tree.node(j), tree.node(i)));
    let mut source = aligned(row)?;
    // A full-width rule can sit between adjacent rows.
    if tree.first_present_child(source).is_none() && !tree.node(source).has_text() {
        source = aligned(source)?;
    }

    path.clear();
    path.push_str(tree.node(source).path.as_str());
    element_path::push_segment(path, Some(key), 0);
    let id = tree.id_of_path(path);
    path.clear();
    let j = tree.index_of_id(id?)?;
    if !tree.is_present(j) { return None; }
    let peer = tree.node(j);
    (peer.parent() == Some(source) && peer.key == node.key && compatible(node, peer) && same_span(slots, geom, peer, node)).then_some(j)
}

impl RuntimeCore {
    #[doc(hidden)] pub fn join_reflow_edge(&mut self, taffy: &LayoutEngine, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, i: usize) {
        let Self { tree, scene, commit, .. } = self;
        let node = tree.node(i);
        let Some(anim) = node.frame_motion() else { return };
        let Some(parent) = node.parent() else { return };
        let geom = apply_geom(tree, taffy);
        let slots = tree.slots_slice();
        let node_local = geom.local_tree(tree, i);
        let mut start = node_local;
        let mut velocity = MRect::ZERO;

        let mut span = None;
        if !node.in_flow() {
            // A pinned backdrop spans a descendant vertically, but shares
            // its horizontal edges with the viewport directly in front of
            // it. That sibling has yet to be retargeted in this commit.
            if !node.cold.get().is_some_and(|c| c.span_y_of.is_some()) { return; }
            let Some(front_slot) = tree
                .first_present_child(i)
                .is_none()
                .then(|| next_present_sibling(tree, i))
                .flatten()
            else { return };
            let front = tree.node(front_slot);
            if front.parent() != Some(parent) || !front.in_flow() || front.frame_motion() != node.frame_motion()
                || !same_span(slots, geom, node, front) { return; }
            span = sample(scene, front).or_else(|| {
                let old_view = tree.old_tree_view(old_scratch, undo);
                scene_access::frame_or_old_at(tree, &old_view, tree.prev_geom(taffy), scene, front_slot, front.id).map(|f| (f, MRect::ZERO))
            });
            if span.is_none() { return; }
        } else if let Some(j) = above(tree, geom, i) && let Some((f, v)) = sample(scene, tree.node(j)) {
            start.y += f.bottom() - geom.local_tree(tree, j).bottom();
            velocity.y = v.bottom();
            if same_span(slots, geom, tree.node(j), node) { span = Some((f, v)); }
        }

        if span.is_none() && let Some(j) = column_peer(tree, &mut commit.memo_reuse.path_scratch, geom, node, parent) {
            // A matching column at rest also wins over a resizing parent.
            span = sample(scene, tree.node(j));
        } else if span.is_none() && compatible(node, tree.node(parent)) {
            // A full-width child keeps its own insets. The parent's leading
            // edge already moves it; only the change of width is local.
            let p = tree.node(parent);
            let [l, _, r, _] = geom.inset(p);
            let pw = geom.w(p);
            if (node_local.x - l).abs() <= 1e-3 && (node_local.right() + r - pw).abs() <= 1e-3
                && let Some((f, v)) = sample(scene, p)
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
        scene_access::set_mounted(scene, node.id, prop::FRAME, start);
        scene.animate_with_velocity(node.id, prop::FRAME, node_local, velocity, anim);
        scene.store_mut().mark_reflow(node.id, prop::FRAME);
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn track_reflow_text(
        &mut self,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        i: usize,
        old: Option<usize>,
        reflowing: bool,
        was: Option<MRect>,
        departing_glides: &tracks::DepartingGlides,
    ) {
        let Self { tree, scene, motion, env, .. } = self;
        let n = tree.node(i);
        let Some(spec) = n.text_spec().filter(|s| s.wrap) else { return };
        if !scene.store().is_animating(n.id, prop::FRAME) { return; }
        let old_view = tree.old_tree_view(old_scratch, undo);
        let old_node = old.and_then(|j| old_view.old_node(j));
        let old_h = old_node.map_or(0.0, |o| tree.prev_geom(taffy).h_old(&old_view, o));
        let new_geom = apply_geom(tree, taffy);
        let new_size = new_geom.size(n);
        let label = n.in_flow() && n.input.is_none() && new_geom.has_zero_inset(n);
        let joined = label && reflowing && !motion.reflow_widths.contains_key(&n.id);
        let prefix = joined && motion.wrap_glides.contains_key(&n.id);
        let Some(frame) = scene.get(n.id, prop::FRAME) else { return };
        // A token arriving with the width change has no departing line.
        // Keep its measured break even when the prefix is already gliding.
        let incoming = prefix || (label && frame.w < new_size.0 && spec.reveal >= 0.0
            && n.parent().is_some_and(|p| { let pn = tree.node(p); pn.vis.clip.is_some() && compatible(n, pn) })
            && spec.cold.live.is_none() && spec.cold.links.is_empty() && spec.cold.span_hovers.is_empty() && !text_layout::needs_inline_placement(spec)
            && old_node.filter(|o| o.input.is_none()).and_then(Node::text_spec).is_some_and(|s| !s.content_eq(spec)));
        if joined && !incoming && (!n.vis.glide_wrap || was.is_some_and(|r| r.w == new_size.0)) { return; }
        let live = spec.cold.live.is_some() && n.cold.get().is_some_and(|c| c.live_text_seen.is_some());
        let state = tracks::ReflowState { width: new_size.0, live };
        if incoming {
            motion.reflow_widths.remove(&n.id);
        } else if !joined {
            motion.reflow_widths.insert(n.id, state);
        }
        if n.vis.glide_wrap || incoming {
            motion.track_wrap(n, new_size, old_node, old_h, frame, env.scale, incoming, departing_glides);
            if joined && !incoming && motion.wrap_glides.contains_key(&n.id) {
                motion.reflow_widths.insert(n.id, state);
            }
        }
    }
}
