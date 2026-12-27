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
        // Reuse `lifted_anchors` (cleared before the lifted-pass section below) to hold one sticky
        // slot per `(parent_bucket, paint_order)` that has a sticky direct child, sorted by that
        // key. Overlay siblings only lift to rank 257 over a sticky sibling in the same parent and
        // `paint_order` band, so a sticky node elsewhere never reorders unrelated siblings.
        let sticky_key = |i: usize| -> (usize, i32) {
            let parent = tree.parent_of(i).map_or(0, |p| p + 1);
            let paint_order = if tree.has_paint_order { i32::from(tree.node(i).vis.paint_order) } else { 0 };
            (parent, paint_order)
        };
        self.lifted_anchors.clear();
        if tree.has_sticky {
            for (i, _) in tree.walk_nodes() {
                if sticky_of(i) {
                    self.lifted_anchors.push(i as u32);
                }
            }
            if self.lifted_anchors.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut self.lifted_anchors, |&a, &b| {
                    sticky_key(a as usize) < sticky_key(b as usize)
                });
                self.lifted_anchors.dedup_by_key(|s| sticky_key(*s as usize));
            }
        }
        let sticky_bands: &[u32] = &self.lifted_anchors;
        // Siblings paint by `El::paint_order`, then (within a parent and `paint_order` band with a
        // sticky child) sticky ones over the rows they're stuck over and anchored overlays, modals,
        // and portals over both.
        let rank = |i: usize| {
            let nd = tree.node(i);
            let paint_order = if tree.has_paint_order { i32::from(nd.vis.paint_order) } else { 0 };
            let place: u16 = if sticky_bands.is_empty() {
                0
            } else if (tree.has_above && nd.above.is_some())
                || nd.handlers.get().is_some_and(|h| h.modal.is_some())
                || (tree.has_portal && nd.portal_meta().is_some())
            {
                let parent = tree.parent_of(i).map_or(0, |p| p + 1);
                if sticky_bands
                    .binary_search_by_key(&(parent, paint_order), |&s| sticky_key(s as usize))
                    .is_ok()
                {
                    257
                } else {
                    0
                }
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
            place_exit_slots(
                &mut self.order_first,
                &mut self.order_next,
                tree,
                n,
                &rank,
                &mut self.order_lifted,
                &mut self.order_lifted_pos,
                &mut self.order_base_rank,
                &mut self.order_above,
            );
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
        if self.order_lifted.len() > 1 {
            rune_core::sort::sort_u32(&mut self.order_lifted);
            self.order_lifted.dedup();
        }
        let has_deps = tree.has_above || tree.has_portal;
        if self.order_lifted.len() > 1 || has_deps {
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
        }
        if self.order_lifted.len() > 1 {
            // Stable `SlotId`s reflect allocation/recycling order, not tree order; sort lifted
            // slots by base paint rank (preorder with `paint_order`, sticky, and exiting slots
            // already placed) before assigning passes.
            let base_rank = &self.order_base_rank;
            rune_core::sort::small_sort_unstable_by(&mut self.order_lifted, |&a, &b| {
                (base_rank[a as usize], a) < (base_rank[b as usize], b)
            });
        }
        self.lifted_anchors.clear();
        self.order_lifted_pos.clear();
        if !self.order_lifted.is_empty() || has_deps {
            self.order_lifted_pos.resize(n, 0);
        }
        let mut next_pass = 1u32;
        for &r in &self.order_lifted {
            self.order_lifted_pos[r as usize] = next_pass;
            next_pass += 1;
        }
        if has_deps {
            // An anchored overlay whose anchor paints after it (either mounted later in tree order,
            // such as a select portal built before its dialog, or inside a `.raise()`/flying
            // subtree) must paint after its anchor so `drawn[anchor]` is populated and the overlay
            // draws and hit-tests above it.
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
                let mut added_lifted = false;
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
                                self.order_lifted.push(i_u32);
                                added_lifted = true;
                            }
                            self.order_lifted_pos[i] = next_pass;
                            next_pass += 1;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
                if added_lifted && self.order_lifted.len() > 1 {
                    let base_rank = &self.order_base_rank;
                    rune_core::sort::small_sort_unstable_by(&mut self.order_lifted, |&a, &b| {
                        (base_rank[a as usize], a) < (base_rank[b as usize], b)
                    });
                }
                // Keep any lifted node after every lifted ancestor so `inh_scratch[parent]` is
                // populated before the lifted child paints. Walk in base paint-rank (preorder)
                // order so sibling lifted descendants preserve tree order instead of raw `SlotId`
                // order and lifted ancestors advance before their descendants.
                for &u_u32 in &self.order_lifted {
                    let u = u_u32 as usize;
                    let Some(p) = tree.parent_of(u) else { continue };
                    if pass_of(p, &self.order_lifted_pos) > self.order_lifted_pos[u] {
                        self.order_lifted_pos[u] = next_pass;
                        next_pass += 1;
                    }
                }
            }
            if self.order_lifted.len() > 1 {
                let lifted_pos = &self.order_lifted_pos;
                rune_core::sort::small_sort_unstable_by(&mut self.order_lifted, |&a, &b| {
                    lifted_pos[a as usize] < lifted_pos[b as usize]
                });
            }
            if self.lifted_anchors.len() > 1 {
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

const EXIT_CYCLE: u32 = u32::MAX;
const EXIT_UNVISITED: u32 = u32::MAX - 1;
const EXIT_VISITING: u32 = u32::MAX - 2;

/// Sorts `chunks` (`[exit_slot, before_slot]`) by `(ex_rank(e), e, s)` (first index in `ex`,
/// `u32::MAX` if absent) and writes the exact anchor-first emission permutation into `order`.
///
/// An empty `order` means the identity sequence `0..chunks.len()` already matches the
/// pass-round schedule (all items resolve in round 0 or all belong to/depend on cycles).
///
/// Preconditions: `chunks.len() > 1`, every `[e, s]` satisfies `e < n` and `s < n`.
/// Postcondition: `table` has length `n` and every entry equals `NONE`.
fn order_exit_pairs(
    chunks: &mut [[u32; 2]],
    ex: &[usize],
    n: usize,
    round: &mut Vec<u32>,
    table: &mut Vec<u32>,
    order: &mut Vec<u32>,
) {
    let m = chunks.len();
    debug_assert!(m > 1);
    assert!(m <= EXIT_VISITING as usize, "exit slot count exceeds u32::MAX - 2 ({m})");
    table.clear();
    table.resize(n, NONE);
    // Preserve first occurrence in `ex`, matching `ex.iter().position(|&s| s == e)`.
    for (pos, &slot) in ex.iter().take(NONE as usize).enumerate() {
        if slot < n && table[slot] == NONE {
            table[slot] = pos as u32;
        }
    }
    rune_core::sort::small_sort_unstable_by(chunks, |a, b| {
        (table[a[0] as usize], a[0], a[1]) < (table[b[0] as usize], b[0], b[1])
    });
    for &slot in ex.iter().take(NONE as usize) {
        if slot < n {
            table[slot] = NONE;
        }
    }

    // Order chained anchors (`b -> c`, `c -> d`) anchor-first (`c -> d` before `b -> c`)
    // while keeping independent same-anchor pairs (`b -> d`, `c -> d`) in `exiting_slots` order.
    let mut has_dup_e = false;
    for (idx, chunk) in chunks.iter().enumerate() {
        let eu = chunk[0] as usize;
        debug_assert!(eu < n && (chunk[1] as usize) < n);
        if table[eu] == NONE {
            table[eu] = idx as u32;
        } else {
            has_dup_e = true;
        }
    }
    if has_dup_e {
        for chunk in chunks.iter() {
            table[chunk[0] as usize] = NONE;
        }
        order_exit_pairs_with_dups(chunks, round, order);
        return;
    }

    // With distinct `e`, each item `u` has at most one blocker `v = table[s_u]`. In the
    // left-to-right fixed-point scan, `u` emits on pass `round[v] + u32::from(v > u)` (or `0`
    // when unblocked, and `EXIT_CYCLE` for cycles and nodes blocked by a cycle).
    round.clear();
    round.resize(m, EXIT_UNVISITED);
    order.clear();
    order.reserve(m);
    let mut max_round = 0u32;
    let mut has_acyclic = false;
    let mut has_cycle = false;
    for start in 0..m {
        if round[start] != EXIT_UNVISITED {
            continue;
        }
        let mut child = start as u32;
        let mut child_round = loop {
            let cu = child as usize;
            let state = round[cu];
            if state == EXIT_VISITING {
                break EXIT_CYCLE;
            }
            if state != EXIT_UNVISITED {
                break state;
            }
            let dep = table[chunks[cu][1] as usize];
            if dep == NONE {
                round[cu] = 0;
                has_acyclic = true;
                break 0;
            }
            round[cu] = EXIT_VISITING;
            order.push(child);
            child = dep;
        };
        if child_round == EXIT_CYCLE {
            has_cycle = true;
            while let Some(u) = order.pop() {
                round[u as usize] = EXIT_CYCLE;
            }
        } else {
            while let Some(u) = order.pop() {
                child_round += u32::from(child > u);
                round[u as usize] = child_round;
                max_round = max_round.max(child_round);
                child = u;
            }
        }
    }
    for chunk in chunks.iter() {
        table[chunk[0] as usize] = NONE;
    }
    if !has_acyclic || (max_round == 0 && !has_cycle) {
        debug_assert!(order.is_empty());
        return;
    }

    // Stable counting sort of `0..m` by `(round[u], u)`, placing `EXIT_CYCLE` items last in
    // ascending index order. Distinct `e < n` implies `max_round + 1 <= m <= n == table.len()`.
    let num_buckets = (max_round as usize) + 1;
    table[..num_buckets].fill(0);
    for &r in round.iter() {
        if r != EXIT_CYCLE {
            table[r as usize] += 1;
        }
    }
    let mut offset = 0u32;
    for slot in &mut table[..num_buckets] {
        let count = *slot;
        *slot = offset;
        offset += count;
    }
    order.resize(m, 0);
    let mut cycle_pos = offset as usize;
    for (idx, &r) in round.iter().enumerate() {
        let dst = if r == EXIT_CYCLE {
            let pos = cycle_pos;
            cycle_pos += 1;
            pos
        } else {
            let bucket = r as usize;
            let pos = table[bucket] as usize;
            table[bucket] = (pos + 1) as u32;
            pos
        };
        order[dst] = idx as u32;
    }
    debug_assert_eq!(cycle_pos, m);
    table[..num_buckets].fill(NONE);
}

#[cold]
#[inline(never)]
fn order_exit_pairs_with_dups(chunks: &[[u32; 2]], done: &mut Vec<u32>, order: &mut Vec<u32>) {
    let m = chunks.len();
    done.clear();
    done.resize(m, 0);
    order.clear();
    order.reserve(m);
    for _ in 0..m {
        let mut progressed = false;
        for idx in 0..m {
            if done[idx] != 0 {
                continue;
            }
            let s = chunks[idx][1];
            let blocked = chunks
                .iter()
                .zip(done.iter())
                .any(|(item, d)| *d == 0 && item[0] == s);
            if !blocked {
                done[idx] = 1;
                order.push(idx as u32);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    for (idx, &d) in done.iter().enumerate() {
        if d == 0 {
            order.push(idx as u32);
        }
    }
}

fn place_exit_slots(
    first: &mut [u32],
    next: &mut [u32],
    tree: &types::TreeState,
    n: usize,
    rank: &impl Fn(usize) -> (i32, u16),
    pairs: &mut Vec<u32>,
    round: &mut Vec<u32>,
    table: &mut Vec<u32>,
    order: &mut Vec<u32>,
) {
    pairs.clear();
    round.clear();
    table.clear();
    order.clear();
    pairs.reserve(tree.exit_slots.len().saturating_mul(2));
    for (&exit_id, &before_id) in &tree.exit_slots {
        let Some(e) = tree.slot_of_id(exit_id) else { continue };
        let Some(s) = tree.slot_of_id(before_id) else { continue };
        if e >= n || s >= n || e == s || tree.parent_of(e) != tree.parent_of(s) {
            continue;
        }
        if (tree.has_sticky || tree.has_paint_order) && rank(e) != rank(s) {
            continue;
        }
        pairs.push(e as u32);
        pairs.push(s as u32);
    }
    let m = pairs.len() / 2;
    if m == 0 {
        return;
    }
    if m > 1 {
        let chunks = pairs.as_chunks_mut::<2>().0;
        order_exit_pairs(chunks, tree.exiting_slots_slice(), n, round, table, order);
    }
    let chunks = pairs.as_chunks::<2>().0;
    if m <= 8 {
        if order.is_empty() {
            for item in chunks {
                let parent = tree.parent_of(item[0] as usize).map_or(0, |p| p + 1);
                move_before(first, next, parent, item[0], item[1]);
            }
        } else {
            for &idx in order.iter() {
                let item = chunks[idx as usize];
                let parent = tree.parent_of(item[0] as usize).map_or(0, |p| p + 1);
                move_before(first, next, parent, item[0], item[1]);
            }
        }
    } else {
        for &head in first.iter().take(n + 1) {
            let mut cur = head;
            while cur != NONE {
                let nxt = next[cur as usize];
                if nxt != NONE {
                    table[nxt as usize] = cur;
                }
                cur = nxt;
            }
        }
        let mut splice_before = |e: u32, s: u32| {
            let (eu, su) = (e as usize, s as usize);
            if next[eu] == s {
                return;
            }
            let parent = tree.parent_of(eu).map_or(0, |p| p + 1);
            let pe = table[eu];
            let ae = next[eu];
            if pe != NONE { next[pe as usize] = ae; } else { first[parent] = ae; }
            if ae != NONE { table[ae as usize] = pe; }
            let ps = table[su];
            next[eu] = s;
            table[eu] = ps;
            table[su] = e;
            if ps != NONE { next[ps as usize] = e; } else { first[parent] = e; }
        };
        if order.is_empty() {
            for item in chunks {
                splice_before(item[0], item[1]);
            }
        } else {
            for &idx in order.iter() {
                let item = chunks[idx as usize];
                splice_before(item[0], item[1]);
            }
        }
    }
    pairs.clear();
    round.clear();
    table.clear();
    order.clear();
}

#[cfg(test)]
#[path = "layer_order_fast_tests.rs"]
mod layer_order_fast_tests;
