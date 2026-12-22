//! Tab order: the sequence Tab and Shift+Tab walk, and where Tab lands entering a scrolled view.

use std::ops::ControlFlow;

use super::*;
use super::modal::{TabBaseStamp, is_present_from_root};

struct GroupPick {
    focused: Option<usize>,
    active: Option<usize>,
    remembered: Option<usize>,
    selected: Option<usize>,
    first: usize,
    full: bool,
}

fn focus_group_above(tree: &types::TreeState, parent: Option<usize>, web_focus: bool) -> Option<usize> {
    for i in ancestor_indices(tree, parent) {
        let pn = tree.node(i);
        if pn.focus.group { return Some(i); }
        if node_takes_focus(pn, web_focus) { return None; }
    }
    None
}

fn focus_group_above_static(
    tree: &types::TreeState,
    parent: Option<usize>,
    web_focus: bool,
    has_nv: &mut bool,
) -> Option<usize> {
    for i in ancestor_indices(tree, parent) {
        let pn = tree.node(i);
        if !pn.focus.disabled && !pn.focus.opt_out && pn.native_view.is_some() {
            *has_nv = true;
        }
        if pn.focus.group { return Some(i); }
        if node_static_takes_focus(pn, web_focus) { return None; }
    }
    None
}

fn dedup_native_views(tree: &types::TreeState, entries: &mut Vec<(usize, Option<usize>)>) {
    let mut last: rune_core::fx::FxHashMap<u64, usize> = rune_core::fx::FxHashMap::default();
    for (pos, &(i, _)) in entries.iter().enumerate() {
        if let Some(nv) = tree.node(i).native_view.as_ref() {
            last.insert(nv.id(), pos);
        }
    }
    let mut write = 0usize;
    for pos in 0..entries.len() {
        let entry = entries[pos];
        if let Some(nv) = tree.node(entry.0).native_view.as_ref()
            && last.get(&nv.id()).copied() != Some(pos)
        {
            continue;
        }
        entries[write] = entry;
        write += 1;
    }
    entries.truncate(write);
}

impl RuntimeCore {
    #[inline]
    fn ancestors_allow_focus(&self, ancestor: usize) -> bool {
        node_visible_tree(&self.tree, ancestor)
            && !self.tree.node(ancestor).focus.disabled
            && !ancestor_disabled_tree(&self.tree, ancestor)
            && !self.subtree_exiting(ancestor)
    }

    /// Visits every reachable, present direct item of roving `focus_group` `g` in exact
    /// `walk_present()` pre-order, pruning hidden/inert/disabled/nested-group subtrees and
    /// avoiding per-item ancestor walks.
    pub(crate) fn for_each_focus_group_item<B>(
        &self,
        g: usize,
        mut f: impl FnMut(usize) -> ControlFlow<B>,
    ) -> Option<B> {
        if !self.tree.is_alive(g)
            || !is_present_from_root(&self.tree, g)
            || !self.ancestors_allow_focus(g)
        {
            return None;
        }
        let geom = self.geom();
        let mut cursor = self.tree.walk_preorder_skip(g);
        let _ = cursor.next();
        while let Some(j) = cursor.next() {
            if !self.tree.is_present(j) {
                cursor.skip_subtree(j);
                continue;
            }
            let n = self.tree.node(j);
            if n.inert() || !(n.vis.opacity > 0.0) || n.focus.disabled || self.is_exiting(n.id) {
                cursor.skip_subtree(j);
                continue;
            }
            let takes = self.takes_focus(n);
            if !n.focus.group_opt_out
                && !n.focus.opt_out
                && (takes || n.input.as_ref().is_some_and(|s| s.access.is_some()))
                && self.modal_member(j)
                && node_sized_tree(&self.tree, geom, j)
                && let ControlFlow::Break(b) = f(j)
            {
                return Some(b);
            }
            if takes || n.focus.group {
                cursor.skip_subtree(j);
            }
        }
        None
    }

    /// Collects every reachable, present direct item of roving `focus_group` `g` in pre-order.
    pub(crate) fn focus_group_items(&self, g: usize) -> Vec<usize> {
        let mut items = Vec::new();
        let _: Option<std::convert::Infallible> = self.for_each_focus_group_item(g, |j| {
            items.push(j);
            ControlFlow::Continue(())
        });
        items
    }

    #[inline]
    pub(crate) fn tab_base_stamp(&self) -> TabBaseStamp {
        let (modal_present, modal_nodes_gen, modal_layers_len) = match self.kbd.modal_scope.as_ref() {
            Some(scope) => (true, scope.nodes_gen, scope.layers.len()),
            None => (false, 0, 0),
        };
        TabBaseStamp {
            commit_gen: self.commit.commit_gen(),
            nodes_gen: self.tree.nodes_gen(),
            present_len: self.tree.present_count(),
            live_len: self.tree.live_len(),
            storage_ptr: self.tree.storage_ptr(),
            modal_scope_gen: self.kbd.focus_index.modal_scope_gen,
            modal_present,
            modal_nodes_gen,
            modal_layers_len,
            live_layout_gen: self.frame.live_layout_gen,
            local_overrides_len: self.tree.local_overrides.len(),
            web_focus: self.commit.defaults.web_focus,
            exiting_len: self.scene.exiting().len(),
        }
    }

    fn collect_subtree_tab_candidates(
        &self,
        root: usize,
        include_root: bool,
        init_group: Option<usize>,
        include_unoccupied_native: bool,
        out: &mut Vec<(usize, Option<usize>)>,
    ) -> bool {
        let geom = self.geom();
        let web = self.commit.defaults.web_focus;
        let mut has_native_view = false;
        let mut group_stack: Vec<(usize, Option<usize>)> = Vec::new();
        let mut cursor = self.tree.walk_preorder_skip(root);
        while let Some(i) = cursor.next() {
            if !self.tree.is_present(i) {
                cursor.skip_subtree(i);
                continue;
            }
            let n = self.tree.node(i);
            if n.inert() || !(n.vis.opacity > 0.0) || n.focus.disabled || self.is_exiting(n.id) {
                cursor.skip_subtree(i);
                continue;
            }
            let has_nv_slot = n.native_view.is_some() && !n.focus.opt_out;
            if include_unoccupied_native && has_nv_slot {
                has_native_view = true;
            }
            let cur_group = if i == root {
                init_group
            } else {
                let p = n.parent();
                while group_stack.last().is_some_and(|&(anc, _)| Some(anc) != p) {
                    group_stack.pop();
                }
                group_stack.last().and_then(|&(_, g)| g)
            };
            let takes = if include_unoccupied_native {
                node_static_takes_focus(n, web)
            } else {
                self.takes_focus(n)
            };
            if (include_root || i != root)
                && n.focus.order >= 0
                && !n.focus.opt_out
                && (takes
                    || (include_unoccupied_native && has_nv_slot)
                    || n.input.as_ref().is_some_and(|s| s.access.is_some()))
                && self.modal_member(i)
                && node_sized_tree(&self.tree, geom, i)
            {
                if n.native_view.is_some() {
                    has_native_view = true;
                }
                out.push((i, (!n.focus.group_opt_out).then_some(cur_group).flatten()));
            }
            if self.tree.first_child(i).is_some() {
                let child_group = if n.focus.group {
                    Some(i)
                } else if takes {
                    None
                } else {
                    cur_group
                };
                group_stack.push((i, child_group));
            }
        }
        has_native_view
    }

    fn record_group_member(
        &self,
        g: usize,
        i: usize,
        group_slots: &mut Option<rune_core::fx::FxHashMap<usize, usize>>,
        groups: &mut Vec<(usize, GroupPick)>,
        mark_full: bool,
    ) {
        let node = self.tree.node(i);
        let group = self.tree.node(g);
        let is_focused = self.kbd.focus.is(&node.path);
        let gextra = group.focus_extra();
        let is_active = gextra
            .and_then(|f| f.group_active.as_deref())
            .is_some_and(|want| node.key.as_deref() == Some(want) || node.path == want);
        let is_remembered = gextra.is_some_and(|f| f.group_memory)
            && self
                .kbd
                .group_memory
                .get(group.path.as_str())
                .is_some_and(|want| want.as_str() == node.path.as_str());
        let is_selected = node.focus.selected;
        let map = group_slots.get_or_insert_with(rune_core::fx::FxHashMap::default);
        if let Some(&slot) = map.get(&g) {
            let pick = &mut groups[slot].1;
            if pick.focused.is_none() && is_focused { pick.focused = Some(i); }
            if pick.active.is_none() && is_active { pick.active = Some(i); }
            if pick.remembered.is_none() && is_remembered { pick.remembered = Some(i); }
            if pick.selected.is_none() && is_selected { pick.selected = Some(i); }
        } else {
            let slot = groups.len();
            map.insert(g, slot);
            groups.push((
                g,
                GroupPick {
                    focused: is_focused.then_some(i),
                    active: is_active.then_some(i),
                    remembered: is_remembered.then_some(i),
                    selected: is_selected.then_some(i),
                    first: i,
                    full: mark_full,
                },
            ));
        }
    }

    /// When focus sits on a `tab_index(-1)` member of a roving `focus_group`, returns
    /// `(group, focused)` so it can substitute as the group's single Tab stop when the group
    /// still has at least one non-negative Tab stop.
    #[inline]
    fn focused_neg_group_member(&self) -> Option<(usize, usize)> {
        self.focused_index()
            .filter(|&f| self.tree.node(f).focus.order < 0 && self.can_focus(f))
            .and_then(|f| self.focus_group(f).map(|g| (g, f)))
    }

    fn finalize_tab_order(
        &self,
        entries: &[(usize, Option<usize>)],
        focused_neg_member: Option<(usize, usize)>,
        in_scope: impl Fn(usize) -> bool,
        group_contained: impl Fn(usize) -> bool,
        abort_on_partial_nv: bool,
    ) -> Option<Vec<usize>> {
        let mut order: Vec<(usize, i32)> = Vec::with_capacity(entries.len());
        let mut group_slots: Option<rune_core::fx::FxHashMap<usize, usize>> = None;
        let mut groups: Vec<(usize, GroupPick)> = Vec::new();
        for &(i, group) in entries {
            match group {
                None => order.push((i, super::super::tab_order_rank(&self.tree, i))),
                Some(g) => {
                    if let Some(&slot) = group_slots.as_ref().and_then(|m| m.get(&g))
                        && groups[slot].1.full
                    {
                        continue;
                    }
                    if !group_contained(g) {
                        if self
                            .for_each_focus_group_item(g, |j| {
                                let n = self.tree.node(j);
                                if n.focus.order >= 0 {
                                    if abort_on_partial_nv && n.native_view.is_some() {
                                        return ControlFlow::Break(());
                                    }
                                    self.record_group_member(g, j, &mut group_slots, &mut groups, true);
                                }
                                ControlFlow::Continue(())
                            })
                            .is_some()
                        {
                            return None;
                        }
                        continue;
                    }
                    self.record_group_member(g, i, &mut group_slots, &mut groups, false);
                }
            }
        }
        if let Some((fg, fi)) = focused_neg_member
            && in_scope(fi)
            && !group_contained(fg)
            && group_slots.as_ref().is_none_or(|m| !m.contains_key(&fg))
            && self
                .for_each_focus_group_item(fg, |j| {
                    let n = self.tree.node(j);
                    if n.focus.order >= 0 {
                        if abort_on_partial_nv && n.native_view.is_some() {
                            return ControlFlow::Break(());
                        }
                        self.record_group_member(fg, j, &mut group_slots, &mut groups, true);
                    }
                    ControlFlow::Continue(())
                })
                .is_some()
        {
            return None;
        }
        for (g, pick) in groups {
            let i = pick.focused.or(pick.active).or(pick.remembered).or(pick.selected).unwrap_or(pick.first);
            let entry = if let Some((fg, fi)) = focused_neg_member
                && fg == g
            {
                let key = if self.tree.node(i).focus.order > 0 {
                    self.tree.node(i).focus.order
                } else {
                    super::super::tab_order_rank(&self.tree, fi)
                };
                (fi, key)
            } else {
                (i, super::super::tab_order_rank(&self.tree, i))
            };
            if in_scope(entry.0) {
                order.push(entry);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| {
            a.1.cmp(&b.1).then_with(|| super::super::cmp_preorder(&self.tree, a.0, b.0))
                == std::cmp::Ordering::Less
        });
        Some(order.into_iter().map(|(i, _)| i).collect())
    }

    /// Tab stops restricted to active modal `modal`'s `own` surface, matching
    /// `tab_order().into_iter().filter(|&i| self.modal_own_member(modal, i))` in `O(|modal|)`.
    pub(crate) fn tab_order_in_modal(&self, modal: usize) -> Vec<usize> {
        let mut entries = Vec::new();
        let mut has_native_view = false;
        let web = self.commit.defaults.web_focus;
        let _: Option<std::convert::Infallible> = self.for_each_modal_own_present(modal, |i| {
            let n = self.tree.node(i);
            if n.focus.order >= 0 && self.can_focus(i) {
                if n.native_view.is_some() {
                    has_native_view = true;
                }
                entries.push((i, node_focus_group_tree(&self.tree, i, web)));
            }
            ControlFlow::Continue(())
        });
        let in_scope = |i: usize| self.modal_own_member(modal, i);
        if !has_native_view {
            let no_exempt = !self.has_modal_exempt();
            let focused_neg = self.focused_neg_group_member();
            if let Some(order) = self.finalize_tab_order(
                &entries,
                focused_neg,
                in_scope,
                |g| no_exempt && self.modal_own_member(modal, g),
                true,
            ) {
                return order;
            }
        }
        let mut order = self.tab_order();
        order.retain(|&i| in_scope(i));
        order
    }

    /// Tab stops restricted to `scope`'s physical subtree, matching `tab_order()` filtered by
    /// `(include_root || i != scope) && contains_descendant(scope, i)` in `O(|scope|)`.
    pub(crate) fn tab_order_in_subtree(&self, scope: usize, include_root: bool) -> Vec<usize> {
        if !self.tree.is_alive(scope) || !is_present_from_root(&self.tree, scope) {
            return Vec::new();
        }
        let parent = self.tree.parent_of(scope);
        if parent.is_some_and(|p| !self.ancestors_allow_focus(p)) {
            return Vec::new();
        }
        let init_group = focus_group_above(&self.tree, parent, self.commit.defaults.web_focus);
        let mut entries = Vec::new();
        let has_native_view = self.collect_subtree_tab_candidates(scope, include_root, init_group, false, &mut entries);
        let in_scope = |i: usize| (include_root || i != scope) && self.tree.contains_descendant(scope, i);
        if !has_native_view {
            let focused_neg = self.focused_neg_group_member();
            if let Some(order) = self.finalize_tab_order(
                &entries,
                focused_neg,
                in_scope,
                |g| g == scope || self.tree.contains_descendant(scope, g),
                true,
            ) {
                return order;
            }
        }
        let mut order = self.tab_order();
        order.retain(|&i| in_scope(i));
        order
    }

    #[doc(hidden)] pub fn tab_order(&self) -> Vec<usize> {
        if self.tree.present_count() == 0 {
            return Vec::new();
        }
        // Evaluate before borrowing `tab_base` so `takes_tab_focus()` cannot re-enter
        // while a `RefCell` guard is held.
        let focused_neg = self.focused_neg_group_member();
        let stamp = self.tab_base_stamp();
        let cached_hit = {
            let cache = self.kbd.focus_index.tab_base.borrow();
            (cache.stamp == Some(stamp)).then_some(cache.has_native_views)
        };
        let has_native_views = match cached_hit {
            Some(has_nv) => has_nv,
            None => {
                #[cfg(any(test, feature = "test-helpers"))]
                super::note_tab_base_build();
                let mut entries = Vec::new();
                let mut has_nv = false;
                if let Some(root) = self.tree.root_slot() {
                    let p0 = self.tree.parent_of(root);
                    if p0.is_none_or(|p| self.ancestors_allow_focus(p)) {
                        let init_group = focus_group_above_static(
                            &self.tree,
                            p0,
                            self.commit.defaults.web_focus,
                            &mut has_nv,
                        );
                        has_nv |= self.collect_subtree_tab_candidates(root, true, init_group, true, &mut entries);
                    }
                }
                let mut cache = self.kbd.focus_index.tab_base.borrow_mut();
                cache.stamp = Some(stamp);
                cache.has_native_views = has_nv;
                cache.entries = entries;
                has_nv
            }
        };
        if has_native_views {
            let raw = self.kbd.focus_index.tab_base.borrow().entries.clone();
            let web = self.commit.defaults.web_focus;
            let mut live: Vec<(usize, Option<usize>)> = raw
                .into_iter()
                .filter(|&(i, _)| {
                    let n = self.tree.node(i);
                    n.native_view.is_none() || self.locally_focusable(n)
                })
                .collect();
            dedup_native_views(&self.tree, &mut live);
            for (i, group) in &mut live {
                *group = node_focus_group_tree(&self.tree, *i, web);
            }
            return self
                .finalize_tab_order(&live, focused_neg, |_| true, |_| true, false)
                .unwrap_or_default();
        }
        let cache = self.kbd.focus_index.tab_base.borrow();
        self.finalize_tab_order(&cache.entries, focused_neg, |_| true, |_| true, false)
            .unwrap_or_default()
    }

    /// Tab into a scrolled view from outside it starts where the reader is: at its first stop
    /// not above the view (Shift+Tab: its last not below it). When a stop represents a roving
    /// [`El::focus_group`](crate::El::focus_group), the chosen member stays if it still intersects
    /// the view; when scrolled off-screen (above or below), the group's first focusable member in
    /// view (Shift+Tab: its last) is picked instead, including `tab_index(-1)` group members. With
    /// no stop in or past the view, `target` (the view's first or last) stays. From inside the
    /// view, or from where a press in it left Tab's start, Tab goes on as before. Only the run of
    /// the view's stops Tab reaches next (`order[next..]`, Shift+Tab `order[..=next]`) counts, so
    /// a stop of the view placed elsewhere in the order (an explicit `tab_index`) is never jumped
    /// back to, and a stop counts as in view only inside every scrolled view around it.
    #[doc(hidden)] pub fn tab_into_view(
        &self,
        order: &[usize],
        next: usize,
        from: Option<usize>,
        back: bool,
        ctx: &crate::runtime::selectable::caret_browse::TabFilterCtx,
    ) -> usize {
        let target = order[next];
        // The outermost scrolled view around the target that focus comes into.
        let mut view = None;
        let mut up = self.tree.parent_of(target);
        while let Some(v) = up {
            if self.tree.node(v).scroll.is_some() && from.is_none_or(|f| !path_inside(&self.tree, f, v)) {
                view = Some(v);
            }
            up = self.tree.parent_of(v);
        }
        let Some(v) = view else { return target };
        let rect = |i: usize| {
            if self.tree.built && self.paint.drawn.len() == self.tree.slot_cap() {
                return Some(self.paint.drawn[i])
                    .filter(|r| r[2] > 0.0 || r[3] > 0.0)
                    .map(|r| self.offset_xywh_for_presented(i, r));
            }
            let t = self.target_box_in_window(i);
            let (w, h) = (t[2] - t[0], t[3] - t[1]);
            if !(w > 0.0 || h > 0.0) {
                return None;
            }
            let [sx, sy] = crate::runtime::motion::tracks::scrolling::scrolled_delta_f64_tree(&self.tree, &self.scroll.scrolls, &self.commit.virtuals, i);
            Some([(f64::from(t[0]) + sx) as f32, (f64::from(t[1]) + sy) as f32, w, h])
        };
        // Not above (Shift+Tab: not below) each scrolled view from `j` out to `v`.
        let in_view = |j: usize| {
            let Some(r) = rect(j) else { return false };
            let mut up = self.tree.parent_of(j);
            while let Some(s) = up {
                if self.tree.node(s).scroll.is_some() {
                    let Some([_, top, _, h]) = rect(s) else {
                        return false;
                    };
                    if if back {
                        r[1] >= top + h - 1.0
                    } else {
                        r[1] + r[3] <= top + 1.0
                    } {
                        return false;
                    }
                }
                if s == v {
                    break;
                }
                up = self.tree.parent_of(s);
            }
            true
        };
        // Intersects (neither above nor below) each scrolled view from `j` out to `v`.
        let overlaps_view = |j: usize| {
            let Some(r) = rect(j) else { return false };
            let mut up = self.tree.parent_of(j);
            while let Some(s) = up {
                if self.tree.node(s).scroll.is_some() {
                    let Some([_, top, _, h]) = rect(s) else {
                        return false;
                    };
                    if r[1] + r[3] <= top + 1.0 || r[1] >= top + h - 1.0 {
                        return false;
                    }
                }
                if s == v {
                    break;
                }
                up = self.tree.parent_of(s);
            }
            true
        };
        let trap_modal = ctx.trap_modal_path.as_deref().and_then(|p| self.trap_modal_node(p));
        let layer_scope = ctx.layer_scope_path.as_deref().and_then(|p| self.live(p));
        let clamp_scope = ctx.clamp_scope_path.as_deref().map(|p| self.clamp_scope_node(p));
        let group_member_in_view = |g: usize| {
            let g_present = self.tree.is_present(g);
            let ok = |m: usize| {
                m != g
                    && !(g_present && self.tree.is_exiting(m))
                    && self.locally_focusable(self.tree.node(m))
                    && path_inside(&self.tree, m, v)
                    && overlaps_view(m)
                    && self.focus_group(m) == Some(g)
                    && self.can_focus(m)
                    && trap_modal.is_none_or(|modal| self.modal_own_member(modal, m))
                    && layer_scope.is_none_or(|layer| path_inside(&self.tree, m, layer))
                    && clamp_scope.is_none_or(|opt| {
                        opt.is_some_and(|scope| m != scope && self.tree.contains_descendant(scope, m))
                    })
                    && self.tab_mode_admits(m, ctx.option_tab)
            };
            if back {
                crate::runtime::input::for_each_rev_preorder(&self.tree, g, |m| {
                    if ok(m) {
                        std::ops::ControlFlow::Break(m)
                    } else {
                        std::ops::ControlFlow::Continue(())
                    }
                })
            } else {
                self.tree.walk_preorder(g).skip(1).find(|&m| ok(m))
            }
        };
        let resolve = |j: usize| {
            if let Some(g) = self.focus_group(j) {
                if overlaps_view(j) {
                    return Some(j);
                }
                if let Some(member) = group_member_in_view(g) {
                    return Some(member);
                }
            }
            in_view(j).then_some(j)
        };
        let inside = |j: &usize| path_inside(&self.tree, *j, v);
        let pick = if back {
            order[..=next]
                .iter()
                .rev()
                .copied()
                .take_while(inside)
                .find_map(resolve)
        } else {
            order[next..]
                .iter()
                .copied()
                .take_while(inside)
                .find_map(resolve)
        };
        pick.unwrap_or(target)
    }
}
