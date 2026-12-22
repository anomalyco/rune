//! Tab order: the sequence Tab and Shift+Tab walk, and where Tab lands entering a scrolled view.

use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn tab_order(&self) -> Vec<usize> {
        let mut all: Vec<_> = self.tree
            .walk_present()
            .filter(|&i| self.tree.node(i).focus.order >= 0 && self.can_focus(i))
            .collect();
        if all
            .iter()
            .any(|&i| self.tree.node(i).native_view.is_some())
        {
            let mut write = 0;
            for pos in 0..all.len() {
                let i = all[pos];
                if let Some(nv) = self.tree.node(i).native_view.as_ref() {
                    let id = nv.id();
                    if all[pos + 1..].iter().any(|&j| {
                        self.tree.node(j)
                            .native_view
                            .as_ref()
                            .is_some_and(|o| o.id() == id)
                    }) {
                        continue;
                    }
                }
                all[write] = i;
                write += 1;
            }
            all.truncate(write);
        }
        // When focus sits on a `tab_index(-1)` member of a roving `focus_group` that still has at
        // least one non-negative Tab stop (for example after arrow-key roving or
        // `Cx::tab_into_view`), substitute that focused member as the group's single Tab stop so
        // Tab and Shift+Tab leave the group instead of jumping back to its fallback stop.
        let focused_neg_member = self
            .focused_index()
            .filter(|&f| self.tree.node(f).focus.order < 0 && self.can_focus(f))
            .and_then(|f| self.focus_group(f).map(|g| (g, f)));
        struct GroupPick {
            focused: Option<usize>,
            active: Option<usize>,
            remembered: Option<usize>,
            selected: Option<usize>,
            first: usize,
        }
        let mut order: Vec<(usize, (i32, usize))> = Vec::with_capacity(all.len());
        let mut group_slots: Option<rune_core::fx::FxHashMap<usize, usize>> = None;
        let mut groups: Vec<(usize, GroupPick)> = Vec::new();
        for &i in &all {
            match self.focus_group(i) {
                None => order.push((i, tab_sort_key(&self.tree.nodes, i))),
                Some(g) => {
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
                            },
                        ));
                    }
                }
            }
        }
        for (g, pick) in groups {
            let i = pick.focused.or(pick.active).or(pick.remembered).or(pick.selected).unwrap_or(pick.first);
            let entry = if let Some((fg, fi)) = focused_neg_member
                && fg == g
            {
                let key = if self.tree.node(i).focus.order > 0 {
                    (self.tree.node(i).focus.order, fi)
                } else {
                    tab_sort_key(&self.tree.nodes, fi)
                };
                (fi, key)
            } else {
                (i, tab_sort_key(&self.tree.nodes, i))
            };
            order.push(entry);
        }
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a.1 < b.1);
        order.into_iter().map(|(i, _)| i).collect()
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
            if self.tree.node(v).scroll.is_some() && from.is_none_or(|f| !path_inside(&self.tree.nodes, f, v)) {
                view = Some(v);
            }
            up = self.tree.parent_of(v);
        }
        let Some(v) = view else { return target };
        let rect = |i: usize| {
            if self.tree.built && self.paint.drawn.len() == self.tree.live_len() {
                return Some(self.paint.drawn[i])
                    .filter(|r| r[2] > 0.0 || r[3] > 0.0)
                    .map(|r| self.offset_xywh_for_presented(i, r));
            }
            let t = self.target_box_in_window(i);
            let (w, h) = (t[2] - t[0], t[3] - t[1]);
            if !(w > 0.0 || h > 0.0) {
                return None;
            }
            let [sx, sy] = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, i);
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
        let trap_modal = ctx.trap_modal_path.as_deref().and_then(|p| self.live(p));
        let layer_scope = ctx.layer_scope_path.as_deref().and_then(|p| self.live(p));
        let clamp_scope = ctx.clamp_scope_path.as_deref().map(|p| self.clamp_scope_node(p));
        let group_member_in_view = |g: usize| {
            let g_present = self.tree.is_present(g);
            let ok = |m: usize| {
                m != g
                    && !(g_present && self.tree.is_exiting(m))
                    && self.locally_focusable(self.tree.node(m))
                    && path_inside(&self.tree.nodes, m, v)
                    && overlaps_view(m)
                    && self.focus_group(m) == Some(g)
                    && self.can_focus(m)
                    && trap_modal.is_none_or(|modal| self.modal_own_member(modal, m))
                    && layer_scope.is_none_or(|layer| path_inside(&self.tree.nodes, m, layer))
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
        let inside = |j: &usize| path_inside(&self.tree.nodes, *j, v);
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
