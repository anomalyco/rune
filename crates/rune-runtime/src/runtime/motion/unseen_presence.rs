//! Presence nobody would see. A removed node that drew nothing last frame has no exit to show: it
//! faded out already, sits under a parent that hid at once, or lies out of the window or its
//! clips with everything it holds (a filtered list's rows scrolled out of view). It goes at
//! once rather than fading where nothing shows; what mounts out of sight enters at once, and a
//! node out of sight before and after (or transparent, or under a clip with no area) lands its
//! layout and colours. Likewise a virtual row that
//! a change mounted with its entrance but that landed out of view lands its entrance at once,
//! and one nobody saw that a filter brings into view enters like the rows new to it.
use super::*;
use crate::runtime::input::focus::set::fallback::find_node_at_path_indexed;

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
    anc_seen_before: Vec<bool>,
    visited: Vec<usize>,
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
            seen, stamp, generation, olds, inner, after, seen_before, alpha, anc_seen_before,
            visited, dirty_unseen, unseen,
            #[cfg(any(test, feature = "test-helpers"))] sweep_runs: _,
            #[cfg(any(test, feature = "test-helpers"))] visited_nodes: _,
        } = self;
        *generation = 0;
        shrink_clear(seen, 64); shrink_clear(stamp, 64); shrink_clear(olds, 64);
        shrink_clear(inner, 64); shrink_clear(after, 64); shrink_clear(seen_before, 64);
        shrink_clear(alpha, 64); shrink_clear(anc_seen_before, 64); shrink_clear(visited, 64);
        shrink_clear(dirty_unseen, 64); shrink_clear(unseen, 64);
    }
}

#[derive(Clone, Copy)]
pub(super) enum UnseenNodes<'a> {
    Slice(&'a [Node]),
    Tree(&'a types::TreeState),
}

impl<'a> UnseenNodes<'a> {
    #[inline] pub(super) fn is_empty(self) -> bool { match self { Self::Slice(n) => n.is_empty(), Self::Tree(t) => t.is_empty() } }
    #[inline] pub(super) fn live_len(self) -> usize { match self { Self::Slice(n) => n.len(), Self::Tree(t) => t.live_len() } }
    #[inline] pub(super) fn slot_cap(self) -> usize { match self { Self::Slice(n) => n.len(), Self::Tree(t) => t.slot_cap() } }
    #[inline] pub(super) fn is_alive(self, i: usize) -> bool { match self { Self::Slice(n) => i < n.len(), Self::Tree(t) => t.is_alive(i) } }
    #[inline] pub(super) fn node(self, i: usize) -> &'a Node { match self { Self::Slice(n) => &n[i], Self::Tree(t) => t.node(i) } }
    #[inline] pub(super) fn get(self, i: usize) -> Option<&'a Node> { match self { Self::Slice(n) => n.get(i), Self::Tree(t) => t.get_node(i) } }
    #[inline] pub(super) fn parent_of(self, i: usize) -> Option<usize> { match self { Self::Slice(n) => n.get(i).and_then(Node::parent), Self::Tree(t) => t.parent_of(i) } }
    #[inline] pub(super) fn target(self, geom: types::NodeGeom<'_>, i: usize) -> [f32; 4] { let n = self.node(i); geom.target_of(n, geom.origin(i)) }
    #[inline] pub(super) fn is_strict_descendant(self, idx: usize, anc: usize) -> bool {
        match self {
            Self::Slice(n) => is_descendant_of(n, idx, anc),
            Self::Tree(t) => idx != anc && t.contains_descendant(anc, idx),
        }
    }
    #[inline] pub(super) fn virtual_omitted_under(self, virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>, j: usize, vp_path: &str) -> f64 {
        super::tracks::scrolling::virtual_omitted_under_path(self.node(j).path.as_str(), virtuals, vp_path)
    }
}

/// True when `idx` lies strictly inside `anc`'s subtree in preorder (`idx > anc`).
#[inline]
fn is_descendant_of(nodes: &[Node], mut idx: usize, anc: usize) -> bool {
    for _ in 0..nodes.len() {
        let Some(p) = nodes[idx].parent().filter(|&p| p != idx) else {
            return false;
        };
        if p == anc {
            return true;
        }
        idx = p;
    }
    false
}

/// Whether `nodes[i]` or an ancestor hides the subtree at rest via `El::group_opacity(rest, _)`
/// with effective rest opacity below `1/512`.
fn rest_group_hidden(nodes: &[Node], i: usize) -> bool {
    let mut cur = Some(i);
    let mut rest_alpha = 1.0f32;
    for _ in 0..nodes.len() {
        let Some(k) = cur else { break };
        let n = &nodes[k];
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

impl RuntimeCore {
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

    /// How tall growth row `id` can be, in its own points, before its bottom passes the bottom
    /// of its clip (a scroll's viewport, the window), from where and how big it last drew
    /// (`El::fold_glide`); unbounded before it draws.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn fold_limit(&self, id: NodeId, hint: usize, held: bool, last: &mut paint_tracks::Finder) -> f32 {
        self.fold_limit_with(id, hint, held.then_some(0.0), None, last)
    }

    /// Commit-time variant of [`Self::fold_limit`] that inspects the incoming `nodes` tree and
    /// target height `target_h` when checking whether an opening from rest is held above by an
    /// active `Keep` (matching `ride_from_end` in `fold_hold.rs`).
    #[doc(hidden)] pub fn fold_limit_for(
        &self,
        nodes: &[Node],
        c: usize,
        j: usize,
        target_h: f32,
        held_deficit: Option<f64>,
        last: &mut paint_tracks::Finder,
    ) -> f32 {
        self.fold_limit_with(nodes[j].id, j, held_deficit, Some((nodes, c, j, target_h)), last)
    }

    fn fold_limit_with(
        &self,
        id: NodeId,
        hint: usize,
        held_deficit: Option<f64>,
        incoming: Option<(&[Node], usize, usize, f32)>,
        last: &mut paint_tracks::Finder,
    ) -> f32 {
        if !self.tree.built || self.paint.drawn.len() != self.tree.slot_cap() { return f32::INFINITY; }
        let Some(g) = self.motion.grows.get(&id) else { return f32::INFINITY };
        // The drawn rectangle measures the part revealed by the held fold
        // and its children. Its clip limit lives in the spring's coordinates.
        let shown = (f64::from(g.h) - held_deficit.unwrap_or_default()) as f32;
        if shown <= 0.5 { return f32::INFINITY; }
        // During `apply`, `self.tree.nodes` holds the previous commit (matching `paint.drawn`)
        // while `self.tree.node_index` already indexes the incoming `nodes`. Probe `hint` first to
        // stay O(1) without forcing `last`'s map build on in-step commits, then use `last`.
        let Some(i) = self.tree.get_node(hint).filter(|n| n.id == id).map(|_| hint)
            .or_else(|| last.find_in_tree(&self.tree, id))
        else { return f32::INFINITY };
        // Only the held header's owner can cut a nested fold: it propagates the same
        // cut up the stack. Independent limits would desynchronize parent and child.
        if held_deficit.is_none() {
            let root_present = self.tree.is_present(i);
            let nested = if self.tree.topo_is_synced() {
                self.tree.walk_preorder(i).skip(1).any(|k| {
                    !(root_present && self.tree.is_exiting(k)) && self.tree.node(k).growth.is_some()
                })
            } else {
                self.tree.walk_nodes().any(|(k, n)| {
                    k != i
                        && !(root_present && self.tree.is_exiting(k))
                        && n.growth.is_some()
                        && self.tree.contains_descendant(i, k)
                })
            };
            let enclosing = std::iter::successors(self.tree.node(i).parent(), |&a| self.tree.node(a).parent())
                .skip(1)
                .take_while(|&a| !(self.tree.node(a).scroll.is_some() && self.tree.node(a).scroll_axes.y()))
                .any(|a| self.tree.node(a).growth.is_some());
            if nested || enclosing { return f32::INFINITY; }
            // `ride_from_end` already bounds pinned opening sweeps via `Stage::RideTo`; shutting or
            // reversing a bottom-pinned fold must never cut `g.h` at `dt = 0`. When an active `Keep`
            // at or above this fold in the incoming tree will unpin `ride_from_end` on an opening
            // from rest, keep the viewport clip limit so the fold stops past the viewport edge.
            let pinned_scroll = std::iter::successors(self.tree.node(i).parent(), |&a| self.tree.node(a).parent())
                .find(|&a| self.tree.node(a).scroll.is_some() && self.tree.node(a).scroll_axes.y())
                .is_some_and(|a| {
                    let pinned = self.tree.node(a).scroll.is_some_and(|sp| sp.stick_bottom)
                        && self.scroll.scrolls.get(&self.tree.node(a).id)
                            .is_some_and(|st| st.pinned() && st.slack.height() == 0.0);
                    if !pinned {
                        return false;
                    }
                    let held_above = incoming.is_some_and(|(nodes, c, j, target_h)| {
                        target_h > g.target + 1e-4
                            && target_h > g.h + 1e-4
                            && !g.shut()
                            && g.lift() <= 1.0 / 64.0
                            && g.give.is_none()
                            && std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
                                .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
                                .is_some_and(|s| {
                                    let viewport = &nodes[s].path;
                                    let mut end = j + 1;
                                    while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= j) {
                                        end += 1;
                                    }
                                    self.scroll.requests.keeps().any(|k| {
                                        k.viewport == *viewport
                                            && (find_node_at_path_indexed(&self.tree, nodes, &k.path).is_some_and(|ki| ki < end)
                                                || k.virtual_row.as_ref().is_some_and(|(vp, key, _)| {
                                                    *vp == nodes[c].path
                                                        && self.commit.virtuals.get(vp.as_str()).is_some_and(|v| {
                                                            match (
                                                                v.index_of(key),
                                                                nodes[j].key.as_deref().and_then(|rk| v.index_of(rk)),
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
        let d = self.spatial_offset_xywh(i, self.paint.drawn[i]);
        let k = d[3] / shown;
        if k.is_nan() || k <= 0.01 { return f32::INFINITY; }
        let clip_px = crate::runtime::elements::spatial_clip_px_from(&self.paint, i, self.screen_clip_of_parent(self.tree.node(i).parent()));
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
        for (_, id) in unmount {
            self.scene.unmount(NodeId(id));
        }
    }

    /// Row `i` of the commit's `nodes`, kept by a change that replaced what the reader saw
    /// ([`crate::el::virtual_list::VirtualList::replaced_view`]) but drawn nowhere before, enters
    /// like the rows new to the view instead of appearing whole.
    #[doc(hidden)] pub fn reenter_unseen_row(&mut self, nodes: &[Node], i: usize, unseen: &HashSet<NodeId>) {
        if !unseen.contains(&nodes[i].id) { return; }
        let Some(p) = nodes[i].parent() else { return };
        let Some(v) = self.commit.virtuals.get_mut(nodes[p].path.as_str()) else { return };
        let Some(key) = nodes[i].key.as_deref() else { return };
        if !v.replaced_view() { return; }
        v.entering.insert(key.to_owned());
        self.scene.reenter(nodes[i].id);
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

    /// Per node of the new tree `nodes`: neither it nor anything under it drew in the last
    /// build (out of sight or transparent), and none of its swept path lands in sight in this
    /// layout (in the window, inside its clips, not transparent). Empty when nothing non-skipped
    /// qualifies. Works in `scratch` and answers in its `unseen` buffer, taken.
    /// Returns `(seen, unseen_end)`: `seen` is true iff old node `o` or any descendant drew last
    /// frame (`paint.seen`) and `inh_scratch[o].opacity >= 1/512`. When `!seen` with
    /// `opacity >= 1/512` on a container, `unseen_end` is the checked subtree end (all false in
    /// `paint.seen`); `0` otherwise.
    #[inline]
    fn old_node_seen_before(
        &self,
        o: usize,
        #[cfg(any(test, feature = "test-helpers"))] visited_nodes: &mut u64,
    ) -> (bool, usize) {
        if self.paint.inh_scratch[o].opacity < 1.0 / 512.0 {
            return (false, 0);
        }
        if self.paint.seen()[o] {
            return (true, 0);
        }
        let old_len = self.tree.slot_cap();
        let synced = self.tree.topo_is_synced();
        if synced {
            if self.tree.first_child(o).is_none() {
                return (false, 0);
            }
        } else if self.tree.get_node(o + 1).is_none_or(|c| c.parent() != Some(o)) {
            return (false, 0);
        }
        if let Some(end) = crate::runtime::hooks::paint::keep_subtree_end_for_gen(&self.paint, o, old_len, self.tree.nodes_gen()) {
            return if self.paint.seen().any_in_range(o, end) { (true, 0) } else { (false, end) };
        }
        if synced {
            let root_present = self.tree.is_present(o);
            let mut cur = self.tree.walk_preorder_skip(o);
            cur.next();
            let mut max_slot = o;
            while let Some(k) = cur.next() {
                if root_present && self.tree.is_exiting(k) {
                    cur.skip_subtree(k);
                    continue;
                }
                #[cfg(any(test, feature = "test-helpers"))]
                { *visited_nodes += 1; }
                if self.paint.seen()[k] {
                    return (true, 0);
                }
                max_slot = max_slot.max(k);
            }
            return (false, max_slot + 1);
        }
        let mut e = o + 1;
        while e < old_len && self.tree.contains_descendant(o, e) {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            e += 1;
        }
        if self.paint.seen().any_in_range(o, e) { (true, 0) } else { (false, e) }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn unseen_before_and_after(
        &self, nodes: &[Node], old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan], needed: bool, has_non_preorder: bool, has_above: bool,
        old_preorder: bool, scratch: &mut UnseenScratch, last: &mut paint_tracks::Finder,
    ) -> Vec<bool> {
        self.unseen_before_and_after_with(
            UnseenNodes::Slice(nodes), old_geom, new_geom, skip, needed, has_non_preorder,
            has_above, old_preorder, scratch, last,
        )
    }

    /// `TreeState` counterpart of [`Self::unseen_before_and_after`].
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn unseen_before_and_after_tree(
        &self, tree: &types::TreeState, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan], needed: bool, has_non_preorder: bool, has_above: bool,
        old_preorder: bool, scratch: &mut UnseenScratch, last: &mut paint_tracks::Finder,
    ) -> Vec<bool> {
        self.unseen_before_and_after_with(
            UnseenNodes::Tree(tree), old_geom, new_geom, skip, needed, has_non_preorder,
            has_above, old_preorder, scratch, last,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn unseen_before_and_after_with(
        &self,
        nodes: UnseenNodes<'_>,
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        skip: &[memo_reuse::CleanApplySpan],
        needed: bool,
        has_non_preorder: bool,
        has_above: bool,
        old_preorder: bool,
        scratch: &mut UnseenScratch,
        last: &mut paint_tracks::Finder,
    ) -> Vec<bool> {
        let UnseenScratch {
            seen, stamp, generation, olds, inner, after, seen_before, alpha, anc_seen_before,
            visited, dirty_unseen, unseen,
            #[cfg(any(test, feature = "test-helpers"))] sweep_runs,
            #[cfg(any(test, feature = "test-helpers"))] visited_nodes,
        } = scratch;
        for &idx in dirty_unseen.iter() {
            if let Some(slot) = unseen.get_mut(idx) {
                *slot = false;
            }
        }
        dirty_unseen.clear();
        let old_len = self.tree.live_len();
        let old_cap = self.tree.slot_cap();
        let n_live = nodes.live_len();
        if !needed
            || nodes.is_empty()
            || !self.tree.built
            || self.paint.seen().len() != old_cap
            || self.paint.inh_scratch.len() != old_cap
            || (skip.len() == 1 && skip[0].new_start == 0 && skip[0].len == n_live)
        {
            return std::mem::take(unseen);
        }
        // New nodes may mount out of sight however much drew.
        let mounts = n_live > old_len;
        let lazy_seen = !skip.is_empty() && !has_non_preorder && !self.tree.has_portal;
        let skip_old_ordered = lazy_seen && skip.windows(2).all(|w| w[0].old_start + w[0].len <= w[1].old_start);
        if lazy_seen {
            if old_len == 0 {
                return std::mem::take(unseen);
            }
            if !mounts {
                let ordered = skip_old_ordered;
                let mut any_active_unseen = false;
                if ordered {
                    let mut os_idx = 0usize;
                    let mut o = 0usize;
                    while o < old_cap {
                        while os_idx < skip.len() && skip[os_idx].old_start + skip[os_idx].len <= o {
                            os_idx += 1;
                        }
                        if let Some(span) = skip.get(os_idx) && span.old_start == o && span.len > 0 {
                            o = (span.old_start + span.len).min(old_cap);
                            os_idx += 1;
                            continue;
                        }
                        if !self.tree.is_alive(o) {
                            o += 1;
                            continue;
                        }
                        #[cfg(any(test, feature = "test-helpers"))]
                        { *visited_nodes += 1; }
                        let seen_o = self.old_node_seen_before(o, #[cfg(any(test, feature = "test-helpers"))] visited_nodes).0;
                        if !seen_o
                            && self.tree.slot_of_id(self.tree.node(o).id)
                                .is_some_and(|ni| !memo_reuse::is_in_clean_spans(skip, ni))
                        {
                            any_active_unseen = true;
                            break;
                        }
                        o += 1;
                    }
                } else {
                    for (o, old_node) in self.tree.walk_nodes() {
                        #[cfg(any(test, feature = "test-helpers"))]
                        { *visited_nodes += 1; }
                        let seen_o = self.old_node_seen_before(o, #[cfg(any(test, feature = "test-helpers"))] visited_nodes).0;
                        if !seen_o
                            && self.tree.slot_of_id(old_node.id)
                                .is_some_and(|ni| !memo_reuse::is_in_clean_spans(skip, ni))
                        {
                            any_active_unseen = true;
                            break;
                        }
                    }
                }
                if !any_active_unseen {
                    return std::mem::take(unseen);
                }
            }
        } else {
            self.drew_nothing_into(seen);
            for s in seen.iter_mut() { *s = !*s; }
            if seen.is_empty() || (!mounts && seen.iter().all(|&s| s)) {
                return std::mem::take(unseen);
            }
            if !mounts {
                let any_active_unseen = self.tree.walk_nodes().zip(seen.iter()).any(|((_, old), &s)| {
                    #[cfg(any(test, feature = "test-helpers"))]
                    { *visited_nodes += 1; }
                    !s && self.tree.slot_of_id(old.id).is_some_and(|ni| !memo_reuse::is_in_clean_spans(skip, ni))
                });
                if !any_active_unseen { return std::mem::take(unseen); }
            }
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { *sweep_runs += 1; }
        last.rewind();
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        *generation = generation.wrapping_add(1);
        if *generation == 0 {
            stamp.clear();
            *generation = 1;
        }
        let cur_gen = *generation;
        let n_len = nodes.slot_cap();
        if stamp.len() < n_len { stamp.resize(n_len, 0); }
        if olds.len() < n_len { olds.resize(n_len, None); }
        if inner.len() < n_len { inner.resize(n_len, (window, [0.0f64; 2], [0.0f64; 2])); }
        if after.len() < n_len { after.resize(n_len, false); }
        if seen_before.len() < n_len { seen_before.resize(n_len, false); }
        if alpha.len() < n_len { alpha.resize(n_len, 1.0f32); }
        if anc_seen_before.len() < n_len { anc_seen_before.resize(n_len, false); }
        if unseen.len() < n_len { unseen.resize(n_len, false); }
        else if unseen.len() > n_len { unseen.truncate(n_len); }
        let eval_flags = EvalFlags {
            has_retained: false,
            has_presented_offset: self.paint.spatial.is_active(),
            has_sticky: self.tree.has_sticky,
            has_virtuals: !self.commit.virtuals.is_empty(),
            has_non_preorder,
        };
        let old_present_count = self.tree.present_count();
        let track_unseen_sub = lazy_seen && old_preorder;
        let (mut unseen_lo, mut unseen_hi) = (0usize, 0usize);
        visited.clear();
        let mut skip_idx = 0usize;
        let mut i = 0usize;
        while i < n_len {
            while skip_idx < skip.len() && skip[skip_idx].new_start + skip[skip_idx].len <= i {
                skip_idx += 1;
            }
            if !nodes.is_alive(i) {
                i += 1;
                continue;
            }
            if !has_non_preorder && let Some(span) = skip.get(skip_idx) && span.new_start <= i {
                let raw_end = span.new_start + span.len;
                let span_end = raw_end.min(n_len);
                let jump_end = nodes
                    .node(i)
                    .parent()
                    .filter(|&p| p < i && stamp[p] == cur_gen)
                    .and_then(|p| {
                        let span_closed = span_end == n_len
                            || nodes.get(span_end).is_some_and(|m| m.parent().is_none_or(|q| q < i));
                        if anc_seen_before[p] || after[p] {
                            if span_closed { return Some(span_end); }
                            let mut stop = span_end;
                            while let Some(q) = nodes.parent_of(stop) {
                                if q < i || q >= stop { break; }
                                stop = q;
                            }
                            return (stop > i && nodes.get(stop).is_some_and(|m| m.parent().is_none_or(|r| r <= p))).then_some(stop);
                        }
                        let clip_empty = inner[p].0[2] <= inner[p].0[0] || inner[p].0[3] <= inner[p].0[1];
                        if alpha[p] >= 1.0 / 512.0 && (has_above || !clip_empty) { return None; }
                        if span_closed && nodes.is_strict_descendant(span_end - 1, p) { return Some(span_end); }
                        // `push_clean_span` coalesces adjacent spans across parent boundaries; cap
                        // the jump to the contiguous preorder prefix `i..lo` strictly under `p`.
                        let (mut lo, mut hi) = (i + 1, span_end);
                        while lo < hi {
                            let mid = lo + (hi - lo) / 2;
                            if nodes.is_strict_descendant(mid, p) { lo = mid + 1; } else { hi = mid; }
                        }
                        (lo < span_end || span_closed).then_some(lo)
                    });
                if let Some(end) = jump_end {
                    last.advance(span.old_start + (end - span.new_start));
                    i = end;
                    if end >= raw_end { skip_idx += 1; }
                    continue;
                }
            }
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            stamp[i] = cur_gen;
            after[i] = false;
            let n = nodes.node(i);
            let span_old = skip
                .get(skip_idx)
                .filter(|sp| i >= sp.new_start && i < sp.new_start + sp.len)
                .map(|sp| sp.old_start + (i - sp.new_start))
                .filter(|&o| self.tree.get_node(o).is_some_and(|old| old.id == n.id));
            let old_i = if let Some(o) = span_old {
                last.advance(o + 1);
                Some(o)
            } else {
                #[cfg(any(test, feature = "test-helpers"))]
                let indexed_before = last.indexed_nodes();
                let found = if lazy_seen {
                    last.find_skipping_in_tree(&self.tree, n.id, skip)
                } else {
                    last.find_in_tree(&self.tree, n.id)
                };
                #[cfg(any(test, feature = "test-helpers"))]
                { *visited_nodes += last.indexed_nodes() - indexed_before; }
                found
            };
            olds[i] = old_i;
            let self_seen = match old_i {
                None => false,
                Some(o) if track_unseen_sub && o > unseen_lo && o < unseen_hi => false,
                Some(o) if lazy_seen => {
                    let (s, end) = self.old_node_seen_before(o, #[cfg(any(test, feature = "test-helpers"))] visited_nodes);
                    if track_unseen_sub && !s && end > o + 1 && end <= old_present_count
                        && !self.tree.contains_descendant(o, end)
                    {
                        (unseen_lo, unseen_hi) = (o, end);
                    }
                    s
                }
                Some(o) => seen[o],
            };
            seen_before[i] = self_seen;
            anc_seen_before[i] = self_seen
                && n.parent().is_none_or(|p| p < i && stamp[p] == cur_gen && anc_seen_before[p]);
            let parent_alpha = n.parent().filter(|&p| p < i).map_or(1.0, |p| alpha[p]);
            let parent_inner = match n.parent() {
                Some(p) if n.above.is_none() && p < i => inner[p],
                Some(_) if n.above.is_none() => { after[i] = true; (window, [0.0; 2], [0.0; 2]) }
                _ => (window, [0.0; 2], [0.0; 2]),
            };
            let (self_after, alpha_i, inner_i) = self.eval_unseen_node(
                nodes, i, old_i, parent_alpha, parent_inner, old_geom, new_geom, skip, skip_idx,
                &eval_flags, #[cfg(any(test, feature = "test-helpers"))] visited_nodes,
            );
            alpha[i] = alpha_i;
            after[i] |= self_after;
            inner[i] = inner_i;
            visited.push(i);
            i += 1;
        }
        for &vi in visited.iter() {
            #[cfg(any(test, feature = "test-helpers"))]
            { *visited_nodes += 1; }
            if !after[vi] {
                continue;
            }
            let mut p = nodes.parent_of(vi);
            while let Some(j) = p {
                #[cfg(any(test, feature = "test-helpers"))]
                { *visited_nodes += 1; }
                if stamp[j] == cur_gen && after[j] {
                    break;
                }
                stamp[j] = cur_gen;
                after[j] = true;
                p = nodes.parent_of(j);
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
