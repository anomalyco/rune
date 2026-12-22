//! Subtree paint-order computation (`PaintState::update_layer_paint_order`) accounting for
//! `El::paint_order`, sticky headers, `.raise()`, matched flights, anchored overlays and portals.
use super::*;

const NONE: u32 = u32::MAX;

impl PaintState {
    #[inline]
    #[doc(hidden)] pub fn layer_paint_order(&self) -> &[u32] {
        &self.layer_paint_order
    }

    #[inline]
    #[doc(hidden)] pub fn layer_order_gen(&self) -> u64 {
        self.layer_order_gen
    }

    #[inline]
    #[doc(hidden)] pub fn clear_layer_paint_order(&mut self) {
        self.layer_paint_order.clear();
        self.lifted_anchors.clear();
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
    }

    /// Remaps cached `layer_paint_order` and `lifted_anchors` slot indices after tree/layout
    /// compaction shrinks or permutes `TreeState`, dropping dead slots and clearing both vectors
    /// when the remapped order matches `tree.walk_nodes()`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn remap_layer_paint_order(
        &mut self,
        remap: &[u32],
        new_len: usize,
        tree: &types::TreeState,
    ) {
        if self.layer_paint_order.is_empty() && self.lifted_anchors.is_empty() {
            return;
        }
        let map_slot = |old: u32| -> Option<u32> {
            let r = *remap.get(old as usize)?;
            (r != NONE && (r as usize) < new_len && tree.is_alive(r as usize)).then_some(r)
        };
        self.layer_paint_order.retain_mut(|slot| match map_slot(*slot) {
            Some(r) => {
                *slot = r;
                true
            }
            None => false,
        });
        self.lifted_anchors.retain_mut(|slot| match map_slot(*slot) {
            Some(r) => {
                *slot = r;
                true
            }
            None => false,
        });
        if self.lifted_anchors.len() > 1 {
            rune_core::sort::sort_u32(&mut self.lifted_anchors);
            self.lifted_anchors.dedup();
        }
        if self.layer_paint_order.iter().copied().eq(tree.walk_nodes().map(|(i, _)| i as u32)) {
            self.layer_paint_order.clear();
            self.lifted_anchors.clear();
        }
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
    }

    #[inline]
    #[doc(hidden)] pub fn is_lifted_anchor(&self, i: usize) -> bool {
        u32::try_from(i).is_ok_and(|idx| self.lifted_anchors.binary_search(&idx).is_ok())
    }

    #[inline]
    #[doc(hidden)] pub fn has_lifted_anchors(&self) -> bool {
        !self.lifted_anchors.is_empty()
    }

    /// Subtree (preorder) paint order, then each flying, raised, or lifted-anchor element's
    /// subtree on top. A sticky element paints after its normal siblings (and before overlay
    /// siblings), so it covers the rows it's stuck over.
    #[inline]
    #[doc(hidden)] pub fn update_layer_paint_order(
        &mut self,
        tree: &types::TreeState,
        key_index: Option<&crate::runtime::key_index::KeyIndex>,
        flying: &[(NodeId, MRect)],
        is_launched: impl Fn(NodeId) -> bool,
        sticky_of: impl Fn(usize) -> bool,
        exiting: impl Fn(usize) -> bool,
    ) {
        self.update_layer_paint_order_dyn(
            tree,
            key_index,
            flying,
            &is_launched,
            &sticky_of,
            &exiting,
        );
    }

    #[inline(never)]
    fn update_layer_paint_order_dyn(
        &mut self,
        tree: &types::TreeState,
        key_index: Option<&crate::runtime::key_index::KeyIndex>,
        flying: &[(NodeId, MRect)],
        is_launched: &dyn Fn(NodeId) -> bool,
        sticky_of: &dyn Fn(usize) -> bool,
        exiting: &dyn Fn(usize) -> bool,
    ) {
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
        let n = tree.slot_cap();
        assert!(n < u32::MAX as usize, "tree exceeds u32::MAX nodes ({n})");
        self.order_first.clear();
        self.order_first.resize(n + 1, NONE);
        self.order_next.clear();
        self.order_next.resize(n, NONE);
        // Siblings paint by `El::paint_order`, then (with sticky elements about) sticky ones over
        // the rows they're stuck over and anchored overlays and modals over both.
        let rank = |i: usize| {
            let nd = tree.node(i);
            let paint_order = if tree.has_paint_order { i32::from(nd.vis.paint_order) } else { 0 };
            let place: u16 = if !tree.has_sticky {
                0
            } else if (tree.has_above && nd.above.is_some())
                || nd.handlers.get().is_some_and(|h| h.modal.is_some())
                || (tree.has_portal && nd.portal_meta().is_some())
            {
                257
            } else if sticky_of(i) {
                let depth = nd.sticky.as_deref().map_or(0, crate::el::Sticky::depth);
                256 - u16::from(depth)
            } else {
                0
            };
            (paint_order, place)
        };
        let prepend = |first: &mut [u32], next: &mut [u32], i: usize| {
            let parent = tree.parent_of(i).map_or(0, |p| p + 1);
            next[i] = first[parent];
            first[parent] = i as u32;
        };
        let mut used_ranked = false;
        if tree.has_sticky || tree.has_paint_order {
            self.order_ranks.clear();
            // Reuse `order_lifted` (cleared immediately below) to hold non-default slot IDs in
            // reverse DFS order so `order_ranks` stores `(rank, rev_dfs_pos)` and ties break by
            // forward DFS order rather than raw recycled `SlotId`.
            self.order_lifted.clear();
            for (i, _) in tree.walk_nodes_rev() {
                let r = rank(i);
                if r != (0, 0) {
                    let pos = self.order_lifted.len() as u32;
                    self.order_lifted.push(i as u32);
                    self.order_ranks.push((r, pos));
                }
            }
            if !self.order_ranks.is_empty() {
                used_ranked = true;
                rune_core::sort::small_sort_unstable_by(&mut self.order_ranks, |a, b| {
                    a.0 < b.0 || (a.0 == b.0 && a.1 > b.1)
                });
                let split = self.order_ranks.partition_point(|&(r, _)| r < (0, 0));
                for &(_, pos) in self.order_ranks[split..].iter().rev() {
                    prepend(&mut self.order_first, &mut self.order_next, self.order_lifted[pos as usize] as usize);
                }
                let mut skip = 0usize;
                for (i, _) in tree.walk_nodes_rev() {
                    if self.order_lifted.get(skip) == Some(&(i as u32)) {
                        skip += 1;
                    } else {
                        prepend(&mut self.order_first, &mut self.order_next, i);
                    }
                }
                debug_assert_eq!(skip, self.order_lifted.len());
                for &(_, pos) in self.order_ranks[..split].iter().rev() {
                    prepend(&mut self.order_first, &mut self.order_next, self.order_lifted[pos as usize] as usize);
                }
            }
        }
        if !used_ranked {
            for (i, _) in tree.walk_nodes_rev() {
                prepend(&mut self.order_first, &mut self.order_next, i);
            }
        }
        if !tree.exit_slots.is_empty() {
            place_exit_slots(&mut self.order_first, &mut self.order_next, tree, n, &rank);
        }
        self.order_lifted.clear();
        self.order_lifted.extend(
            flying
                .iter()
                .filter_map(|(id, _)| tree.slot_of_id(*id))
                .filter(|&i| !tree.node(i).vis.flight_in_place || is_launched(tree.node(i).id))
                .map(|i| i as u32),
        );
        if tree.has_raise {
            self.order_lifted.extend(tree.walk_nodes().filter(|(_, nd)| nd.vis_flags.raise()).map(|(i, _)| i as u32));
        }
        rune_core::sort::sort_u32(&mut self.order_lifted);
        self.order_lifted.dedup();
        self.lifted_anchors.clear();
        self.order_lifted_pos.clear();
        if !self.order_lifted.is_empty() || tree.has_above || tree.has_portal {
            self.order_lifted_pos.resize(n, 0);
        }
        let mut next_pass = 1u32;
        for &r in &self.order_lifted {
            self.order_lifted_pos[r as usize] = next_pass;
            next_pass += 1;
        }
        if tree.has_above || tree.has_portal {
            // An anchored overlay whose anchor paints after it (either mounted later in tree order,
            // such as a select portal built before its dialog, or inside a `.raise()`/flying
            // subtree) must paint after its anchor so `drawn[anchor]` is populated and the overlay
            // draws and hit-tests above it.
            self.order_base_rank.clear();
            self.order_base_rank.resize(n, 0);
            let mut rank_pos = 0u32;
            let mut cur = self.order_first[0];
            while cur != NONE {
                let cu = cur as usize;
                self.order_base_rank[cu] = rank_pos;
                rank_pos += 1;
                if self.order_first[cu + 1] != NONE {
                    cur = self.order_first[cu + 1];
                    continue;
                }
                loop {
                    let cu = cur as usize;
                    if self.order_next[cu] != NONE {
                        cur = self.order_next[cu];
                        break;
                    }
                    match tree.parent_of(cu) {
                        Some(parent) => cur = parent as u32,
                        None => {
                            cur = NONE;
                            break;
                        }
                    }
                }
            }
            self.order_above.clear();
            self.order_above.extend(
                tree.walk_nodes()
                    .filter(|(_, nd)| nd.above.is_some() || nd.portal_meta().is_some())
                    .map(|(i, _)| i as u32),
            );
            let pass_of = |mut k: usize, pos: &[u32]| -> u32 {
                loop {
                    if pos[k] != 0 {
                        return pos[k];
                    }
                    let Some(p) = tree.parent_of(k) else { return 0 };
                    k = p;
                }
            };
            let max_rounds = self.order_above.len() + self.order_lifted.len() + 2;
            let built_index;
            let key_index = match key_index {
                Some(ix) => Some(ix),
                None if self.order_above.len() > crate::runtime::key_index::SCAN_READS => {
                    built_index = crate::runtime::key_index::KeyIndex::of_tree(tree);
                    Some(&built_index)
                }
                None => None,
            };
            for _ in 0..max_rounds {
                let mut changed = false;
                for &i_u32 in &self.order_above {
                    let i = i_u32 as usize;
                    let anchor_dep = tree.node(i).above.as_ref().and_then(|a| {
                        crate::runtime::anchor::scope_index_live_in_tree(tree, key_index, i, a, exiting)
                    });
                    let boundary_dep = tree.node(i).above.as_ref().filter(|a| a.rect.is_some()).and_then(|_| {
                        crate::runtime::anchor::boundary_index_live_tree(tree, key_index, i, exiting)
                    });
                    let owner_dep = tree.node(i).portal_owner_path().and_then(|owner| {
                        tree.index_of_path(owner).filter(|&j| j != i && !exiting(j) && !tree.is_descendant(j, i))
                    });
                    for j in anchor_dep.into_iter().chain(boundary_dep).chain(owner_dep) {
                        if (pass_of(j, &self.order_lifted_pos), self.order_base_rank[j]) > (pass_of(i, &self.order_lifted_pos), self.order_base_rank[i]) {
                            if self.order_lifted_pos[i] == 0 {
                                self.lifted_anchors.push(i_u32);
                            }
                            self.order_lifted_pos[i] = next_pass;
                            next_pass += 1;
                            changed = true;
                        }
                    }
                }
                // Keep any lifted node after every lifted ancestor so `inh_scratch[parent]` is
                // populated before the lifted child paints.
                for u in 0..n {
                    if self.order_lifted_pos[u] == 0 {
                        continue;
                    }
                    let Some(p) = tree.parent_of(u) else { continue };
                    if pass_of(p, &self.order_lifted_pos) > self.order_lifted_pos[u] {
                        self.order_lifted_pos[u] = next_pass;
                        next_pass += 1;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            if !self.lifted_anchors.is_empty() || !self.order_lifted.is_empty() {
                let lifted_pos = &self.order_lifted_pos;
                self.order_lifted.clear();
                self.order_lifted.extend((0..n).filter(|&i| lifted_pos[i] != 0).map(|i| i as u32));
                rune_core::sort::small_sort_unstable_by(&mut self.order_lifted, |&a, &b| {
                    lifted_pos[a as usize] < lifted_pos[b as usize]
                });
                rune_core::sort::sort_u32(&mut self.lifted_anchors);
                self.lifted_anchors.dedup();
            }
        }
        self.layer_paint_order.clear();
        for top in std::iter::once(None).chain(self.order_lifted.iter().map(|&r| Some(r))) {
            let mut i = top.unwrap_or(self.order_first[0]);
            while i != NONE {
                let iu = i as usize;
                // A flying, raised or lifted-anchor subtree paints in its own pass, not where the tree reaches it.
                if top == Some(i) || self.order_lifted_pos.get(iu).copied().unwrap_or(0) == 0 {
                    self.layer_paint_order.push(i);
                    if self.order_first[iu + 1] != NONE {
                        i = self.order_first[iu + 1];
                        continue;
                    }
                }
                loop {
                    if top == Some(i) {
                        i = NONE;
                        break;
                    }
                    let iu = i as usize;
                    if self.order_next[iu] != NONE {
                        i = self.order_next[iu];
                        break;
                    }
                    match tree.parent_of(iu) {
                        Some(parent) => i = parent as u32,
                        None => {
                            i = NONE;
                            break;
                        }
                    }
                }
            }
        }
        if self.layer_paint_order.iter().copied().eq(tree.walk_nodes().map(|(i, _)| i as u32)) {
            self.layer_paint_order.clear();
            self.lifted_anchors.clear();
        }
    }
}

fn move_before(first: &mut [u32], next: &mut [u32], parent: usize, e: u32, s: u32) {
    if e == s || next[e as usize] == s {
        return;
    }
    let (mut prev_e, mut prev_s) = (None, None);
    let (mut found_e, mut found_s) = (false, false);
    let (mut prev, mut cur) = (None, first[parent]);
    while cur != NONE {
        if cur == e {
            prev_e = prev;
            found_e = true;
        } else if cur == s {
            prev_s = prev;
            found_s = true;
        }
        if found_e && found_s {
            break;
        }
        prev = Some(cur);
        cur = next[cur as usize];
    }
    if !found_e || !found_s {
        return;
    }
    let after_e = next[e as usize];
    match prev_e {
        Some(pe) => next[pe as usize] = after_e,
        None => first[parent] = after_e,
    }
    next[e as usize] = s;
    match prev_s {
        Some(ps) => next[ps as usize] = e,
        None => first[parent] = e,
    }
}

fn place_exit_slots(
    first: &mut [u32],
    next: &mut [u32],
    tree: &types::TreeState,
    n: usize,
    rank: &impl Fn(usize) -> (i32, u16),
) {
    let mut placed: Vec<(u32, u32)> = Vec::with_capacity(tree.exit_slots.len());
    for (&exit_id, &before_id) in &tree.exit_slots {
        let Some(e) = tree.slot_of_id(exit_id) else { continue };
        let Some(s) = tree.slot_of_id(before_id) else { continue };
        if e >= n || s >= n || e == s || tree.parent_of(e) != tree.parent_of(s) {
            continue;
        }
        if (tree.has_sticky || tree.has_paint_order) && rank(e) != rank(s) {
            continue;
        }
        placed.push((e as u32, s as u32));
    }
    if placed.is_empty() {
        return;
    }
    if placed.len() > 1 {
        let ex = tree.exiting_slots_slice();
        let ex_pos = |e: u32| ex.iter().position(|&s| s == e as usize).unwrap_or(usize::MAX);
        rune_core::sort::small_sort_unstable_by(&mut placed, |&(ea, sa), &(eb, sb)| {
            (ex_pos(ea), ea, sa) < (ex_pos(eb), eb, sb)
        });
        // Order chained anchors (`b -> c`, `c -> d`) anchor-first (`c -> d` before `b -> c`)
        // while keeping independent same-anchor pairs (`b -> d`, `c -> d`) in `exiting_slots` order.
        let mut ordered: Vec<(u32, u32)> = Vec::with_capacity(placed.len());
        let mut done = vec![false; placed.len()];
        for _ in 0..placed.len() {
            let mut progressed = false;
            for idx in 0..placed.len() {
                if done[idx] { continue; }
                let s = placed[idx].1;
                let blocked = placed.iter().enumerate().any(|(j, &(ej, _))| !done[j] && ej == s);
                if !blocked {
                    done[idx] = true;
                    ordered.push(placed[idx]);
                    progressed = true;
                }
            }
            if !progressed { break; }
        }
        for (idx, item) in placed.iter().copied().enumerate() {
            if !done[idx] { ordered.push(item); }
        }
        placed = ordered;
    }
    if placed.len() <= 8 {
        for (e, s) in placed {
            let parent = tree.parent_of(e as usize).map_or(0, |p| p + 1);
            move_before(first, next, parent, e, s);
        }
        return;
    }
    let mut prev = vec![NONE; n];
    for &head in first.iter().take(n + 1) {
        let mut cur = head;
        while cur != NONE {
            let nxt = next[cur as usize];
            if nxt != NONE {
                prev[nxt as usize] = cur;
            }
            cur = nxt;
        }
    }
    for (e, s) in placed {
        let (eu, su) = (e as usize, s as usize);
        if next[eu] == s {
            continue;
        }
        let parent = tree.parent_of(eu).map_or(0, |p| p + 1);
        let pe = prev[eu];
        let ae = next[eu];
        if pe != NONE { next[pe as usize] = ae; } else { first[parent] = ae; }
        if ae != NONE { prev[ae as usize] = pe; }
        let ps = prev[su];
        next[eu] = s;
        prev[eu] = ps;
        prev[su] = e;
        if ps != NONE { next[ps as usize] = e; } else { first[parent] = e; }
    }
}
