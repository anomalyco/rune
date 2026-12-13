//! Outermost-first lexicographic pre-order keys (`TreeOrder`) and multi-list selection span /
//! between-hash helpers across sibling and nested virtual lists.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use super::EndRef;
use crate::el::virtual_list::VirtualList;
use crate::runtime::RuntimeCore;

const INLINE_STEPS: usize = 4;

/// One level in an outermost-first lexicographic pre-order path through mounted nodes and
/// virtual-list logical rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OrderStep(pub(crate) usize, pub(crate) usize);

impl OrderStep {
    /// Mounted node `i` outside (or before the rows of) any virtual list at this level.
    #[inline]
    pub(crate) const fn node(i: usize) -> Self {
        Self(i * 2, 0)
    }

    /// Logical row `row_index` of the virtual list mounted at `list_node`.
    #[inline]
    pub(crate) const fn virtual_row(list_node: usize, row_index: usize) -> Self {
        Self(list_node * 2 + 1, row_index)
    }

    /// Pre-order leaf ordinal `order_in_row` inside an offscreen virtual row.
    #[inline]
    pub(crate) const fn offscreen_leaf(order_in_row: usize) -> Self {
        Self(order_in_row, 0)
    }
}

/// Outermost-first lexicographic pre-order key for any mounted or offscreen selectable text,
/// remaining strictly monotonic across arbitrarily nested and sibling virtual lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeOrder {
    inline: [OrderStep; INLINE_STEPS],
    len: usize,
    extra: Option<Box<[OrderStep]>>,
}

impl TreeOrder {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[OrderStep] {
        match &self.extra {
            Some(b) => b,
            None => &self.inline[..self.len],
        }
    }

    /// Builds a `TreeOrder` for an offscreen text at `order_in_row` inside row `row_index` of
    /// `list_node`, given `list_node`'s outer virtual-row ancestor steps `anc`.
    pub(crate) fn with_row_leaf(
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
    pub(crate) fn with_leaf_order(&self, order_in_row: usize) -> Self {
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
    pub(crate) fn row_min(anc: &[OrderStep], list_node: usize, row_index: usize) -> Self {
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
    pub(crate) fn row_max(anc: &[OrderStep], list_node: usize, row_index: usize) -> Self {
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

impl RuntimeCore {
    /// Outermost-first virtual-row steps enclosing `node` (excluding `node` itself).
    pub(super) fn list_ancestor_steps(&self, node: usize) -> Vec<OrderStep> {
        let mut steps = Vec::new();
        if node >= self.tree.nodes.len() {
            return steps;
        }
        let mut cur = node;
        while let Some(p) = self.tree.nodes[cur].parent() {
            if let Some(v) = self.commit.virtuals.get(self.tree.nodes[p].path.as_str()) {
                let row_index = self.tree.nodes[cur]
                    .key
                    .as_deref()
                    .and_then(|k| v.index_of(k))
                    .unwrap_or(0);
                steps.push(OrderStep::virtual_row(p, row_index));
            }
            cur = p;
        }
        steps.reverse();
        steps
    }

    fn build_tree_order(
        &self,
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
        if start_node < self.tree.nodes.len() {
            let mut cur = start_node;
            while let Some(p) = self.tree.nodes[cur].parent() {
                if let Some(v) = self.commit.virtuals.get(self.tree.nodes[p].path.as_str()) {
                    let row_index = self.tree.nodes[cur]
                        .key
                        .as_deref()
                        .and_then(|k| v.index_of(k))
                        .unwrap_or(0);
                    push(OrderStep::virtual_row(p, row_index));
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

    /// Canonical outermost-first lexicographic pre-order key for any mounted or offscreen
    /// selectable text across arbitrarily nested and sibling virtual lists.
    pub(crate) fn tree_order(&self, end: EndRef) -> TreeOrder {
        match end {
            EndRef::Mounted(i) => self.build_tree_order(i, OrderStep::node(i), None),
            EndRef::Offscreen(vi, ti) => {
                let t = self.offscreen_text(vi, ti);
                let list_node = self.selection_live(&t.list_path).unwrap_or(0);
                let row_index = self.commit.virtuals.get(&t.list_path)
                    .and_then(|v| v.index_of(&t.row_key))
                    .unwrap_or(t.row_index);
                self.build_tree_order(
                    list_node,
                    OrderStep::virtual_row(list_node, row_index),
                    Some(OrderStep::offscreen_leaf(t.order_in_row)),
                )
            }
        }
    }

    /// True when `ord` lies inside the virtual list mounted at `list_node`.
    pub(super) fn ord_in_list(&self, ord: &TreeOrder, list_node: usize) -> bool {
        let anc = self.list_ancestor_steps(list_node);
        let s = ord.as_slice();
        s.len() > anc.len() && s[..anc.len()] == anc[..] && s[anc.len()].0 == list_node * 2 + 1
    }

    /// Inclusive logical row range `(r0, r1)` of the virtual list `v` mounted at `list_node`
    /// that intersects `[first_ord, last_ord]`.
    pub(super) fn list_row_span_in_range(
        &self,
        list_node: usize,
        v: &VirtualList,
        first_ord: &TreeOrder,
        last_ord: &TreeOrder,
    ) -> Option<(usize, usize)> {
        if v.keys.is_empty() {
            return None;
        }
        let anc = self.list_ancestor_steps(list_node);
        let min_ord = TreeOrder::row_min(&anc, list_node, 0);
        let max_ord = TreeOrder::row_max(&anc, list_node, v.keys.len() - 1);
        if last_ord < &min_ord || first_ord > &max_ord {
            return None;
        }
        let d = anc.len();
        let slot = list_node * 2 + 1;
        let in_list = |ord: &TreeOrder| {
            let s = ord.as_slice();
            s.len() > d && s[..d] == anc[..] && s[d].0 == slot
        };
        let last_idx = v.keys.len() - 1;
        let r0 = if in_list(first_ord) { first_ord.as_slice()[d].1.min(last_idx) } else { 0 };
        let r1 = if in_list(last_ord) { last_ord.as_slice()[d].1.min(last_idx) } else { last_idx };
        (r0 <= r1).then_some((r0, r1))
    }

    /// All top-level (non-descendant) live virtual lists crossed by `[first_ord, last_ord]`
    /// (spanning multiple rows or entered/exited from outside), sorted in ascending pre-order by
    /// `list_node`. Nested lists inside an already-crossed outer list are omitted so scrolling the
    /// outer row offscreen never invalidates `between_hash_ends`.
    pub(super) fn top_level_crossed_virtuals(
        &self,
        first_ord: &TreeOrder,
        last_ord: &TreeOrder,
    ) -> Vec<(String, usize, usize, usize)> {
        let mut all = Vec::new();
        for (lp, v) in &self.commit.virtuals {
            if v.keys.is_empty() {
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
            all.sort_unstable_by_key(|(_, ln, _, _)| *ln);
            let mut filtered: Vec<(String, usize, usize, usize)> = Vec::with_capacity(all.len());
            for item in all {
                if filtered.last().is_some_and(|&(_, outer_ln, _, _)| self.tree.is_descendant(item.1, outer_ln)) {
                    continue;
                }
                filtered.push(item);
            }
            filtered
        } else {
            all
        }
    }

    /// Single flat crossed virtual list for incremental copy (`JobMode::VirtualSpan`), returning
    /// `None` when multiple sibling lists or a nested virtual list is crossed (so incremental copy
    /// delegates cleanly to multi-list `collect_virtual_selection`).
    pub(super) fn is_cross_row_virtual(&self, h: EndRef, f: EndRef) -> Option<(String, usize, usize)> {
        let (first, last) = if self.tree_order(h) <= self.tree_order(f) { (h, f) } else { (f, h) };
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
        if crossed.len() != 1 {
            return None;
        }
        let (list_path, ln, r0, r1) = crossed.into_iter().next()?;
        let has_nested = self.commit.virtuals.keys().any(|other| {
            other != &list_path
                && self.selection_live(other).is_some_and(|on| self.tree.is_descendant(on, ln))
        });
        if has_nested {
            return None;
        }
        Some((list_path, r0, r1))
    }

    /// Hashes all selectable group content strictly between `h` and `f`, handling mounted siblings
    /// and any number of crossed sibling or nested virtual lists.
    pub(crate) fn between_hash_ends(&self, h: EndRef, f: EndRef) -> u64 {
        let mut hasher = rustc_hash::FxHasher::default();
        let Some(g_path) = self.end_group_path(h).filter(|_| h != f) else {
            return hasher.finish();
        };
        let (first, last) = if self.tree_order(h) < self.tree_order(f) { (h, f) } else { (f, h) };
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
        if !crossed.is_empty() {
            if let Some(g) = self.selection_live(g_path) {
                let g_end = self.tree.subtree_end(g);
                for j in (g + 1..=g_end)
                    .filter(|&j| !crossed.iter().any(|&(_, ln, ..)| self.tree.is_descendant(j, ln)) && self.member(j, g))
                {
                    let ord = self.tree_order(EndRef::Mounted(j));
                    if ord > first_ord && ord < last_ord {
                        (&self.tree.nodes[j].path, self.content_of(j)).hash(&mut hasher);
                    }
                }
            }
            let multi = crossed.len() > 1;
            for (list_path, _, r0, r1) in &crossed {
                if let Some(v) = self.commit.virtuals.get(list_path) && *r1 < v.keys.len() {
                    if multi {
                        list_path.as_str().hash(&mut hasher);
                    }
                    v.keys[*r0..=*r1].hash(&mut hasher);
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
                    for j in (i0 + 1..i1).filter(|&j| self.member(j, g)) {
                        (&self.tree.nodes[j].path, self.content_of(j)).hash(&mut hasher);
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