//! Which nodes sit in an exiting subtree, found once a frame. Hit registration, reports and
//! sticky headers ask this of most nodes; without it each asks the scene for every ancestor.

use super::*;

/// One flag per node of the tree generation and exiting root set it was filled for.
pub(in crate::runtime) enum Mask {
    /// Kept only for its scratch buffers: either nothing is exiting or the tree changed.
    Forgotten { exiting: Vec<bool>, roots: Vec<NodeId> },
    /// One flag per node for `nodes_gen` and exact exiting root list `roots`.
    Fresh { exiting: Vec<bool>, roots: Vec<NodeId>, nodes_gen: u64 },
}

impl Default for Mask {
    fn default() -> Self {
        Mask::Forgotten { exiting: Vec::new(), roots: Vec::new() }
    }
}

impl Mask {
    fn into_parts(self) -> (Vec<bool>, Vec<NodeId>) {
        match self {
            Mask::Forgotten { exiting, roots } | Mask::Fresh { exiting, roots, .. } => (exiting, roots),
        }
    }

    pub(in crate::runtime) fn forget(&mut self) {
        if matches!(self, Mask::Forgotten { .. }) {
            return;
        }
        let (exiting, roots) = std::mem::take(self).into_parts();
        *self = Mask::Forgotten { exiting, roots };
    }

    pub(in crate::runtime) fn rest(&mut self, live_nodes: usize) {
        use crate::runtime::rest::{shrink_clear, shrink_vec};
        let nf = live_nodes.saturating_mul(2).max(64);
        match self {
            Mask::Forgotten { exiting, roots } => {
                shrink_clear(exiting, nf);
                shrink_clear(roots, 16);
            }
            Mask::Fresh { exiting, roots, .. } => {
                shrink_vec(exiting, nf);
                shrink_vec(roots, 16);
            }
        }
    }

    #[inline]
    fn get(&self, i: usize, len: usize, nodes_gen: u64, scene_exiting: &[NodeId]) -> Option<bool> {
        match self {
            Mask::Fresh { exiting, roots, nodes_gen: g }
                if *g == nodes_gen && exiting.len() == len && roots.as_slice() == scene_exiting =>
            {
                exiting.get(i).copied()
            }
            Mask::Forgotten { .. } | Mask::Fresh { .. } => None,
        }
    }
}

impl RuntimeCore {
    /// Fills the mask for this frame's paint and reports. No-op in O(1) when nothing is exiting
    /// or when the mask already matches `nodes_gen` and `scene.exiting()`.
    #[inline]
    pub(in crate::runtime) fn begin_exit_mask(&mut self) {
        if self.scene.exiting().is_empty() {
            self.tree.exit_mask.forget();
            return;
        }
        self.begin_exit_mask_cold();
    }

    #[cold]
    #[inline(never)]
    fn begin_exit_mask_cold(&mut self) {
        let len = self.tree.nodes.len();
        let nodes_gen = self.tree.nodes_gen();
        if matches!(
            &self.tree.exit_mask,
            Mask::Fresh { exiting, roots, nodes_gen: g }
                if *g == nodes_gen && exiting.len() == len && roots.as_slice() == self.scene.exiting()
        ) {
            return;
        }
        let (mut exiting, mut roots) = std::mem::take(&mut self.tree.exit_mask).into_parts();
        roots.clear();
        roots.extend_from_slice(self.scene.exiting());
        exiting.clear();
        exiting.resize(len, false);
        for &id in &roots {
            if let Some(&i) = self.tree.node_index.get(&id)
                && i < len
            {
                exiting[i] = true;
            }
        }
        for i in 0..len {
            if exiting[i] {
                continue;
            }
            if let Some(p) = self.tree.nodes[i].parent() {
                exiting[i] = if p < i {
                    exiting[p]
                } else {
                    let mut cur = Some(p);
                    let mut any = false;
                    while let Some(k) = cur {
                        if exiting[k] {
                            any = true;
                            break;
                        }
                        cur = self.tree.nodes[k].parent();
                    }
                    any
                };
            }
        }
        self.tree.exit_mask = Mask::Fresh { exiting, roots, nodes_gen };
    }

    #[inline]
    pub(in crate::runtime) fn end_exit_mask(&mut self) {}

    #[inline]
    pub(crate) fn subtree_exiting(&self, i: usize) -> bool {
        if self.scene.exiting().is_empty() {
            return false;
        }
        self.subtree_exiting_slow(i)
    }

    fn subtree_exiting_slow(&self, mut i: usize) -> bool {
        let len = self.tree.nodes.len();
        if let Some(exiting) = self.tree.exit_mask.get(i, len, self.tree.nodes_gen(), self.scene.exiting()) {
            return exiting;
        }
        for _ in 0..len {
            let Some(node) = self.tree.nodes.get(i) else {
                return false;
            };
            if self.is_exiting(node.id) {
                return true;
            }
            let Some(parent) = node.parent() else {
                return false;
            };
            i = parent;
        }
        false
    }
}
