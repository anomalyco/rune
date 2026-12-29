use super::*;
pub use rune_el::runtime::pick::{Pick, Picked};

impl RuntimeCore {
    /// The topmost element drawn at window point (`x`, `y`) in points, as of the last frame: the
    /// point is tested against each element's drawn box the way a press is, through `El::rotate`,
    /// `El::scale`, `El::origin`, offsets and scrolling, and inside its ancestors' clips
    /// (including a turned ancestor's clip), in paint order (so `El::raise`, sticky and flying
    /// elements count). Unlike a press, it also finds elements with no handlers, and it ignores
    /// `El::inert` and modals, so a press can land on a different element than this returns.
    /// Elements that are exiting or fully transparent are skipped (see
    /// [`Runtime::element_at_with`] to include transparent ones or filter to interactive/drop
    /// targets). `El::hit`, which marks native overlay input, makes no difference for the
    /// default filter, and overlay panels outside the window are not considered. An element is
    /// not cut by its own clip, only by its ancestors'. This is box geometry, not pixel/alpha
    /// picking: a box with no fill remains pickable (as an invisible input area does), and
    /// rounded corners and soft clip fades do not trim its hit box. Running handlers can use
    /// [`Tx::element_at`] without holding a `Runtime`.
    pub fn element_at(&self, x: f32, y: f32) -> Option<Picked> {
        self.element_at_with(x, y, Pick::default())
    }

    /// [`Runtime::element_at`] with options: [`Pick::transparent`] also finds fully transparent
    /// elements (exiting ones stay skipped); [`Pick::interactive`] matches only live pointer hit
    /// targets; [`Pick::drop_targets`] matches only live drop targets.
    pub fn element_at_with(&self, x: f32, y: f32, pick: Pick) -> Option<Picked> {
        self.element_at_within(None, x, y, pick)
    }

    /// [`Runtime::element_at`] restricted to an element and its descendants, ignoring other
    /// subtrees. `within` accepts a key or key path as [`Cx::layout`] does.
    pub fn element_at_in(&self, within: &str, x: f32, y: f32) -> Option<Picked> {
        self.element_at_in_with(within, x, y, Pick::default())
    }

    /// [`Runtime::element_at_in`] with options, as [`Runtime::element_at_with`].
    pub fn element_at_in_with(&self, within: &str, x: f32, y: f32, pick: Pick) -> Option<Picked> {
        self.element_at_within(Some(within), x, y, pick)
    }

    #[cold] #[inline(never)] fn resolve_within(&self, key: &str) -> Option<usize> { self.tree.selects_index(key) }
    #[cold] #[inline(never)] fn within_contains(&self, scope: usize, i: usize) -> bool { self.tree.contains_descendant(scope, i) }

    #[cold] #[inline(never)] fn resolve_pick_hit(&self, id: NodeId, scope: Option<usize>) -> Option<usize> {
        let i = self.tree.slot_of_id(id)?;
        (self.paint.drawn.get(i).is_some() && !self.subtree_exiting(i) && self.allowed(i) && scope.is_none_or(|s| self.within_contains(s, i))).then_some(i)
    }

    #[inline(never)] fn element_at_packed_interactive(&self, x: f32, y: f32, scope: Option<usize>) -> Option<Picked> {
        self.find_packed_interactive_hit_at(x, y, scope).map(|p| self.picked_fast(p, x, y))
    }

    #[cold] #[inline(never)] fn element_at_hit_slow(&self, x: f32, y: f32, pick: Pick, scope: Option<usize>) -> Option<usize> {
        match (pick.interactive, pick.drop_targets) {
            (true, false) => self.find_hit_at(x, y, |id, r| self.hit_contains(id, r, x, y).then(|| self.resolve_pick_hit(id, scope)).flatten()),
            (false, true) => self.find_drop_hit_at(x, y, |id, r, _| self.hit_contains(id, r, x, y).then(|| self.resolve_pick_hit(id, scope)).flatten()),
            (true, true) => self.top_drop_or_hit_at(x, y, |id| self.resolve_pick_hit(id, scope)),
            (false, false) => None,
        }
    }

    #[cold] #[inline(never)] fn element_at_scan_slow(&self, x: f32, y: f32, pick: Pick, scope: Option<usize>) -> Option<usize> {
        let order = self.paint.layer_paint_order();
        let ok = |i: usize| scope.is_none_or(|s| self.within_contains(s, i)) && self.pickable(i, x, y, pick);
        if order.is_empty() { crate::runtime::input::find_rev_present_safe(&self.tree, ok) }
        else { order.iter().rev().map(|&k| k as usize).find(|&i| ok(i)) }
    }

    #[doc(hidden)] pub fn element_at_within(&self, within: Option<&str>, x: f32, y: f32, pick: Pick) -> Option<Picked> {
        let scope = match within { Some(key) => Some(self.resolve_within(key)?), None => None };
        if pick.interactive && !pick.drop_targets {
            return self.element_at_packed_interactive(x, y, scope);
        }
        let hit = if pick.interactive || pick.drop_targets {
            self.element_at_hit_slow(x, y, pick, scope)
        } else if let Some(hit) = self.pick_top_in_grid(x, y, pick.transparent, scope) {
            return hit.map(|p| self.picked_fast(p, x, y));
        } else {
            self.element_at_scan_slow(x, y, pick, scope)
        };
        hit.map(|i| self.picked(i, x, y))
    }

    /// Every element drawn at window point (`x`, `y`) in points, topmost first, with the same
    /// geometry, clipping and visibility rules as [`Runtime::element_at`]. Running handlers can
    /// use [`Tx::elements_at`] or [`Tx::elements_at_any`] without holding a `Runtime`.
    pub fn elements_at(&self, x: f32, y: f32) -> Vec<Picked> {
        self.elements_at_with(x, y, Pick::default())
    }

    /// [`Runtime::elements_at`] with options, as [`Runtime::element_at_with`].
    pub fn elements_at_with(&self, x: f32, y: f32, pick: Pick) -> Vec<Picked> {
        self.elements_at_within(None, x, y, pick)
    }

    /// [`Runtime::elements_at`] restricted to an element and its descendants, topmost first.
    /// `within` accepts a key or key path as [`Cx::layout`] does; a missing scope returns an
    /// empty `Vec`.
    pub fn elements_at_in(&self, within: &str, x: f32, y: f32) -> Vec<Picked> {
        self.elements_at_in_with(within, x, y, Pick::default())
    }

    /// [`Runtime::elements_at_in`] with options, as [`Runtime::element_at_with`].
    pub fn elements_at_in_with(&self, within: &str, x: f32, y: f32, pick: Pick) -> Vec<Picked> {
        self.elements_at_within(Some(within), x, y, pick)
    }

    #[doc(hidden)] pub fn elements_at_within(&self, within: Option<&str>, x: f32, y: f32, pick: Pick) -> Vec<Picked> {
        let scope = match within { Some(key) => match self.resolve_within(key) { Some(i) => Some(i), None => return Vec::new() }, None => None };
        let mut indices = Vec::new();
        if pick.interactive || pick.drop_targets {
            self.collect_hits_at(x, y, pick.interactive, pick.drop_targets, |id| self.resolve_pick_hit(id, scope), &mut indices);
        } else if !self.collect_pick_in_grid(x, y, pick.transparent, scope, &mut indices) {
            let order = self.paint.layer_paint_order();
            let mut push = |i: usize| {
                if scope.is_none_or(|s| self.within_contains(s, i)) && self.pickable(i, x, y, pick) { indices.push(i); }
            };
            if order.is_empty() {
                let _ = crate::runtime::input::for_each_rev_present_safe(&self.tree, |i| { push(i); std::ops::ControlFlow::<()>::Continue(()) });
            } else {
                for &k in order.iter().rev() { push(k as usize); }
            }
        }
        indices.into_iter().map(|i| self.picked(i, x, y)).collect()
    }

    /// Whether window point (`x`, `y`), in points, is inside the drawn, clipped and turned box
    /// of the element keyed `key`, whatever is drawn above it and whether or not it has handlers.
    /// False when there is no such element, it is exiting or fully transparent. Same geometry
    /// as [`Runtime::element_at`].
    pub fn contains(&self, key: &str, x: f32, y: f32) -> bool {
        self.contains_with(key, x, y, Pick::default())
    }

    /// [`Runtime::contains`] with options, as [`Runtime::element_at_with`].
    pub fn contains_with(&self, key: &str, x: f32, y: f32, pick: Pick) -> bool {
        self.tree.selects_index(key).is_some_and(|i| self.pickable(i, x, y, pick))
    }

    fn pickable(&self, i: usize, x: f32, y: f32, pick: Pick) -> bool {
        if pick.interactive || pick.drop_targets {
            if self.paint.drawn.get(i).is_none() || self.subtree_exiting(i) || !self.allowed(i) {
                return false;
            }
            let id = self.tree.node(i).id;
            let in_hits = pick.interactive && self.node_in_hits_at(id, x, y);
            let in_drops = pick.drop_targets && self.node_in_drop_hits_at(id, x, y);
            return in_hits || in_drops;
        }
        self.paint.drawn.get(i).is_some()
            && self.paint.inh_scratch.get(i).is_some_and(|h| pick.transparent || h.opacity > 0.0)
            && !self.subtree_exiting(i)
            && self.node_contains(i, x, y)
    }

    #[inline]
    fn picked_fast(&self, p: super::input::hit::PackedPick, x: f32, y: f32) -> Picked {
        let n = self.tree.node(p.node_idx);
        if p.unit_axis_aligned && !n.virtual_list() {
            let rect = self.spatial_offset_xywh(p.node_idx, p.drawn_rect.unwrap_or_else(|| self.paint.drawn[p.node_idx]));
            let data = if p.no_el_data {
                Vec::new()
            } else {
                self.data_path(p.node_idx)
            };
            return Picked {
                path: n.path.clone(),
                key: n.key.clone(),
                rect,
                local: [x - rect[0], y - rect[1]],
                data,
            };
        }
        self.picked(p.node_idx, x, y)
    }

    #[inline(never)] fn picked(&self, i: usize, x: f32, y: f32) -> Picked {
        let rect = self.paint.drawn.get(i).copied().map_or_else(
            || {
                self.target_rect_in_window(i)
            },
            |d| self.offset_xywh_for_presented(i, d),
        );
        let data = if (self.tree.is_present(i) && self.knows_no_el_data())
            || self.hit.pick_grid_knows_no_data(self.tree.nodes_gen())
        {
            Vec::new()
        } else {
            self.data_path(i)
        };
        Picked {
            path: self.tree.node(i).path.clone(),
            key: self.tree.node(i).key.clone(),
            rect,
            local: self.to_local(i, x, y),
            data,
        }
    }

    /// `El::data` values from node `i` up to the root, nearest first.
    #[cold] #[inline(never)] fn data_path(&self, i: usize) -> Vec<crate::el::data::ElData> {
        let mut data = Vec::new();
        let mut at = Some(i);
        while let Some(j) = at {
            let n = self.tree.node(j);
            if let Some(c) = n.cold.get() && !c.data.is_empty() {
                data.extend_from_slice(&c.data);
            }
            at = n.parent();
        }
        data
    }
}

impl RuntimeCore {
    /// Snapshot of what the pointer hovers for [`Tx::hovered`] and [`Tx::is_hovered`], cached
    /// until pointer, capture, modal, layout or commit state changes.
    #[doc(hidden)] pub fn hover_snapshot(&self) -> Option<Rc<crate::el::HoverSnapshot>> {
        if !self.pointer.hovers() { return None; }
        let (x, y) = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y))?;
        let held = self.pointer.hover_held() && !self.pointer.captured();
        let pos = Some((x.to_bits(), y.to_bits()));
        let commits = self.commit.commits;
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let hit_geom_gen = self.tree.hit_geom_gen;
        let built = self.tree.built;
        let pressing = self.pointer.pressing();
        let press_inside = self.pointer.press_inside();
        let secondary_held = self.pointer.secondary_held();
        let captured = self.pointer.captured_path();
        let modal = self.active_modal();
        {
            let cache = self.pointer.hover_cache.borrow();
            if let Some(b) = cache.basis.as_ref()
                && b.commits == commits
                && b.commit_gen == commit_gen
                && b.nodes_gen == nodes_gen
                && b.hit_geom_gen == hit_geom_gen
                && b.built == built
                && b.pos == pos
                && b.pressing == pressing
                && b.press_inside == press_inside
                && b.secondary_held == secondary_held
                && b.held == held
                && b.modal == modal
                && b.captured.as_deref() == captured
            {
                return cache.snapshot.clone();
            }
        }
        let snapshot = if held || !built {
            let last = self.pointer.hover_cache.borrow().last_built.clone()
                .filter(|(p, _)| *p == pos)
                .map(|(_, s)| s);
            self.live_hover_snapshot(last.as_deref(), !built && !held)
        } else {
            self.compute_hover_snapshot(x, y)
        }.map(Rc::new);
        let mut cache = self.pointer.hover_cache.borrow_mut();
        #[cfg(any(test, feature = "test-helpers"))]
        {
            cache.recomputes += 1;
        }
        if built && !held {
            cache.last_built = snapshot.clone().map(|s| (pos, s));
        }
        let basis = cache.basis.get_or_insert_with(Default::default);
        basis.commits = commits;
        basis.commit_gen = commit_gen;
        basis.nodes_gen = nodes_gen;
        basis.hit_geom_gen = hit_geom_gen;
        basis.built = built;
        basis.pos = pos;
        basis.pressing = pressing;
        basis.press_inside = press_inside;
        basis.secondary_held = secondary_held;
        basis.held = held;
        basis.modal = modal;
        match (&mut basis.captured, captured) {
            (Some(dst), Some(src)) => src.clone_into(dst),
            (dst, src) => *dst = src.map(str::to_owned),
        }
        cache.snapshot = snapshot.clone();
        snapshot
    }

    /// [`Self::hover_live`], through the path's id (`TreeState::find_path`) rather than a scan.
    fn hover_node(&self, path: &str) -> Option<usize> {
        let found = self.tree.find_path(path, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i)).filter(|&i| self.allowed(i));
        #[cfg(any(test, feature = "test-helpers"))]
        assert_eq!(found, self.hover_live(path), "finding {path:?} to hover differs from hover_live");
        found
    }

    fn node_visually_contains(&self, i: usize, x: f32, y: f32) -> bool {
        !self.tree.node(i).focus.hover_below
            && self.paint.drawn.get(i).is_some()
            && self.paint.inh_scratch.get(i).is_some_and(|h| h.opacity > 0.001)
            && self.allowed(i)
            && self.node_contains(i, x, y)
            && !self.subtree_exiting(i)
            && !self.subtree_unmounted(i)
    }

    fn hovered_link_at(&self, i: usize, x: f32, y: f32) -> Option<(String, String)> {
        if self.node_disabled(i) { return None; }
        let k = self.link_at(i, x, y)?;
        let id = self.tree.node(i).text_spec()?.cold.links.get(k)?.id.clone();
        Some((self.tree.node(i).path.to_string(), id))
    }

    #[cold] #[inline(never)] fn push_hover_leaf(paths: &mut Vec<String>, path: &str) {
        if paths.iter().any(|p| super::hover::holds(path, p)) { return; }
        paths.retain(|p| !super::hover::holds(p, path));
        paths.push(path.to_owned());
    }

    #[cold] #[inline(never)] fn push_hover_leaf_index(&self, leaves: &mut Vec<usize>, j: usize) {
        let path = self.tree.node(j).path.as_str();
        if leaves.iter().any(|&k| super::hover::holds(path, &self.tree.node(k).path)) { return; }
        leaves.retain(|&k| !super::hover::holds(&self.tree.node(k).path, path));
        leaves.push(j);
    }

    // EG2-PR7A: tests swap `tree.nodes` without `sync_topo()`; already falls back to `node_holds`.
    #[cold] #[inline(never)] fn ensure_hover_tree_index(&self, scratch: &mut HoverPickScratch) {
        let tree = &self.tree;
        let total_len = tree.live_len();
        let slot_cap = tree.slot_cap();
        let present_count = tree.present_count();
        let exiting_len = self.scene.exiting().len();
        let stamp = HoverTreeStamp {
            runtime_id: self.host.companion.runtime_id(),
            commits: self.commit.commits,
            commit_gen: self.commit.commit_gen(),
            nodes_gen: tree.nodes_gen(),
            nodes_ptr: tree.storage_ptr(),
            nodes_len: total_len,
            present_count,
            exiting_len,
        };
        if scratch.trees[0].stamp == Some(stamp) { return; }
        if scratch.trees[1].stamp == Some(stamp) {
            scratch.trees.swap(0, 1);
            return;
        }
        if scratch.trees[0].stamp.is_some() {
            scratch.trees.swap(0, 1);
        }
        let skip_exiting = tree.has_exiting()
            && exiting_len > 0
            && tree.exiting_slots().all(|j| self.subtree_exiting(j));
        let entry = &mut scratch.trees[0];
        let stack = &mut scratch.dfs_stack;
        entry.keyed.clear();
        stack.clear();
        let mut preorder = u32::try_from(slot_cap).is_ok();
        entry.subtree_end.clear();
        if preorder {
            entry.subtree_end.resize(slot_cap, 0);
        }
        let mut prev_slot: Option<usize> = None;
        let mut visit = |i: usize, node: &Node| {
            if node.key.is_some() { entry.keyed.push(i as u32); }
            if preorder {
                if prev_slot.is_some_and(|prev| i <= prev) {
                    preorder = false;
                    return;
                }
                prev_slot = Some(i);
                let parent = node.parent();
                while stack.last().copied() != parent {
                    if let Some(closed) = stack.pop() { entry.subtree_end[closed] = i as u32; } else { break; }
                }
                if parent.is_some() && stack.is_empty() { preorder = false; } else { stack.push(i); }
            }
        };
        if skip_exiting {
            for (i, node) in tree.walk_present_nodes() { visit(i, node); }
        } else {
            for (i, node) in tree.walk_nodes() { visit(i, node); }
        }
        if preorder {
            let end = slot_cap as u32;
            for closed in stack.drain(..) {
                entry.subtree_end[closed] = end;
            }
        } else {
            stack.clear();
            entry.subtree_end.clear();
        }
        if entry.subtree_end.capacity() > 16_384 && entry.subtree_end.capacity() > entry.subtree_end.len().saturating_mul(4) {
            entry.subtree_end.shrink_to(entry.subtree_end.len().saturating_mul(2).max(256));
        }
        if entry.keyed.capacity() > 16_384 && entry.keyed.capacity() > entry.keyed.len().saturating_mul(4) {
            entry.keyed.shrink_to(entry.keyed.len().saturating_mul(2).max(256));
        }
        if stack.capacity() > 1024 {
            stack.shrink_to(256);
        }
        entry.skip_exiting = skip_exiting;
        entry.preorder = preorder;
        entry.stamp = Some(stamp);
        scratch.sync_gauge();
    }

    #[cold] #[inline(never)] fn finish_keyed_matches(&self, scratch: &mut HoverPickScratch, paths: &mut Vec<String>) {
        if scratch.found.is_empty() { return; }
        if scratch.found.len() == 1 {
            paths.push(self.tree.node(scratch.found[0]).path.to_string());
            scratch.found.clear();
            return;
        }
        let order = self.paint.layer_paint_order();
        if !order.is_empty() {
            let n_nodes = self.tree.slot_cap();
            let runtime_id = self.host.companion.runtime_id();
            let layer_order_gen = self.paint.layer_order_gen();
            let order_ptr = order.as_ptr().addr();
            let order_len = order.len();
            let mut cache = self.pointer.hover_cache.borrow_mut();
            let rank = &mut cache.rank_scratch;
            if rank.len() != n_nodes
                || !scratch.has_rank_stamp(runtime_id, layer_order_gen, order_ptr, order_len, n_nodes)
            {
                rank.clear();
                rank.resize(n_nodes, 0);
                for (pos, &node_i) in order.iter().enumerate() {
                    if let Some(slot) = rank.get_mut(node_i as usize) {
                        *slot = pos as u32;
                    }
                }
                if rank.capacity() > 16_384 && rank.capacity() > n_nodes.saturating_mul(4) {
                    rank.shrink_to(n_nodes.saturating_mul(2).max(256));
                }
                scratch.set_rank_stamp(runtime_id, layer_order_gen, order_ptr, order_len, n_nodes);
            }
            rune_core::sort::small_sort_unstable_by(&mut scratch.found, |&a, &b| {
                rank.get(b).copied().unwrap_or(0) < rank.get(a).copied().unwrap_or(0)
            });
        }
        scratch.leaves.clear();
        for &j in &scratch.found {
            self.push_hover_leaf_index(&mut scratch.leaves, j);
        }
        paths.extend(scratch.leaves.drain(..).map(|j| self.tree.node(j).path.to_string()));
        scratch.found.clear();
    }

    #[doc(hidden)] pub fn collect_keyed_descendants(&self, root: usize, x: f32, y: f32, paths: &mut Vec<String>) {
        let n = self.tree.live_len();
        if !self.tree.is_alive(root) { return; }
        with_hover_pick_scratch(|scratch| {
            scratch.found.clear();
            if n > HOVER_INDEX_MIN_NODES && u32::try_from(self.tree.slot_cap()).is_ok() {
                self.ensure_hover_tree_index(scratch);
                let (trees, found) = (&scratch.trees, &mut scratch.found);
                let entry = &trees[0];
                if entry.skip_exiting && self.tree.is_exiting(root) { return; }
                if entry.preorder {
                    let end = entry.subtree_end[root] as usize;
                    if end > root + 1 {
                        let lo = entry.keyed.partition_point(|&k| (k as usize) <= root);
                        let hi = lo + entry.keyed[lo..].partition_point(|&k| (k as usize) < end);
                        for &k in entry.keyed[lo..hi].iter().rev() {
                            let j = k as usize;
                            if self.tree.node(j).key.is_some() && self.node_visually_contains(j, x, y) {
                                found.push(j);
                            }
                        }
                    }
                } else {
                    for &k in entry.keyed.iter().rev() {
                        let j = k as usize;
                        if j != root
                            && self.tree.node(j).key.is_some()
                            && self.node_holds(root, j)
                            && self.node_visually_contains(j, x, y)
                        {
                            found.push(j);
                        }
                    }
                }
            } else {
                for (j, node) in self.tree.walk_nodes_rev() {
                    if j != root
                        && node.key.is_some()
                        && self.node_holds(root, j)
                        && self.node_visually_contains(j, x, y)
                    {
                        scratch.found.push(j);
                    }
                }
            }
            self.finish_keyed_matches(scratch, paths);
        });
    }

    #[cold] #[inline(never)] fn compute_hover_snapshot(&self, x: f32, y: f32) -> Option<crate::el::HoverSnapshot> {
        let mut paths = Vec::new();
        let mut link = None;
        let mut hit = false;
        if let Some(cap) = self.pointer.captured_path() {
            let cap_i = self.hover_node(cap)?;
            let cap_on = if self.pointer.pressing() {
                self.pointer.press_inside()
            } else {
                self.node_visually_contains(cap_i, x, y)
            };
            if cap_on {
                hit = true;
                link = self.hovered_link_at(cap_i, x, y);
                self.collect_keyed_descendants(cap_i, x, y, &mut paths);
                if paths.is_empty() {
                    paths.push(self.tree.node(cap_i).path.to_string());
                }
            } else if let Some(a) = std::iter::successors(self.tree.node(cap_i).parent(), |&p| self.tree.node(p).parent())
                .find(|&a| self.node_visually_contains(a, x, y))
                && crate::el::innermost_hover_key(&self.tree.node(a).path).is_some()
            {
                paths.push(self.tree.node(a).path.to_string());
            }
        } else if let Some(t) = self.top_hover_hit(x, y) {
            hit = true;
            link = self.hovered_link_at(t, x, y);
            self.collect_keyed_descendants(t, x, y, &mut paths);
            if paths.is_empty() {
                paths.push(self.tree.node(t).path.to_string());
            }
        } else {
            with_hover_pick_scratch(|scratch| {
                let order = self.paint.layer_paint_order();
                let n = self.tree.live_len();
                if n > HOVER_INDEX_MIN_NODES
                    && u32::try_from(self.tree.slot_cap()).is_ok()
                    && (order.is_empty() || order.len() == n)
                {
                    self.ensure_hover_tree_index(scratch);
                    let (trees, found) = (&scratch.trees, &mut scratch.found);
                    found.clear();
                    for &k in trees[0].keyed.iter().rev() {
                        let j = k as usize;
                        if self.tree.node(j).key.is_some() && self.node_visually_contains(j, x, y) {
                            found.push(j);
                        }
                    }
                    self.finish_keyed_matches(scratch, &mut paths);
                } else {
                    scratch.leaves.clear();
                    let mut visit = |i: usize| {
                        if self.tree.node(i).key.is_some() && self.node_visually_contains(i, x, y) {
                            self.push_hover_leaf_index(&mut scratch.leaves, i);
                        }
                    };
                    if order.is_empty() {
                        for (i, _) in self.tree.walk_nodes_rev() { visit(i); }
                    } else {
                        for &i in order.iter().rev() { visit(i as usize); }
                    }
                    paths.extend(scratch.leaves.drain(..).map(|j| self.tree.node(j).path.to_string()));
                }
            });
        }
        if paths.is_empty() && link.is_none() { return None; }
        let key = link.as_ref().map(|(_, id)| id.clone())
            .or_else(|| paths.iter().find_map(|p| crate::el::innermost_hover_key(p)))
            .or_else(|| hit.then(|| paths.first().map(|p| p.rsplit('/').next().unwrap_or(p).to_owned())).flatten());
        Some(crate::el::HoverSnapshot { key, paths, link })
    }

    #[cold] #[inline(never)] fn live_hover_snapshot(&self, prev: Option<&crate::el::HoverSnapshot>, allow_ancestors: bool) -> Option<crate::el::HoverSnapshot> {
        let mut paths = Vec::new();
        let mut keep = |p: &str| {
            if self.hover_node(p).is_some() {
                Self::push_hover_leaf(&mut paths, p);
            } else if allow_ancestors {
                let mut cur = p;
                while let Some((above, _)) = cur.rsplit_once('/') {
                    if self.hover_node(above).is_some() && crate::el::innermost_hover_key(above).is_some() {
                        Self::push_hover_leaf(&mut paths, above);
                        break;
                    }
                    cur = above;
                }
            }
        };
        let mut link = None;
        if let Some(prev) = prev {
            for p in &prev.paths { keep(p); }
            if let Some((p, id)) = prev.link.as_ref()
                && self.hover_node(p).is_some_and(|i| !self.node_disabled(i))
            {
                link = Some((p.clone(), id.clone()));
            }
        } else {
            if let Some(p) = self.pointer.hover_hit.as_deref() { keep(p); }
            if let Some(p) = self.pointer.hovered.as_deref() { keep(p); }
            for p in &self.pointer.hover_within { keep(p); }
            if let Some(l) = self.pointer.link_hover.as_deref()
                && self.hover_node(&l.path).is_some_and(|i| !self.node_disabled(i))
            {
                link = Some((l.path.as_str().to_owned(), l.link_id.clone()));
            }
        }
        if paths.is_empty() && link.is_none() { return None; }
        let unkeyed_hit = self.pointer.hover_hit.as_deref().is_some_and(|p| self.hover_node(p).is_some());
        let key = link.as_ref().map(|(_, id)| id.clone())
            .or_else(|| paths.iter().find_map(|p| crate::el::innermost_hover_key(p)))
            .or_else(|| unkeyed_hit.then(|| paths.first().map(|p| p.rsplit('/').next().unwrap_or(p).to_owned())).flatten());
        Some(crate::el::HoverSnapshot { key, paths, link })
    }
}

const HOVER_INDEX_MIN_NODES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
struct HoverTreeStamp {
    runtime_id: u64,
    commits: u64,
    commit_gen: u64,
    nodes_gen: u64,
    nodes_ptr: usize,
    nodes_len: usize,
    present_count: usize,
    exiting_len: usize,
}

struct HoverTreeEntry {
    stamp: Option<HoverTreeStamp>,
    skip_exiting: bool,
    preorder: bool,
    subtree_end: Vec<u32>,
    keyed: Vec<u32>,
}

impl HoverTreeEntry {
    const EMPTY: Self = Self {
        stamp: None,
        skip_exiting: false,
        preorder: false,
        subtree_end: Vec::new(),
        keyed: Vec::new(),
    };
}

#[derive(Clone, Copy)]
struct RankStampEntry {
    occupied: bool,
    runtime_id: u64,
    layer_order_gen: u64,
    order_ptr: usize,
    order_len: usize,
    n_nodes: usize,
}

impl RankStampEntry {
    const EMPTY: Self = Self {
        occupied: false,
        runtime_id: 0,
        layer_order_gen: 0,
        order_ptr: 0,
        order_len: 0,
        n_nodes: 0,
    };
}

struct HoverPickScratch {
    found: Vec<usize>,
    leaves: Vec<usize>,
    dfs_stack: Vec<usize>,
    trees: [HoverTreeEntry; 2],
    rank_stamps: [RankStampEntry; 4],
    rank_next: usize,
    lease: procwatch::Lease,
}

impl HoverPickScratch {
    const fn new() -> Self {
        Self {
            found: Vec::new(),
            leaves: Vec::new(),
            dfs_stack: Vec::new(),
            trees: [HoverTreeEntry::EMPTY; 2],
            rank_stamps: [RankStampEntry::EMPTY; 4],
            rank_next: 0,
            lease: procwatch::Lease::empty(&crate::runtime::types::tree_state::NODES_GAUGE),
        }
    }

    fn has_rank_stamp(&self, runtime_id: u64, layer_order_gen: u64, order_ptr: usize, order_len: usize, n_nodes: usize) -> bool {
        self.rank_stamps.iter().any(|e| {
            e.occupied
                && e.runtime_id == runtime_id
                && e.layer_order_gen == layer_order_gen
                && e.order_ptr == order_ptr
                && e.order_len == order_len
                && e.n_nodes == n_nodes
        })
    }

    fn set_rank_stamp(&mut self, runtime_id: u64, layer_order_gen: u64, order_ptr: usize, order_len: usize, n_nodes: usize) {
        let entry = RankStampEntry { occupied: true, runtime_id, layer_order_gen, order_ptr, order_len, n_nodes };
        if let Some(slot) = self.rank_stamps.iter_mut().find(|e| e.occupied && e.runtime_id == runtime_id) {
            *slot = entry;
            return;
        }
        if let Some(slot) = self.rank_stamps.iter_mut().find(|e| !e.occupied) {
            *slot = entry;
            return;
        }
        let idx = self.rank_next & 3;
        self.rank_stamps[idx] = entry;
        self.rank_next = (idx + 1) & 3;
    }

    #[cold] #[inline(never)] fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let mut bytes = self.found.capacity().saturating_mul(std::mem::size_of::<usize>())
                .saturating_add(self.leaves.capacity().saturating_mul(std::mem::size_of::<usize>()))
                .saturating_add(self.dfs_stack.capacity().saturating_mul(std::mem::size_of::<usize>()));
            for t in &self.trees {
                bytes = bytes
                    .saturating_add(t.subtree_end.capacity().saturating_mul(std::mem::size_of::<u32>()))
                    .saturating_add(t.keyed.capacity().saturating_mul(std::mem::size_of::<u32>()));
            }
            self.lease.set(bytes);
        }
    }
}

rune_core::tls::thread_local! {
    static HOVER_PICK_SCRATCH: std::cell::RefCell<HoverPickScratch> =
        const { std::cell::RefCell::new(HoverPickScratch::new()) };
    static HOVER_PICK_HOOKS_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cold] #[inline(never)] fn clear_hover_pick_scratch() {
    HOVER_PICK_SCRATCH.try_with(|cell| {
        if let Ok(mut s) = cell.try_borrow_mut() {
            s.found = Vec::new();
            s.leaves = Vec::new();
            s.dfs_stack = Vec::new();
            s.trees = [HoverTreeEntry::EMPTY; 2];
            s.rank_stamps = [RankStampEntry::EMPTY; 4];
            s.rank_next = 0;
            s.sync_gauge();
        }
    }).ok();
}

#[cold] #[inline(never)] fn trim_hover_pick_scratch() {
    HOVER_PICK_SCRATCH.try_with(|cell| {
        if let Ok(mut s) = cell.try_borrow_mut() {
            crate::runtime::rest::shrink_clear(&mut s.found, 64);
            crate::runtime::rest::shrink_clear(&mut s.leaves, 64);
            crate::runtime::rest::shrink_clear(&mut s.dfs_stack, 64);
            s.trees[1] = HoverTreeEntry::EMPTY;
            if s.trees[0].subtree_end.capacity() > 32_768 {
                s.trees[0] = HoverTreeEntry::EMPTY;
            }
            s.sync_gauge();
        }
    }).ok();
}

#[inline]
fn with_hover_pick_scratch<R>(f: impl FnOnce(&mut HoverPickScratch) -> R) -> R {
    if let Ok(false) = HOVER_PICK_HOOKS_REGISTERED.try_with(|c| c.replace(true)) {
        crate::runtime::rest::register_thread_rest_hook(clear_hover_pick_scratch);
        crate::runtime::rest::register_thread_trim_hook(trim_hover_pick_scratch);
    }
    HOVER_PICK_SCRATCH.with(|cell| f(&mut cell.borrow_mut()))
}
