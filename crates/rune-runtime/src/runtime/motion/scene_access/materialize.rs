//! Lazy top-down materialization of implicit-static slots into `rune_motion::Scene`.

#![forbid(unsafe_code)]

use rune_layout::LayoutEngine;
use rune_motion::{Color, Corners, LayoutAnim, NodeId, Rect as MRect, SCENE_NONE, Scene};

use crate::runtime::types::{CommitUndo, NodeGeom, OldTreeScratch, OldTreeView, TreeState};

use super::{implicit_local_rect, implicit_local_rect_old, implicit_slot_of_id};

struct ApplySeed {
    slot: usize,
    id: NodeId,
    parent_slot: Option<usize>,
    parent_id: Option<NodeId>,
    was_unpresented: bool,
    seed_rect: MRect,
    curr_rect: MRect,
    opacity: f32,
    radii: Corners,
    queue_instant: bool,
}

#[inline]
fn collect_implicit_chain(tree: &TreeState, start: usize, check_scene: Option<&Scene>, stack: &mut [usize; 32], overflow: &mut Vec<usize>) -> usize {
    let mut len = 0usize;
    let mut cur = start;
    loop {
        if !tree.is_implicit_static(cur) || check_scene.is_some_and(|s| s.contains(tree.node(cur).id)) {
            break;
        }
        if len < stack.len() { stack[len] = cur; len += 1; } else { overflow.push(cur); }
        let Some(p) = tree.node(cur).parent() else { break };
        cur = p;
    }
    len
}

#[inline]
fn insert_one(scene: &mut Scene, slot: usize, id: NodeId, parent_slot: Option<usize>, parent_id: Option<NodeId>, already_presented: bool, rect: MRect, opacity: f32, radii: Corners) {
    let pslot = parent_slot
        .map(|p| scene.slot_raw(p as u32))
        .filter(|&r| r != SCENE_NONE)
        .or_else(|| parent_id.and_then(|pid| scene.slot_of(pid)));
    scene.insert_implicit_resting(
        Some(slot as u32), already_presented, id, parent_id, pslot,
        rect, opacity, radii, Color::TRANSPARENT, None, false, 0.0,
    );
}

/// Materializes implicit-static `slot` (and any implicit ancestors, top-down) into `scene` using
/// committed `layout` geometry, without bumping `presence_gen` or `mutation_gen`.
#[inline]
#[doc(hidden)]
pub fn ensure_scene_mounted_with_layout(tree: &mut TreeState, layout: &LayoutEngine, scene: &mut Scene, slot: usize) {
    if !tree.is_implicit_static(slot) { return; }
    ensure_scene_mounted_with_layout_cold(tree, layout, scene, slot);
}

#[cold]
#[inline(never)]
pub(super) fn ensure_scene_mounted_with_layout_cold(tree: &mut TreeState, layout: &LayoutEngine, scene: &mut Scene, slot: usize) {
    let mut stack = [0usize; 32];
    let mut overflow = Vec::new();
    let len = collect_implicit_chain(tree, slot, None, &mut stack, &mut overflow);
    let pg = scene.present_gen();
    let mount_one = |tree: &mut TreeState, scene: &mut Scene, s: usize| {
        let (id, ps, pid, rect, op, radii, unpres) = {
            let geom = tree.geom(layout);
            let n = tree.node(s);
            let ps = n.parent();
            (n.id, ps, ps.map(|p| tree.node(p).id), implicit_local_rect(geom, tree, s), n.vis.opacity, Corners(n.vis.radii()), tree.is_implicit_unpresented(s, pg))
        };
        insert_one(scene, s, id, ps, pid, !unpres, rect, op, radii);
        tree.set_implicit_static(s, false);
        tree.clear_implicit_unpresented(s);
    };
    for &s in overflow.iter().rev() { mount_one(tree, scene, s); }
    for &s in stack[..len].iter().rev() { mount_one(tree, scene, s); }
}

/// Same as [`ensure_scene_mounted_with_layout`], resolving `id` to its slot first.
#[inline]
#[doc(hidden)]
pub fn ensure_scene_mounted_id_with_layout(tree: &mut TreeState, layout: &LayoutEngine, scene: &mut Scene, id: NodeId) {
    if let Some(slot) = implicit_slot_of_id(tree, id) {
        ensure_scene_mounted_with_layout_cold(tree, layout, scene, slot);
    }
}

#[cold]
#[inline(never)]
fn collect_apply_seeds(tree: &TreeState, taffy: &LayoutEngine, old_view: &OldTreeView<'_>, scene: &Scene, slot: usize, already_applied: bool, out: &mut Vec<ApplySeed>) {
    out.clear();
    let mut chain = [0usize; 32];
    let mut overflow = Vec::new();
    let len = collect_implicit_chain(tree, slot, Some(scene), &mut chain, &mut overflow);
    if len == 0 && overflow.is_empty() { return; }
    let prev_geom = tree.prev_geom(taffy);
    let curr_geom = NodeGeom::curr(taffy, &tree.local_overrides, &tree.exiting_boxes, &[], &tree.root_origins);
    let pg = scene.present_gen();
    let mut push_seed = |s: usize| {
        let n = tree.node(s);
        let id = n.id;
        let ps = n.parent();
        let pid = ps.map(|p| tree.node(p).id);
        let curr_rect = curr_geom.local_tree(tree, s);
        let old_n = old_view.old_is_present(s).then(|| old_view.old_node(s)).flatten().filter(|o| o.id == id && o.is_implicit_static());
        let (was_unpresented, seed_rect, opacity, radii, queue_instant) = if let Some(on) = old_n {
            let old_rect = implicit_local_rect_old(prev_geom, old_view, on);
            let qi = (s != slot || already_applied) && (curr_rect.edges() != old_rect.edges() || curr_rect != old_rect);
            (tree.is_implicit_unpresented(s, pg), old_rect, on.vis.opacity, Corners(on.vis.radii()), qi)
        } else {
            (true, curr_rect, n.vis.opacity, Corners(n.vis.radii()), false)
        };
        out.push(ApplySeed { slot: s, id, parent_slot: ps, parent_id: pid, was_unpresented, seed_rect, curr_rect, opacity, radii, queue_instant });
    };
    for &s in overflow.iter().rev() { push_seed(s); }
    for &s in chain[..len].iter().rev() { push_seed(s); }
}

fn apply_seeds(scene: &mut Scene, seeds: &[ApplySeed]) {
    for seed in seeds {
        insert_one(scene, seed.slot, seed.id, seed.parent_slot, seed.parent_id, !seed.was_unpresented, seed.seed_rect, seed.opacity, seed.radii);
        if seed.queue_instant {
            scene.set_frame_by_slot(seed.slot as u32, seed.curr_rect, LayoutAnim::INSTANT);
        }
    }
}

/// Materializes implicit-static `slot` (and implicit ancestors, top-down) during `apply()` using
/// `prev_geom` + `OldTreeView` so prior-frame poses are seeded accurately.
#[inline]
#[doc(hidden)]
pub fn ensure_scene_mounted_in_apply(tree: &mut TreeState, scene: &mut Scene, taffy: &LayoutEngine, old_scratch: &OldTreeScratch, undo: &CommitUndo, slot: usize, already_applied: bool) {
    if !tree.is_implicit_static(slot) { return; }
    ensure_scene_mounted_in_apply_cold(tree, scene, taffy, old_scratch, undo, slot, already_applied);
}

#[derive(Default)]
struct ApplySeedsScratch(Vec<ApplySeed>);

impl crate::runtime::commit::measure::scratch::ScratchBuf for ApplySeedsScratch {
    fn clear(&mut self) { self.0.clear(); }
    fn cap(&mut self) { crate::runtime::rest::shrink_clear(&mut self.0, 64); }
    fn trim(&mut self) { crate::runtime::rest::shrink_clear(&mut self.0, 16); }
    fn retained_bytes(&self) -> usize { crate::runtime::commit::measure::scratch::vec_cap_bytes(&self.0) }
}

rune_core::tls::thread_local! {
    static APPLY_SEEDS_SCRATCH: std::cell::RefCell<crate::runtime::commit::measure::scratch::ScratchSlot<ApplySeedsScratch>> =
        const { std::cell::RefCell::new(crate::runtime::commit::measure::scratch::ScratchSlot::new()) };
}

fn rest_apply_seeds_scratch() { crate::runtime::commit::measure::scratch::rest_slot(&APPLY_SEEDS_SCRATCH); }
fn trim_apply_seeds_scratch() { crate::runtime::commit::measure::scratch::trim_slot(&APPLY_SEEDS_SCRATCH); }

#[inline]
fn take_apply_seeds_scratch() -> crate::runtime::commit::measure::scratch::ScratchGuard<ApplySeedsScratch> {
    crate::runtime::commit::measure::scratch::take_slot(&APPLY_SEEDS_SCRATCH, rest_apply_seeds_scratch, trim_apply_seeds_scratch)
}

#[cold]
#[inline(never)]
fn ensure_scene_mounted_in_apply_cold(tree: &mut TreeState, scene: &mut Scene, taffy: &LayoutEngine, old_scratch: &OldTreeScratch, undo: &CommitUndo, slot: usize, already_applied: bool) {
    let mut seeds = take_apply_seeds_scratch();
    {
        let old_view = tree.old_tree_view(old_scratch, undo);
        collect_apply_seeds(tree, taffy, &old_view, scene, slot, already_applied, &mut seeds.0);
    }
    apply_seeds(scene, &seeds.0);
    for seed in seeds.0.iter() {
        tree.set_implicit_static(seed.slot, false);
        tree.clear_implicit_unpresented(seed.slot);
    }
}

/// Inserts implicit-static present ancestors of `slot` into `scene` while `old_view` immutably
/// borrows `tree`. Caller clears `IMPLICIT_STATIC` on every slot pushed to `cleared_slots`.
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn mount_implicit_present_in_retire(tree: &TreeState, scene: &mut Scene, taffy: &LayoutEngine, old_view: &OldTreeView<'_>, slot: usize, cleared_slots: &mut Vec<usize>) {
    if !tree.is_implicit_static(slot) || scene.contains(tree.node(slot).id) { return; }
    let mut seeds = take_apply_seeds_scratch();
    collect_apply_seeds(tree, taffy, old_view, scene, slot, true, &mut seeds.0);
    apply_seeds(scene, &seeds.0);
    cleared_slots.extend(seeds.0.iter().map(|s| s.slot));
}

/// Materializes an implicit-static slot using an explicit `seed_rect` (used by `live_size` where
/// `taffy` already holds the updated box and `scratch.prev` holds the previous local rect).
#[cold]
#[inline(never)]
#[doc(hidden)]
pub fn ensure_scene_mounted_with_rect(tree: &mut TreeState, layout: &LayoutEngine, scene: &mut Scene, slot: usize, seed_rect: MRect) {
    if !tree.is_implicit_static(slot) { return; }
    if let Some(p) = tree.node(slot).parent() {
        ensure_scene_mounted_with_layout(tree, layout, scene, p);
    }
    let (id, ps, pid, op, radii, unpres) = {
        let n = tree.node(slot);
        let ps = n.parent();
        (n.id, ps, ps.map(|p| tree.node(p).id), n.vis.opacity, Corners(n.vis.radii()), tree.is_implicit_unpresented(slot, scene.present_gen()))
    };
    insert_one(scene, slot, id, ps, pid, !unpres, seed_rect, op, radii);
    tree.set_implicit_static(slot, false);
    tree.clear_implicit_unpresented(slot);
}