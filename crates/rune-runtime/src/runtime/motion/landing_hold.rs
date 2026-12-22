//! `El::hold_landing_width`: a column whose width springs (a side panel opening beside it) takes
//! its landing layout at once, so its text wraps once, and slides as one from where its first
//! child in view was drawn. The commit lands the held subtree's layout and gives the holding
//! element an offset of that child's jump, which springs back to its own offset.
use super::*;

/// The nodes the last commit held at their landing width, kept for the frame that draws them:
/// motion checks take that frame's re-layout as designed.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct LandingHolds(HashSet<NodeId>);

impl LandingHolds {
    #[doc(hidden)] pub fn clear(&mut self) {
        self.0.clear();
    }

    #[doc(hidden)] pub fn holds(&self, id: NodeId) -> bool {
        !self.0.is_empty() && self.0.contains(&id)
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_set(&mut self.0, 16);
    }
}

impl tracks::MotionState {
    /// Marks in `held`, per node of `nodes`, those this commit lands under an
    /// `El::hold_landing_width` element whose width changes, and returns each such element's
    /// index with how far it shifts so its anchor child stays where it was drawn. `held` stays
    /// empty when nothing holds.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn landing_holds(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        old: &types::OldTreeView<'_>,
        old_geom: types::NodeGeom<'_>,
        seen: &crate::runtime::paint::state::BitVec,
        scene: &Scene,
        animated: bool,
        reduced_motion: bool,
        held: &mut Vec<bool>,
    ) -> Vec<(usize, f32)> {
        held.clear();
        let mut out = Vec::new();
        if !animated || reduced_motion {
            return out;
        }
        let cap = tree.slot_cap();
        let mut stack: Vec<usize> = Vec::new();
        for (i, n) in tree.walk_present_nodes() {
            if !n.vis.cold.get().is_some_and(|c| c.hold_landing) || n.has_live_rect() || !scene_access::contains_at(tree, scene, i, n.id) {
                continue;
            }
            let Some(drawn) = scene_access::frame_or_old_at(tree, old, old_geom, scene, i, n.id) else { continue };
            let was = scene.store().target(n.id, prop::FRAME).unwrap_or(drawn);
            if (was.w - geom.w(n)).abs() < 0.5 {
                continue;
            }
            let present: Vec<usize> = tree
                .children(i)
                .filter(|&c| {
                    if !tree.is_present(c) { return false; }
                    let cn = tree.node(c);
                    !cn.has_live_rect()
                        && scene_access::contains_at(tree, scene, c, cn.id)
                        && !scene_access::is_exiting_phase_at(scene, c, cn.id)
                })
                .collect();
            let anchor = present.iter().copied()
                .find(|&c| old.old_slot_by_id(tree.node(c).id, Some(c)).is_some_and(|o| Self::drew_old(old, seen, o, &mut stack)))
                .or(present.first().copied());
            let jump = anchor.and_then(|c| scene_access::frame_or_old_at(tree, old, old_geom, scene, c, tree.node(c).id).map(|r| r.x - geom.local_tree(tree, c).x)).unwrap_or(0.0);
            held.resize(cap, false);
            for j in tree.walk_present_from(i) {
                held[j] = true;
                self.landing_holds.0.insert(tree.node(j).id);
            }
            out.push((i, drawn.x - geom.local_tree(tree, i).x + jump));
        }
        out
    }

    /// Whether old node `o`, or anything under it, drew in the last build.
    fn drew_old(old: &types::OldTreeView<'_>, seen: &crate::runtime::paint::state::BitVec, o: usize, stack: &mut Vec<usize>) -> bool {
        if seen.len() != old.saved_slot_len() {
            return false;
        }
        stack.clear();
        stack.push(o);
        while let Some(s) = stack.pop() {
            if seen.get(s) == Some(&true) {
                return true;
            }
            for c in old.old_children(s) {
                if old.was_alive(c) {
                    stack.push(c);
                }
            }
        }
        false
    }
}
