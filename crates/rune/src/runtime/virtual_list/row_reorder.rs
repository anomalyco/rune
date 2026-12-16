//! Rows a commit reorders in a growth stack, and so in a virtual list, slide from where they
//! were drawn into their new places. A growth stack owns its rows' vertical places and lays them
//! out at once, so without this a reordered row would jump there in one frame.
//!
//! Only a change of order counts. The rows a stack held before and after the commit are placed
//! twice, in their old order and in their new one, each at its presented height, and a row slides
//! by the difference. Rows that kept their order relative to each other (the old places that
//! still increase) place the same unless a moved row passed them, which moves them by its
//! height. Rows that came or went, window shifts, estimate corrections and height changes move
//! no row here: growth carries those, as it does a row inserted or removed above another.
use super::*;

#[path = "handoff.rs"]
pub(in crate::runtime) mod handoff;
pub(in crate::runtime) mod joined;

/// One growth stack's rows that the last commit reordered.
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct Reorder {
    /// How far each moved row's top jumped: where it was drawn, less where it now lays out.
    jumps: HashMap<NodeId, f32>,
    old_at: HashMap<NodeId, usize>,
    kept: Vec<(NodeId, usize)>,
    before: Vec<(usize, NodeId)>,
    was: HashMap<NodeId, f32>,
}

impl Reorder {
    /// Measures a commit taking the stack from `old` to `new` presented order, given each row's
    /// presented height (`None` for a row with none), its old and new effective vertical margins
    /// `(top, bottom)`, and the gap between rows. A commit that lands its changes (`animates`
    /// false) moves nothing.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn measure(
        &mut self,
        animates: bool,
        old: &[NodeId],
        new: &[NodeId],
        gap: f32,
        h: impl Fn(NodeId) -> Option<f32>,
        old_margin: impl Fn(NodeId) -> (f32, f32),
        new_margin: impl Fn(NodeId) -> (f32, f32),
    ) {
        self.jumps.clear();
        if !animates || old == new {
            return;
        }
        self.old_at.clear();
        self.old_at.extend(
            old.iter()
                .enumerate()
                .filter(|(_, id)| h(**id).is_some())
                .map(|(k, id)| (*id, k)),
        );
        self.kept.clear();
        self.kept.extend(
            new.iter()
                .filter_map(|id| self.old_at.get(id).map(|&k| (*id, k))),
        );
        if self.kept.windows(2).all(|w| w[0].1 < w[1].1) {
            return;
        }
        self.before.clear();
        self.before.extend(self.kept.iter().map(|&(id, k)| (k, id)));
        rune_core::sort::small_sort_unstable_by(&mut self.before, |a, b| a.0 < b.0);
        let mut top = 0.0;
        self.was.clear();
        for (idx, &(_, id)) in self.before.iter().enumerate() {
            if idx > 0 {
                top += gap;
            }
            let (mt, mb) = old_margin(id);
            top += mt;
            self.was.insert(id, top);
            top += h(id).unwrap_or(0.0) + mb;
        }
        let mut top = 0.0;
        for (idx, &(id, _)) in self.kept.iter().enumerate() {
            if idx > 0 {
                top += gap;
            }
            let (mt, mb) = new_margin(id);
            top += mt;
            let jump = self.was[&id] - top;
            if jump.abs() > 1.0 / 64.0 {
                self.jumps.insert(id, jump);
            }
            top += h(id).unwrap_or(0.0) + mb;
        }
    }

    pub(in crate::runtime) fn jump(&self, id: NodeId) -> f32 {
        self.jumps.get(&id).copied().unwrap_or(0.0)
    }

    /// Clears and releases transient reorder scratch buffers while idle and trims excess `jumps`
    /// capacity.
    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::{shrink_clear, shrink_map};
        shrink_map(&mut self.jumps, 16);
        self.old_at.clear();
        shrink_map(&mut self.old_at, 0);
        shrink_clear(&mut self.kept, 0);
        shrink_clear(&mut self.before, 0);
        self.was.clear();
        shrink_map(&mut self.was, 0);
    }

    #[inline]
    pub(in crate::runtime) fn estimated_bytes(&self) -> usize {
        self.jumps
            .capacity()
            .saturating_mul(size_of::<(NodeId, f32)>() + 1)
            .saturating_add(
                self.old_at
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, usize)>() + 1),
            )
            .saturating_add(self.kept.capacity().saturating_mul(size_of::<(NodeId, usize)>()))
            .saturating_add(self.before.capacity().saturating_mul(size_of::<(usize, NodeId)>()))
            .saturating_add(
                self.was
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, f32)>() + 1),
            )
    }
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct LiveRow {
    pub ink: bool,
    /// Some(0) for a resizing row: its inset still rides its height.
    pub shift: Option<f32>,
    /// A row that stays put can gain or lose a joined corner as its neighbour moves.
    pub joins: bool,
}

impl RuntimeCore {
    pub(in crate::runtime) fn live_row(&self, row: &Node, reorder: &Reorder, ink: bool, joins: bool, list: &crate::el::virtual_list::VirtualList, range: &std::ops::Range<usize>) -> Option<(NodeId, LiveRow)> {
        let jump = reorder.jump(row.id);
        let shift = (jump != 0.0 || ink && self.motion.grows.get(&row.id).is_some_and(|g| g.moving())).then_some(jump);
        if shift.is_none() && !joins { return None; }
        let key = row.key.as_deref()?;
        (range.contains(&list.index_of(key)?) && list.drawn.iter().any(|old| old == key)).then_some((row.id, LiveRow { ink, shift, joins }))
    }

    /// Only a virtual list already showing its tail, in the same viewport, can grow it for a
    /// live arrival. If its viewport changes height too (a tray closing under it), landing
    /// both together avoids first moving by the tray's height and then back by the row's.
    pub(in crate::runtime) fn live_tail(&self, nodes: &[Node], i: usize, tx: &Tx, stack: &mut Stack) -> Option<std::ops::Range<usize>> {
        let node = &nodes[i];
        if !matches!(tx.commit, Commit::Animate | Commit::Unprompted) || node.instant_changes() || !tx.growth_asked().iter().any(|(key, _)| node.named(key)) { return None; }
        let list = self.commit.virtuals.get(node.path.as_str())?;
        let scroll = self.tree.id_of_path(&list.scroll_path)?;
        if list.nested || list.replaced_view() || list.drawn.is_empty() || !self.scroll.scrolls.get(&scroll)?.pinned() { return None; }
        // The list's own tail is the viewport's tail only if nothing extends below it.
        // A toolbar *after* the list may cover even its last overscanned rows.
        let parent = node.parent()?;
        if nodes[parent].id != scroll || nodes[i + 1..].iter().take_while(|n| n.parent() >= Some(parent))
            .any(|n| n.parent() == Some(parent) && n.target[3] > node.target[3]) { return None; }
        let range = list.visible_range(0.0, true);
        if (stack.viewport_height - list.viewport).abs() >= 1.0 / 64.0
            && let Some((_, row, room)) = tx.tail_rooms_asked().iter().rfind(|(key, _, _)| node.named(key))
        {
            if !range.contains(&list.index_of(row)?) { return None; }
            stack.handoff = self.tree.tail_handoff(&self.scene, &self.motion.grows, nodes, i, parent, row, room)?;
        }
        Some(range)
    }

    /// How far node `i`, a growth row, jumped because its stack's rows changed order this commit.
    pub(in crate::runtime) fn reorder_jump(&self, nodes: &[Node], i: usize) -> f32 {
        nodes[i].parent().and_then(|p| self.motion.stacks.get(&nodes[p].id)).map_or(0.0, |s| s.reorder.jump(nodes[i].id))
    }

    /// Starts row `id`'s offset `jump` points down from where it shows, so it stays where it was
    /// drawn, and springs it to `to` on `anim`, keeping the speed it had.
    pub(in crate::runtime) fn slide_reordered(&mut self, id: NodeId, jump: f32, to: rune_motion::Vec2, anim: Anim) {
        let now = self.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let speed = self.scene.store().velocity(id, prop::OFFSET).filter(|v| *v != rune_motion::Vec2::ZERO);
        self.scene.set(id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + jump));
        self.scene.animate(id, prop::OFFSET, to, anim);
        if let Some(v) = speed {
            self.scene.store_mut().animate_with_velocity(id, prop::OFFSET, to, v, anim);
        }
    }
}

#[cfg(test)]
#[path = "../row_reorder_tests.rs"]
mod tests;
