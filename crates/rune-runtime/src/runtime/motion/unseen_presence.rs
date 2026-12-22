//! Presence nobody would see. A removed node that drew nothing last frame has no exit to show: it
//! faded out already, sits under a parent that hid at once, or lies out of the window or its
//! clips with everything it holds (a filtered list's rows scrolled out of view). It goes at
//! once rather than fading where nothing shows; what mounts out of sight enters at once, and a
//! node out of sight before and after (or transparent, or under a clip with no area) lands its
//! layout and colours. Likewise a virtual row that
//! a change mounted with its entrance but that landed out of view lands its entrance at once,
//! and one nobody saw that a filter brings into view enters like the rows new to it.
use super::*;

mod lazy;
#[doc(hidden)] pub use lazy::{LazyUnseen, UnseenState};
use lazy::EvalFlags;

/// What `unseen_before_and_after` works in, kept between commits (`ApplyScratch`): a tree of a
/// few thousand nodes otherwise allocates each of these on every commit.
#[derive(Default)]
#[doc(hidden)] pub struct UnseenScratch {
    seen: Vec<bool>,
    stamp: Vec<u32>,
    generation: u32,
    #[doc(hidden)] pub olds: Vec<Option<usize>>,
    inner: Vec<([f32; 4], [f64; 2], [f64; 2])>,
    after: Vec<bool>,
    seen_before: Vec<bool>,
    alpha: Vec<f32>,
    visited: Vec<usize>,
    old_stack: Vec<usize>,
    dirty_unseen: Vec<usize>,
    /// The answer's buffer, given back once the commit is done with it.
    #[doc(hidden)] pub unseen: Vec<bool>,
    /// Number of full clip-sweep passes executed by `unseen_before_and_after`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub sweep_runs: u64,
    /// Cumulative non-skipped nodes visited across all passes of `unseen_before_and_after`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub visited_nodes: u64,
}

impl UnseenScratch {
    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_clear;
        let Self {
            seen, stamp, generation, olds, inner, after, seen_before, alpha,
            visited, old_stack, dirty_unseen, unseen,
            #[cfg(any(test, feature = "test-helpers"))] sweep_runs: _,
            #[cfg(any(test, feature = "test-helpers"))] visited_nodes: _,
        } = self;
        *generation = 0;
        shrink_clear(seen, 64); shrink_clear(stamp, 64); shrink_clear(olds, 64);
        shrink_clear(inner, 64); shrink_clear(after, 64); shrink_clear(seen_before, 64);
        shrink_clear(alpha, 64); shrink_clear(visited, 64); shrink_clear(old_stack, 64);
        shrink_clear(dirty_unseen, 64); shrink_clear(unseen, 64);
    }
}

/// Whether `tree.node(i)` or an ancestor hides the subtree at rest via `El::group_opacity(rest, _)`
/// with effective rest opacity below `1/512`.
pub(super) fn rest_group_hidden(tree: &types::TreeState, i: usize) -> bool {
    let mut cur = Some(i);
    let mut rest_alpha = 1.0f32;
    for _ in 0..tree.live_len() {
        let Some(k) = cur else { break };
        let Some(n) = tree.get_node(k) else { break };
        if let Some(g) = n.vis.group_opacity {
            rest_alpha *= g[0].max(0.0);
            if rest_alpha < 1.0 / 512.0 {
                return true;
            }
        }
        cur = n.parent().filter(|&p| p != k);
    }
    false
}

/// Whether `a` lies inside `j`'s subtree or precedes `j` in `tree`'s pre-order walk.
fn is_before_or_in_subtree(tree: &types::TreeState, j: usize, a: usize) -> bool {
    if a == j || tree.contains_descendant(j, a) || tree.contains_descendant(a, j) {
        return true;
    }
    let mut anc_a = Vec::new();
    let mut cur = a;
    while let Some(p) = tree.parent_of(cur) {
        if p == cur { break; }
        anc_a.push((p, cur));
        cur = p;
    }
    let mut cur_j = j;
    while let Some(p) = tree.parent_of(cur_j) {
        if p == cur_j { break; }
        if let Some(&(_, ca)) = anc_a.iter().find(|&&(ap, _)| ap == p) {
            if !tree.topo_is_synced() {
                return ca < cur_j;
            }
            let mut sib = tree.prev_sibling(cur_j);
            while let Some(s) = sib {
                if s == ca { return true; }
                sib = tree.prev_sibling(s);
            }
            return false;
        }
        cur_j = p;
    }
    false
}

impl RuntimeCore {
    #[inline(always)]
    fn resolved_sid_old(&self, old: &types::OldTreeView<'_>, i: usize) -> u16 {
        let sid = self.paint.spatial.cur_sid_of(i);
        if sid != 0 || self.paint.seen().get(i).copied().unwrap_or(true) {
            return sid;
        }
        self.fallback_spatial_sid_old(old, i)
    }

    #[cold]
    #[inline(never)]
    fn fallback_spatial_sid_old(&self, old: &types::OldTreeView<'_>, i: usize) -> u16 {
        let entries = &self.paint.spatial.entries;
        if entries.len() <= 1
            || !(self.paint.spatial.frame_enabled || self.tree.built)
            || self.paint.drawn.len() != old.saved_slot_len()
        {
            return 0;
        }
        let Some(node) = old.old_node(i) else { return 0 };
        if node.hidden()
            || node.above.is_some()
            || node.vis_flags.raise()
            || self.paint.inh_scratch.get(i).is_some_and(|h| h.anchor_hidden())
            || self.scene_presented(node.id).is_none()
        {
            return 0;
        }
        let mut cur = node.parent();
        let mut limit = old.saved_slot_len();
        while let Some(p) = cur {
            if limit == 0 { break; }
            limit -= 1;
            let Some(pn) = old.old_node(p) else { break };
            for (sid, e) in entries.iter().enumerate().skip(1).rev() {
                if e.node_idx == p && e.node_id == pn.id {
                    return sid as u16;
                }
            }
            if pn.above.is_some() || pn.vis_flags.raise() {
                break;
            }
            cur = pn.parent();
        }
        0
    }

    /// Shifts a pre-commit slot's `[x, y, w, h]` drawn rect by its active spatial offset,
    /// resolving any offscreen fallback scope against `old` rather than the mutated `self.tree`.
    #[inline(always)]
    pub(crate) fn spatial_offset_xywh_old(&self, old: &types::OldTreeView<'_>, i: usize, r: [f32; 4]) -> [f32; 4] {
        if !self.paint.spatial.is_active() { return r; }
        let sid = self.resolved_sid_old(old, i);
        if sid == 0 { return r; }
        let [dx, dy] = self.paint.spatial.exact_offset_pt(sid);
        [r[0] + dx, r[1] + dy, r[2], r[3]]
    }

    #[inline(always)]
    pub(super) fn spatial_offset_edges_old(&self, old: &types::OldTreeView<'_>, i: usize, r: [f32; 4]) -> [f32; 4] {
        if !self.paint.spatial.is_active() { return r; }
        let sid = self.resolved_sid_old(old, i);
        if sid == 0 { return r; }
        let [dx, dy] = self.paint.spatial.exact_offset_pt(sid);
        [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
    }

    /// Per node of the last build: neither it nor anything under it drew. Empty before the first
    /// build and after a commit, until the next one draws.
    #[doc(hidden)] pub fn drew_nothing(&self) -> Vec<bool> {
        let mut nothing = Vec::new();
        self.drew_nothing_into(&mut nothing);
        nothing
    }

    /// [`Self::drew_nothing`], into `nothing`'s buffer.
    #[doc(hidden)] pub fn drew_nothing_into(&self, nothing: &mut Vec<bool>) {
        nothing.clear();
        let cap = self.tree.slot_cap();
        if !self.tree.built || self.paint.seen().len() != cap || self.paint.inh_scratch.len() != cap {
            return;
        }
        if self.paint.seen().all_ones() {
            nothing.extend(self.paint.inh_scratch.iter().map(|h| h.opacity < 1.0 / 512.0));
            return;
        }
        if self.paint.seen().all_zeros() {
            nothing.resize(cap, true);
            return;
        }
        self.paint.seen().extend_bools_into(nothing);
        super::tracks::scrolling::mark_ancestors_tree(&self.tree, nothing);
        for (seen, h) in nothing.iter_mut().zip(&self.paint.inh_scratch) { *seen = !*seen || h.opacity < 1.0 / 512.0; }
    }

    /// Pre-commit counterpart of [`Self::drew_nothing_into`] for `apply`, walking ancestors in
    /// `old` while `self.tree` already holds the incoming commit.
    #[doc(hidden)] pub fn drew_nothing_into_old(&self, old: types::OldTreeView<'_>, nothing: &mut Vec<bool>) {
        nothing.clear();
        let cap = old.saved_slot_len();
        if !self.tree.built || self.paint.seen().len() != cap || self.paint.inh_scratch.len() != cap {
            return;
        }
        if self.paint.seen().all_ones() {
            nothing.extend(self.paint.inh_scratch.iter().map(|h| h.opacity < 1.0 / 512.0));
            return;
        }
        if self.paint.seen().all_zeros() {
            nothing.resize(cap, true);
            return;
        }
        self.paint.seen().extend_bools_into(nothing);
        for i in 0..cap {
            if !nothing[i] || !old.was_alive(i) { continue; }
            let mut p = old.old_parent_of(i);
            while let Some(j) = p {
                if nothing.get(j).copied().unwrap_or(true) { break; }
                nothing[j] = true;
                p = old.old_parent_of(j);
            }
        }
        for (seen, h) in nothing.iter_mut().zip(&self.paint.inh_scratch) { *seen = !*seen || h.opacity < 1.0 / 512.0; }
    }

    /// How tall growth row `id` can be, in its own points, before its bottom passes the bottom
    /// of its clip (a scroll's viewport, the window), from where and how big it last drew
    /// (`El::fold_glide`); unbounded before it draws.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn fold_limit(&self, id: NodeId, hint: usize, held: bool, last: &mut paint_tracks::Finder) -> f32 {
        let Some(i) = self.tree.get_node(hint).filter(|n| n.id == id).map(|_| hint)
            .or_else(|| last.find_in_tree(&self.tree, id))
        else { return f32::INFINITY };
        let empty_scratch = types::OldTreeScratch::default();
        let empty_undo = types::CommitUndo::default();
        let old = self.tree.old_tree_view(&empty_scratch, &empty_undo);
        self.fold_limit_at(&old, i, held.then_some(0.0), None)
    }

    /// Commit-time variant of [`Self::fold_limit`] that reads pre-commit drawn geometry via `old`
    /// and inspects the incoming `self.tree` and target height `target_h` when checking whether an
    /// opening from rest is held above by an active `Keep` (matching `ride_from_end` in `fold_hold.rs`).
    #[doc(hidden)] pub fn fold_limit_for(
        &self,
        old: types::OldTreeView<'_>,
        c: usize,
        j: usize,
        target_h: f32,
        held_deficit: Option<f64>,
    ) -> f32 {
        let id = self.tree.node(j).id;
        let Some(i) = old.old_slot_by_id(id, Some(j)) else { return f32::INFINITY };
        self.fold_limit_at(&old, i, held_deficit, Some((c, j, target_h)))
    }

    fn fold_limit_at(
        &self,
        old: &types::OldTreeView<'_>,
        i: usize,
        held_deficit: Option<f64>,
        incoming: Option<(usize, usize, f32)>,
    ) -> f32 {
        let old_cap = old.saved_slot_len();
        if !self.tree.built || self.paint.drawn.len() != old_cap { return f32::INFINITY; }
        let Some(old_node) = old.old_node(i) else { return f32::INFINITY };
        let id = old_node.id;
        let Some(g) = self.motion.grows.get(&id) else { return f32::INFINITY };
        // The drawn rectangle measures the part revealed by the held fold
        // and its children. Its clip limit lives in the spring's coordinates.
        let shown = (f64::from(g.h) - held_deficit.unwrap_or_default()) as f32;
        if shown <= 0.5 { return f32::INFINITY; }
        // Only the held header's owner can cut a nested fold: it propagates the same
        // cut up the stack. Independent limits would desynchronize parent and child.
        if held_deficit.is_none() {
            let root_present = old.old_is_present(i);
            let mut nested = false;
            let mut stack: rune_core::SmallVec<usize, 16> = rune_core::SmallVec::new();
            for ch in old.old_children(i) {
                if !(root_present && old.was_exiting(ch)) && old.was_alive(ch) {
                    stack.push(ch);
                }
            }
            while let Some(k) = stack.pop() {
                if old.old_node(k).is_some_and(|n| n.growth.is_some()) {
                    nested = true;
                    break;
                }
                for ch in old.old_children(k) {
                    if !(root_present && old.was_exiting(ch)) && old.was_alive(ch) {
                        stack.push(ch);
                    }
                }
            }
            let enclosing = std::iter::successors(old_node.parent(), |&a| old.old_parent_of(a))
                .skip(1)
                .take_while(|&a| old.old_node(a).is_some_and(|n| !(n.scroll.is_some() && n.scroll_axes.y())))
                .any(|a| old.old_node(a).is_some_and(|n| n.growth.is_some()));
            if nested || enclosing { return f32::INFINITY; }
            // `ride_from_end` already bounds pinned opening sweeps via `Stage::RideTo`; shutting or
            // reversing a bottom-pinned fold must never cut `g.h` at `dt = 0`. When an active `Keep`
            // at or above this fold in the incoming tree will unpin `ride_from_end` on an opening
            // from rest, keep the viewport clip limit so the fold stops past the viewport edge.
            let pinned_scroll = std::iter::successors(old_node.parent(), |&a| old.old_parent_of(a))
                .find(|&a| old.old_node(a).is_some_and(|n| n.scroll.is_some() && n.scroll_axes.y()))
                .is_some_and(|a| {
                    let Some(an) = old.old_node(a) else { return false };
                    let pinned = an.scroll.is_some_and(|sp| sp.stick_bottom)
                        && self.scroll.scrolls.get(&an.id)
                            .is_some_and(|st| st.pinned() && st.slack.height() == 0.0);
                    if !pinned {
                        return false;
                    }
                    let held_above = incoming.is_some_and(|(c, j, target_h)| {
                        let cn = self.tree.node(c);
                        let jn = self.tree.node(j);
                        target_h > g.target + 1e-4
                            && target_h > g.h + 1e-4
                            && !g.shut()
                            && g.lift() <= 1.0 / 64.0
                            && g.give.is_none()
                            && std::iter::successors(cn.parent(), |&p| self.tree.parent_of(p))
                                .find(|&p| {
                                    let pn = self.tree.node(p);
                                    pn.scroll.is_some() && pn.scroll_axes.y()
                                })
                                .is_some_and(|s| {
                                    let viewport = &self.tree.node(s).path;
                                    self.scroll.requests.keeps().any(|k| {
                                        k.viewport == *viewport
                                            && (self.tree
                                                .find_path(&k.path, |ki| self.tree.is_present(ki))
                                                .is_some_and(|ki| is_before_or_in_subtree(&self.tree, j, ki))
                                                || k.virtual_row.as_ref().is_some_and(|(vp, key, _)| {
                                                    *vp == cn.path
                                                        && self.commit.virtuals.get(vp.as_str()).is_some_and(|v| {
                                                            match (
                                                                v.index_of(key),
                                                                jn.key.as_deref().and_then(|rk| v.index_of(rk)),
                                                            ) {
                                                                (Some(ki), Some(ji)) => ki <= ji,
                                                                _ => false,
                                                            }
                                                        })
                                                }))
                                    })
                                })
                    });
                    !held_above
                });
            if pinned_scroll { return f32::INFINITY; }
        }
        let d = self.spatial_offset_xywh_old(old, i, self.paint.drawn[i]);
        let k = d[3] / shown;
        if k.is_nan() || k <= 0.01 { return f32::INFINITY; }
        let clip_px = crate::runtime::elements::spatial_clip_px_from(&self.paint, i, self.screen_clip_of_parent(old_node.parent()));
        let bottom = (clip_px[3] / self.env.scale).min(self.viewport.1);
        let room = bottom - d[1] - d[3];
        let room = if room < 0.0 && room * self.env.scale >= -1.0 { 0.0 } else { room };
        g.h + room / k
    }

    /// Ends the exits that drew nothing last frame. A flight paints outside its clips, so it stays.
    #[doc(hidden)] pub fn end_unseen_exits(&mut self) {
        if !self.tree.built || self.scene.exiting().is_empty() { return; }
        let mut hid: Option<Vec<bool>> = None;
        let index_flying = self.motion.flying.len() > 8 && self.scene.exiting().len() > 4;
        let mut flying_set: Option<std::collections::HashSet<NodeId>> = None;
        // Store raw `NodeId.0` (`u64`): `SmallVec` requires `Default + Copy`, and `NodeId` omits `Default`.
        let mut unmount: rune_core::SmallVec<(usize, u64), 16> = rune_core::SmallVec::new();
        #[cfg(any(test, feature = "test-helpers"))]
        let mut checks = 0u64;
        for &id in self.scene.exiting() {
            #[cfg(any(test, feature = "test-helpers"))]
            { checks += 1; }
            let Some(i) = self.tree.slot_of_id(id) else { continue };
            let faded = self.paint.inh_scratch.get(i).is_some_and(|h| h.opacity < 1.0 / 512.0);
            if !faded && self.paint.was_seen(i, true) {
                continue;
            }
            let is_flying = if index_flying {
                flying_set
                    .get_or_insert_with(|| self.motion.flying.iter().map(|f| f.0).collect())
                    .contains(&id)
            } else {
                self.motion.flying.iter().any(|f| f.0 == id)
            };
            if is_flying {
                continue;
            }
            if hid.get_or_insert_with(|| self.drew_nothing()).get(i).copied().unwrap_or(false) {
                unmount.push((i, id.0));
            }
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { self.motion.unseen_exit_checks += checks; }
        if unmount.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut unmount, |a, b| a.0 < b.0);
        }
        if self.tracing() && !unmount.is_empty() {
            let ids: HashSet<NodeId> = unmount.iter().map(|&(_, id)| NodeId(id)).collect();
            let len = self.tree.live_len();
            for (j, n) in self.tree.walk_nodes() {
                let (mut cur, mut steps) = (Some(j), 0usize);
                while let Some(k) = cur {
                    if ids.contains(&self.tree.node(k).id) {
                        self.motion.landed.note_gone(n.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
                        break;
                    }
                    steps += 1;
                    if steps >= len { break; }
                    cur = self.tree.node(k).parent();
                }
            }
        }
        for (slot, id) in unmount {
            self.scene_unmount_at(slot, NodeId(id));
        }
    }

    /// Row `i` of `self.tree`, kept by a change that replaced what the reader saw
    /// ([`crate::el::virtual_list::VirtualList::replaced_view`]) but drawn nowhere before, enters
    /// like the rows new to the view instead of appearing whole.
    #[doc(hidden)] pub fn reenter_unseen_row(&mut self, i: usize, unseen: &HashSet<NodeId>) {
        let id = self.tree.node(i).id;
        if !unseen.contains(&id) { return; }
        let Some(p) = self.tree.parent_of(i) else { return };
        let Some(v) = self.commit.virtuals.get_mut(self.tree.node(p).path.as_str()) else { return };
        let Some(key) = self.tree.node(i).key.as_deref() else { return };
        if !v.replaced_view() { return; }
        v.entering.insert(key.to_owned());
        self.scene.reenter(id);
    }

    /// Virtual rows mounted with their entrance have just drawn once: the ones out of view land.
    /// Its own fade starts a row at no opacity, so only where it drew counts, strictly: a row
    /// touching its viewport's edge shows nothing. Runs after each draw, since a list filling its
    /// window commits again on the frames that follow.
    #[doc(hidden)] pub fn land_unseen_entrances(&mut self) {
        if self.commit.virtuals.values().all(|v| v.entering.is_empty()) { return; }
        let s = self.env.scale;
        let (w, h) = self.viewport;
        // Store raw `NodeId.0` (`u64`): `SmallVec` requires `Default + Copy`, and `NodeId` omits `Default`.
        let mut land: rune_core::SmallVec<u64, 16> = rune_core::SmallVec::new();
        let mut scratch_path = String::new();
        let mut drained_entering = false;
        for (path, v) in &mut self.commit.virtuals {
            if v.entering.is_empty() { continue; }
            let before = v.entering.len();
            scratch_path.clear();
            scratch_path.push_str(path);
            let prefix_len = scratch_path.len();
            let grows = &self.motion.grows;
            let tree = &self.tree;
            let paint = &self.paint;
            let drawn = &paint.drawn;
            let inh = &paint.inh_scratch;
            let inh_mods = &paint.inh_mods;
            let inh_clips = &paint.inh_clips;
            let inh_cold = &paint.inh_cold;
            let turns = &paint.turn_scratch;
            v.entering.retain(|key| {
                scratch_path.truncate(prefix_len);
                crate::runtime::element_path::push_segment(&mut scratch_path, Some(key), 0);
                let Some(id) = tree.id_of_path(scratch_path.as_str()) else { return false };
                let Some(i) = tree.slot_of_id(id) else { return false };
                let Some(&raw) = drawn.get(i) else { return false };
                let [x, y, rw, rh] = crate::runtime::elements::spatial_offset_xywh_from(paint, s, i, raw);
                // A row mounting from zero height on a 0-dt poll/timer commit paints at `rh == 0`
                // before `step_growth` advances `g.h`; wait only while `g.h` is still at zero so a
                // zero-scale or singular-transform ancestor never traps the row in `entering`.
                if rh <= 1e-4 && grows.get(&id).is_some_and(|g| g.h <= 1e-4 && g.target > 1e-4) {
                    return true;
                }
                let clip = crate::runtime::elements::spatial_clip_px_from(
                    paint,
                    i,
                    screen_clip_of(tree.parent_of(i), inh, inh_mods, inh_clips, inh_cold, turns),
                );
                let shows = (x + rw).min(clip[2] / s).min(w) > x.max(clip[0] / s).max(0.0)
                    && (y + rh).min(clip[3] / s).min(h) > y.max(clip[1] / s).max(0.0);
                if !shows { land.push(id.0); }
                false
            });
            drained_entering |= v.entering.len() != before;
        }
        if drained_entering {
            self.commit.sync_virtuals_gauge();
        }
        if !land.is_empty() {
            crate::runtime::hooks::paint::set_last_build_landed_entrance(&mut self.paint);
            let tracing = self.tracing();
            for raw in land {
                let id = NodeId(raw);
                if tracing {
                    self.motion.landed.note_next_build(id, rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
                }
                self.scene.enter_now(id);
            }
        }
    }

    /// Returns true iff old slot `o` or any live descendant in `old` drew last frame
    /// (`paint.seen`) and `inh_scratch[o].opacity >= 1/512`.
    #[inline]
    pub(super) fn old_node_seen_before(
        &self,
        old: &types::OldTreeView<'_>,
        o: usize,
        old_stack: &mut Vec<usize>,
        #[cfg(any(test, feature = "test-helpers"))] visited_nodes: &mut u64,
    ) -> bool {
        if self.paint.inh_scratch.get(o).is_none_or(|h| h.opacity < 1.0 / 512.0) {
            return false;
        }
        if self.paint.seen().get(o) == Some(&true) {
            return true;
        }
        if old.old_children(o).next().is_none() {
            return false;
        }
        let old_cap = old.saved_slot_len();
        if let Some(end) = crate::runtime::hooks::paint::keep_subtree_end_for_gen(&self.paint, o, old_cap, self.tree.nodes_gen()) {
            return self.paint.seen().any_in_range(o, end.min(old_cap));
        }
        let root_present = old.old_is_present(o);
        old_stack.clear();
        for c in old.old_children(o) {
            if !(root_present && old.was_exiting(c)) && old.was_alive(c) {
                old_stack.push(c);
            }
        }
        while let Some(k) = old_stack.pop() {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            if self.paint.seen().get(k) == Some(&true) {
                old_stack.clear();
                return true;
            }
            for c in old.old_children(k) {
                if !(root_present && old.was_exiting(c)) && old.was_alive(c) {
                    old_stack.push(c);
                }
            }
        }
        false
    }

    /// Per present slot of `self.tree`: neither it nor anything under it drew in the last
    /// build (out of sight or transparent), and none of its swept path lands in sight in this
    /// layout (in the window, inside its clips, not transparent). Empty when nothing qualifies.
    /// Works in `scratch` and answers in its `unseen` buffer, taken.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn unseen_before_and_after(
        &self,
        old: types::OldTreeView<'_>,
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        delta: &types::CommitDelta,
        needed: bool,
        has_non_preorder: bool,
        has_above: bool,
        old_preorder: bool,
        scratch: &mut UnseenScratch,
    ) -> Vec<bool> {
        let _ = (has_non_preorder, has_above, old_preorder);
        let UnseenScratch {
            seen, stamp, generation, olds, inner, after, seen_before, alpha,
            visited, old_stack: _, dirty_unseen, unseen,
            #[cfg(any(test, feature = "test-helpers"))] sweep_runs,
            #[cfg(any(test, feature = "test-helpers"))] visited_nodes,
        } = scratch;
        for &idx in dirty_unseen.iter() {
            if let Some(slot) = unseen.get_mut(idx) {
                *slot = false;
            }
        }
        dirty_unseen.clear();
        let old_cap = old.saved_slot_len();
        let old_len = if old.undo().saved_valid { old.old_live_count() } else { self.tree.live_len() };
        let n_live = self.tree.present_count();
        if !needed
            || n_live == 0
            || !self.tree.built
            || self.paint.seen().len() != old_cap
            || self.paint.inh_scratch.len() != old_cap
        {
            return std::mem::take(unseen);
        }
        // New nodes may mount out of sight however much drew.
        let mounts = !delta.inserted.is_empty() || !delta.unparked.is_empty() || n_live > old_len;
        self.drew_nothing_into_old(old, seen);
        for s in seen.iter_mut() { *s = !*s; }
        if seen.is_empty() {
            return std::mem::take(unseen);
        }
        if !mounts {
            if (0..old_cap).all(|o| !old.was_alive(o) || seen[o]) {
                return std::mem::take(unseen);
            }
            let mut any_active_unseen = false;
            for o in 0..old_cap {
                let Some(old_node) = old.old_node(o) else { continue };
                #[cfg(any(test, feature = "test-helpers"))]
                { *visited_nodes += 1; }
                if !seen[o] && self.tree.slot_of_id(old_node.id).is_some_and(|ni| self.tree.is_present(ni)) {
                    any_active_unseen = true;
                    break;
                }
            }
            if !any_active_unseen { return std::mem::take(unseen); }
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { *sweep_runs += 1; }
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        *generation = generation.wrapping_add(1);
        if *generation == 0 {
            stamp.clear();
            *generation = 1;
        }
        let cur_gen = *generation;
        let n_len = self.tree.slot_cap();
        if stamp.len() < n_len { stamp.resize(n_len, 0); }
        if olds.len() < n_len { olds.resize(n_len, None); }
        if inner.len() < n_len { inner.resize(n_len, (window, [0.0f64; 2], [0.0f64; 2])); }
        if after.len() < n_len { after.resize(n_len, false); }
        if seen_before.len() < n_len { seen_before.resize(n_len, false); }
        if alpha.len() < n_len { alpha.resize(n_len, 1.0f32); }
        if unseen.len() < n_len { unseen.resize(n_len, false); }
        else if unseen.len() > n_len { unseen.truncate(n_len); }
        let eval_flags = EvalFlags {
            has_retained: false,
            has_presented_offset: self.paint.spatial.is_active(),
            has_sticky: self.tree.has_sticky,
            has_virtuals: !self.commit.virtuals.is_empty(),
        };
        visited.clear();
        for (i, n) in self.tree.walk_present_nodes() {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            stamp[i] = cur_gen;
            after[i] = false;
            let old_i = old.old_slot_by_id(n.id, Some(i));
            olds[i] = old_i;
            seen_before[i] = old_i.is_some_and(|o| seen.get(o).copied().unwrap_or(false));
            let parent_alpha = n.parent().filter(|&p| stamp[p] == cur_gen).map_or(1.0, |p| alpha[p]);
            let parent_inner = match n.parent() {
                Some(p) if n.above.is_none() && stamp[p] == cur_gen => inner[p],
                Some(_) if n.above.is_none() => { after[i] = true; (window, [0.0; 2], [0.0; 2]) }
                _ => (window, [0.0; 2], [0.0; 2]),
            };
            let (self_after, alpha_i, inner_i) = self.eval_unseen_node(
                &old, i, old_i, parent_alpha, parent_inner, old_geom, new_geom, &eval_flags,
                #[cfg(any(test, feature = "test-helpers"))] visited_nodes,
            );
            alpha[i] = alpha_i;
            after[i] |= self_after;
            inner[i] = inner_i;
            visited.push(i);
        }
        for &vi in visited.iter() {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            if !after[vi] {
                continue;
            }
            let mut p = self.tree.parent_of(vi);
            while let Some(j) = p {
                #[cfg(any(test, feature = "test-helpers"))]
                { *visited_nodes += 1; }
                if stamp[j] == cur_gen && after[j] {
                    break;
                }
                stamp[j] = cur_gen;
                after[j] = true;
                p = self.tree.parent_of(j);
            }
        }
        // A node new out of sight (a ticking digit in a row scrolled out of view, a row mounting
        // past its list's viewport) enters where nothing shows, so it lands at once too.
        for &vi in visited.iter() {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            if !after[vi] && !seen_before[vi] {
                unseen[vi] = true;
                dirty_unseen.push(vi);
            }
        }
        std::mem::take(unseen)
    }
}
