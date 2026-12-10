//! Subtree paint-order computation (`PaintState::update_layer_paint_order`) accounting for
//! `El::paint_order`, sticky headers, `.raise()`, matched flights, anchored overlays and portals.
use super::*;

impl PaintState {
    #[inline]
    pub(in crate::runtime) fn layer_paint_order(&self) -> &[usize] {
        &self.layer_paint_order
    }

    #[inline]
    pub(in crate::runtime) fn layer_order_gen(&self) -> u64 {
        self.layer_order_gen
    }

    #[inline]
    pub(in crate::runtime) fn clear_layer_paint_order(&mut self) {
        self.layer_paint_order.clear();
        self.lifted_anchors.clear();
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
    }

    #[inline]
    pub(in crate::runtime) fn is_lifted_anchor(&self, i: usize) -> bool {
        self.lifted_anchors.binary_search(&i).is_ok()
    }

    #[inline]
    pub(in crate::runtime) fn has_lifted_anchors(&self) -> bool {
        !self.lifted_anchors.is_empty()
    }

    /// Subtree (preorder) paint order, then each flying, raised, or lifted-anchor element's
    /// subtree on top. A sticky element paints after its normal siblings (and before overlay
    /// siblings), so it covers the rows it's stuck over.
    pub(in crate::runtime) fn update_layer_paint_order(
        &mut self,
        tree: &types::TreeState,
        key_index: Option<&crate::runtime::key_index::KeyIndex>,
        flying: &[(NodeId, MRect)],
        is_launched: impl Fn(NodeId) -> bool,
        sticky_of: impl Fn(usize) -> bool,
        exiting: impl Fn(usize) -> bool,
    ) {
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
        let n = tree.nodes.len();
        self.order_first.clear();
        self.order_first.resize(n + 1, n);
        self.order_next.clear();
        self.order_next.resize(n, n);
        // Siblings paint by `El::paint_order`, then (with sticky elements about) sticky ones over
        // the rows they're stuck over and anchored overlays and modals over both.
        let rank = |i: usize| {
            let nd = &tree.nodes[i];
            let paint_order = if tree.has_paint_order { i32::from(nd.vis.paint_order) } else { 0 };
            let place = if !tree.has_sticky {
                0
            } else if (tree.has_above && nd.above.is_some())
                || nd.handlers.get().is_some_and(|h| h.modal.is_some())
                || (tree.has_portal && nd.portal_meta().is_some())
            {
                2
            } else if sticky_of(i) {
                1
            } else {
                0
            };
            (paint_order, place)
        };
        let prepend = |first: &mut [usize], next: &mut [usize], i: usize| {
            let parent = tree.nodes[i].parent().map_or(0, |p| p + 1);
            next[i] = first[parent];
            first[parent] = i;
        };
        let mut used_ranked = false;
        if tree.has_sticky || tree.has_paint_order {
            self.order_ranks.clear();
            for i in (0..n).rev() {
                let r = rank(i);
                if r != (0, 0) {
                    self.order_ranks.push((r, i));
                }
            }
            if !self.order_ranks.is_empty() {
                used_ranked = true;
                // Reuse `order_lifted` (cleared immediately below) for descending non-default indices.
                self.order_lifted.clear();
                self.order_lifted.extend(self.order_ranks.iter().map(|&(_, i)| i));
                self.order_ranks.sort_unstable();
                let split = self.order_ranks.partition_point(|&(r, _)| r < (0, 0));
                for &(_, i) in self.order_ranks[split..].iter().rev() {
                    prepend(&mut self.order_first, &mut self.order_next, i);
                }
                let mut skip = 0usize;
                for i in (0..n).rev() {
                    if self.order_lifted.get(skip) == Some(&i) {
                        skip += 1;
                    } else {
                        prepend(&mut self.order_first, &mut self.order_next, i);
                    }
                }
                debug_assert_eq!(skip, self.order_lifted.len());
                for &(_, i) in self.order_ranks[..split].iter().rev() {
                    prepend(&mut self.order_first, &mut self.order_next, i);
                }
            }
        }
        if !used_ranked {
            for i in (0..n).rev() {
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
                .filter_map(|(id, _)| tree.node_index.get(id).copied())
                .filter(|&i| !tree.nodes[i].vis.flight_in_place || is_launched(tree.nodes[i].id)),
        );
        if tree.has_raise {
            self.order_lifted.extend((0..n).filter(|&i| tree.nodes[i].vis_flags.raise()));
        }
        self.order_lifted.sort_unstable();
        self.order_lifted.dedup();
        self.lifted_anchors.clear();
        self.order_lifted_pos.clear();
        if !self.order_lifted.is_empty() || tree.has_above || tree.has_portal {
            self.order_lifted_pos.resize(n, 0);
        }
        let mut next_pass = 1u32;
        for &r in &self.order_lifted {
            self.order_lifted_pos[r] = next_pass;
            next_pass += 1;
        }
        if tree.has_above || tree.has_portal {
            // An anchored overlay whose anchor paints after it (either mounted later in tree order,
            // such as a select portal built before its dialog, or inside a `.raise()`/flying
            // subtree) must paint after its anchor so `drawn[anchor]` is populated and the overlay
            // draws and hit-tests above it.
            self.order_base_rank.clear();
            self.order_base_rank.resize(n, 0);
            let mut rank_pos = 0usize;
            let mut cur = self.order_first[0];
            while cur < n {
                self.order_base_rank[cur] = rank_pos;
                rank_pos += 1;
                if self.order_first[cur + 1] < n {
                    cur = self.order_first[cur + 1];
                    continue;
                }
                loop {
                    if self.order_next[cur] < n {
                        cur = self.order_next[cur];
                        break;
                    }
                    match tree.nodes[cur].parent() {
                        Some(parent) => cur = parent,
                        None => {
                            cur = n;
                            break;
                        }
                    }
                }
            }
            self.order_above.clear();
            self.order_above.extend((0..n).filter(|&i| tree.nodes[i].above.is_some() || tree.nodes[i].portal_meta().is_some()));
            let pass_of = |mut k: usize, pos: &[u32]| -> u32 {
                loop {
                    if pos[k] != 0 {
                        return pos[k];
                    }
                    let Some(p) = tree.nodes[k].parent() else { return 0 };
                    k = p;
                }
            };
            let max_rounds = self.order_above.len() + self.order_lifted.len() + 2;
            let built_index;
            let key_index = match key_index {
                Some(ix) => Some(ix),
                None if self.order_above.len() > crate::runtime::key_index::SCAN_READS => {
                    built_index = crate::runtime::key_index::KeyIndex::of(&tree.nodes);
                    Some(&built_index)
                }
                None => None,
            };
            for _ in 0..max_rounds {
                let mut changed = false;
                for &i in &self.order_above {
                    let anchor_dep = tree.nodes[i].above.as_ref().and_then(|a| {
                        crate::runtime::anchor_index_live_in(&tree.nodes, key_index, i, a, &exiting)
                    });
                    let owner_dep = tree.nodes[i].portal_owner_path().and_then(|owner| {
                        tree.index_of_path(owner).filter(|&j| j != i && !exiting(j) && !tree.is_descendant(j, i))
                    });
                    for j in anchor_dep.into_iter().chain(owner_dep) {
                        if (pass_of(j, &self.order_lifted_pos), self.order_base_rank[j]) > (pass_of(i, &self.order_lifted_pos), self.order_base_rank[i]) {
                            if self.order_lifted_pos[i] == 0 {
                                self.lifted_anchors.push(i);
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
                    let Some(p) = tree.nodes[u].parent() else { continue };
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
                self.order_lifted.extend((0..n).filter(|&i| lifted_pos[i] != 0));
                self.order_lifted.sort_unstable_by_key(|&i| lifted_pos[i]);
                self.lifted_anchors.sort_unstable();
                self.lifted_anchors.dedup();
            }
        }
        self.layer_paint_order.clear();
        for top in std::iter::once(None).chain(self.order_lifted.iter().map(|&r| Some(r))) {
            let mut i = top.unwrap_or(self.order_first[0]);
            while i < n {
                // A flying, raised or lifted-anchor subtree paints in its own pass, not where the tree reaches it.
                if top == Some(i) || self.order_lifted_pos.get(i).copied().unwrap_or(0) == 0 {
                    self.layer_paint_order.push(i);
                    if self.order_first[i + 1] < n {
                        i = self.order_first[i + 1];
                        continue;
                    }
                }
                loop {
                    if top == Some(i) {
                        i = n;
                        break;
                    }
                    if self.order_next[i] < n {
                        i = self.order_next[i];
                        break;
                    }
                    match tree.nodes[i].parent() {
                        Some(parent) => i = parent,
                        None => {
                            i = n;
                            break;
                        }
                    }
                }
            }
        }
        if self.layer_paint_order.iter().copied().eq(0..n) {
            self.layer_paint_order.clear();
            self.lifted_anchors.clear();
        }
    }
}

fn move_before(first: &mut [usize], next: &mut [usize], parent: usize, e: usize, s: usize, n: usize) {
    if e == s || next[e] == s {
        return;
    }
    let (mut prev_e, mut prev_s) = (None, None);
    let (mut found_e, mut found_s) = (false, false);
    let (mut prev, mut cur) = (None, first[parent]);
    while cur < n {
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
        cur = next[cur];
    }
    if !found_e || !found_s {
        return;
    }
    let after_e = next[e];
    match prev_e {
        Some(pe) => next[pe] = after_e,
        None => first[parent] = after_e,
    }
    next[e] = s;
    match prev_s {
        Some(ps) => next[ps] = e,
        None => first[parent] = e,
    }
}

fn place_exit_slots(
    first: &mut [usize],
    next: &mut [usize],
    tree: &types::TreeState,
    n: usize,
    rank: &impl Fn(usize) -> (i32, u8),
) {
    let mut placed: Vec<(usize, usize)> = Vec::with_capacity(tree.exit_slots.len());
    for (&exit_id, &before_id) in &tree.exit_slots {
        let Some(&e) = tree.node_index.get(&exit_id) else { continue };
        let Some(&s) = tree.node_index.get(&before_id) else { continue };
        if e >= n || s >= n || e == s || tree.nodes[e].parent() != tree.nodes[s].parent() {
            continue;
        }
        if (tree.has_sticky || tree.has_paint_order) && rank(e) != rank(s) {
            continue;
        }
        placed.push((e, s));
    }
    if placed.is_empty() {
        return;
    }
    placed.sort_unstable_by_key(|&(e, _)| e);
    if placed.len() <= 8 {
        for (e, s) in placed {
            let parent = tree.nodes[e].parent().map_or(0, |p| p + 1);
            move_before(first, next, parent, e, s, n);
        }
        return;
    }
    let mut prev = vec![n; n];
    for &head in first.iter().take(n + 1) {
        let mut cur = head;
        while cur < n {
            let nxt = next[cur];
            if nxt < n {
                prev[nxt] = cur;
            }
            cur = nxt;
        }
    }
    for (e, s) in placed {
        if next[e] == s {
            continue;
        }
        let parent = tree.nodes[e].parent().map_or(0, |p| p + 1);
        let pe = prev[e];
        let ae = next[e];
        if pe < n { next[pe] = ae; } else { first[parent] = ae; }
        if ae < n { prev[ae] = pe; }
        let ps = prev[s];
        next[e] = s;
        prev[e] = ps;
        prev[s] = e;
        if ps < n { next[ps] = e; } else { first[parent] = e; }
    }
}

#[cfg(test)]
#[path = "layer_order_tests.rs"]
mod tests;
