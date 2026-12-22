//! Virtual-list row-reorder coordination: live-row tracking, pinned tail handoff, and joined
//! row seams. Non-virtual `El::growth(...)` reorder state (`Reorder`) and `RuntimeCore` slide
//! helpers live in `crate::runtime::motion::reorder`.
use super::*;

#[path = "handoff.rs"]
#[doc(hidden)] pub mod handoff;
#[doc(hidden)] pub mod joined;

#[doc(hidden)] pub use crate::runtime::motion::reorder::Reorder;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LiveRow {
    pub ink: bool,
    /// Some(0) for a resizing row: its inset still rides its height.
    pub shift: Option<f32>,
    /// A row that stays put can gain or lose a joined corner as its neighbour moves.
    pub joins: bool,
}

impl RuntimeCore {
    #[doc(hidden)] pub fn live_row(&self, row: &Node, reorder: &Reorder, ink: bool, joins: bool, list: &crate::el::virtual_list::VirtualList, range: &std::ops::Range<usize>) -> Option<(NodeId, LiveRow)> {
        let jump = reorder.jump(row.id);
        let shift = (jump != 0.0 || ink && self.motion.grows.get(&row.id).is_some_and(|g| g.moving())).then_some(jump);
        if shift.is_none() && !joins { return None; }
        let key = row.key.as_deref()?;
        (range.contains(&list.index_of(key)?) && list.drawn.iter().any(|old| old == key)).then_some((row.id, LiveRow { ink, shift, joins }))
    }

    /// Only a virtual list already showing its tail, in the same viewport, can grow it for a
    /// live arrival. If its viewport changes height too (a tray closing under it), landing
    /// both together avoids first moving by the tray's height and then back by the row's.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn live_tail(&self, old: &types::OldTreeView<'_>, geom: types::NodeGeom<'_>, old_geom: types::NodeGeom<'_>, i: usize, tx: &Tx, stack: &mut Stack) -> Option<std::ops::Range<usize>> {
        let node = self.tree.node(i);
        if !matches!(tx.commit, Commit::Animate | Commit::Unprompted) || node.instant_changes() || !tx.growth_asked().iter().any(|(key, _)| node.named(key)) { return None; }
        let list = self.commit.virtuals.get(node.path.as_str())?;
        let scroll = self.tree.id_of_path(&list.scroll_path)?;
        if list.nested || list.replaced_view() || list.drawn.is_empty() || !self.scroll.scrolls.get(&scroll)?.pinned() { return None; }
        // The list's own tail is the viewport's tail only if nothing extends below it.
        // A toolbar *after* the list may cover even its last overscanned rows.
        let parent = node.parent()?;
        let node_bot = geom.target_tree(&self.tree, i)[3];
        if self.tree.node(parent).id != scroll
            || self.tree
                .children(parent)
                .skip_while(|&j| j != i)
                .skip(1)
                .filter(|&j| self.tree.is_present(j))
                .any(|j| geom.target_tree(&self.tree, j)[3] > node_bot)
        {
            return None;
        }
        let range = list.visible_range(0.0, true);
        if (stack.viewport_height - list.viewport).abs() >= 1.0 / 64.0
            && let Some((_, row, room)) = tx.tail_rooms_asked().iter().rfind(|(key, _, _)| node.named(key))
        {
            if !range.contains(&list.index_of(row)?) { return None; }
            stack.handoff = self.tree.tail_handoff(&self.scene, &self.motion.grows, old, geom, old_geom, i, parent, row, room)?;
        }
        Some(range)
    }
}
