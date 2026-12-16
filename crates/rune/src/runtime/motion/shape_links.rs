use super::*;

impl RuntimeCore {
    pub(in crate::runtime) fn retarget_shape(&mut self, n: &Node, old: Option<usize>, quiet: bool, keep_flight: bool) {
        let Some(link) = n.vis.shape_builder.as_ref().and_then(|b| b.link()) else { return };
        let id = n.id;
        let animate = !quiet && !self.reduced_motion;
        let prev = old.and_then(|i| self.tree.nodes[i].vis.shape_builder.as_ref()?.link());
        if let Some(prev) = prev {
            let t = animate.then(|| self.scene.get(id, P_SHAPE_MIX).unwrap_or(1.0));
            if let Some((start, sign, spring)) = link.retarget(prev, t) {
                let v = self.scene.store().velocity(id, P_SHAPE_MIX).unwrap_or(0.0);
                self.scene.snap(id, P_SHAPE_MIX, start);
                self.scene.animate_with_velocity(id, P_SHAPE_MIX, 1.0, v * sign, spring);
                if n.vis.reflow_motion { self.scene.store_mut().mark_reflow(id, P_SHAPE_MIX); }
            }
        }
        // A moved memo already owns its source even when the previous slot is a stub.
        // Peek can resolve this node before the next frame projects the anchors.
        if link.active() && (animate || (keep_flight && self.scene.store().is_reflowing(id, P_SHAPE_MIX))) {
            link.sync(self.shape_progress(id));
        } else {
            if self.scene.store().is_animating(id, P_SHAPE_MIX) { self.scene.snap(id, P_SHAPE_MIX, 1.0); }
            link.sync(None);
        }
    }

    fn shape_progress(&self, id: NodeId) -> Option<f32> {
        if self.scene.store().is_animating(id, P_SHAPE_MIX) { self.scene.get(id, P_SHAPE_MIX) } else { None }
    }

    /// Use the scene's just-sampled local geometry, independent of paint order.
    /// Common ancestor transforms (including scroll) apply to the whole diagram.
    #[inline]
    pub(in crate::runtime) fn project_shape_links(&self) {
        if self.tree.versioned_shape_nodes.is_empty() {
            return;
        }
        self.project_shape_links_cold();
    }

    #[cold]
    #[inline(never)]
    fn project_shape_links_cold(&self) {
        let mut path = String::new();
        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.nodes.get(i) else { continue };
            let Some(link) = n.vis.shape_builder.as_ref().and_then(|b| b.link()) else { continue };
            if link.active() {
                link.sync(self.shape_progress(n.id));
            }
            let Some(parent) = n.parent() else { continue };
            let Some(canvas) = self.scene.presented(n.id) else { continue };
            let mut frame = |key: &str| {
                path.clear();
                path.push_str(self.tree.nodes[parent].path.as_str());
                commit::path::push_segment(&mut path, Some(key), 0);
                let &id = self.tree.path_ids.get(path.as_str())?;
                let node = &self.tree.nodes[*self.tree.node_index.get(&id)?];
                let p = self.scene.presented(id)?;
                let k = self.scene.get(id, P_SCALE).unwrap_or(node.static_scale) * p.transform.scale.x;
                let [ox, oy] = node.vis.origin.unwrap_or([0.5, 0.5]);
                Some([
                    p.rect.x - canvas.rect.x + p.rect.w * ox * (1.0 - k),
                    p.rect.y - canvas.rect.y + p.rect.h * oy * (1.0 - k),
                    p.rect.w * k,
                    p.rect.h * k,
                ])
            };
            link.update(&mut frame);
        }
    }
}
