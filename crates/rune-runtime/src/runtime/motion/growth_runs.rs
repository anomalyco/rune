//! Fold rows that open or shut together move as one block. Consecutive `El::fold_glide` rows a
//! commit brings into a growth stack (or takes out of it) share one spring, which fills them top
//! to bottom (or empties them bottom to top) under one feathered edge, as a code diff opens a
//! hunk. On their own spring each, every row of the block would open at once, each half open
//! under an edge of its own, and the rows below would cross the block's lower lines.
use super::*;
use crate::growth::{FoldGlide, GrowTrack};

/// Per-row state reported by [`MotionState::step_growth_runs`] for rows in an active run.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RunRow {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub started_zero: bool,
    #[doc(hidden)] pub held: bool,
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum GrowthRun {
    /// Consecutive rows of one stack, moving on one spring.
    Formed {
        rows: Vec<NodeId>,
        /// Each row's full extent: its target when opening, its height when shutting.
        extents: Vec<f32>,
        /// What each row aimed at when the block formed; a later change to any breaks the block.
        targets: Vec<f32>,
        /// The block's height on the rows' fold spring.
        track: GrowTrack,
    },
    /// The block no longer stands: it broke at the commit that moved a row off its aim, and its
    /// rows carry on alone from where they are.
    Broken,
}

impl GrowthRun {
    /// One block of `ids` (consecutive rows of one stack), from their tracks as they stand.
    #[doc(hidden)] pub fn link(ids: &[NodeId], grows: &HashMap<NodeId, GrowTrack>) -> Option<GrowthRun> {
        let tracks: Vec<&GrowTrack> = ids.iter().map(|id| grows.get(id)).collect::<Option<_>>()?;
        let spring = tracks[0].glide()?;
        let mut track = GrowTrack::settled(tracks.iter().map(|g| g.h).sum());
        track.set_kind(false, true, Some((FoldGlide { spring, feather: tracks[0].feather() }, f32::INFINITY)));
        track.retarget(tracks.iter().map(|g| g.target).sum());
        Some(GrowthRun::Formed {
            rows: ids.to_vec(),
            extents: tracks.iter().map(|g| g.target.max(g.h)).collect(),
            targets: tracks.iter().map(|g| g.target).collect(),
            track,
        })
    }

    /// A commit's verdict on the block: true while every row still aims where it did and they
    /// still stand together in `order`. Otherwise it breaks, and each row carries on alone from
    /// where it is, the row at the edge with the block's speed.
    #[doc(hidden)] pub fn commit(&mut self, order: &[NodeId], grows: &mut HashMap<NodeId, GrowTrack>) -> bool {
        let GrowthRun::Formed { rows, extents, targets, track } = self else { return false };
        let aims = rows.iter().zip(&*targets).all(|(id, &t)| {
            if t > 1e-4 {
                grows.get(id).is_some_and(|g| (g.target - t).abs() < 1e-4) && order.contains(id)
            } else {
                grows.get(id).is_none_or(|g| (g.target - t).abs() < 1e-4)
            }
        });
        let present: Vec<usize> = rows.iter().filter_map(|id| order.iter().position(|o| o == id)).collect();
        if aims && !present.is_empty() && present.windows(2).all(|w| w[1] == w[0] + 1) { return true; }
        let speed = track.v;
        for (id, &extent) in rows.iter().zip(&*extents) {
            if let Some(g) = grows.get_mut(id)
                && g.h > 1e-4
                && g.h < extent - 1e-4
                && (g.h - g.target).abs() > 1e-4
            {
                g.v = speed;
            }
        }
        *self = GrowthRun::Broken;
        false
    }

    /// The block's rows, none of them once it has broken.
    fn rows(&self) -> &[NodeId] {
        match self {
            GrowthRun::Formed { rows, .. } => rows,
            GrowthRun::Broken => &[],
        }
    }

    /// Whether the block still has motion to step.
    #[doc(hidden)] pub fn moving(&self) -> bool {
        matches!(self, GrowthRun::Formed { track, .. } if track.moving())
    }

    /// Steps the block and gives each row its share: rows above the edge whole, the row at the
    /// edge its part and the feather, rows past it nothing. Returns how far the rows grew.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn step(&mut self, steps: crate::growth::Substeps, spring: rune_motion::Spring, edge: &crate::growth::StreamEdge, grows: &mut HashMap<NodeId, GrowTrack>) -> f32 {
        self.step_with_margins(steps, spring, edge, grows, &HashMap::default())
    }

    fn step_with_margins(
        &mut self,
        steps: crate::growth::Substeps,
        spring: rune_motion::Spring,
        edge: &crate::growth::StreamEdge,
        grows: &mut HashMap<NodeId, GrowTrack>,
        margins: &HashMap<NodeId, RowMargin>,
    ) -> f32 {
        let GrowthRun::Formed { rows, extents, track, .. } = self else { return 0.0 };
        for dt in steps {
            track.step_by(dt, spring, edge, false, false);
        }
        let (mut left, mut grown) = (track.h, 0.0);
        for (id, &extent) in rows.iter().zip(&*extents) {
            let h = left.clamp(0.0, extent);
            left -= extent;
            let Some(g) = grows.get_mut(id) else { continue };
            let at_edge = h > 1e-4 && h < extent - 1e-4;
            let h0 = g.h;
            let (mt0, mb0, mt1, mb1) = if !margins.is_empty()
                && let Some(m) = margins.get(id)
            {
                let (t0, b0) = m.effective(h0);
                let (t1, b1) = m.effective(h);
                (t0, b0, t1, b1)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            grown += ((h + mt1 + mb1) - (h0 + mt0 + mb0)).max(0.0);
            g.h = h;
            g.v = if at_edge { track.v } else { 0.0 };
            g.mask = if at_edge { track.mask } else { 0.0 };
        }
        grown
    }
}

impl tracks::MotionState {
    /// At a commit, after the stack's rows have their new targets: breaks blocks this commit
    /// changed and forms new ones from runs of rows in `order` that were `opened` (new fold rows
    /// growing from nothing) or `shut` (fold rows that left) by it.
    #[doc(hidden)] pub fn link_growth_runs(&mut self, stack: &mut Stack, order: &[NodeId], opened: &[NodeId], shut: &[NodeId]) {
        let grows = &mut self.grows;
        stack.runs.retain_mut(|run| run.commit(order, grows));
        for id in shut {
            if let Some(g) = grows.get_mut(id) { g.retarget(0.0); }
        }
        let fold = |g: &GrowTrack| (g.glide(), g.feather());
        for set in [opened, shut] {
            let mut block: Vec<NodeId> = Vec::new();
            for id in order.iter().map(Some).chain([None]) {
                let eligible = id.filter(|id| set.contains(id))
                    .and_then(|id| grows.get(id))
                    .filter(|g| g.glide().is_some() && !g.staged() && g.lift() == 0.0);
                if let (Some(g), Some(id)) = (eligible, id)
                    && block.last().and_then(|last| grows.get(last)).is_none_or(|last| fold(last) == fold(g))
                {
                    block.push(*id);
                    continue;
                }
                if block.len() > 1 && let Some(run) = GrowthRun::link(&block, grows) {
                    stack.runs.push(run);
                }
                block.clear();
                if let (Some(_), Some(id)) = (eligible, id) { block.push(*id); }
            }
        }
        self.mark_growth_active();
    }

    /// Steps a stack's blocks before its rows, and returns each active run row (which skips its
    /// own step this frame, paired with whether it started at zero height and whether its run held
    /// behind an unrevealed paced row) and how far they grew.
    #[doc(hidden)] pub fn step_growth_runs(
        stack: &mut Stack,
        grows: &mut HashMap<NodeId, GrowTrack>,
        steps: crate::growth::Substeps,
        spec: crate::el::GrowthSpec,
    ) -> (Vec<RunRow>, f32) {
        let (mut rows, mut grown) = (Vec::new(), 0.0);
        let order = &stack.order;
        let closing = &stack.closing;
        let margins = &stack.margins;
        stack.runs.retain_mut(|run| {
            let waiting_on_paced = matches!(run, GrowthRun::Formed { rows: r, track, .. }
                if track.h <= 1e-4 && track.target > 0.0
                    && r.first()
                        .and_then(|&first| order.iter().position(|&id| id == first))
                        .is_some_and(|pos| {
                            order[..pos].iter().any(|id| {
                                !closing.contains_key(id)
                                    && grows.get(id).is_some_and(|g| !g.streaming && g.paced() && g.h + 1.0 < g.target)
                            })
                        }));
            rows.extend(run.rows().iter().map(|&id| RunRow {
                id,
                started_zero: grows.get(&id).is_some_and(|g| g.h <= 1e-4),
                held: waiting_on_paced,
            }));
            if waiting_on_paced {
                return true;
            }
            grown += run.step_with_margins(steps, spec.spring, &spec.edge, grows, margins);
            run.moving()
        });
        (rows, grown)
    }
}
