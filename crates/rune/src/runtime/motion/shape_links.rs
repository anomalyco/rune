use super::*;

impl RuntimeCore {
    /// Use the scene's just-sampled local geometry, independent of paint order.
    /// Common ancestor transforms (including scroll) apply to the whole diagram.
    pub(in crate::runtime) fn project_shape_links(&self) {
        let mut path = String::new();
        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.nodes.get(i) else { continue };
            let Some(link) = n.vis.shape_builder.as_ref().and_then(|b| b.link.as_ref()) else { continue };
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
            link.update(frame(&link.keys[0]).zip(frame(&link.keys[1])).map(|(a, b)| [a, b]));
        }
    }
}
