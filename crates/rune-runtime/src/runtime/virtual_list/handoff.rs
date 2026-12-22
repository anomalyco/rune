//! The viewport and the panel that gave it room share the incoming row's actual height
//! track. Only local vertical edges that changed at their seam need a presentation delta.
use super::*;

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct GrowingHandoff {
    row: NodeId,
    viewport: NodeId,
    frames: Box<[(NodeId, rune_motion::Rect, f32, f32)]>,
    rows: Box<[(NodeId, f32, f32)]>,
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub enum Handoff {
    #[default]
    Idle,
    Growing(Box<GrowingHandoff>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Handoff>() == 8);

impl types::TreeState {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn tail_handoff(
        &self,
        scene: &Scene,
        grows: &HashMap<NodeId, GrowTrack>,
        old: &types::OldTreeView<'_>,
        geom: types::NodeGeom<'_>,
        old_geom: types::NodeGeom<'_>,
        stack: usize,
        viewport: usize,
        row: &str,
        room: &str,
    ) -> Option<Handoff> {
        let (r, panel) = self.walk_present_nodes().find(|(_, n)| n.named(room))?;
        let view = self.node(viewport);
        let old_slot = |id| old.old_slot_by_id(id, self.slot_of_id(id));
        let (oi_v, oi_p) = (old_slot(view.id)?, old_slot(panel.id)?);
        let (a, b) = (old_geom.target_old(old, oi_v), old_geom.target_old(old, oi_p));
        let (vt, pt) = (geom.target_tree(self, viewport), geom.target_tree(self, r));
        let close = |x: f32, y: f32| (x - y).abs() < 1.0 / 64.0;
        if pt[1] <= b[1] || !close(a[3], b[1]) || !close(vt[3], pt[1])
            || !close(pt[3], b[3]) || a[..3] != vt[..3] { return None; }
        let row = self.children(stack)
            .filter(|&c| self.is_present(c))
            .map(|c| self.node(c))
            .find(|n| n.key.as_deref() == Some(row) && !n.virtual_mount() && !n.is_implicit_static() && !scene.contains(n.id))?;
        let ancestors = |k| std::iter::successors(Some(k), |&j: &usize| self.parent_of(j));
        let mut chain: HashSet<usize> = ancestors(viewport).collect();
        chain.extend(ancestors(r));
        let frames: Box<[_]> = self.walk_present_nodes()
            .filter(|&(k, n)| chain.contains(&k) || self.contains_descendant(r, k)
                || (n.parent() == panel.parent() && old_slot(n.id).is_some_and(|oi| old_geom.target_old(old, oi) == geom.target_tree(self, k))))
            .filter_map(|(k, n)| {
                if n.has_live_rect() { return None; }
                let was = if n.is_implicit_static() { old_slot(n.id).map(|oi| old_geom.local_old(old, oi))? } else { scene.get(n.id, prop::FRAME)? };
                let nl = geom.local_tree(self, k);
                let (dy, dh) = (was.y - nl.y, was.h - nl.h);
                (dy != 0.0 || dh != 0.0).then_some((n.id, nl, dy, dh))
            }).collect();
        // A kept row can lose its footer to the arriving row. Tie that height to the same
        // progress too: independent whole-row and fold springs land at different tolerances.
        let rows: Box<[_]> = self.children(stack)
            .filter(|&c| self.is_present(c))
            .map(|c| self.node(c))
            .filter(|n| (n.whole() || n.glide.is_some()) && !n.streaming() && n.id != row.id)
            .filter_map(|n| {
                let from = grows.get(&n.id)?.h;
                let nh = geom.h(n);
                (from != nh).then_some((n.id, from, nh))
            }).collect();
        Some(Handoff::Growing(Box::new(GrowingHandoff { row: row.id, viewport: view.id, frames, rows })))
    }
}

impl Handoff {
    /// The row a running handoff grows.
    #[doc(hidden)] pub fn row(&self) -> Option<NodeId> {
        match self { Self::Growing(g) => Some(g.row), Self::Idle => None }
    }

    /// Updates each tracked handoff row's starting height to match its current growth track.
    #[doc(hidden)] pub fn sync_row_heights(&mut self, grows: &HashMap<NodeId, GrowTrack>) {
        if let Self::Growing(g) = self {
            for (id, from, _) in g.rows.iter_mut() {
                if let Some(track) = grows.get(id) {
                    *from = track.h;
                }
            }
        }
    }

    #[doc(hidden)] pub fn place(&mut self, grows: &mut HashMap<NodeId, GrowTrack>, scene: &mut rune_motion::Scene, tree: &mut types::TreeState, layout: &rune_layout::LayoutEngine, scrolls: &mut HashMap<NodeId, ScrollState>) -> bool {
        let Self::Growing(g) = self else { return false };
        let GrowingHandoff { row, viewport, frames, rows } = g.as_ref();
        let (left, rate) = grows.get(row).filter(|g| g.target > 0.0).map_or((0.0, 0.0), |g| ((1.0 - g.h / g.target).clamp(0.0, 1.0), g.v / g.target));
        for &(id, from, to) in rows.iter() {
            if let Some(g) = grows.get_mut(&id) && g.target == to { g.h = to + (from - to) * left; g.v = (to - from) * rate; }
        }
        // The edge was already paid for by the row. Don't add the same space to slack.
        if let Some(s) = scrolls.get_mut(viewport) { s.slack.follow = true; }
        for &(id, target, dy, dh) in frames.iter() {
            let Some(k) = tree.slot_of_id(id) else { continue };
            let nl = {
                let geom = tree.geom(layout);
                let n = tree.node(k);
                geom.local_with_parent(n, n.parent().and_then(|p| tree.get_node(p)))
            };
            if nl.y != target.y || nl.h != target.h { continue; }
            scene_access::set(tree, layout, scene, id, prop::FRAME, rune_motion::Rect { y: target.y + dy * left, h: target.h + dh * left, ..nl });
        }
        if left == 0.0 { *self = Self::Idle; }
        true
    }
}
