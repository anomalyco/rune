//! Internal chunked order-statistic B-tree nodes, run-length encoding, bulk construction, point
//! mutation, and `O(log N)` split/join primitives backing [`super::RowExtentIndex`].

use super::gens::{LeafGens, MergedLeaf, merge_leaf_runs};

/// Minimum runs per non-root leaf (`MAX_LEAF / 2`).
const MIN_LEAF: usize = 32;
/// Maximum runs per leaf before splitting.
#[doc(hidden)] pub const MAX_LEAF: usize = 64;
/// Minimum children per non-root internal node (`MAX_INTERNAL / 2`).
const MIN_INTERNAL: usize = 16;
/// Maximum children per internal node before splitting.
const MAX_INTERNAL: usize = 32;
/// Sentinel stored in [`Run::extent`] for rows inheriting `default_extent`.
/// Every explicit extent is finite and `>= 0.0`, so negative values never collide.
#[doc(hidden)] pub const DEFAULT_SENTINEL: f64 = -1.0;

#[inline]
#[doc(hidden)] pub fn normalize_extent(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 { 0.0 } else { v }
}

/// Checked addition for row counts so RLE runs and subtree summaries never wrap on 32-bit targets.
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[inline]
#[doc(hidden)] pub fn checked_count_add(a: usize, b: usize) -> usize {
    match a.checked_add(b) {
        Some(total) => total,
        None => panic!("RowExtentIndex row count overflow ({a} + {b})"),
    }
}

/// Compact 16-byte run of consecutive rows sharing either the default extent or one explicit extent.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Run {
    pub count: usize,
    #[doc(hidden)] pub extent: f64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Run>() == 16);

impl Run {
    #[inline]
    #[doc(hidden)] pub const fn default_run(count: usize) -> Self {
        Self { count, extent: DEFAULT_SENTINEL }
    }

    #[inline]
    #[doc(hidden)] pub fn fixed(count: usize, extent: f64) -> Self {
        Self { count, extent: normalize_extent(extent) }
    }

    #[inline]
    #[doc(hidden)] pub fn from_opt(count: usize, extent: Option<f64>) -> Self {
        match extent {
            Some(h) => Self::fixed(count, h),
            None => Self::default_run(count),
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn is_default(self) -> bool {
        self.extent < 0.0
    }

    #[inline]
    #[doc(hidden)] pub const fn resolved(self, default_extent: f64) -> f64 {
        if self.is_default() { default_extent } else { self.extent }
    }

    #[inline]
    #[doc(hidden)] pub fn same_extent(self, other: Self) -> bool {
        self.extent.to_bits() == other.extent.to_bits()
    }

    #[inline]
    #[doc(hidden)] pub fn summary_with_gen(self, generation: u32) -> Summary {
        if self.is_default() {
            Summary {
                count: self.count,
                default_count: self.count,
                custom_extent: 0.0,
                min_gen: generation,
            }
        } else {
            Summary {
                count: self.count,
                default_count: 0,
                custom_extent: (self.count as f64) * self.extent,
                min_gen: generation,
            }
        }
    }
}

/// Subtree order-statistic summary excluding inter-row gaps (added algebraically in `O(1)`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Summary {
    pub count: usize,
    #[doc(hidden)] pub default_count: usize,
    pub custom_extent: f64,
    /// Smallest generation across all runs in this subtree (`u32::MAX` when empty).
    #[doc(hidden)] pub min_gen: u32,
}

impl Default for Summary {
    #[inline]
    fn default() -> Self {
        Self::ZERO
    }
}

impl Summary {
    #[doc(hidden)] pub const ZERO: Self = Self {
        count: 0,
        default_count: 0,
        custom_extent: 0.0,
        min_gen: u32::MAX,
    };

    #[inline]
    #[doc(hidden)] pub fn add(self, other: Self) -> Self {
        Self {
            count: checked_count_add(self.count, other.count),
            default_count: checked_count_add(self.default_count, other.default_count),
            custom_extent: self.custom_extent + other.custom_extent,
            min_gen: self.min_gen.min(other.min_gen),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn extent(self, default_extent: f64) -> f64 {
        self.custom_extent + (self.default_count as f64) * default_extent
    }
}

#[inline]
#[doc(hidden)] pub fn sum_runs(runs: &[Run], gens: &LeafGens) -> Summary {
    match gens {
        LeafGens::Uniform(g) => runs
            .iter()
            .fold(Summary::ZERO, |acc, &r| acc.add(r.summary_with_gen(*g))),
        LeafGens::Mixed(gv) => runs
            .iter()
            .zip(gv.iter())
            .fold(Summary::ZERO, |acc, (&r, &g)| acc.add(r.summary_with_gen(g))),
    }
}

#[inline]
#[doc(hidden)] pub fn sum_children(children: &[Node]) -> Summary {
    children.iter().fold(Summary::ZERO, |acc, c| acc.add(c.summary()))
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum Node {
    Leaf {
        summary: Summary,
        runs: Vec<Run>,
        gens: LeafGens,
    },
    Internal {
        height: u8,
        summary: Summary,
        children: Vec<Node>,
    },
}

impl Node {
    #[inline]
    #[doc(hidden)] pub fn leaf_uniform(runs: Vec<Run>, generation: u32) -> Self {
        let gens = LeafGens::Uniform(generation);
        let summary = sum_runs(&runs, &gens);
        Self::Leaf { summary, runs, gens }
    }

    #[inline]
    #[doc(hidden)] pub fn leaf_with_gens(runs: Vec<Run>, mut gens: LeafGens) -> Self {
        gens.collapse();
        let summary = sum_runs(&runs, &gens);
        Self::Leaf { summary, runs, gens }
    }

    #[inline]
    #[doc(hidden)] pub fn internal(height: u8, children: Vec<Node>) -> Self {
        let summary = sum_children(&children);
        Self::Internal { height, summary, children }
    }

    #[inline]
    #[doc(hidden)] pub const fn height(&self) -> u8 {
        match self {
            Self::Leaf { .. } => 0,
            Self::Internal { height, .. } => *height,
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn summary(&self) -> Summary {
        match self {
            Self::Leaf { summary, .. } | Self::Internal { summary, .. } => *summary,
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn run_count(&self) -> usize {
        match self {
            Self::Leaf { runs, .. } => runs.len(),
            Self::Internal { children, .. } => children.iter().map(Self::run_count).sum(),
        }
    }

    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Leaf { runs, gens, .. } => {
                runs.capacity().saturating_mul(std::mem::size_of::<Run>()).saturating_add(gens.heap_bytes())
            }
            Self::Internal { children, .. } => {
                children.iter().fold(
                    children.capacity().saturating_mul(std::mem::size_of::<Node>()),
                    |acc, child| acc.saturating_add(child.heap_bytes()),
                )
            }
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn assert_invariants(&self, is_root: bool) -> (u8, Summary) {
        match self {
            Self::Leaf { summary, runs, gens } => {
                if is_root {
                    assert!(!runs.is_empty() && runs.len() <= MAX_LEAF, "root leaf len {}", runs.len());
                } else {
                    assert!(
                        (MIN_LEAF..=MAX_LEAF).contains(&runs.len()),
                        "non-root leaf len {} outside {MIN_LEAF}..={MAX_LEAF}",
                        runs.len()
                    );
                }
                if let LeafGens::Mixed(v) = gens {
                    assert_eq!(v.len(), runs.len(), "mixed leaf gens len mismatch");
                    assert!(
                        v.iter().any(|&g| g != v[0]),
                        "mixed leaf gens with uniform entries should have collapsed"
                    );
                }
                for &r in runs {
                    assert!(r.count > 0, "zero-count run");
                    if !r.is_default() {
                        assert!(r.extent.is_finite() && r.extent >= 0.0, "invalid extent {}", r.extent);
                    }
                }
                let expected = sum_runs(runs, gens);
                assert_eq!(summary.count, expected.count, "leaf count mismatch");
                assert_eq!(summary.default_count, expected.default_count, "leaf default_count mismatch");
                assert_eq!(summary.custom_extent.to_bits(), expected.custom_extent.to_bits(), "leaf custom_extent mismatch");
                assert_eq!(summary.min_gen, expected.min_gen, "leaf min_gen mismatch");
                (0, expected)
            }
            Self::Internal { height, summary, children } => {
                assert!(*height >= 1, "internal height must be >= 1");
                if is_root {
                    assert!(
                        (2..=MAX_INTERNAL).contains(&children.len()),
                        "root internal len {} outside 2..={MAX_INTERNAL}",
                        children.len()
                    );
                } else {
                    assert!(
                        (MIN_INTERNAL..=MAX_INTERNAL).contains(&children.len()),
                        "non-root internal len {} outside {MIN_INTERNAL}..={MAX_INTERNAL}",
                        children.len()
                    );
                }
                let mut acc = Summary::ZERO;
                for c in children {
                    let (ch, cs) = c.assert_invariants(false);
                    assert_eq!(ch + 1, *height, "child height {ch} vs parent {}", *height);
                    acc = acc.add(cs);
                }
                assert_eq!(summary.count, acc.count, "internal count mismatch");
                assert_eq!(summary.default_count, acc.default_count, "internal default_count mismatch");
                assert_eq!(summary.custom_extent.to_bits(), acc.custom_extent.to_bits(), "internal custom_extent mismatch");
                assert_eq!(summary.min_gen, acc.min_gen, "internal min_gen mismatch");
                (*height, acc)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub enum Root {
    #[default]
    Empty,
    /// Inline single run with its generation: zero heap allocations for empty or uniform lists.
    Single(Run, u32),
    /// Balanced order-statistic B-tree (`height >= 0`).
    Tree(Box<Node>),
}

#[inline]
#[doc(hidden)] pub fn push_coalesced(runs: &mut Vec<Run>, run: Run) {
    if run.count == 0 {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.same_extent(run)
    {
        last.count = checked_count_add(last.count, run.count);
    } else {
        runs.push(run);
    }
}

#[doc(hidden)] pub fn root_from_coalesced(runs: &[Run], generation: u32) -> Root {
    match runs.len() {
        0 => Root::Empty,
        1 => Root::Single(runs[0], generation),
        _ => root_from_opt_node(build_tree_coalesced(runs, generation)),
    }
}

#[doc(hidden)] pub fn root_from_coalesced_vec(runs: Vec<Run>, generation: u32) -> Root {
    match runs.len() {
        0 => Root::Empty,
        1 => Root::Single(runs[0], generation),
        2..=MAX_LEAF => Root::Tree(Box::new(Node::leaf_uniform(runs, generation))),
        _ => root_from_opt_node(build_tree_coalesced(&runs, generation)),
    }
}

#[doc(hidden)] pub fn root_from_opt_node(node: Option<Node>) -> Root {
    match node {
        None => Root::Empty,
        Some(Node::Leaf { runs, gens, .. }) if runs.len() == 1 => Root::Single(runs[0], gens.first()),
        Some(n) => Root::Tree(Box::new(n)),
    }
}

#[inline]
fn balanced_chunk_len(rem: usize, min: usize, max: usize) -> usize {
    if rem <= max { rem } else if rem < max + min { rem / 2 } else { max }
}

#[doc(hidden)] pub fn build_tree_coalesced(runs: &[Run], generation: u32) -> Option<Node> {
    if runs.is_empty() {
        return None;
    }
    if runs.len() <= MAX_LEAF {
        return Some(Node::leaf_uniform(runs.to_vec(), generation));
    }
    let mut level = Vec::with_capacity(runs.len().div_ceil(MAX_LEAF));
    let mut pos = 0usize;
    while pos < runs.len() {
        let take = balanced_chunk_len(runs.len() - pos, MIN_LEAF, MAX_LEAF);
        level.push(Node::leaf_uniform(runs[pos..pos + take].to_vec(), generation));
        pos += take;
    }
    let mut height = 1u8;
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(MAX_INTERNAL));
        let mut iter = level.into_iter();
        let mut rem = iter.len();
        while rem > 0 {
            let take = balanced_chunk_len(rem, MIN_INTERNAL, MAX_INTERNAL);
            let mut kids = Vec::with_capacity(take);
            for _ in 0..take {
                if let Some(child) = iter.next() {
                    kids.push(child);
                }
            }
            rem -= take;
            next.push(Node::internal(height, kids));
        }
        level = next;
        height += 1;
    }
    level.pop()
}

#[doc(hidden)] pub fn extend_last_if_same(node: &mut Node, run: Run, generation: u32) -> bool {
    match node {
        Node::Leaf { summary, runs, gens } => {
            if let Some(last) = runs.last_mut()
                && last.same_extent(run)
                && gens.last() == generation
            {
                last.count = checked_count_add(last.count, run.count);
                *summary = sum_runs(runs, gens);
                true
            } else {
                false
            }
        }
        Node::Internal { summary, children, .. } => {
            if let Some(last) = children.last_mut()
                && extend_last_if_same(last, run, generation)
            {
                *summary = sum_children(children);
                true
            } else {
                false
            }
        }
    }
}

#[doc(hidden)] pub fn extend_first_if_same(node: &mut Node, run: Run, generation: u32) -> bool {
    match node {
        Node::Leaf { summary, runs, gens } => {
            if let Some(first) = runs.first_mut()
                && first.same_extent(run)
                && gens.first() == generation
            {
                first.count = checked_count_add(first.count, run.count);
                *summary = sum_runs(runs, gens);
                true
            } else {
                false
            }
        }
        Node::Internal { summary, children, .. } => {
            if let Some(first) = children.first_mut()
                && extend_first_if_same(first, run, generation)
            {
                *summary = sum_children(children);
                true
            } else {
                false
            }
        }
    }
}

#[doc(hidden)] pub fn set_run_in_node(
    node: &mut Node,
    index: usize,
    target_raw: f64,
    target_gen: u32,
    is_root: bool,
) -> (f64, Option<Node>) {
    match node {
        Node::Leaf { summary, runs, gens } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < runs.len() && acc + runs[i].count <= index {
                acc += runs[i].count;
                i += 1;
            }
            let orig = runs[i];
            let orig_gen = gens.get(i);
            let local = index - acc;
            debug_assert!(local < orig.count);
            if orig.extent.to_bits() == target_raw.to_bits() && orig_gen == target_gen {
                return (orig.extent, None);
            }
            let old_len = runs.len();
            if orig.count == 1 {
                runs[i].extent = target_raw;
                gens.set(old_len, i, target_gen);
                if i + 1 < runs.len()
                    && runs[i].same_extent(runs[i + 1])
                    && gens.get(i) == gens.get(i + 1)
                    && (is_root || runs.len() > MIN_LEAF)
                {
                    let c = runs.remove(i + 1).count;
                    gens.remove(i + 1);
                    runs[i].count += c;
                }
                if i > 0
                    && runs[i - 1].same_extent(runs[i])
                    && gens.get(i - 1) == gens.get(i)
                    && (is_root || runs.len() > MIN_LEAF)
                {
                    let c = runs.remove(i).count;
                    gens.remove(i);
                    runs[i - 1].count += c;
                }
            } else if local == 0 {
                runs[i].count -= 1;
                if i > 0
                    && runs[i - 1].extent.to_bits() == target_raw.to_bits()
                    && gens.get(i - 1) == target_gen
                {
                    runs[i - 1].count += 1;
                } else {
                    runs.insert(i, Run { count: 1, extent: target_raw });
                    gens.insert(old_len, i, target_gen);
                }
            } else if local + 1 == orig.count {
                runs[i].count -= 1;
                if i + 1 < runs.len()
                    && runs[i + 1].extent.to_bits() == target_raw.to_bits()
                    && gens.get(i + 1) == target_gen
                {
                    runs[i + 1].count += 1;
                } else {
                    runs.insert(i + 1, Run { count: 1, extent: target_raw });
                    gens.insert(old_len, i + 1, target_gen);
                }
            } else {
                let right_count = orig.count - local - 1;
                runs[i].count = local;
                runs.splice(
                    i + 1..i + 1,
                    [
                        Run { count: 1, extent: target_raw },
                        Run { count: right_count, extent: orig.extent },
                    ],
                );
                gens.splice_two(old_len, i + 1, target_gen, orig_gen);
            }
            if runs.len() > MAX_LEAF {
                let mid = runs.len() / 2;
                let right_runs = runs.split_off(mid);
                let right_gens = gens.split_off(mid);
                if runs.capacity() > MAX_LEAF {
                    runs.shrink_to(MAX_LEAF);
                }
                *summary = sum_runs(runs, gens);
                return (orig.extent, Some(Node::leaf_with_gens(right_runs, right_gens)));
            }
            *summary = sum_runs(runs, gens);
            (orig.extent, None)
        }
        Node::Internal { height, summary, children } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < children.len() && acc + children[i].summary().count <= index {
                acc += children[i].summary().count;
                i += 1;
            }
            let (old_raw, split) = set_run_in_node(&mut children[i], index - acc, target_raw, target_gen, false);
            if let Some(right_child) = split {
                children.insert(i + 1, right_child);
                if children.len() > MAX_INTERNAL {
                    let mid = children.len() / 2;
                    let right_children = children.split_off(mid);
                    if children.capacity() > MAX_INTERNAL {
                        children.shrink_to(MAX_INTERNAL);
                    }
                    *summary = sum_children(children);
                    return (old_raw, Some(Node::internal(*height, right_children)));
                }
            }
            *summary = sum_children(children);
            (old_raw, None)
        }
    }
}

fn wrap_internal(height: u8, mut children: Vec<Node>) -> Option<Node> {
    match children.len() {
        0 => None,
        1 => children.pop(),
        _ => Some(Node::internal(height, children)),
    }
}

#[doc(hidden)] pub fn split_tree(node: Node, at: usize) -> (Option<Node>, Option<Node>) {
    let total = node.summary().count;
    if at == 0 {
        return (None, Some(node));
    }
    if at >= total {
        return (Some(node), None);
    }
    match node {
        Node::Leaf { mut runs, mut gens, .. } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < runs.len() && acc + runs[i].count <= at {
                acc += runs[i].count;
                i += 1;
            }
            let rem = at - acc;
            if rem == 0 {
                let right_runs = runs.split_off(i);
                let right_gens = gens.split_off(i);
                (
                    Some(Node::leaf_with_gens(runs, gens)),
                    Some(Node::leaf_with_gens(right_runs, right_gens)),
                )
            } else {
                let orig = runs[i];
                let orig_gen = gens.get(i);
                let mut right_runs = runs.split_off(i + 1);
                let right_old_len = right_runs.len();
                let mut right_gens = gens.split_off(i + 1);
                runs[i] = Run { count: rem, extent: orig.extent };
                right_runs.insert(0, Run { count: orig.count - rem, extent: orig.extent });
                right_gens.insert(right_old_len, 0, orig_gen);
                (
                    Some(Node::leaf_with_gens(runs, gens)),
                    Some(Node::leaf_with_gens(right_runs, right_gens)),
                )
            }
        }
        Node::Internal { height, mut children, .. } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < children.len() && acc + children[i].summary().count <= at {
                acc += children[i].summary().count;
                i += 1;
            }
            let rem = at - acc;
            let right_children = children.split_off(i + 1);
            let Some(mid) = children.pop() else {
                return (None, wrap_internal(height, right_children));
            };
            let (mid_l, mid_r) = split_tree(mid, rem);
            (
                join_opt(wrap_internal(height, children), mid_l),
                join_opt(mid_r, wrap_internal(height, right_children)),
            )
        }
    }
}

enum JoinPair {
    One(Node),
    Two(Node, Node),
}

fn merge_leaves(a_runs: Vec<Run>, a_gens: LeafGens, b_runs: Vec<Run>, b_gens: LeafGens) -> JoinPair {
    match merge_leaf_runs(a_runs, a_gens, b_runs, b_gens) {
        MergedLeaf::One(lr, lg) => JoinPair::One(Node::leaf_with_gens(lr, lg)),
        MergedLeaf::Two(lr, lg, rr, rg) => {
            JoinPair::Two(Node::leaf_with_gens(lr, lg), Node::leaf_with_gens(rr, rg))
        }
    }
}

fn merge_internals(height: u8, mut a_kids: Vec<Node>, b_kids: Vec<Node>) -> JoinPair {
    a_kids.extend(b_kids);
    split_or_wrap(height, a_kids)
}

fn split_or_wrap(height: u8, mut children: Vec<Node>) -> JoinPair {
    if children.len() <= MAX_INTERNAL {
        JoinPair::One(Node::internal(height, children))
    } else {
        let mid = children.len() / 2;
        let right = children.split_off(mid);
        if children.capacity() > MAX_INTERNAL {
            children.shrink_to(MAX_INTERNAL);
        }
        JoinPair::Two(Node::internal(height, children), Node::internal(height, right))
    }
}

fn join_same_height(a: Node, b: Node) -> JoinPair {
    match (a, b) {
        (Node::Leaf { runs: ar, gens: ag, .. }, Node::Leaf { runs: br, gens: bg, .. }) => {
            merge_leaves(ar, ag, br, bg)
        }
        (Node::Internal { height: h, children: ac, .. }, Node::Internal { children: bc, .. }) => {
            merge_internals(h, ac, bc)
        }
        _ => unreachable!("matching heights imply matching node variants"),
    }
}

fn join_right(a: Node, b: Node) -> JoinPair {
    if a.height() == b.height() {
        return join_same_height(a, b);
    }
    let Node::Internal { height, mut children, .. } = a else {
        unreachable!("a.height() > b.height() implies Internal");
    };
    let Some(last) = children.pop() else {
        return JoinPair::One(b);
    };
    match join_right(last, b) {
        JoinPair::One(m) => children.push(m),
        JoinPair::Two(l, r) => {
            children.push(l);
            children.push(r);
        }
    }
    split_or_wrap(height, children)
}

fn join_left(a: Node, b: Node) -> JoinPair {
    if a.height() == b.height() {
        return join_same_height(a, b);
    }
    let Node::Internal { height, mut children, .. } = b else {
        unreachable!("b.height() > a.height() implies Internal");
    };
    if children.is_empty() {
        return JoinPair::One(a);
    }
    let placeholder = Node::Leaf {
        summary: Summary::ZERO,
        runs: Vec::new(),
        gens: LeafGens::Uniform(0),
    };
    let first = std::mem::replace(&mut children[0], placeholder);
    match join_left(a, first) {
        JoinPair::One(m) => children[0] = m,
        JoinPair::Two(l, r) => {
            children[0] = r;
            children.insert(0, l);
        }
    }
    split_or_wrap(height, children)
}

#[doc(hidden)] pub fn join_opt(left: Option<Node>, right: Option<Node>) -> Option<Node> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(a), Some(b)) => {
            let pair = if a.height() >= b.height() { join_right(a, b) } else { join_left(a, b) };
            Some(match pair {
                JoinPair::One(n) => n,
                JoinPair::Two(l, r) => {
                    let h = l.height() + 1;
                    Node::internal(h, vec![l, r])
                }
            })
        }
    }
}