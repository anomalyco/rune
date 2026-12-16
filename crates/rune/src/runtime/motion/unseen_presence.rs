//! Presence nobody would see. A removed node that drew nothing last frame has no exit to show: it
//! faded out already, sits under a parent that hid at once, or lies out of the window or its
//! clips with everything it holds (a filtered list's rows scrolled out of view). It goes at
//! once rather than fading where nothing shows; what mounts out of sight enters at once, and a
//! node out of sight before and after (or transparent, or under a clip with no area) lands its
//! layout and colours. Likewise a virtual row that
//! a change mounted with its entrance but that landed out of view lands its entrance at once,
//! and one nobody saw that a filter brings into view enters like the rows new to it.
use super::*;
use crate::el::Flow;

/// What `unseen_before_and_after` works in, kept between commits (`ApplyScratch`): a tree of a
/// few thousand nodes otherwise allocates each of these on every commit.
#[derive(Default)]
pub(in crate::runtime) struct UnseenScratch {
    seen: Vec<bool>,
    olds: Vec<Option<usize>>,
    inner: Vec<([f32; 4], [f64; 2], [f64; 2])>,
    after: Vec<bool>,
    alpha: Vec<f32>,
    anc_seen_before: Vec<bool>,
    visited: Vec<usize>,
    /// The answer's buffer, given back once the commit is done with it.
    pub(in crate::runtime) unseen: Vec<bool>,
    /// Number of full clip-sweep passes executed by `unseen_before_and_after`.
    #[cfg(test)]
    pub(in crate::runtime) sweep_runs: u64,
    /// Cumulative non-skipped nodes visited by `unseen_before_and_after`.
    #[cfg(test)]
    pub(in crate::runtime) visited_nodes: u64,
}

impl UnseenScratch {
    pub(in crate::runtime) fn rest(&mut self) {
        use crate::runtime::rest::shrink_clear;
        let Self {
            seen,
            olds,
            inner,
            after,
            alpha,
            anc_seen_before,
            visited,
            unseen,
            #[cfg(test)]
            sweep_runs: _,
            #[cfg(test)]
            visited_nodes: _,
        } = self;
        shrink_clear(seen, 64);
        shrink_clear(olds, 64);
        shrink_clear(inner, 64);
        shrink_clear(after, 64);
        shrink_clear(alpha, 64);
        shrink_clear(anc_seen_before, 64);
        shrink_clear(visited, 64);
        shrink_clear(unseen, 64);
    }
}

/// Whether `nodes[i]` or an ancestor hides the subtree at rest via `El::group_opacity(rest, _)`
/// with effective rest opacity below `1/512`.
fn rest_group_hidden(nodes: &[Node], i: usize) -> bool {
    let mut cur = Some(i);
    let mut rest_alpha = 1.0f32;
    while let Some(k) = cur {
        let n = &nodes[k];
        if let Some(g) = n.vis.group_opacity {
            rest_alpha *= g[0].max(0.0);
            if rest_alpha < 1.0 / 512.0 {
                return true;
            }
        }
        cur = n.parent().filter(|&p| p < k);
    }
    false
}

impl RuntimeCore {
    /// Per node of the last build: neither it nor anything under it drew. Empty before the first
    /// build and after a commit, until the next one draws.
    pub(in crate::runtime) fn drew_nothing(&self) -> Vec<bool> {
        let mut nothing = Vec::new();
        self.drew_nothing_into(&mut nothing);
        nothing
    }

    /// [`Self::drew_nothing`], into `nothing`'s buffer.
    pub(in crate::runtime) fn drew_nothing_into(&self, nothing: &mut Vec<bool>) {
        nothing.clear();
        if !self.tree.built || self.paint.seen().len() != self.tree.nodes.len() || self.paint.inh_scratch.len() != self.tree.nodes.len() {
            return;
        }
        if self.paint.seen().all_ones() {
            nothing.extend(self.paint.inh_scratch.iter().map(|h| h.opacity < 1.0 / 512.0));
            return;
        }
        if self.paint.seen().all_zeros() {
            nothing.resize(self.tree.nodes.len(), true);
            return;
        }
        self.paint.seen().extend_bools_into(nothing);
        mark_ancestors(&self.tree.nodes, nothing);
        for (seen, h) in nothing.iter_mut().zip(&self.paint.inh_scratch) { *seen = !*seen || h.opacity < 1.0 / 512.0; }
    }

    /// How tall growth row `id` can be, in its own points, before its bottom passes the bottom
    /// of its clip (a scroll's viewport, the window), from where and how big it last drew
    /// (`El::fold_glide`); unbounded before it draws.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::runtime) fn fold_limit(&self, id: NodeId, hint: usize, held: bool, last: &mut paint_tracks::Finder) -> f32 {
        self.fold_limit_with(id, hint, held, None, last)
    }

    /// Commit-time variant of [`Self::fold_limit`] that inspects the incoming `nodes` tree and
    /// target height `target_h` when checking whether an opening from rest is held above by an
    /// active `Keep` (matching `ride_from_end` in `fold_hold.rs`).
    pub(in crate::runtime) fn fold_limit_for(
        &self,
        nodes: &[Node],
        c: usize,
        j: usize,
        target_h: f32,
        held: bool,
        last: &mut paint_tracks::Finder,
    ) -> f32 {
        self.fold_limit_with(nodes[j].id, j, held, Some((nodes, c, j, target_h)), last)
    }

    fn fold_limit_with(
        &self,
        id: NodeId,
        hint: usize,
        held: bool,
        incoming: Option<(&[Node], usize, usize, f32)>,
        last: &mut paint_tracks::Finder,
    ) -> f32 {
        if !self.tree.built || self.paint.drawn.len() != self.tree.nodes.len() { return f32::INFINITY; }
        let Some(g) = self.motion.grows.get(&id).filter(|g| g.h > 0.5) else { return f32::INFINITY };
        let h = g.h;
        // During `apply`, `self.tree.nodes` holds the previous commit (matching `paint.drawn`)
        // while `self.tree.node_index` already indexes the incoming `nodes`. Probe `hint` first to
        // stay O(1) without forcing `last`'s map build on in-step commits, then use `last`.
        let Some(i) = self.tree.nodes.get(hint).filter(|n| n.id == id).map(|_| hint)
            .or_else(|| last.find(&self.tree.nodes, id))
        else { return f32::INFINITY };
        // Only the held header's owner can cut a nested fold: it propagates the same
        // cut up the stack. Independent limits would desynchronize parent and child.
        if !held {
            let nested = self.tree.nodes[i + 1..].iter()
                .take_while(|n| n.parent().is_some_and(|p| p >= i))
                .any(|n| n.growth.is_some());
            let enclosing = std::iter::successors(self.tree.nodes[i].parent(), |&a| self.tree.nodes[a].parent())
                .skip(1)
                .take_while(|&a| !(self.tree.nodes[a].scroll.is_some() && self.tree.nodes[a].scroll_axes.y()))
                .any(|a| self.tree.nodes[a].growth.is_some());
            if nested || enclosing { return f32::INFINITY; }
            // `ride_from_end` already bounds pinned opening sweeps via `Stage::RideTo`; shutting or
            // reversing a bottom-pinned fold must never cut `g.h` at `dt = 0`. When an active `Keep`
            // at or above this fold in the incoming tree will unpin `ride_from_end` on an opening
            // from rest, keep the viewport clip limit so the fold stops past the viewport edge.
            let pinned_scroll = std::iter::successors(self.tree.nodes[i].parent(), |&a| self.tree.nodes[a].parent())
                .find(|&a| self.tree.nodes[a].scroll.is_some() && self.tree.nodes[a].scroll_axes.y())
                .is_some_and(|a| {
                    let pinned = self.tree.nodes[a].scroll.is_some_and(|sp| sp.stick_bottom)
                        && self.scroll.scrolls.get(&self.tree.nodes[a].id)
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
                                            && (nodes.iter().position(|n| n.path == k.path).is_some_and(|ki| ki < end)
                                                || k.virtual_row.as_ref().is_some_and(|(vp, key, _)| {
                                                    *vp == nodes[c].path
                                                        && self.commit.virtuals.get(vp).is_some_and(|v| {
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
        let d = self.paint.drawn[i];
        let k = d[3] / h;
        if k.is_nan() || k <= 0.01 { return f32::INFINITY; }
        let bottom = (self.screen_clip_of_parent(self.tree.nodes[i].parent())[3] / self.env.scale).min(self.viewport.1);
        let room = bottom - d[1] - d[3];
        let room = if room < 0.0 && room * self.env.scale >= -1.0 { 0.0 } else { room };
        h + room / k
    }

    /// Node `i` of the commit is out of sight before and after (`unseen_before_and_after`), so
    /// its entrance, colours and blur land. A matched element still flies to its match.
    pub(in crate::runtime) fn enters_unseen(&self, nodes: &[Node], unseen: &[bool], i: usize) -> bool {
        unseen.get(i).copied().unwrap_or(false) && nodes[i].matched.is_none()
    }

    /// Node `i` of the commit mounts out of sight: either out of sight before and after
    /// (`enters_unseen`), or hidden at rest under an `El::group_opacity` whose effective rest
    /// opacity is invisible (`< 1/512`). While `unseen_before_and_after` counts `g[0].max(g[1])`
    /// so existing hover-revealable elements keep riding a widening parent's layout spring, a
    /// newly mounting subtree hidden at rest by `group_opacity` lands its presence entrance at
    /// once (`Mount::Initial`) so a hidden `Transition::opacity()` fade does not fight
    /// `group_motion` or `P_HOVER` when hover reveals it right after mount. A matched element
    /// still flies to its match.
    pub(in crate::runtime) fn mounts_unseen(&self, nodes: &[Node], unseen: &[bool], i: usize) -> bool {
        if nodes[i].matched.is_some() {
            return false;
        }
        unseen.get(i).copied().unwrap_or(false) || rest_group_hidden(nodes, i)
    }

    /// Ends the exits that drew nothing last frame. A flight paints outside its clips, so it stays.
    pub(in crate::runtime) fn end_unseen_exits(&mut self) {
        if !self.tree.built || self.scene.exiting().is_empty() { return; }
        let mut hid: Option<Vec<bool>> = None;
        let mut unmount: Vec<(usize, NodeId)> = Vec::new();
        #[cfg(test)]
        let mut checks = 0u64;
        for &id in self.scene.exiting() {
            #[cfg(test)]
            { checks += 1; }
            let Some(&i) = self.tree.node_index.get(&id) else { continue };
            let faded = self.paint.inh_scratch.get(i).is_some_and(|h| h.opacity < 1.0 / 512.0);
            if (!faded && self.paint.was_seen(i, true)) || self.motion.flying.iter().any(|f| f.0 == id) {
                continue;
            }
            if hid.get_or_insert_with(|| self.drew_nothing()).get(i).copied().unwrap_or(false) {
                unmount.push((i, id));
            }
        }
        #[cfg(test)]
        { self.motion.unseen_exit_checks += checks; }
        if unmount.len() > 1 {
            unmount.sort_unstable_by_key(|&(i, _)| i);
        }
        if self.tracing() && !unmount.is_empty() {
            let ids: HashSet<NodeId> = unmount.iter().map(|&(_, id)| id).collect();
            let len = self.tree.nodes.len();
            for (j, n) in self.tree.nodes.iter().enumerate() {
                let (mut cur, mut steps) = (Some(j), 0usize);
                while let Some(k) = cur {
                    if ids.contains(&self.tree.nodes[k].id) {
                        self.motion.landed.note_gone(n.path.as_str(), rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
                        break;
                    }
                    steps += 1;
                    if steps >= len { break; }
                    cur = self.tree.nodes[k].parent();
                }
            }
        }
        for (_, id) in unmount {
            self.scene.unmount(id);
        }
    }

    /// Row `i` of the commit's `nodes`, kept by a change that replaced what the reader saw
    /// ([`crate::el::virtual_list::VirtualList::replaced_view`]) but drawn nowhere before, enters
    /// like the rows new to the view instead of appearing whole.
    pub(in crate::runtime) fn reenter_unseen_row(&mut self, nodes: &[Node], i: usize, unseen: &HashSet<NodeId>) {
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
    pub(in crate::runtime) fn land_unseen_entrances(&mut self) {
        if self.commit.virtuals.values().all(|v| v.entering.is_empty()) { return; }
        let s = self.env.scale;
        let (w, h) = self.viewport;
        let mut land = Vec::new();
        let mut drained_entering = false;
        for (path, v) in &mut self.commit.virtuals {
            let before = v.entering.len();
            let grows = &self.motion.grows;
            let path_ids = &self.tree.path_ids;
            let node_index = &self.tree.node_index;
            let nodes = &self.tree.nodes;
            let drawn = &self.paint.drawn;
            let inh = &self.paint.inh_scratch;
            let inh_mods = &self.paint.inh_mods;
            let inh_clips = &self.paint.inh_clips;
            let inh_cold = &self.paint.inh_cold;
            let turns = &self.paint.turn_scratch;
            v.entering.retain(|key| {
                let Some(&id) = path_ids.get(node_path(path, Some(key), 0).as_str()) else { return false };
                let Some(&i) = node_index.get(&id) else { return false };
                let Some(&[x, y, rw, rh]) = drawn.get(i) else { return false };
                // A row mounting from zero height on a 0-dt poll/timer commit paints at `rh == 0`
                // before `step_growth` advances `g.h`; wait only while `g.h` is still at zero so a
                // zero-scale or singular-transform ancestor never traps the row in `entering`.
                if rh <= 1e-4 && grows.get(&id).is_some_and(|g| g.h <= 1e-4 && g.target > 1e-4) {
                    return true;
                }
                let clip = screen_clip_of(nodes[i].parent(), inh, inh_mods, inh_clips, inh_cold, turns);
                let shows = (x + rw).min(clip[2] / s).min(w) > x.max(clip[0] / s).max(0.0)
                    && (y + rh).min(clip[3] / s).min(h) > y.max(clip[1] / s).max(0.0);
                if !shows { land.push(id); }
                false
            });
            drained_entering |= v.entering.len() != before;
        }
        if drained_entering {
            self.commit.sync_virtuals_gauge();
        }
        if !land.is_empty() {
            self.paint.fast.last_build_landed_entrance = true;
            let tracing = self.tracing();
            for id in land {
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
    pub(in crate::runtime) fn unseen_before_and_after(
        &self,
        nodes: &[Node],
        skip: &[memo_reuse::CleanApplySpan],
        needed: bool,
        has_non_preorder: bool,
        scratch: &mut UnseenScratch,
        last: &mut paint_tracks::Finder,
    ) -> Vec<bool> {
        let UnseenScratch {
            seen,
            olds,
            inner,
            after,
            alpha,
            anc_seen_before,
            visited,
            unseen,
            #[cfg(test)]
            sweep_runs,
            #[cfg(test)]
            visited_nodes,
        } = scratch;
        unseen.clear();
        if !needed
            || nodes.is_empty()
            || (skip.len() == 1 && skip[0].new_start == 0 && skip[0].len == nodes.len())
        {
            return std::mem::take(unseen);
        }
        self.drew_nothing_into(seen);
        for s in seen.iter_mut() { *s = !*s; }
        // New nodes may mount out of sight however much drew.
        let mounts = nodes.len() > self.tree.nodes.len();
        if seen.is_empty() || (!mounts && seen.iter().all(|&s| s)) {
            return std::mem::take(unseen);
        }
        if !mounts {
            let any_active_unseen = self.tree.nodes.iter().zip(seen.iter()).any(|(old, &s)| {
                !s && self.tree.node_index.get(&old.id).is_some_and(|&ni| !memo_reuse::is_in_clean_spans(skip, ni))
            });
            if !any_active_unseen { return std::mem::take(unseen); }
        }
        #[cfg(test)]
        { *sweep_runs += 1; }
        last.rewind();
        olds.clear();
        olds.resize(nodes.len(), None);
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        // Per node: the swept clip and scroll-offset range its children are under, in points.
        inner.clear();
        inner.resize(nodes.len(), (window, [0.0f64; 2], [0.0f64; 2]));
        after.clear();
        after.resize(nodes.len(), false);
        // Per node: the highest opacity it can show without a new commit, its ancestors' included.
        // A live opacity, a loop, or a hover-revealed `El::group_opacity` may show it mid-flight.
        alpha.clear();
        alpha.resize(nodes.len(), 1.0f32);
        anc_seen_before.clear();
        anc_seen_before.resize(nodes.len(), false);
        visited.clear();
        unseen.resize(nodes.len(), false);
        let mut skip_idx = 0usize;
        let mut i = 0usize;
        while i < nodes.len() {
            while skip_idx < skip.len() && skip[skip_idx].new_start + skip[skip_idx].len <= i {
                skip_idx += 1;
            }
            if let Some(span) = skip.get(skip_idx)
                && span.new_start == i
                && span.len > 0
            {
                let new_end = span.new_start + span.len;
                let descendant_closed = !has_non_preorder
                    && new_end <= nodes.len()
                    && (new_end == nodes.len()
                        || nodes[new_end].parent().is_none_or(|p| p < span.new_start));
                let parent_seen = nodes[i]
                    .parent()
                    .filter(|&p| p < i)
                    .is_some_and(|p| anc_seen_before[p]);
                if descendant_closed && parent_seen {
                    last.seek(span.old_start + span.len);
                    i = new_end;
                    skip_idx += 1;
                    continue;
                }
            }
            #[cfg(test)]
            { *visited_nodes += 1; }
            let n = &nodes[i];
            let old_i = last.find(&self.tree.nodes, n.id);
            olds[i] = old_i;
            let self_seen = old_i.is_some_and(|o| seen[o]);
            anc_seen_before[i] = self_seen
                && match n.parent() {
                    None => true,
                    Some(p) if p < i => anc_seen_before[p],
                    Some(_) => false,
                };
            // A hover group's actions (`El::group_opacity`) show at their hovered level once the
            // pointer or focus arrives, which may happen while their layout is still moving:
            // landing them unseen would place them at their destination apart from a moving
            // parent. Hit testing counts that level too (`Inh::hit_opacity`).
            let own = if n.looping.is_some() || n.live.iter().any(|b| b.property == crate::live::Property::Opacity) {
                1.0
            } else {
                n.vis.opacity * n.vis.group_opacity.map_or(1.0, |g| g[0].max(g[1]).max(0.0))
            };
            alpha[i] = own * n.parent().filter(|&p| p < i).map_or(1.0, |p| alpha[p]);
            let (clip, shift_min, shift_max) = match n.parent() {
                Some(p) if n.above.is_none() && p < i => inner[p],
                Some(_) if n.above.is_none() => { after[i] = true; (window, [0.0; 2], [0.0; 2]) }
                _ => (window, [0.0; 2], [0.0; 2]),
            };
            // A stuck element draws where it's held, not where scrolling puts it: its shift last
            // frame brings it, and everything it holds, back into its viewport (a header's
            // ticking number mounts in sight there).
            let (shift_min, shift_max) = match olds[i].filter(|_| self.tree.has_sticky).and_then(|o| self.scroll.stuck.get(o).copied().filter(|&s| s != [0.0; 2])) {
                Some([sx, sy]) => (
                    [shift_min[0] - f64::from(sx), shift_min[1] - f64::from(sy)],
                    [shift_max[0] - f64::from(sx), shift_max[1] - f64::from(sy)],
                ),
                None => (shift_min, shift_max),
            };
            let (virtual_origin, virtual_extra) = if n.virtual_list() && !self.commit.virtuals.is_empty() {
                self.commit.virtuals
                    .get(n.path.as_str())
                    .filter(|v| !v.horizontal)
                    .map_or((0.0, 0.0), |v| (v.layout_origin, v.layout_extent_correction()))
            } else {
                (0.0, 0.0)
            };
            let t = n.target;
            let r = [
                (f64::from(t[0]) - shift_max[0]) as f32,
                (f64::from(t[1]) - shift_max[1]) as f32,
                (f64::from(t[2]) - shift_min[0]) as f32,
                (f64::from(t[3]) + virtual_extra - shift_min[1]) as f32,
            ];
            let drew = olds[i].filter(|&o| { let t = self.tree.nodes[o].target; t[2] > t[0] || t[3] > t[1] });
            let swept = match drew.map(|o| self.drawn_edges(o)) {
                Some(b) => [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])],
                None => r,
            };
            // Under a clip with no area nothing draws, shadows included.
            // Room for its shadows, blur and a focus ring, which draw past its rect.
            let margin = self.shadow_bleed_px(n.id, &n.vis.shadows, 1.5, false, 1.0) + n.vis.blur * 3.0
                + if n.focus.enabled { 4.0 } else { 0.0 };
            // A rect that only touches the clip's edge draws nothing inside it.
            after[i] |= alpha[i] >= 1.0 / 512.0 && clip[2] > clip[0] && clip[3] > clip[1]
                && swept[2] > clip[0] - margin && swept[0] < clip[2] + margin
                && swept[3] > clip[1] - margin && swept[1] < clip[3] + margin;
            let clip = match n.clip_axes() {
                Some(axes) => axes.intersect(clip, swept),
                None => clip,
            };
            let (shift_min, shift_max) = match (self.scroll.scrolls.get(&n.id), n.scroll) {
                (Some(st), Some(sp)) => {
                    let children = || (i + 1..nodes.len()).take_while(|&j| nodes[j].parent() >= Some(i)).filter(|&j| nodes[j].parent() == Some(i));
                    let ins = self.tree.tables.node_inset(n);
                    let max_x = match (n.scroll_axes.x(), st.x.flow) {
                        (false, _) => 0.0_f64,
                        (true, Flow::Ltr) => {
                            let end_x = f64::from(ins[2].max(0.0));
                            children().fold(0.0_f64, |m, c| m.max(f64::from(nodes[c].target[2] - n.target[2]) + end_x))
                        }
                        (true, Flow::Rtl) => {
                            let end_x = f64::from(ins[0].max(0.0));
                            children().fold(0.0_f64, |m, c| m.max(f64::from(n.target[0] - nodes[c].target[0]) + end_x))
                        }
                    };
                    let any_corr = any_virtual_extent_correction(&self.commit.virtuals);
                    let max_y = if n.scroll_axes.y() {
                        let end_y = f64::from(ins[3].max(0.0));
                        children().fold(0.0_f64, |m, c| {
                            let extra = if any_corr {
                                virtual_omitted_under_in(nodes, &self.commit.virtuals, c, &n.path)
                            } else {
                                0.0
                            };
                            m.max(f64::from(nodes[c].target[3] - n.target[3]) + extra + end_y)
                        })
                    } else {
                        0.0
                    };
                    let ox0 = st.x.shift();
                    let ox1 = match st.x.flow { Flow::Ltr => ox0.clamp(0.0, max_x), Flow::Rtl => ox0.clamp(-max_x, 0.0) };
                    let slack = f64::from(st.slack.height());
                    let oy0 = (st.offset + slack).max(0.0);
                    let hi = (max_y + slack).max(0.0);
                    let oy1 = if st.pinned() && sp.stick_bottom { hi } else { oy0.clamp(0.0, hi) };
                    (
                        [shift_min[0] + ox0.min(ox1), shift_min[1] + oy0.min(oy1)],
                        [shift_max[0] + ox0.max(ox1), shift_max[1] + oy0.max(oy1)],
                    )
                }
                _ => (shift_min, shift_max),
            };
            let (shift_min, shift_max) = if virtual_origin != 0.0 {
                (
                    [shift_min[0], shift_min[1] - virtual_origin],
                    [shift_max[0], shift_max[1] - virtual_origin],
                )
            } else {
                (shift_min, shift_max)
            };
            inner[i] = (clip, shift_min, shift_max);
            visited.push(i);
            i += 1;
        }
        for &vi in visited.iter() {
            if !after[vi] {
                continue;
            }
            let mut p = nodes[vi].parent();
            while let Some(j) = p {
                if after[j] {
                    break;
                }
                after[j] = true;
                p = nodes[j].parent();
            }
        }
        // A node new out of sight (a ticking digit in a row scrolled out of view, a row mounting
        // past its list's viewport) enters where nothing shows, so it lands at once too.
        for &vi in visited.iter() {
            unseen[vi] = !after[vi] && olds[vi].is_none_or(|o| !seen[o]);
        }
        std::mem::take(unseen)
    }
}

#[cfg(test)]
#[path = "unseen_presence_tests.rs"]
mod tests;
