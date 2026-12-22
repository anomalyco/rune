//! A fold shutting under its own header, held stuck to the top of its viewport by
//! `Tx::keep_on_screen`. Most of what it held may sit above that header, out of sight: that part
//! goes at once, with the viewport's offset dropping by as much so nothing on screen moves, and
//! the contents left ride the fold's bottom edge (`GrowTrack::hide_above`). What shows then
//! slides up under the header on the fold's spring, the rows below rising with it. When the
//! viewport's end will stop them short, the header gives way from the start instead, coming
//! down a fixed share of each point the fold shuts by (`give_way`), so the bottom edge eases
//! into its rest as the header comes down over the rest, and the two land together. Opened
//! again before it lands, the contents ride back down, and what went above comes back there
//! as the glide lands (`restore_above`), again with the offset taking it up; at a pinned end,
//! it grows from its bottom instead, the header rising back to the top (`ride_from_end`).
use super::*;
use crate::runtime::input::focus::set::fallback::find_node_at_path_indexed;

/// The farthest a fold's own spring carries it across its viewport: at most this share of the
/// window, and never more than 320 pt. The rest lands at once out of view (`Stage::StopAt`), so
/// opening a 1,150–7,000 pt tool group or diff at a pinned end never sweeps thousands of points
/// of it past the reader in a fifth of a second.
fn max_end_sweep(viewport_h: f32) -> f32 {
    (viewport_h * 0.55).min(320.0)
}

#[cfg(test)]
#[inline]
fn find_old_node(old_nodes: &[Node], hint: usize, id: NodeId, old_finder: &mut paint_tracks::Finder) -> Option<usize> {
    if old_nodes.get(hint).is_some_and(|n| n.id == id) { return Some(hint); }
    old_finder.find(old_nodes, id)
}

#[inline]
fn find_old_node_in_tree(old: &types::TreeState, hint: usize, id: NodeId, old_finder: &mut paint_tracks::Finder) -> Option<usize> {
    if old.get_node(hint).is_some_and(|n| n.id == id) { return Some(hint); }
    old_finder.find_in_tree(old, id)
}

#[inline]
fn find_built_id(built_ids: &[NodeId], hint: usize, id: NodeId) -> Option<usize> {
    if built_ids.get(hint) == Some(&id) { Some(hint) } else { built_ids.iter().position(|&built| built == id) }
}

fn is_preorder_le(tree: &types::TreeState, a: usize, b: usize) -> bool {
    if a == b { return true; }
    if !tree.topo_is_synced() { return a <= b; }
    let n = tree.live_len();
    let depth = |mut s: usize| -> usize {
        let mut d = 0usize;
        while d < n && let Some(p) = tree.parent_of(s).filter(|&p| p != s) { d += 1; s = p; }
        d
    };
    let (da0, db0) = (depth(a), depth(b));
    let (mut da, mut db, mut ca, mut cb) = (da0, db0, a, b);
    while da > db { let Some(p) = tree.parent_of(ca) else { return ca <= cb }; ca = p; da -= 1; }
    while db > da { let Some(p) = tree.parent_of(cb) else { return ca <= cb }; cb = p; db -= 1; }
    if ca == cb { return da0 <= db0; }
    for _ in 0..da {
        let (Some(pa), Some(pb)) = (tree.parent_of(ca), tree.parent_of(cb)) else { break };
        if pa == pb {
            let (mut fa, mut fb) = (tree.next_sibling(ca), tree.next_sibling(cb));
            while let (Some(na), Some(nb)) = (fa, fb) {
                if na == cb { return true; }
                if nb == ca { return false; }
                fa = tree.next_sibling(na);
                fb = tree.next_sibling(nb);
            }
            return fa.is_some();
        }
        ca = pa; cb = pb;
    }
    ca <= cb
}

/// Row `j`'s leading in-flow `StickyEdge::Top` header `(node_index, effective_top_inset)`, if no
/// nested scroll/growth/clipping/partial-height container or preceding non-ancestor block sits
/// between row `j` and the header.
#[doc(hidden)] pub fn fold_leading_top_header(nodes: &[Node], geom: types::NodeGeom<'_>, j: usize, end: usize) -> Option<(usize, f32)> {
    let h = (j + 1..end).find(|&i| {
        nodes[i].in_flow() && nodes[i].sticky.as_ref().is_some_and(|st| st.is_top())
    })?;
    let row_content_bottom = geom.target(nodes, j)[3] - geom.inset(&nodes[j])[3] - 0.5;
    let valid_chain = std::iter::successors(nodes[h].parent(), |&p| nodes[p].parent())
        .take_while(|&p| p > j)
        .all(|p| {
            nodes[p].in_flow()
                && nodes[p].scroll.is_none()
                && nodes[p].growth.is_none()
                && !nodes[p].clips_y()
                && nodes[p].vis.clip_radius.is_none()
                && nodes[p].vis.clip_corners.is_none()
                && geom.target(nodes, p)[3] >= row_content_bottom
        });
    if !valid_chain {
        return None;
    }
    let is_ancestor = |k: usize| {
        std::iter::successors(nodes[h].parent(), |&p| nodes[p].parent())
            .take_while(|&p| p > j)
            .any(|p| p == k)
    };
    let leading = (j + 1..h).all(|k| {
        !nodes[k].in_flow() || { let t = geom.target(nodes, k); t[3] - t[1] <= 0.5 } || is_ancestor(k)
    });
    let inset = nodes[h].sticky.as_ref().and_then(|st| st.vertical()).map_or(0.0, |(_, inset, tail)| {
        if tail { let ht = geom.target(nodes, h); inset - (ht[3] - ht[1]) } else { inset }
    });
    leading.then_some((h, inset))
}

/// `TreeState` counterpart of [`fold_leading_top_header`] walking row `j`'s subtree via `tree`.
#[doc(hidden)] pub fn fold_leading_top_header_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, j: usize) -> Option<(usize, f32)> {
    if !tree.is_alive(j) {
        return None;
    }
    let root_present = tree.is_present(j);
    let descendants: Vec<usize> = if tree.topo_is_synced() {
        let mut out = Vec::new();
        let mut cur = tree.walk_preorder_skip(j);
        cur.next();
        while let Some(i) = cur.next() {
            if root_present && tree.is_exiting(i) {
                cur.skip_subtree(i);
                continue;
            }
            out.push(i);
        }
        out
    } else {
        tree.walk_nodes()
            .skip_while(|&(i, _)| i <= j)
            .take_while(|&(i, _)| tree.contains_descendant(j, i))
            .filter(|&(i, _)| !(root_present && tree.is_exiting(i)))
            .map(|(i, _)| i)
            .collect()
    };
    let h_pos = descendants.iter().position(|&i| {
        let n = tree.node(i);
        n.in_flow() && n.sticky.as_ref().is_some_and(|st| st.is_top())
    })?;
    let h = descendants[h_pos];
    let target_of = |i: usize| geom.target_of(tree.node(i), geom.origin(i));
    let row_content_bottom = target_of(j)[3] - geom.inset(tree.node(j))[3] - 0.5;
    let limit = tree.live_len();
    let valid_chain = std::iter::successors(tree.parent_of(h), |&p| tree.parent_of(p))
        .take(limit)
        .take_while(|&p| p != j)
        .all(|p| {
            let n = tree.node(p);
            n.in_flow()
                && n.scroll.is_none()
                && n.growth.is_none()
                && !n.clips_y()
                && n.vis.clip_radius.is_none()
                && n.vis.clip_corners.is_none()
                && target_of(p)[3] >= row_content_bottom
        });
    if !valid_chain {
        return None;
    }
    let is_ancestor = |k: usize| {
        std::iter::successors(tree.parent_of(h), |&p| tree.parent_of(p))
            .take(limit)
            .take_while(|&p| p != j)
            .any(|p| p == k)
    };
    let leading = descendants[..h_pos].iter().copied().all(|k| {
        !tree.node(k).in_flow() || { let t = target_of(k); t[3] - t[1] <= 0.5 } || is_ancestor(k)
    });
    let inset = tree.node(h).sticky.as_ref().and_then(|st| st.vertical()).map_or(0.0, |(_, inset, tail)| {
        if tail { let ht = target_of(h); inset - (ht[3] - ht[1]) } else { inset }
    });
    leading.then_some((h, inset))
}

impl RuntimeCore {
    /// Row `j` of the commit's `nodes`, a fold shutting to `to` points: how many of its points
    /// sit above the header held stuck in it, and that header's path, when it keeps no more
    /// than that header shows.
    #[doc(hidden)] pub fn fold_hidden_above(&self, nodes: &[Node], geom: types::NodeGeom<'_>, j: usize, to: f32, old_finder: &mut paint_tracks::Finder) -> Option<(f32, String)> {
        let stuck_matches_nodes = self.tree.built && self.scroll.stuck.len() == self.tree.slot_cap();
        let stuck_matches_built = !self.tree.built
            && !self.scroll.stuck.is_empty()
            && self.tree.built_ids.len() == self.scroll.stuck.len();
        if !self.scroll.requests.has_keeps() || (!stuck_matches_nodes && !stuck_matches_built) { return None; }
        let row = &nodes[j].path;
        let within = |path: &str| path.starts_with(row.as_str()) && path.as_bytes().get(row.len()) == Some(&b'/');
        let hold = self.scroll.requests.keeps().filter_map(|k| k.hold.as_ref()).find(|h| within(&h.path))?;
        let mut end = j + 1;
        while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= j) { end += 1; }
        let header = (j + 1..end).find(|&i| nodes[i].path == hold.path)?;
        let hdr_bot = geom.target(nodes, header)[3];
        if to > hdr_bot - geom.target(nodes, j)[1] + 0.5 { return None; }
        // Only the innermost shutting fold owns `header`: when a nested fold is the last child
        // of an outer fold, both satisfy `to <= header_bottom + 0.5`, so defer to the inner
        // shutting fold here and let `cut_enclosing_shutting_folds` propagate its single cut up.
        let inner_fold_owns_header = std::iter::successors(nodes[header].parent(), |&p| nodes[p].parent())
            .take_while(|&p| p != j)
            .any(|anc| {
                nodes[anc].glide.is_some()
                    && nodes[anc].parent().is_some_and(|stack| {
                        stack != j
                            && nodes[stack].growth.is_some()
                            && !nodes[stack].instant_changes()
                            && self.commit.virtuals.get(nodes[stack].path.as_str()).is_none_or(|v| v.uses_growth_rows())
                    })
                    && {
                        let at = geom.target(nodes, anc);
                        let anc_to = at[3] - at[1];
                        anc_to <= hdr_bot - at[1] + 0.5
                            && self.motion.grows.get(&nodes[anc].id).is_some_and(|g| {
                                anc_to < g.target - 1e-4 && g.h > anc_to + 0.01
                            })
                    }
            });
        if inner_fold_owns_header {
            return None;
        }
        let header_id = nodes[header].id;
        let was = if stuck_matches_nodes {
            find_old_node_in_tree(&self.tree, header, header_id, old_finder).or_else(|| {
                (self.tree.built_ids.len() == self.scroll.stuck.len())
                    .then(|| find_built_id(&self.tree.built_ids, header, header_id))
                    .flatten()
            })?
        } else {
            find_built_id(&self.tree.built_ids, header, header_id)?
        };
        let s = self.scroll.stuck[was][1]; (s > 0.5).then(|| (s, hold.path.as_str().to_owned()))
    }

    /// A nested fold in growth stack `c` dropped the part hidden below the viewport
    /// and the part hidden above its held header. Subtract `cut` from every enclosing `shutting_fold()` track up
    /// to that viewport (without lifting its own contents, which the inner fold already lifted) so
    /// outer and inner fold heights stay locked 1:1 and rows below never jump.
    #[doc(hidden)] pub fn cut_enclosing_shutting_folds(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, c: usize, cut: f32) {
        if cut <= 0.0 {
            return;
        }
        let mut changed = false;
        for anc in std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent()) {
            if nodes[anc].scroll.is_some() && nodes[anc].scroll_axes.y() {
                break;
            }
            if let Some(g_anc) = self.motion.grows.get_mut(&nodes[anc].id) {
                if g_anc.shutting_fold() {
                    g_anc.cut_nested_above(cut);
                    changed = true;
                } else if nodes[anc].parent().is_some_and(|p| nodes[p].growth.is_some()) {
                    // Bottom-up `apply_growth_stacks` cuts inner folds before outer stacks run:
                    // subtract the offscreen cut from the enclosing row now so outer delegation
                    // sees only the animated nested deficit.
                    let at = geom.target(nodes, anc);
                    let new_h = (at[3] - at[1]).max(0.0);
                    let take = cut.min((g_anc.h - new_h).max(0.0));
                    if take > 0.0 {
                        g_anc.set_exact_h((g_anc.exact_h() - f64::from(take)).max(0.0));
                        g_anc.target = (f64::from(g_anc.target) - f64::from(take)).max(f64::from(new_h)) as f32;
                        changed = true;
                    }
                }
            }
        }
        if changed { self.motion.mark_growth_active(); }
    }

    /// The scroll viewport around growth stack `c` of the commit's `nodes` steps `cut` points
    /// back, as the folds in it dropped that much above what shows.
    #[doc(hidden)] pub fn scroll_by_cut(&mut self, nodes: &[Node], c: usize, cut: f32) {
        let Some(s) = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y()) else { return };
        let Some(st) = self.scroll.scrolls.get_mut(&nodes[s].id) else { return };
        let cut = f64::from(cut);
        let before = st.offset;
        st.offset = (st.offset - cut).max(0.0);
        let actual = st.offset - before;
        if actual.abs() > 1e-6 {
            st.note_anchor_shift(actual);
            st.note_source(crate::ScrollSource::Programmatic);
        }
        st.max = (st.max - cut).max(0.0);
        if let ScrollMode::Glide { to: GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to), .. } = &mut st.mode { *to = (*to - cut).max(0.0); }
    }

    /// Folds `held` (id, points cut below the window) in growth stack `c` of the commit's
    /// `nodes` just shut under their held headers. Riding their bottom edges up, what shows would
    /// meet the viewport's end, stop dead and leave the header to come down the rest on its own:
    /// instead each header comes down the share of the fold's travel the end can't take, so the
    /// bottom slides `slack` points over the whole shut, on the same spring.
    #[doc(hidden)] pub fn give_way(&mut self, nodes: &[Node], c: usize, held: &[(NodeId, f32)]) {
        let Some(s) = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y()) else { return };
        let Some(st) = self.scroll.scrolls.get(&nodes[s].id) else { return };
        // How far the content's end sits below the viewport's bottom once the cuts land.
        let slack = (st.max - st.offset) as f32 - held.iter().map(|&(_, below)| below).sum::<f32>();
        let travel: f32 = held.iter().filter_map(|(id, _)| self.motion.grows.get(id)).map(|g| g.h - g.target).sum();
        if travel <= 1.0 || slack >= travel { return; }
        let share = 1.0 - slack.max(0.0) / travel;
        let mut changed = false;
        for (id, _) in held {
            if let Some(g) = self.motion.grows.get_mut(id) { g.give = Some(share); changed = true; }
        }
        if changed { self.motion.mark_growth_active(); }
    }

    /// Whether `header_path` belongs to a fold row currently shutting with `give_way`.
    #[inline]
    #[doc(hidden)] pub fn fold_header_giving(&self, header_path: &str) -> bool {
        !self.motion.fold_headers.is_empty()
            && self.motion.fold_headers.iter().any(|(id, path)| {
                path == header_path
                    && self.motion.grows.get(id).is_some_and(|g| g.give.is_some())
            })
    }

    /// Whether `header_path` belongs to a fold row actively collapsing (`GrowTrack::shut` and
    /// still `GrowTrack::moving`), excluding post-landing frames where exiting descendants keep
    /// `shut()` true after collapse motion has finished.
    #[inline]
    #[doc(hidden)] pub fn fold_header_shut(&self, header_path: &str) -> bool {
        !self.motion.fold_headers.is_empty()
            && self.motion.fold_headers.iter().any(|(id, path)| {
                path == header_path
                    && self.motion.grows.get(id).is_some_and(|g| g.shut() && g.moving())
            })
    }

    /// Marks any `Hold` whose shutting fold just landed (`GrowTrack::moving()` flipped
    /// `true -> false`) so `scroll_pose` and `follow_keeps` recognize that single final landing
    /// step without suppressing subsequent post-landing compensations while descendants exit.
    #[doc(hidden)] pub fn finish_shut_hold(&mut self, row: NodeId) {
        let Some(header) = self.motion.fold_headers.get(&row) else { return };
        for k in self.scroll.requests.keeps_mut().filter(|k| k.hold.as_ref().is_some_and(|h| h.path == *header)) {
            if let Some(h) = &mut k.hold {
                h.just_finished_shut_frames = 2;
            }
        }
    }

    /// Resting vertical scroll offset for a fold header held on viewport `i` when `RigidGlide`
    /// should target-lock onto that offset during the collapse: `st.laid().unwrap_or(st.max)` for
    /// `give_way` descent, or `(hdr_doc_y - h.inset)` clamped to `[0.0, end]` while a shutting
    /// fold's shrinking bottom edge clamps its held header
    /// (`hdr_doc_y - st.offset <= h.inset - keep_deadband_pt(env.scale)`).
    #[inline]
    #[doc(hidden)] pub fn viewport_fold_hold_target_y(&self, i: usize, st: &ScrollState) -> Option<f64> {
        if !self.scroll.requests.has_keeps() {
            return None;
        }
        let vp = self.tree.node(i).path.as_str();
        for k in self.scroll.requests.keeps() {
            if k.viewport != vp {
                continue;
            }
            let Some(h) = &k.hold else { continue };
            if h.just_finished_give || self.fold_header_giving(&h.path) {
                return Some(st.laid().unwrap_or(st.max));
            }
            if !(h.just_finished_shut_frames > 0
                || self.fold_header_shut(&h.path)
                || self.fold_hold_spine_moving(&h.path, vp))
            {
                continue;
            }
            let Some(hi) = self.live_index(&h.path) else { continue };
            let Some(fi) = self.fold_row_for_header(&h.path, hi, i) else { continue };
            let Some(g) = self.motion.grows.get(&self.tree.node(fi).id) else { continue };
            let hdr_doc_y = f64::from(self.node_target(hi)[1] - self.node_target(i)[1])
                + self.virtual_layout_origin_between(hi, i);
            let deadband = f64::from(sticky::keeps::keep_deadband_pt(self.env.scale));
            if hdr_doc_y - st.offset > f64::from(h.inset) - deadband {
                continue;
            }
            let fold_doc_y = f64::from(self.node_target(fi)[1] - self.node_target(i)[1])
                + self.virtual_layout_origin_between(fi, i);
            let hdr_h = f64::from(self.node_h(self.tree.node(hi)));
            if fold_doc_y + f64::from(g.h) <= st.offset + f64::from(h.inset) + hdr_h + 1e-3 {
                let end = st.laid().unwrap_or(st.max).max(0.0);
                return Some((hdr_doc_y - f64::from(h.inset)).clamp(0.0, end));
            }
        }
        None
    }

    /// Whether the shutting fold row for `header_path` or any ancestor up to (excluding)
    /// `viewport_path` still has an active `prop::FRAME` or `prop::OFFSET` track.
    #[inline]
    #[doc(hidden)] pub fn fold_hold_spine_moving(
        &self,
        header_path: &str,
        viewport_path: &str,
    ) -> bool {
        let Some(hi) = self.live_index(header_path) else { return false };
        let Some(vi) = self.live_index(viewport_path) else { return false };
        let Some(fi) = self.fold_row_for_header(header_path, hi, vi) else { return false };
        let store = self.scene.store();
        std::iter::successors(Some(fi), |&a| self.tree.node(a).parent())
            .take_while(|&a| a != vi)
            .any(|a| {
                let id = self.tree.node(a).id;
                store.is_moving(id, prop::FRAME) || store.is_moving(id, prop::OFFSET)
            })
    }

    fn fold_row_for_header(&self, header_path: &str, hi: usize, viewport: usize) -> Option<usize> {
        self.motion
            .fold_headers
            .iter()
            .find_map(|(id, path)| if path == header_path { self.tree.slot_of_id(*id) } else { None })
            .or_else(|| {
                std::iter::successors(self.tree.node(hi).parent(), |&a| self.tree.node(a).parent())
                    .take_while(|&a| a != viewport)
                    .find(|&a| self.tree.node(a).growth.is_none() && self.motion.grows.contains_key(&self.tree.node(a).id))
            })
    }

    /// Fold `row`, shutting under its held header with `GrowTrack::give`, shut `d` points
    /// further times its share: the hold on its header expects it that much lower. When `finished`
    /// is true (`GrowTrack::give` just cleared on its final step), marks `Hold::just_finished_give`
    /// for the single `follow_keeps` pass that consumes this final descent delta.
    #[doc(hidden)] pub fn lower_hold(&mut self, row: NodeId, d: f32, finished: bool) {
        let Some(header) = self.motion.fold_headers.get(&row) else { return };
        for k in self.scroll.requests.keeps_mut().filter(|k| k.hold.as_ref().is_some_and(|h| h.path == *header)) {
            k.was += d;
            if finished && let Some(h) = &mut k.hold {
                h.just_finished_give = true;
            }
        }
    }

    /// A header giving way lands as its viewport's end comes within pinning distance: the end
    /// brings it the last fraction of a point, rather than the two trading it back and forth.
    /// Short of that, a frame that shuts more than the end has left clamps the viewport at its
    /// end before the hold moves it back; the hold stays.
    #[doc(hidden)] pub fn end_takes_over(&mut self) {
        if self.motion.fold_headers.is_empty() || !self.scroll.requests.has_keeps() { return; }
        let giving: Vec<&String> = self.motion.fold_headers.iter()
            .filter(|(id, _)| self.motion.grows.get(id).is_some_and(|g| {
                g.give.is_some_and(|share| {
                    let rem = g.h - g.target;
                    if share >= 1.0 - 1e-4 { rem < 0.5 } else { rem * (1.0 - share) < 0.5 }
                })
            }))
            .map(|(_, p)| p).collect();
        if giving.is_empty() { return; }
        let pinned = |viewport: &str| self.tree.path_ids.get(viewport).and_then(|id| self.scroll.scrolls.get(id)).is_some_and(|st| st.pinned());
        self.scroll.requests.step(requests::EndTakesOver { giving: &giving, pinned });
    }

    /// Empty room below the presented content inside growth stack `c`'s scroll viewport before
    /// its folds grow (points), matching `scroll_overflow`: present direct in-flow children of `s`
    /// use `stack_h` for `c`, `stack_extent` for already-applied outer/sibling stacks, and
    /// `target[3]` otherwise, compared against `nodes[s].target[3]`.
    #[doc(hidden)] pub fn viewport_spare(&self, nodes: &[Node], geom: types::NodeGeom<'_>, c: usize, stack_h: f32) -> f32 {
        let Some(s) = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y()) else { return 0.0 };
        let content_bottom = (s + 1..nodes.len())
            .take_while(|&k| nodes[k].parent() >= Some(s))
            .filter(|&k| nodes[k].parent() == Some(s) && nodes[k].in_flow() && !self.is_exiting(nodes[k].id))
            .map(|k| {
                if k == c {
                    geom.target(nodes, c)[1] + stack_h
                } else if let Some(ext) = self.motion.stack_extent_node(&nodes[k]) {
                    geom.target(nodes, k)[1] + ext as f32
                } else {
                    geom.target(nodes, k)[3]
                }
            })
            .reduce(f32::max)
            .unwrap_or(geom.target(nodes, c)[1] + stack_h);
        (geom.target(nodes, s)[3] - geom.inset(&nodes[s])[3].max(0.0) - content_bottom).max(0.0)
    }

    /// Row `j` of the commit's `nodes`, a fold opening from rest or again while its contents
    /// draw lifted (`lifted`), in growth stack `c`: with its viewport pinned to its end, or its
    /// header giving way to it (`giving`), the holds on it, in it or above it let go, so it grows
    /// from its bottom with the end (or, short of it, the row below) held and its contents still,
    /// rather than pushing the end down and then snapping its header up as it lands. When opening
    /// from rest (`!giving && !lifted`), an explicit `Tx::keep_on_screen` holding the fold's header
    /// or any row at or above it unpins the viewport instead of letting go. `ride` is
    /// `(giving, lifted, spare)`, where `spare` is the empty room remaining below the viewport's
    /// presented content; returns how much of `spare` this fold consumes.
    #[doc(hidden)] pub fn ride_from_end(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, c: usize, j: usize, ride: (bool, bool, f32), old_finder: &mut paint_tracks::Finder) -> f32 {
        let (giving, lifted, spare) = ride;
        let Some(s) = std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
            .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y()) else { return 0.0 };
        let viewport = &nodes[s].path;
        let pinned = self.scroll.scrolls.get(&nodes[s].id).is_some_and(|st| st.pinned());
        if !pinned && !giving { return 0.0; }
        let mut end = j + 1;
        while end < nodes.len() && nodes[end].parent().is_some_and(|p| p >= j) { end += 1; }
        let held_above = !giving && !lifted && self.scroll.requests.keeps().any(|k| {
            k.viewport == *viewport
                && (find_node_at_path_indexed(&self.tree, nodes, &k.path).is_some_and(|i| i < end)
                    || k.virtual_row.as_ref().is_some_and(|(vp, key, _)| {
                        *vp == nodes[c].path
                            && self.commit.virtuals.get(vp.as_str()).is_some_and(|v| {
                                match (v.index_of(key), nodes[j].key.as_deref().and_then(|rk| v.index_of(rk))) {
                                    (Some(ki), Some(ji)) => ki <= ji,
                                    _ => false,
                                }
                            })
                    }))
        });
        if held_above {
            if let Some(st) = self.scroll.scrolls.get_mut(&nodes[s].id) {
                st.unpin();
            }
            return 0.0;
        }
        let tree = &self.tree;
        self.scroll.requests.step(requests::FoldOpens { viewport, end, index: |path: &str| find_node_at_path_indexed(tree, nodes, path) });
        let drawn_matches = self.paint.drawn.len() == self.tree.slot_cap();
        let mut cached_view: Option<Option<usize>> = None;
        if !pinned && drawn_matches
            && let Some(below) = nodes.get(end).filter(|n| n.path.starts_with(viewport.as_str()))
            && let Some(i) = find_old_node_in_tree(&self.tree, end, below.id, old_finder)
        {
            let view = find_old_node_in_tree(&self.tree, s, nodes[s].id, old_finder);
            cached_view = Some(view);
            if let Some(v) = view {
                let was = sticky::keeps::keep_y_at(&self.paint, self.env.scale, i, v);
                self.scroll.requests.step(requests::Event::Arrive(requests::Request::FoldAnchor(sticky::Keep {
                    path: below.path.clone(),
                    viewport: viewport.clone(),
                    was,
                    virtual_row: None,
                    hold: None,
                    fallbacks: Vec::new(),
                    explicit: false,
                })));
            }
        }
        // How far below the viewport's top the fold's top (or its leading sticky top header)
        // showed: its header rises that far.
        let raw_row_y = drawn_matches.then(|| {
            let row = find_old_node_in_tree(&self.tree, j, nodes[j].id, old_finder)?;
            let view = cached_view.unwrap_or_else(|| find_old_node_in_tree(&self.tree, s, nodes[s].id, old_finder))?;
            let scale = self.paint.drawn_scale_at(view);
            if scale <= 1e-4 { return None; }
            let dr = self.spatial_offset_xywh(row, self.paint.drawn[row]);
            let dv = self.spatial_offset_xywh(view, self.paint.drawn[view]);
            Some((dr[1] - dv[1]) / scale)
        }).flatten();
        let shown = raw_row_y.unwrap_or(0.0).max(0.0);
        let leading_hdr = fold_leading_top_header(nodes, geom, j, end);
        let hdr_shown = match (raw_row_y, leading_hdr) {
            (Some(ry), Some((h, inset))) => {
                (ry + (geom.target(nodes, h)[1] - geom.target(nodes, j)[1]).max(0.0) - inset).max(shown)
            }
            _ => shown,
        };
        let Some(g) = self.motion.grows.get_mut(&nodes[j].id) else { return 0.0 };
        // And what its contents hid below its bottom edge shows: for a fold opening from rest,
        // all it opens, so its spring carries it whole with its contents still in its layout.
        let below = (g.target - g.h - g.lift()).max(0.0);
        // Only an opening from rest is capped: one reopened mid-shut has contents still riding
        // its edge in view, and landing the rest at once would jump them.
        let already_lifted = g.lift() > 1.0 / 64.0;
        // A nested growth stack has its own presented extent and clip. Capping both it and
        // its containing row lifts the same content twice, then restores it on different
        // frames. Only a single growth owner can land an offscreen remainder atomically
        // with the viewport offset; nested folds must traverse their full spring instead.
        let nested = nodes[j + 1..end].iter().any(|n| n.growth.is_some())
            || std::iter::successors(nodes[c].parent(), |&p| nodes[p].parent())
                .take_while(|&p| p != s).any(|p| nodes[p].growth.is_some());
        let sweep = if already_lifted || nested { f32::INFINITY } else { let st = geom.target(nodes, s); hdr_shown.max(max_end_sweep(st[3] - st[1])) };
        let consumed = if already_lifted { 0.0 } else { (g.target - g.h).max(0.0).min(spare) };
        g.ride_up_within(hdr_shown + below, sweep, spare);
        let lifts = g.has_lift();
        self.motion.mark_growth_active();
        if lifts
            && !self.motion.fold_headers.contains_key(&nodes[j].id)
            && let Some((h, _)) = leading_hdr
        {
            self.motion.insert_fold_header(nodes[j].id, nodes[h].path.to_string());
        }
        consumed
    }

    /// Fold `row` in growth stack `ci` landed whole with `r` points of its contents still drawn
    /// lifted: they come back above it, out of sight, so its viewport's offset steps `r` on and
    /// the holds on the fold or above it expect it that much higher.
    #[doc(hidden)] pub fn restore_above(&mut self, ci: usize, row: NodeId, r: f32) {
        let Some(s) = self.viewport_of(ci) else { return };
        let (path, id) = (self.tree.node(s).path.clone(), self.tree.node(s).id);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
        if st.pinned() { return; }
        let delta = f64::from(r);
        st.offset += delta;
        st.note_anchor_shift(delta);
        st.max = st.max.max(st.offset);
        if let ScrollMode::Glide { to: GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to), .. } = &mut st.mode {
            *to = (*to + delta).max(0.0);
        }
        let Some(ri) = self.tree.slot_of_id(row) else { return };
        for k in self.scroll.requests.keeps_mut().filter(|k| k.viewport == path) {
            if self.tree.find_path(&k.path, |_| true).is_some_and(|i| is_preorder_le(&self.tree, i, ri)) { k.was -= r; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare_node(id: u64) -> Node {
        Node {
            id: NodeId(id),
            path: types::NodePath::from("n"),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: crate::el::Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::from_option(None),
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        }
    }

    #[test]
    fn find_old_node_checks_hint_and_reuses_finder_out_of_order() {
        let nodes: Vec<Node> = (10..22).map(bare_node).collect();
        let mut finder = paint_tracks::Finder::default();
        assert_eq!(find_old_node(&nodes, 7, NodeId(17), &mut finder), Some(7));
        assert_eq!(finder.map_builds(), 0);
        assert_eq!(find_old_node(&nodes, 0, NodeId(20), &mut finder), Some(10));
        assert_eq!(finder.map_builds(), 1);
        assert_eq!(find_old_node(&nodes, 11, NodeId(11), &mut finder), Some(1));
        assert_eq!(find_old_node(&nodes, 99, NodeId(999), &mut finder), None);
        assert_eq!(finder.map_builds(), 1);
    }

    #[test]
    fn find_built_id_checks_hint_then_first_wins() {
        let ids = [NodeId(1), NodeId(2), NodeId(3), NodeId(2)];
        assert_eq!(find_built_id(&ids, 2, NodeId(3)), Some(2));
        assert_eq!(find_built_id(&ids, 0, NodeId(2)), Some(1));
        assert_eq!(find_built_id(&ids, 99, NodeId(3)), Some(2));
        assert_eq!(find_built_id(&ids, 0, NodeId(99)), None);
    }
}
