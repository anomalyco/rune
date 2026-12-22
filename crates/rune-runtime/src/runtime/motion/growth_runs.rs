//! Fold rows that open or shut together move as one block. Consecutive `El::fold_glide` rows a
//! commit brings into a growth stack (or takes out of it) share one spring, which fills them top
//! to bottom (or empties them bottom to top) under one feathered edge, as a code diff opens a
//! hunk. On their own spring each, every row of the block would open at once, each half open
//! under an edge of its own, and the rows below would cross the block's lower lines.
use std::cell::{Cell, RefCell};

use super::*;
use crate::growth::{FoldGlide, GrowTrack};
use crate::runtime::rest::{
    hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook, shrink_clear,
    shrink_map, shrink_set,
};
use rune_core::SmallBuf;

/// Slice length above which `order`, `opened`, and `shut` build a temporary SipHash lookup index.
const INDEX_THRESHOLD: usize = 16;
/// Logical entry floor retained per pooled buffer after an active thread trim hook fires.
const ACTIVE_TRIM_CAP: usize = 32;
/// Logical entry ceiling retained per pooled buffer between calls in steady state.
const MAX_RETAINED_CAP: usize = 512;

/// Reusable SipHash lookup tables and run buffer for growth-run commit, linking, and stepping.
#[derive(Default)]
struct GrowthRunsScratch {
    order_pos: std::collections::HashMap<NodeId, usize>,
    set_index: std::collections::HashSet<NodeId>,
    block: Vec<NodeId>,
}

rune_core::tls::thread_local! {
    static GROWTH_RUNS_SCRATCH: RefCell<Option<GrowthRunsScratch>> = const { RefCell::new(None) };
    static GROWTH_RUNS_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static GROWTH_RUNS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn take_scratch() -> Option<GrowthRunsScratch> {
    GROWTH_RUNS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_rest_epoch() -> Option<u64> {
    GROWTH_RUNS_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut GrowthRunsScratch, max_cap: usize) -> bool {
    let hash_bound = hash_usable_cap(max_cap);
    scratch.order_pos.clear();
    shrink_map(&mut scratch.order_pos, max_cap);
    if scratch.order_pos.capacity() > hash_bound {
        scratch.order_pos = std::collections::HashMap::new();
    }
    scratch.set_index.clear();
    shrink_set(&mut scratch.set_index, max_cap);
    if scratch.set_index.capacity() > hash_bound {
        scratch.set_index = std::collections::HashSet::new();
    }
    shrink_clear(&mut scratch.block, max_cap);
    if scratch.block.capacity() > max_cap {
        scratch.block = Vec::new();
    }
    scratch.order_pos.capacity() > 0
        || scratch.set_index.capacity() > 0
        || scratch.block.capacity() > 0
}

fn park_scratch(scratch: GrowthRunsScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    GROWTH_RUNS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && GROWTH_RUNS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_growth_runs_scratch() {
    let epoch = bump_rest_epoch();
    let Some(mut scratch) = take_scratch() else { return };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_growth_runs_scratch() {
    bump_rest_epoch();
    let evicted = take_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_growth_runs_hooks() {
    register_thread_trim_hook(trim_growth_runs_scratch);
    register_thread_rest_hook(release_growth_runs_scratch);
}

struct GrowthRunsScratchGuard {
    scratch: GrowthRunsScratch,
    rest_epoch: u64,
}

impl Drop for GrowthRunsScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking()
            || (self.scratch.order_pos.capacity() == 0
                && self.scratch.set_index.capacity() == 0
                && self.scratch.block.capacity() == 0)
        {
            return;
        }
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if GROWTH_RUNS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

fn with_growth_runs_scratch<R>(f: impl FnOnce(&mut GrowthRunsScratch) -> R) -> R {
    if !GROWTH_RUNS_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_growth_runs_hooks();
    }
    let rest_epoch = GROWTH_RUNS_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_scratch().unwrap_or_default();
    scratch.order_pos.clear();
    scratch.set_index.clear();
    scratch.block.clear();
    let mut guard = GrowthRunsScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

/// Populates `map` with SipHash first-occurrence indices (`NodeId`s derive from element paths/keys).
fn index_positions_into(ids: &[NodeId], map: &mut std::collections::HashMap<NodeId, usize>) {
    map.clear();
    map.reserve(ids.len());
    for (i, &id) in ids.iter().enumerate() {
        map.entry(id).or_insert(i);
    }
}

#[inline]
fn lookup_order_pos(
    order: &[NodeId],
    order_pos: &mut Option<&mut std::collections::HashMap<NodeId, usize>>,
    indexed: &mut bool,
    seen: &mut bool,
    first: NodeId,
) -> Option<usize> {
    if let Some(map) = order_pos.as_deref_mut() {
        if *indexed {
            return map.get(&first).copied();
        }
        if order.len() > INDEX_THRESHOLD && *seen {
            index_positions_into(order, map);
            *indexed = true;
            return map.get(&first).copied();
        }
    }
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
        if rows.len() > 1 && order.len() > INDEX_THRESHOLD {
            with_growth_runs_scratch(|scratch| {
                index_positions_into(order, &mut scratch.order_pos);
                self.commit_indexed(order, Some(&scratch.order_pos), grows)
            })
        } else {
            self.commit_indexed(order, None, grows)
        }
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
        let need_order_pos = !stack.runs.is_empty() && order.len() > INDEX_THRESHOLD;
        let need_scan = order.len() > 1 && (!opened.is_empty() || !shut.is_empty());
        if !need_order_pos && !need_scan {
            if !stack.runs.is_empty() {
                stack.runs.retain_mut(|run| run.commit_indexed(order, None, grows));
            }
            for id in shut { if let Some(g) = grows.get_mut(id) { g.retarget(0.0); } }
            self.mark_growth_active();
            return;
        }
        with_growth_runs_scratch(|scratch| {
            let GrowthRunsScratch { order_pos, set_index, block } = scratch;
            if !stack.runs.is_empty() {
                let pos_index = if need_order_pos {
                    index_positions_into(order, order_pos);
                    Some(&*order_pos)
                } else {
                    None
                };
                stack.runs.retain_mut(|run| run.commit_indexed(order, pos_index, grows));
            }
            for id in shut { if let Some(g) = grows.get_mut(id) { g.retarget(0.0); } }
            if !need_scan { return; }
            let fold = |g: &GrowTrack| (g.glide(), g.feather());
            for set in [opened, shut] {
                if set.is_empty() { continue; }
                block.clear();
                let index = if set.len() > INDEX_THRESHOLD {
                    set_index.clear();
                    set_index.reserve(set.len());
                    set_index.extend(set.iter().copied());
                    Some(&*set_index)
                } else {
                    None
                };
                let mut pending_first = None::<NodeId>;
                let mut block_fold = None;
                for id in order.iter().map(Some).chain([None]) {
                    let cur_fold = id.filter(|&id| index.map_or_else(|| set.contains(id), |s| s.contains(id)))
                        .and_then(|id| grows.get(id))
                        .filter(|g| g.glide().is_some() && !g.staged() && g.lift() == 0.0)
                        .map(fold);
                    if let (Some(cf), Some(&id)) = (cur_fold, id) && block_fold.is_none_or(|prev| prev == cf) {
                        if let Some(first) = pending_first.take() {
                            block.push(first);
                            block.push(id);
                        } else if block.is_empty() {
                            pending_first = Some(id);
                        } else {
                            block.push(id);
                        }
                        block_fold = Some(cf);
                        continue;
                    }
                    if block.len() > 1 && let Some(run) = GrowthRun::link(block, grows) { stack.runs.push(run); }
                    block.clear();
                    pending_first = None;
                    block_fold = None;
                    if let (Some(cf), Some(&id)) = (cur_fold, id) {
                        pending_first = Some(id);
                        block_fold = Some(cf);
                    }
                }
            }
        });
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
        if stack.runs.is_empty() {
            return 0.0;
        }
        if stack.runs.len() > 1 && stack.order.len() > INDEX_THRESHOLD {
            with_growth_runs_scratch(|scratch| {
                Self::step_growth_runs_with(stack, grows, steps, spec, out_rows, Some(&mut scratch.order_pos))
            })
        } else {
            Self::step_growth_runs_with(stack, grows, steps, spec, out_rows, None)
        }
    }

    fn step_growth_runs_with(
        stack: &mut Stack, grows: &mut HashMap<NodeId, GrowTrack>,
        steps: crate::growth::Substeps, spec: crate::el::GrowthSpec,
        out_rows: &mut SmallBuf<RunRow, 16>,
        mut order_pos: Option<&mut std::collections::HashMap<NodeId, usize>>,
    ) -> f32 {
        let (mut grown, order, closing, margins) = (0.0, &stack.order, &stack.closing, &stack.margins);
        let (mut first_unrevealed_paced, mut indexed, mut seen_pos) = (None::<Option<usize>>, false, false);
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
                first_paced.is_some_and(|p_idx| {
                    lookup_order_pos(order, &mut order_pos, &mut indexed, &mut seen_pos, first)
                        .is_some_and(|p| p_idx < p)
                })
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

#[cfg(test)]
#[path = "growth_reveals_fast_tests.rs"]
mod fast_tests;
