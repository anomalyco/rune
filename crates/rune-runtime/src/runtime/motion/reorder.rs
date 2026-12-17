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
#![forbid(unsafe_code)]

use super::*;

/// One growth stack's rows that the last commit reordered.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct Reorder {
    /// How far each moved row's top jumped: where it was drawn, less where it now lays out.
    #[doc(hidden)] pub jumps: HashMap<NodeId, f32>,
    #[doc(hidden)] pub old_at: HashMap<NodeId, usize>,
    #[doc(hidden)] pub kept: Vec<(NodeId, usize)>,
    #[doc(hidden)] pub before: Vec<(usize, NodeId)>,
    #[doc(hidden)] pub was: HashMap<NodeId, f32>,
}

impl Reorder {
    /// Measures a commit taking the stack from `old` to `new` presented order, given each row's
    /// presented height (`None` for a row with none), its old and new effective vertical margins
    /// `(top, bottom)`, and the gap between rows. A commit that lands its changes (`animates`
    /// false) moves nothing.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn measure(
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

    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.jumps.is_empty()
    }

    #[doc(hidden)] pub fn jump(&self, id: NodeId) -> f32 {
        self.jumps.get(&id).copied().unwrap_or(0.0)
    }

    /// Clears and releases transient reorder scratch buffers while idle and trims excess `jumps`
    /// capacity.
    #[doc(hidden)] pub fn rest(&mut self) {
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
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.jumps
            .capacity()
            .saturating_mul(size_of::<(NodeId, f32)>() + 1)
            .saturating_add(
                self.old_at
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, usize)>() + 1),
            )
            .saturating_add(
                self.kept
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, usize)>()),
            )
            .saturating_add(
                self.before
                    .capacity()
                    .saturating_mul(size_of::<(usize, NodeId)>()),
            )
            .saturating_add(
                self.was
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, f32)>() + 1),
            )
    }
}

impl RuntimeCore {
    /// How far node `i`, a growth row, jumped because its stack's rows changed order this commit.
    #[doc(hidden)] pub fn reorder_jump(&self, nodes: &[Node], i: usize) -> f32 {
        nodes[i]
            .parent()
            .and_then(|p| self.motion.stacks.get(&nodes[p].id))
            .map_or(0.0, |s| s.reorder.jump(nodes[i].id))
    }

    /// Starts row `id`'s offset `jump` points down from where it shows, so it stays where it was
    /// drawn, and springs it to `to` on `anim`, keeping the speed it had.
    #[doc(hidden)] pub fn slide_reordered(
        &mut self,
        id: NodeId,
        jump: f32,
        to: rune_motion::Vec2,
        anim: Anim,
    ) {
        let now = self
            .scene
            .get(id, prop::OFFSET)
            .unwrap_or(rune_motion::Vec2::ZERO);
        let speed = self
            .scene
            .store()
            .velocity(id, prop::OFFSET)
            .filter(|v| *v != rune_motion::Vec2::ZERO);
        self.scene.set(
            id,
            prop::OFFSET,
            rune_motion::Vec2::new(now.x, now.y + jump),
        );
        self.scene.animate(id, prop::OFFSET, to, anim);
        if let Some(v) = speed {
            self.scene
                .store_mut()
                .animate_with_velocity(id, prop::OFFSET, to, v, anim);
        }
    }
}
