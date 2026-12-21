//! Fold rows that open or shut together move as one block. Consecutive `El::fold_glide` rows a
//! commit brings into a growth stack (or takes out of it) share one spring, which fills them top
//! to bottom (or empties them bottom to top) under one feathered edge, as a code diff opens a
//! hunk. On their own spring each, every row of the block would open at once, each half open
//! under an edge of its own, and the rows below would cross the block's lower lines.
use super::*;
use crate::growth::{FoldGlide, GrowTrack};
use rune_core::SmallBuf;

/// Slice length above which `order`, `opened`, and `shut` build a temporary SipHash lookup index.
const INDEX_THRESHOLD: usize = 16;

/// SipHash first-occurrence index (`NodeId`s derive from element paths/keys).
fn index_positions(ids: &[NodeId]) -> std::collections::HashMap<NodeId, usize> {
    let mut map = std::collections::HashMap::with_capacity(ids.len());
    for (i, &id) in ids.iter().enumerate() { map.entry(id).or_insert(i); }
    map
}

#[inline]
fn lookup_order_pos(order: &[NodeId], index: &mut Option<std::collections::HashMap<NodeId, usize>>, seen: &mut bool, first: NodeId) -> Option<usize> {
    if let Some(map) = index.as_ref() { return map.get(&first).copied(); }
    if order.len() > INDEX_THRESHOLD && *seen { return index.insert(index_positions(order)).get(&first).copied(); }
    *seen = true;
    order.iter().position(|&id| id == first)
}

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
        let first = grows.get(ids.first()?)?;
        let spring = first.glide()?;
        // Start from `+0.0` to match `Iterator::sum` (`-0.0` -> `+0.0`) in forward order.
        let (mut h_sum, mut target_sum) = (0.0_f32, 0.0_f32);
        let (mut extents, mut targets) = (Vec::with_capacity(ids.len()), Vec::with_capacity(ids.len()));
        for (i, id) in ids.iter().enumerate() {
            let g = if i == 0 { first } else { grows.get(id)? };
            h_sum += g.h;
            target_sum += g.target;
            extents.push(g.target.max(g.h));
            targets.push(g.target);
        }
        let mut track = GrowTrack::settled(h_sum);
        track.set_kind(false, true, Some((FoldGlide { spring, feather: first.feather() }, f32::INFINITY)));
        track.retarget(target_sum);
        Some(GrowthRun::Formed { rows: ids.to_vec(), extents, targets, track })
    }

    /// A commit's verdict on the block: true while every row still aims where it did and they
    /// still stand together in `order`. Otherwise it breaks, and each row carries on alone from
    /// where it is, the row at the edge with the block's speed.
    #[doc(hidden)] pub fn commit(&mut self, order: &[NodeId], grows: &mut HashMap<NodeId, GrowTrack>) -> bool {
        let GrowthRun::Formed { rows, .. } = self else { return false };
        let order_pos = (rows.len() > 1 && order.len() > INDEX_THRESHOLD).then(|| index_positions(order));
        self.commit_indexed(order, order_pos.as_ref(), grows)
    }

    fn commit_indexed(&mut self, order: &[NodeId], order_pos: Option<&std::collections::HashMap<NodeId, usize>>, grows: &mut HashMap<NodeId, GrowTrack>) -> bool {
        let GrowthRun::Formed { rows, extents, targets, track } = self else { return false };
        let intact = rows.iter().enumerate().try_fold(None::<usize>, |prev, (i, id)| {
            let target = targets.get(i).copied();
            let must_exist = target.is_some_and(|t| t > 1e-4);
            if let Some(t) = target {
                let ok = if must_exist {
                    grows.get(id).is_some_and(|g| (g.target - t).abs() < 1e-4)
                } else {
                    grows.get(id).is_none_or(|g| (g.target - t).abs() < 1e-4)
                };
                if !ok { return None; }
            }
            match order_pos.map_or_else(|| order.iter().position(|o| o == id), |m| m.get(id).copied()) {
                Some(idx) if prev.is_some_and(|p| idx != p + 1) => None,
                Some(idx) => Some(Some(idx)),
                None if must_exist => None,
                None => Some(prev),
            }
        });
        if intact.flatten().is_some() { return true; }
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
        self.step_with_margins(steps, spring, edge, grows, &HashMap::default()).0
    }

    fn step_with_margins(
        &mut self,
        steps: crate::growth::Substeps,
        spring: rune_motion::Spring,
        edge: &crate::growth::StreamEdge,
        grows: &mut HashMap<NodeId, GrowTrack>,
        margins: &HashMap<NodeId, RowMargin>,
    ) -> (f32, bool) {
        let GrowthRun::Formed { rows, extents, track, .. } = self else { return (0.0, false) };
        for dt in steps {
            track.step_by(dt, spring, edge, false, false);
        }
        let (mut left, mut grown, mut paced_changed) = (track.h, 0.0, false);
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
            if !g.streaming && g.paced() && (h0 + 1.0 < g.target) != (h + 1.0 < g.target) { paced_changed = true; }
            g.h = h;
            g.v = if at_edge { track.v } else { 0.0 };
            g.mask = if at_edge { track.mask } else { 0.0 };
        }
        (grown, paced_changed)
    }
}

impl tracks::MotionState {
    /// At a commit, after the stack's rows have their new targets: breaks blocks this commit
    /// changed and forms new ones from runs of rows in `order` that were `opened` (new fold rows
    /// growing from nothing) or `shut` (fold rows that left) by it.
    #[doc(hidden)] pub fn link_growth_runs(&mut self, stack: &mut Stack, order: &[NodeId], opened: &[NodeId], shut: &[NodeId]) {
        let grows = &mut self.grows;
        if !stack.runs.is_empty() {
            let order_pos = (order.len() > INDEX_THRESHOLD).then(|| index_positions(order));
            stack.runs.retain_mut(|run| run.commit_indexed(order, order_pos.as_ref(), grows));
        }
        for id in shut { if let Some(g) = grows.get_mut(id) { g.retarget(0.0); } }
        let fold = |g: &GrowTrack| (g.glide(), g.feather());
        let (mut block, mut set_index) = (Vec::<NodeId>::new(), None::<std::collections::HashSet<NodeId>>);
        for set in [opened, shut] {
            if set.is_empty() { continue; }
            block.clear();
            let index = if set.len() > INDEX_THRESHOLD {
                let s = set_index.get_or_insert_with(std::collections::HashSet::new);
                s.clear();
                s.reserve(set.len());
                s.extend(set.iter().copied());
                Some(&*s)
            } else { None };
            let mut block_fold = None;
            for id in order.iter().map(Some).chain([None]) {
                let cur_fold = id.filter(|&id| index.map_or_else(|| set.contains(id), |s| s.contains(id)))
                    .and_then(|id| grows.get(id))
                    .filter(|g| g.glide().is_some() && !g.staged() && g.lift() == 0.0)
                    .map(fold);
                if let (Some(cf), Some(id)) = (cur_fold, id) && block_fold.is_none_or(|prev| prev == cf) {
                    block.push(*id);
                    block_fold = Some(cf);
                    continue;
                }
                if block.len() > 1 && let Some(run) = GrowthRun::link(&block, grows) { stack.runs.push(run); }
                block.clear();
                block_fold = None;
                if let (Some(cf), Some(id)) = (cur_fold, id) { block.push(*id); block_fold = Some(cf); }
            }
        }
        self.mark_growth_active();
    }

    /// Steps a stack's blocks before its rows, and returns each active run row (which skips its
    /// own step this frame, paired with whether it started at zero height and whether its run held
    /// behind an unrevealed paced row) and how far they grew.
    #[doc(hidden)] pub fn step_growth_runs(stack: &mut Stack, grows: &mut HashMap<NodeId, GrowTrack>, steps: crate::growth::Substeps, spec: crate::el::GrowthSpec) -> (Vec<RunRow>, f32) {
        let mut rows = SmallBuf::new();
        let grown = Self::step_growth_runs_into(stack, grows, steps, spec, &mut rows);
        (rows.into_vec(), grown)
    }

    /// Clears `out_rows`, steps `stack`'s active runs into it, and returns how far they grew.
    pub(super) fn step_growth_runs_into(
        stack: &mut Stack, grows: &mut HashMap<NodeId, GrowTrack>,
        steps: crate::growth::Substeps, spec: crate::el::GrowthSpec, out_rows: &mut SmallBuf<RunRow, 16>,
    ) -> f32 {
        out_rows.clear();
        let (mut grown, order, closing, margins) = (0.0, &stack.order, &stack.closing, &stack.margins);
        let (mut first_unrevealed_paced, mut order_pos, mut seen_pos) = (None::<Option<usize>>, None, false);
        stack.runs.retain_mut(|run| {
            let waiting_on_paced = if let GrowthRun::Formed { rows: r, track, .. } = &*run
                && track.h <= 1e-4 && track.target > 0.0 && let Some(&first) = r.first()
            {
                let first_paced = *first_unrevealed_paced.get_or_insert_with(|| {
                    order.iter().position(|id| {
                        !closing.contains_key(id)
                            && grows.get(id).is_some_and(|g| !g.streaming && g.paced() && g.h + 1.0 < g.target)
                    })
                });
                first_paced.is_some_and(|p_idx| lookup_order_pos(order, &mut order_pos, &mut seen_pos, first).is_some_and(|p| p_idx < p))
            } else { false };
            out_rows.extend(run.rows().iter().map(|&id| RunRow {
                id,
                started_zero: grows.get(&id).is_some_and(|g| g.h <= 1e-4),
                held: waiting_on_paced,
            }));
            if waiting_on_paced { return true; }
            let (delta, paced_changed) = run.step_with_margins(steps, spec.spring, &spec.edge, grows, margins);
            grown += delta;
            if paced_changed { first_unrevealed_paced = None; }
            run.moving()
        });
        grown
    }
}
