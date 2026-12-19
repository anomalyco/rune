//! Generation-tagged leaf storage ([`LeafGens`]) and `O(log N)` stale-range queries for
//! [`super::RowExtentIndex`].

use std::ops::Range;

use super::tree::{MAX_LEAF, Node, Run, sum_children, sum_runs};

/// Explicit state machine for per-run generations inside a leaf node.
///
/// Allocates zero heap memory when every run in the leaf belongs to the same generation (the
/// steady-state case before and after reconciliation) and collapses back to [`Self::Uniform`] as
/// soon as all runs in the leaf converge to one generation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LeafGens {
    /// Every run in this leaf shares a single generation (zero heap allocation).
    Uniform(u32),
    /// Per-run generations aligned 1:1 with `runs` while a leaf is partially reconciled.
    Mixed(Vec<u32>),
}

impl LeafGens {
    #[inline]
    #[doc(hidden)] pub fn get(&self, index: usize) -> u32 {
        match self {
            Self::Uniform(g) => *g,
            Self::Mixed(v) => v[index],
        }
    }

    #[inline]
    #[doc(hidden)] pub fn first(&self) -> u32 {
        match self {
            Self::Uniform(g) => *g,
            Self::Mixed(v) => v[0],
        }
    }

    #[inline]
    #[doc(hidden)] pub fn last(&self) -> u32 {
        match self {
            Self::Uniform(g) => *g,
            Self::Mixed(v) => v.last().copied().unwrap_or(0),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn collapse(&mut self) {
        if let Self::Mixed(v) = self
            && let Some(&first) = v.first()
            && v.iter().all(|&g| g == first)
        {
            *self = Self::Uniform(first);
        }
    }

    fn ensure_mixed(&mut self, len: usize) -> &mut Vec<u32> {
        if let Self::Uniform(g) = *self {
            *self = Self::Mixed(vec![g; len]);
        }
        let Self::Mixed(v) = self else { unreachable!() };
        v
    }

    #[inline]
    #[doc(hidden)] pub fn set(&mut self, len: usize, index: usize, generation: u32) {
        match self {
            Self::Uniform(g) if *g == generation => {}
            Self::Uniform(_) if len == 1 => *self = Self::Uniform(generation),
            Self::Uniform(_) => {
                let v = self.ensure_mixed(len);
                v[index] = generation;
            }
            Self::Mixed(v) => {
                v[index] = generation;
                self.collapse();
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, old_len: usize, index: usize, generation: u32) {
        match self {
            Self::Uniform(g) if *g == generation => {}
            Self::Uniform(_) => {
                let v = self.ensure_mixed(old_len);
                v.insert(index, generation);
            }
            Self::Mixed(v) => v.insert(index, generation),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn remove(&mut self, index: usize) {
        if let Self::Mixed(v) = self {
            v.remove(index);
            self.collapse();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn splice_two(&mut self, old_len: usize, index: usize, first: u32, second: u32) {
        match self {
            Self::Uniform(g) if *g == first && *g == second => {}
            Self::Uniform(_) => {
                let v = self.ensure_mixed(old_len);
                v.splice(index..index, [first, second]);
            }
            Self::Mixed(v) => {
                v.splice(index..index, [first, second]);
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn split_off(&mut self, mid: usize) -> Self {
        match self {
            Self::Uniform(g) => Self::Uniform(*g),
            Self::Mixed(v) => {
                let right = v.split_off(mid);
                if v.capacity() > MAX_LEAF {
                    v.shrink_to(MAX_LEAF);
                }
                self.collapse();
                let mut out = Self::Mixed(right);
                out.collapse();
                out
            }
        }
    }

    #[doc(hidden)] pub fn append_from(
        &mut self,
        self_len: usize,
        other: Self,
        other_len: usize,
        skip_first: bool,
    ) {
        let take = if skip_first {
            other_len.saturating_sub(1)
        } else {
            other_len
        };
        if take == 0 {
            return;
        }
        if self_len == 0 {
            *self = match other {
                Self::Uniform(g) => Self::Uniform(g),
                Self::Mixed(mut v) => {
                    if skip_first {
                        let collapsed = v
                            .get(1..)
                            .and_then(<[u32]>::split_first)
                            .filter(|&(&first, rest)| rest.iter().all(|&g| g == first))
                            .map(|(&first, _)| first);
                        if let Some(first) = collapsed {
                            Self::Uniform(first)
                        } else {
                            if !v.is_empty() {
                                v.drain(..1);
                            }
                            Self::Mixed(v)
                        }
                    } else {
                        let mut out = Self::Mixed(v);
                        out.collapse();
                        out
                    }
                }
            };
            return;
        }
        match (&mut *self, other) {
            (Self::Uniform(a), Self::Uniform(b)) if *a == b => {}
            (Self::Uniform(a), Self::Uniform(b)) => {
                let mut v = Vec::with_capacity(self_len + take);
                v.resize(self_len, *a);
                v.resize(self_len + take, b);
                *self = Self::Mixed(v);
            }
            (_, Self::Uniform(b)) => {
                let v = self.ensure_mixed(self_len);
                v.resize(self_len + take, b);
                self.collapse();
            }
            (_, Self::Mixed(bv)) => {
                let v = self.ensure_mixed(self_len);
                v.extend(bv.into_iter().skip(usize::from(skip_first)));
                self.collapse();
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Uniform(_) => 0,
            Self::Mixed(v) => v.capacity().saturating_mul(std::mem::size_of::<u32>()),
        }
    }
}

/// Normalizes all generations on `u32::MAX` wrap: `< current` -> `0`, `>= current` -> `1`.
#[doc(hidden)] pub fn normalize_generations_in_node(node: &mut Node, current: u32) {
    match node {
        Node::Leaf {
            summary,
            runs,
            gens,
        } => {
            match gens {
                LeafGens::Uniform(g) => *g = u32::from(*g >= current),
                LeafGens::Mixed(v) => {
                    for g in v.iter_mut() {
                        *g = u32::from(*g >= current);
                    }
                    gens.collapse();
                }
            }
            *summary = sum_runs(runs, gens);
        }
        Node::Internal {
            summary, children, ..
        } => {
            for c in children.iter_mut() {
                normalize_generations_in_node(c, current);
            }
            *summary = sum_children(children);
        }
    }
}

/// Returns `(raw_extent, generation)` for `index` inside `node`, or `None` if out of bounds.
#[doc(hidden)] pub fn raw_extent_and_gen(node: &Node, index: usize) -> Option<(f64, u32)> {
    let (mut cur, mut rem) = (node, index);
    loop {
        match cur {
            Node::Leaf { runs, gens, .. } => {
                for (i, &r) in runs.iter().enumerate() {
                    if rem < r.count {
                        return Some((r.extent, gens.get(i)));
                    }
                    rem -= r.count;
                }
                return None;
            }
            Node::Internal { children, .. } => {
                let mut next = None;
                for c in children {
                    let cnt = c.summary().count;
                    if rem < cnt {
                        next = Some(c);
                        break;
                    }
                    rem -= cnt;
                }
                cur = next?;
            }
        }
    }
}

/// Returns the first contiguous run range and its generation inside `query` whose generation is
/// strictly less than `current_gen`, skipping fresh subtrees in `O(1)` via `Summary::min_gen`.
#[doc(hidden)] pub fn first_stale_in_node(
    node: &Node,
    base: usize,
    query: Range<usize>,
    current_gen: u32,
) -> Option<(Range<usize>, u32)> {
    let s = node.summary();
    let end = base + s.count;
    if s.min_gen >= current_gen || query.start >= end || query.end <= base {
        return None;
    }
    match node {
        Node::Leaf { runs, gens, .. } => {
            let mut pos = base;
            for (i, &r) in runs.iter().enumerate() {
                let run_end = pos + r.count;
                let run_gen = gens.get(i);
                if run_end > query.start && pos < query.end && run_gen < current_gen {
                    return Some((pos.max(query.start)..run_end.min(query.end), run_gen));
                }
                pos = run_end;
                if pos >= query.end {
                    break;
                }
            }
            None
        }
        Node::Internal { children, .. } => {
            let mut pos = base;
            for c in children {
                let cnt = c.summary().count;
                let child_end = pos + cnt;
                if child_end > query.start
                    && pos < query.end
                    && c.summary().min_gen < current_gen
                    && let Some(found) = first_stale_in_node(c, pos, query.clone(), current_gen)
                {
                    return Some(found);
                }
                pos = child_end;
                if pos >= query.end {
                    break;
                }
            }
            None
        }
    }
}

/// Returns the last contiguous run range inside `query` whose generation is strictly less than
/// `current_gen`, skipping fresh subtrees in `O(1)` via `Summary::min_gen`.
#[doc(hidden)] pub fn last_stale_in_node(
    node: &Node,
    base: usize,
    query: Range<usize>,
    current_gen: u32,
) -> Option<Range<usize>> {
    let s = node.summary();
    let end = base + s.count;
    if s.min_gen >= current_gen || query.start >= end || query.end <= base {
        return None;
    }
    match node {
        Node::Leaf { runs, gens, .. } => {
            let mut pos = end;
            for (i, &r) in runs.iter().enumerate().rev() {
                let run_start = pos - r.count;
                if pos > query.start && run_start < query.end && gens.get(i) < current_gen {
                    return Some(run_start.max(query.start)..pos.min(query.end));
                }
                pos = run_start;
                if pos <= query.start {
                    break;
                }
            }
            None
        }
        Node::Internal { children, .. } => {
            let mut pos = end;
            for c in children.iter().rev() {
                let cnt = c.summary().count;
                let child_start = pos - cnt;
                if pos > query.start
                    && child_start < query.end
                    && c.summary().min_gen < current_gen
                    && let Some(found) =
                        last_stale_in_node(c, child_start, query.clone(), current_gen)
                {
                    return Some(found);
                }
                pos = child_start;
                if pos <= query.start {
                    break;
                }
            }
            None
        }
    }
}

/// Result of concatenating two leaf run/generation vectors.
#[doc(hidden)] pub enum MergedLeaf {
    One(Vec<Run>, LeafGens),
    Two(Vec<Run>, LeafGens, Vec<Run>, LeafGens),
}

/// Keeps `runs` and `gens` synchronized on single-leaf splits when merging leaves.
#[doc(hidden)] pub fn merge_leaf_runs(
    mut a_runs: Vec<Run>,
    mut a_gens: LeafGens,
    b_runs: Vec<Run>,
    b_gens: LeafGens,
) -> MergedLeaf {
    let a_len = a_runs.len();
    let b_len = b_runs.len();
    a_runs.reserve(b_len);
    let mut iter = b_runs.into_iter();
    let mut merged_seam = false;
    if let Some(first) = iter.next() {
        if let Some(last) = a_runs.last_mut()
            && last.same_extent(first)
            && a_gens.last() == b_gens.first()
        {
            last.count = super::tree::checked_count_add(last.count, first.count);
            merged_seam = true;
        } else {
            a_runs.push(first);
        }
        a_runs.extend(iter);
    }
    a_gens.append_from(a_len, b_gens, b_len, merged_seam);
    if a_runs.len() <= MAX_LEAF {
        MergedLeaf::One(a_runs, a_gens)
    } else {
        let mid = a_runs.len() / 2;
        let right_runs = a_runs.split_off(mid);
        let right_gens = a_gens.split_off(mid);
        if a_runs.capacity() > MAX_LEAF {
            a_runs.shrink_to(MAX_LEAF);
        }
        MergedLeaf::Two(a_runs, a_gens, right_runs, right_gens)
    }
}

#[cfg(test)]
#[path = "gens_tests.rs"]
mod gens_tests;
