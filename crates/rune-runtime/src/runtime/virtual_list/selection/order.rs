//! Outermost-first lexicographic pre-order keys (`TreeOrder`) and multi-list selection span /
//! between-hash helpers across sibling and nested virtual lists.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::ops::ControlFlow;

use rune_core::tls::thread_local;

use super::EndRef;
use crate::el::virtual_list::VirtualList;
use crate::runtime::rest::{register_thread_rest_hook, register_thread_trim_hook};
use crate::runtime::types::TreeState;
use crate::runtime::{Node, RuntimeCore};

const INLINE_STEPS: usize = 4;

/// Compares two committed slots in DFS pre-order using [`TreeState`]'s intrusive topology links
/// (falling back to slot order only across disconnected roots).
pub(crate) fn preorder_cmp(tree: &TreeState, a: usize, b: usize) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let n = tree.live_len();
    let depth = |mut s: usize| -> usize {
        let mut d = 0usize;
        while d < n
            && let Some(p) = tree.parent_of(s).filter(|&p| p != s)
        {
            d += 1;
            s = p;
        }
        d
    };
    let (da0, db0) = (depth(a), depth(b));
    let (mut da, mut db) = (da0, db0);
    let (mut ca, mut cb) = (a, b);
    while da > db {
        let Some(p) = tree.parent_of(ca) else { return ca.cmp(&cb) };
        ca = p;
        da -= 1;
    }
    while db > da {
        let Some(p) = tree.parent_of(cb) else { return ca.cmp(&cb) };
        cb = p;
        db -= 1;
    }
    if ca == cb {
        return da0.cmp(&db0);
    }
    for _ in 0..da {
        let (Some(pa), Some(pb)) = (tree.parent_of(ca), tree.parent_of(cb)) else {
            break;
        };
        if pa == pb {
            let (mut fa, mut fb) = (tree.next_sibling(ca), tree.next_sibling(cb));
            while let (Some(na), Some(nb)) = (fa, fb) {
                if na == cb {
                    return Ordering::Less;
                }
                if nb == ca {
                    return Ordering::Greater;
                }
                fa = tree.next_sibling(na);
                fb = tree.next_sibling(nb);
            }
            return if fa.is_none() { Ordering::Greater } else { Ordering::Less };
        }
        ca = pa;
        cb = pb;
    }
    ca.cmp(&cb)
}

/// Whether `slot` comes strictly after `root`'s entire subtree in DFS pre-order.
#[inline]
pub(crate) fn is_after_subtree(tree: &TreeState, slot: usize, root: usize) -> bool {
    !tree.contains_descendant(root, slot) && preorder_cmp(tree, slot, root).is_gt()
}

/// Next slot in `root`'s pre-order walk after skipping `cur`'s entire subtree (`cur` in `root`).
#[inline]
pub(crate) fn next_after_in_subtree(tree: &TreeState, root: usize, mut cur: usize) -> Option<usize> {
    while cur != root {
        if let Some(sib) = tree.next_sibling(cur) {
            return Some(sib);
        }
        cur = tree.parent_of(cur)?;
    }
    None
}

/// Next slot after `cur` in `root`'s pre-order walk, staying strictly inside `root`'s subtree.
#[inline]
pub(crate) fn next_preorder_in_subtree(tree: &TreeState, root: usize, cur: usize) -> Option<usize> {
    tree.first_child(cur).or_else(|| next_after_in_subtree(tree, root, cur))
}

/// Stackless pre-order iterator from `start` through `end` (inclusive) within `root`'s subtree.
#[inline]
pub(crate) fn walk_preorder_inclusive(
    tree: &TreeState,
    root: usize,
    start: usize,
    end: usize,
) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(tree.contains_descendant(root, start).then_some(start), move |&cur| {
        (cur != end).then(|| next_preorder_in_subtree(tree, root, cur)).flatten()
    })
}

/// Stackless reverse pre-order walk of `root`'s subtree, stopping early on [`ControlFlow::Break`].
#[inline]
pub(crate) fn for_each_rev_preorder<T>(
    tree: &TreeState,
    root: usize,
    mut visit: impl FnMut(usize) -> ControlFlow<T>,
) -> Option<T> {
    let mut out = None;
    for_each_rev_preorder_dyn(tree, root, &mut |cur| match visit(cur) {
        ControlFlow::Break(v) => {
            out = Some(v);
            true
        }
        ControlFlow::Continue(()) => false,
    });
    out
}

#[inline(never)]
fn for_each_rev_preorder_dyn(
    tree: &TreeState,
    root: usize,
    visit: &mut dyn FnMut(usize) -> bool,
) -> bool {
    if tree.get_node(root).is_none() {
        return false;
    }
    let descend_right = |mut u: usize| -> usize {
        while let Some(c) = tree.last_child(u) {
            u = c;
        }
        u
    };
    let mut cur = descend_right(root);
    loop {
        if visit(cur) {
            return true;
        }
        if cur == root {
            return false;
        }
        cur = if let Some(prev) = tree.prev_sibling(cur) {
            descend_right(prev)
        } else if let Some(parent) = tree.parent_of(cur) {
            parent
        } else {
            return false;
        };
    }
}

/// One level in an outermost-first lexicographic pre-order path through mounted nodes and
/// virtual-list logical rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)] pub struct OrderStep(#[doc(hidden)] pub usize, #[doc(hidden)] pub usize);

impl OrderStep {
    /// Mounted node `i` outside (or before the rows of) any virtual list at this level.
    #[inline]
    #[doc(hidden)] pub const fn node(i: usize) -> Self {
        Self(i * 2, 0)
    }

    /// Logical row `row_index` of the virtual list mounted at `list_node`.
    #[inline]
    #[doc(hidden)] pub const fn virtual_row(list_node: usize, row_index: usize) -> Self {
        Self(list_node * 2 + 1, row_index)
    }

    /// Pre-order leaf ordinal `order_in_row` inside an offscreen virtual row.
    #[inline]
    #[doc(hidden)] pub const fn offscreen_leaf(order_in_row: usize) -> Self {
        Self(order_in_row, 0)
    }
}

/// Outermost-first lexicographic pre-order key for any mounted or offscreen selectable text,
/// remaining strictly monotonic across arbitrarily nested and sibling virtual lists.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TreeOrder {
    inline: [OrderStep; INLINE_STEPS],
    len: usize,
    extra: Option<Box<[OrderStep]>>,
}

impl TreeOrder {
    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[OrderStep] {
        match &self.extra {
            Some(b) => b,
            None => &self.inline[..self.len],
        }
    }

    /// Builds a `TreeOrder` for an offscreen text at `order_in_row` inside row `row_index` of
    /// `list_node`, given `list_node`'s outer virtual-row ancestor steps `anc`.
    #[doc(hidden)] pub fn with_row_leaf(
        anc: &[OrderStep],
        list_node: usize,
        row_index: usize,
        order_in_row: usize,
    ) -> Self {
        let total = anc.len() + 2;
        if total <= INLINE_STEPS {
            let mut inline = [OrderStep(0, 0); INLINE_STEPS];
            inline[..anc.len()].copy_from_slice(anc);
            inline[anc.len()] = OrderStep::virtual_row(list_node, row_index);
            inline[anc.len() + 1] = OrderStep::offscreen_leaf(order_in_row);
            Self { inline, len: total, extra: None }
        } else {
            let mut v = Vec::with_capacity(total);
            v.extend_from_slice(anc);
            v.push(OrderStep::virtual_row(list_node, row_index));
            v.push(OrderStep::offscreen_leaf(order_in_row));
            Self {
                inline: [OrderStep(0, 0); INLINE_STEPS],
                len: total,
                extra: Some(v.into_boxed_slice()),
            }
        }
    }

    /// Replaces the final offscreen leaf step in `self` with `order_in_row` (for siblings in the
    /// same offscreen row).
    #[doc(hidden)] pub fn with_leaf_order(&self, order_in_row: usize) -> Self {
        let mut next = self.clone();
        let last = next.len.saturating_sub(1);
        match &mut next.extra {
            Some(b) => {
                if let Some(slot) = b.get_mut(last) {
                    *slot = OrderStep::offscreen_leaf(order_in_row);
                }
            }
            None => {
                if next.len > 0 {
                    next.inline[last] = OrderStep::offscreen_leaf(order_in_row);
                }
            }
        }
        next
    }

    /// Lower bound strictly preceding every text inside row `row_index` of `list_node` and
    /// strictly following every text in rows `< row_index`.
    #[doc(hidden)] pub fn row_min(anc: &[OrderStep], list_node: usize, row_index: usize) -> Self {
        let total = anc.len() + 1;
        if total <= INLINE_STEPS {
            let mut inline = [OrderStep(0, 0); INLINE_STEPS];
            inline[..anc.len()].copy_from_slice(anc);
            inline[anc.len()] = OrderStep::virtual_row(list_node, row_index);
            Self { inline, len: total, extra: None }
        } else {
            let mut v = Vec::with_capacity(total);
            v.extend_from_slice(anc);
            v.push(OrderStep::virtual_row(list_node, row_index));
            Self {
                inline: [OrderStep(0, 0); INLINE_STEPS],
                len: total,
                extra: Some(v.into_boxed_slice()),
            }
        }
    }

    /// Upper bound strictly following every text inside row `row_index` of `list_node` and
    /// strictly preceding every text in rows `> row_index`.
    #[doc(hidden)] pub fn row_max(anc: &[OrderStep], list_node: usize, row_index: usize) -> Self {
        let total = anc.len() + 2;
        if total <= INLINE_STEPS {
            let mut inline = [OrderStep(0, 0); INLINE_STEPS];
            inline[..anc.len()].copy_from_slice(anc);
            inline[anc.len()] = OrderStep::virtual_row(list_node, row_index);
            inline[anc.len() + 1] = OrderStep(usize::MAX, usize::MAX);
            Self { inline, len: total, extra: None }
        } else {
            let mut v = Vec::with_capacity(total);
            v.extend_from_slice(anc);
            v.push(OrderStep::virtual_row(list_node, row_index));
            v.push(OrderStep(usize::MAX, usize::MAX));
            Self {
                inline: [OrderStep(0, 0); INLINE_STEPS],
                len: total,
                extra: Some(v.into_boxed_slice()),
            }
        }
    }
}

impl PartialOrd for TreeOrder {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TreeOrder {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_slice().cmp(other.as_slice())
    }
}

pub(crate) type PreorderRankKey = (u64, usize, usize, usize, bool);

pub(crate) const PREORDER_RANK_TRIM_CAP: usize = 4096;
pub(crate) const INVALID_PREORDER_RANK_KEY: PreorderRankKey = (u64::MAX, 0, 0, 0, false);

struct PreorderRankCache {
    key: PreorderRankKey,
    ranks: Vec<u32>,
}

thread_local! {
    static PREORDER_RANK_CACHE: RefCell<PreorderRankCache> = const {
        RefCell::new(PreorderRankCache { key: INVALID_PREORDER_RANK_KEY, ranks: Vec::new() })
    };
    static PREORDER_RANK_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn trim_preorder_rank_cache() {
    let evicted = PREORDER_RANK_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return None;
            };
            if cache.ranks.capacity() > PREORDER_RANK_TRIM_CAP {
                cache.key = INVALID_PREORDER_RANK_KEY;
                return Some(std::mem::take(&mut cache.ranks));
            }
            None
        })
        .ok()
        .flatten();
    drop(evicted);
}

fn release_preorder_rank_cache() {
    let evicted = PREORDER_RANK_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return None;
            };
            cache.key = INVALID_PREORDER_RANK_KEY;
            Some(std::mem::take(&mut cache.ranks))
        })
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_preorder_rank_hooks() {
    register_thread_trim_hook(trim_preorder_rank_cache);
    register_thread_rest_hook(release_preorder_rank_cache);
}

#[inline]
fn ensure_preorder_rank_hooks() {
    if !PREORDER_RANK_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_preorder_rank_hooks();
    }
}

#[cold]
#[inline(never)]
fn fallback_tree_order_rank(tree: &TreeState, slot: usize) -> usize {
    let cap = tree.slot_cap();
    let mut found = slot;
    for (rank, s) in tree.walk_present().chain(tree.exiting_slots()).enumerate() {
        if s < cap && s == slot {
            let r = rank as u32;
            found = if r != u32::MAX { r as usize } else { slot };
        }
    }
    found
}

fn cached_tree_order_rank(tree: &TreeState, slot: usize) -> usize {
    let synced = tree.topo_is_synced();
    if !synced {
        return slot;
    }
    let cap = tree.slot_cap();
    let key = (
        tree.nodes_gen(),
        cap,
        tree.storage_ptr(),
        tree.exiting_count(),
        synced,
    );
    ensure_preorder_rank_hooks();
    let cached = PREORDER_RANK_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return None;
            };
            if cache.key != key || cache.ranks.len() != cap {
                cache.key = INVALID_PREORDER_RANK_KEY;
                cache.ranks.clear();
                cache.ranks.resize(cap, u32::MAX);
                for (rank, s) in tree.walk_present().chain(tree.exiting_slots()).enumerate() {
                    if s < cap {
                        cache.ranks[s] = rank as u32;
                    }
                }
                cache.key = key;
            }
            Some(
                cache
                    .ranks
                    .get(slot)
                    .copied()
                    .filter(|&r| r != u32::MAX)
                    .map_or(slot, |r| r as usize),
            )
        })
        .ok()
        .flatten();
    cached.unwrap_or_else(|| fallback_tree_order_rank(tree, slot))
}

#[cfg(test)]
pub(crate) fn preorder_rank_for_test(tree: &TreeState, slot: usize) -> usize {
    cached_tree_order_rank(tree, slot)
}

#[cfg(test)]
pub(crate) fn preorder_rank_cache_stats() -> Option<(PreorderRankKey, usize, usize)> {
    PREORDER_RANK_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            Some((cache.key, cache.ranks.len(), cache.ranks.capacity()))
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(crate) fn seed_preorder_rank_cache_for_test(key: PreorderRankKey, ranks: Vec<u32>) {
    ensure_preorder_rank_hooks();
    let mut incoming = Some(ranks);
    let mut evicted = None;
    PREORDER_RANK_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut()
                && let Some(next) = incoming.take()
            {
                cache.key = key;
                evicted = Some(std::mem::replace(&mut cache.ranks, next));
            }
        })
        .ok();
    drop(evicted);
    drop(incoming);
}

#[cfg(test)]
pub(crate) fn with_preorder_rank_cache_borrowed_for_test<R>(f: impl FnOnce() -> R) -> Option<R> {
    PREORDER_RANK_CACHE
        .try_with(|cell| {
            let _held = cell.try_borrow_mut().ok()?;
            Some(f())
        })
        .ok()
        .flatten()
}

fn build_tree_order_with<'a>(
    virtuals: &crate::runtime::HashMap<String, VirtualList>,
    len: usize,
    node_at: impl Fn(usize) -> &'a Node,
    rank_of: impl Fn(usize) -> usize,
    start_node: usize,
    leaf_a: OrderStep,
    leaf_b: Option<OrderStep>,
) -> TreeOrder {
    let mut rev = [OrderStep(0, 0); INLINE_STEPS];
    let mut n = 0usize;
    let mut overflow: Option<Vec<OrderStep>> = None;
    let mut push = |step: OrderStep| {
        if let Some(v) = &mut overflow {
            v.push(step);
        } else if n < INLINE_STEPS {
            rev[n] = step;
            n += 1;
        } else {
            let mut v = Vec::with_capacity(INLINE_STEPS + 4);
            v.extend_from_slice(&rev);
            v.push(step);
            overflow = Some(v);
        }
    };
    if let Some(b) = leaf_b {
        push(b);
    }
    push(leaf_a);
    if start_node < len {
        let mut cur = start_node;
        while let Some(p) = node_at(cur).parent() {
            if let Some(v) = virtuals.get(node_at(p).path.as_str()) {
                let row_index = node_at(cur)
                    .key
                    .as_deref()
                    .and_then(|k| v.index_of(k))
                    .unwrap_or(0);
                push(OrderStep::virtual_row(rank_of(p), row_index));
            }
            cur = p;
        }
    }
    match overflow {
        Some(mut v) => {
            v.reverse();
            TreeOrder {
                inline: [OrderStep(0, 0); INLINE_STEPS],
                len: v.len(),
                extra: Some(v.into_boxed_slice()),
            }
        }
        None => {
            rev[..n].reverse();
            TreeOrder { inline: rev, len: n, extra: None }
        }
    }
}

impl RuntimeCore {
    /// Returns `slot`'s DFS pre-order rank in `self.tree` (present nodes before exiting nodes),
    /// falling back to `slot` only when `SlotTopo` is unsynced.
    #[inline]
    #[doc(hidden)] pub fn tree_order_rank(&self, slot: usize) -> usize {
        cached_tree_order_rank(&self.tree, slot)
    }

    /// Outermost-first virtual-row steps enclosing `node` (excluding `node` itself).
    #[doc(hidden)] pub fn list_ancestor_steps(&self, node: usize) -> Vec<OrderStep> {
        let mut steps = Vec::new();
        if !self.tree.is_alive(node) {
            return steps;
        }
        let mut cur = node;
        while let Some(p) = self.tree.node(cur).parent() {
            if let Some(v) = self.commit.virtuals.get(self.tree.node(p).path.as_str()) {
                let row_index = self.tree.node(cur)
                    .key
                    .as_deref()
                    .and_then(|k| v.index_of(k))
                    .unwrap_or(0);
                steps.push(OrderStep::virtual_row(self.tree_order_rank(p), row_index));
            }
            cur = p;
        }
        steps.reverse();
        steps
    }

    #[doc(hidden)] pub fn build_tree_order_in(
        &self,
        nodes: &[Node],
        start_node: usize,
        leaf_a: OrderStep,
        leaf_b: Option<OrderStep>,
    ) -> TreeOrder {
        build_tree_order_with(&self.commit.virtuals, nodes.len(), |i| &nodes[i], |i| i, start_node, leaf_a, leaf_b)
    }

    #[doc(hidden)] pub fn build_tree_order_in_tree(
        &self,
        start_node: usize,
        leaf_a: OrderStep,
        leaf_b: Option<OrderStep>,
    ) -> TreeOrder {
        build_tree_order_with(&self.commit.virtuals, self.tree.slot_cap(), |s| self.tree.node(s), |s| self.tree_order_rank(s), start_node, leaf_a, leaf_b)
    }

    /// Canonical outermost-first lexicographic pre-order key for any mounted or offscreen
    /// selectable text across arbitrarily nested and sibling virtual lists.
    #[doc(hidden)] pub fn tree_order(&self, end: EndRef) -> TreeOrder {
        match end {
            EndRef::Mounted(i) => {
                let ri = self.tree_order_rank(i);
                build_tree_order_with(&self.commit.virtuals, self.tree.slot_cap(), |s| self.tree.node(s), |s| self.tree_order_rank(s), i, OrderStep::node(ri), None)
            }
            EndRef::Offscreen(vi, ti) => {
                let t = self.offscreen_text(vi, ti);
                let list_node = self.selection_live(&t.list_path).unwrap_or(0);
                let row_index = self.commit.virtuals.get(&t.list_path)
                    .and_then(|v| v.index_of(&t.row_key))
                    .unwrap_or(t.row_index);
                build_tree_order_with(
                    &self.commit.virtuals,
                    self.tree.slot_cap(),
                    |s| self.tree.node(s),
                    |s| self.tree_order_rank(s),
                    list_node,
                    OrderStep::virtual_row(self.tree_order_rank(list_node), row_index),
                    Some(OrderStep::offscreen_leaf(t.order_in_row)),
                )
            }
        }
    }

    /// True when `ord` lies inside the virtual list mounted at `list_node`.
    #[doc(hidden)] pub fn ord_in_list(&self, ord: &TreeOrder, list_node: usize) -> bool {
        let anc = self.list_ancestor_steps(list_node);
        let s = ord.as_slice();
        s.len() > anc.len() && s[..anc.len()] == anc[..] && s[anc.len()].0 == self.tree_order_rank(list_node) * 2 + 1
    }

    /// Inclusive logical row range `(r0, r1)` of the virtual list `v` mounted at `list_node`
    /// that intersects `[first_ord, last_ord]`.
    #[doc(hidden)] pub fn list_row_span_in_range(
        &self,
        list_node: usize,
        v: &VirtualList,
        first_ord: &TreeOrder,
        last_ord: &TreeOrder,
    ) -> Option<(usize, usize)> {
        let len = v.logical_item_count();
        if len == 0 {
            return None;
        }
        let anc = self.list_ancestor_steps(list_node);
        let list_rank = self.tree_order_rank(list_node);
        let min_ord = TreeOrder::row_min(&anc, list_rank, 0);
        let max_ord = TreeOrder::row_max(&anc, list_rank, len - 1);
        if last_ord < &min_ord || first_ord > &max_ord {
            return None;
        }
        let d = anc.len();
        let slot = list_rank * 2 + 1;
        let in_list = |ord: &TreeOrder| {
            let s = ord.as_slice();
            s.len() > d && s[..d] == anc[..] && s[d].0 == slot
        };
        let last_idx = len - 1;
        let r0 = if in_list(first_ord) { first_ord.as_slice()[d].1.min(last_idx) } else { 0 };
        let r1 = if in_list(last_ord) { last_ord.as_slice()[d].1.min(last_idx) } else { last_idx };
        (r0 <= r1).then_some((r0, r1))
    }

    /// All top-level (non-descendant) live virtual lists crossed by `[first_ord, last_ord]`
    /// (spanning multiple rows or entered/exited from outside), sorted in ascending pre-order by
    /// `list_node`. Nested lists inside an already-crossed outer list are omitted so scrolling the
    /// outer row offscreen never invalidates `between_hash_ends`.
    #[doc(hidden)] pub fn top_level_crossed_virtuals(
        &self,
        first_ord: &TreeOrder,
        last_ord: &TreeOrder,
    ) -> Vec<(String, usize, usize, usize)> {
        let mut all = Vec::new();
        for (lp, v) in &self.commit.virtuals {
            if v.logical_item_count() == 0 {
                continue;
            }
            let Some(ln) = self.selection_live(lp) else { continue };
            let Some((r0, r1)) = self.list_row_span_in_range(ln, v, first_ord, last_ord) else {
                continue;
            };
            let crossed = r0 < r1
                || !self.ord_in_list(first_ord, ln)
                || !self.ord_in_list(last_ord, ln);
            if crossed {
                all.push((lp.clone(), ln, r0, r1));
            }
        }
        if all.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut all, |a, b| preorder_cmp(&self.tree, a.1, b.1).is_lt());
            let mut filtered: Vec<(String, usize, usize, usize)> = Vec::with_capacity(all.len());
            for item in all {
                if filtered.last().is_some_and(|&(_, outer_ln, _, _)| self.tree.contains_descendant(outer_ln, item.1)) {
                    continue;
                }
                filtered.push(item);
            }
            filtered
        } else {
            all
        }
    }


    /// Hashes all selectable group content strictly between `h` and `f`, handling mounted siblings
    /// and any number of crossed sibling or nested virtual lists.
    #[doc(hidden)] pub fn between_hash_ends(&self, h: EndRef, f: EndRef) -> u64 {
        let mut hasher = rune_core::fx::FxHasher::default();
        let Some(g_path) = self.end_group_path(h).filter(|_| h != f) else {
            return hasher.finish();
        };
        let (first, last) = if self.tree_order(h) < self.tree_order(f) { (h, f) } else { (f, h) };
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
        if !crossed.is_empty() {
            if let Some(g) = self.selection_live(g_path)
                && !crossed.iter().any(|&(_, ln, ..)| self.tree.contains_descendant(ln, g))
            {
                let mut cur = self.tree.walk_preorder_skip(g);
                cur.next();
                while let Some(j) = cur.next() {
                    if crossed.iter().any(|&(_, ln, ..)| j == ln) {
                        cur.skip_subtree(j);
                        continue;
                    }
                    if self.member(j, g) {
                        let ord = self.tree_order(EndRef::Mounted(j));
                        if ord > first_ord && ord < last_ord {
                            (&self.tree.node(j).path, self.content_of(j)).hash(&mut hasher);
                        }
                    }
                }
            }
            let multi = crossed.len() > 1;
            for (list_path, _, r0, r1) in &crossed {
                if let Some(v) = self.commit.virtuals.get(list_path) && *r1 < v.keys.len() {
                    if multi {
                        list_path.as_str().hash(&mut hasher);
                    }
                    v.hash_key_range(*r0..=*r1, &mut hasher);
                }
            }
            if let Some(rev) = self.virtual_document_copy_revision_for(first, last) {
                (true, rev).hash(&mut hasher);
            }
            return hasher.finish();
        }
        match (first, last) {
            (EndRef::Mounted(i0), EndRef::Mounted(i1)) => {
                if let Some(g) = self.group_of(i0) {
                    for j in walk_preorder_inclusive(&self.tree, g, i0, i1)
                        .skip(1)
                        .take_while(|&j| j != i1)
                        .filter(|&j| self.member(j, g))
                    {
                        (&self.tree.node(j).path, self.content_of(j)).hash(&mut hasher);
                    }
                }
            }
            (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, ti1)) if vi0 == vi1 => {
                let (_, v) = self.commit.virtuals.iter().nth(vi0).unwrap();
                let texts = v.selection.pins.texts();
                let row_key = &texts[ti0].row_key;
                let (o0, o1) = (texts[ti0].order_in_row, texts[ti1].order_in_row);
                for t in texts {
                    if &t.row_key == row_key && t.order_in_row > o0 && t.order_in_row < o1 && t.group_path.as_deref() == Some(g_path) {
                        (&t.path, t.spec.content_str()).hash(&mut hasher);
                    }
                }
            }
            _ => {}
        }
        hasher.finish()
    }
}
