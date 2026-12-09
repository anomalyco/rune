//! Internal chunked order-statistic B-tree nodes, run-length encoding, bulk construction, point
//! mutation, and `O(log N)` split/join primitives backing [`super::RowExtentIndex`].

/// Minimum runs per non-root leaf (`MAX_LEAF / 2`).
const MIN_LEAF: usize = 32;
/// Maximum runs per leaf before splitting.
const MAX_LEAF: usize = 64;
/// Minimum children per non-root internal node (`MAX_INTERNAL / 2`).
const MIN_INTERNAL: usize = 16;
/// Maximum children per internal node before splitting.
const MAX_INTERNAL: usize = 32;
/// Sentinel stored in [`Run::extent`] for rows inheriting `default_extent`.
/// Every explicit extent is finite and `>= 0.0`, so negative values never collide.
pub(super) const DEFAULT_SENTINEL: f64 = -1.0;

#[inline]
pub(super) fn normalize_extent(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 { 0.0 } else { v }
}

/// Checked addition for row counts so RLE runs and subtree summaries never wrap on 32-bit targets.
#[inline]
pub(super) fn checked_count_add(a: usize, b: usize) -> usize {
    match a.checked_add(b) {
        Some(total) => total,
        None => panic!("RowExtentIndex row count overflow ({a} + {b})"),
    }
}

/// Compact 16-byte run of consecutive rows sharing either the default extent or one explicit extent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Run {
    pub(super) count: usize,
    pub(super) extent: f64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Run>() == 16);

impl Run {
    #[inline]
    pub(super) const fn default_run(count: usize) -> Self {
        Self { count, extent: DEFAULT_SENTINEL }
    }

    #[inline]
    pub(super) fn fixed(count: usize, extent: f64) -> Self {
        Self { count, extent: normalize_extent(extent) }
    }

    #[inline]
    pub(super) fn from_opt(count: usize, extent: Option<f64>) -> Self {
        match extent {
            Some(h) => Self::fixed(count, h),
            None => Self::default_run(count),
        }
    }

    #[inline]
    pub(super) const fn is_default(self) -> bool {
        self.extent < 0.0
    }

    #[inline]
    pub(super) const fn resolved(self, default_extent: f64) -> f64 {
        if self.is_default() { default_extent } else { self.extent }
    }

    #[inline]
    pub(super) fn same_extent(self, other: Self) -> bool {
        self.extent.to_bits() == other.extent.to_bits()
    }

    #[inline]
    pub(super) fn summary(self) -> Summary {
        if self.is_default() {
            Summary { count: self.count, default_count: self.count, custom_extent: 0.0 }
        } else {
            Summary {
                count: self.count,
                default_count: 0,
                custom_extent: (self.count as f64) * self.extent,
            }
        }
    }
}

/// Subtree order-statistic summary excluding inter-row gaps (added algebraically in `O(1)`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Summary {
    pub(super) count: usize,
    pub(super) default_count: usize,
    pub(super) custom_extent: f64,
}

impl Summary {
    pub(super) const ZERO: Self = Self { count: 0, default_count: 0, custom_extent: 0.0 };

    #[inline]
    pub(super) fn add(self, other: Self) -> Self {
        Self {
            count: checked_count_add(self.count, other.count),
            default_count: checked_count_add(self.default_count, other.default_count),
            custom_extent: self.custom_extent + other.custom_extent,
        }
    }

    #[inline]
    pub(super) fn extent(self, default_extent: f64) -> f64 {
        self.custom_extent + (self.default_count as f64) * default_extent
    }
}

#[inline]
pub(super) fn sum_runs(runs: &[Run]) -> Summary {
    runs.iter().fold(Summary::ZERO, |acc, &r| acc.add(r.summary()))
}

#[inline]
pub(super) fn sum_children(children: &[Node]) -> Summary {
    children.iter().fold(Summary::ZERO, |acc, c| acc.add(c.summary()))
}

#[derive(Clone, Debug)]
pub(super) enum Node {
    Leaf {
        summary: Summary,
        runs: Vec<Run>,
    },
    Internal {
        height: u8,
        summary: Summary,
        children: Vec<Node>,
    },
}

impl Node {
    #[inline]
    pub(super) fn leaf(runs: Vec<Run>) -> Self {
        let summary = sum_runs(&runs);
        Self::Leaf { summary, runs }
    }

    #[inline]
    pub(super) fn internal(height: u8, children: Vec<Node>) -> Self {
        let summary = sum_children(&children);
        Self::Internal { height, summary, children }
    }

    #[inline]
    pub(super) const fn height(&self) -> u8 {
        match self {
            Self::Leaf { .. } => 0,
            Self::Internal { height, .. } => *height,
        }
    }

    #[inline]
    pub(super) const fn summary(&self) -> Summary {
        match self {
            Self::Leaf { summary, .. } | Self::Internal { summary, .. } => *summary,
        }
    }

    #[cfg(test)]
    pub(super) fn run_count(&self) -> usize {
        match self {
            Self::Leaf { runs, .. } => runs.len(),
            Self::Internal { children, .. } => children.iter().map(Self::run_count).sum(),
        }
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Leaf { runs, .. } => runs.capacity() * std::mem::size_of::<Run>(),
            Self::Internal { children, .. } => {
                children.capacity() * std::mem::size_of::<Node>()
                    + children.iter().map(Self::heap_bytes).sum::<usize>()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn assert_invariants(&self, is_root: bool) -> (u8, Summary) {
        match self {
            Self::Leaf { summary, runs } => {
                if is_root {
                    assert!(!runs.is_empty() && runs.len() <= MAX_LEAF, "root leaf len {}", runs.len());
                } else {
                    assert!(
                        (MIN_LEAF..=MAX_LEAF).contains(&runs.len()),
                        "non-root leaf len {} outside {MIN_LEAF}..={MAX_LEAF}",
                        runs.len()
                    );
                }
                for &r in runs {
                    assert!(r.count > 0, "zero-count run");
                    if !r.is_default() {
                        assert!(r.extent.is_finite() && r.extent >= 0.0, "invalid extent {}", r.extent);
                    }
                }
                let expected = sum_runs(runs);
                assert_eq!(summary.count, expected.count, "leaf count mismatch");
                assert_eq!(summary.default_count, expected.default_count, "leaf default_count mismatch");
                assert_eq!(summary.custom_extent.to_bits(), expected.custom_extent.to_bits(), "leaf custom_extent mismatch");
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
                (*height, acc)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum Root {
    #[default]
    Empty,
    /// Inline single run: zero heap allocations for empty or uniform lists (even 10M+ rows).
    Single(Run),
    /// Balanced order-statistic B-tree (`height >= 0`).
    Tree(Box<Node>),
}

#[inline]
pub(super) fn push_coalesced(runs: &mut Vec<Run>, run: Run) {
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

pub(super) fn root_from_coalesced(runs: Vec<Run>) -> Root {
    match runs.len() {
        0 => Root::Empty,
        1 => Root::Single(runs[0]),
        _ => root_from_opt_node(build_tree_coalesced(&runs)),
    }
}

pub(super) fn root_from_opt_node(node: Option<Node>) -> Root {
    match node {
        None => Root::Empty,
        Some(Node::Leaf { runs, .. }) if runs.len() == 1 => Root::Single(runs[0]),
        Some(n) => Root::Tree(Box::new(n)),
    }
}

#[inline]
fn balanced_chunk_len(rem: usize, min: usize, max: usize) -> usize {
    if rem <= max { rem } else if rem < max + min { rem / 2 } else { max }
}

pub(super) fn build_tree_coalesced(runs: &[Run]) -> Option<Node> {
    if runs.is_empty() {
        return None;
    }
    if runs.len() <= MAX_LEAF {
        return Some(Node::leaf(runs.to_vec()));
    }
    let mut level = Vec::with_capacity(runs.len().div_ceil(MAX_LEAF));
    let mut pos = 0usize;
    while pos < runs.len() {
        let take = balanced_chunk_len(runs.len() - pos, MIN_LEAF, MAX_LEAF);
        level.push(Node::leaf(runs[pos..pos + take].to_vec()));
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

pub(super) fn extend_last_if_same(node: &mut Node, run: Run) -> bool {
    match node {
        Node::Leaf { summary, runs } => {
            if let Some(last) = runs.last_mut()
                && last.same_extent(run)
            {
                last.count = checked_count_add(last.count, run.count);
                *summary = sum_runs(runs);
                true
            } else {
                false
            }
        }
        Node::Internal { summary, children, .. } => {
            if let Some(last) = children.last_mut()
                && extend_last_if_same(last, run)
            {
                *summary = sum_children(children);
                true
            } else {
                false
            }
        }
    }
}

pub(super) fn extend_first_if_same(node: &mut Node, run: Run) -> bool {
    match node {
        Node::Leaf { summary, runs } => {
            if let Some(first) = runs.first_mut()
                && first.same_extent(run)
            {
                first.count = checked_count_add(first.count, run.count);
                *summary = sum_runs(runs);
                true
            } else {
                false
            }
        }
        Node::Internal { summary, children, .. } => {
            if let Some(first) = children.first_mut()
                && extend_first_if_same(first, run)
            {
                *summary = sum_children(children);
                true
            } else {
                false
            }
        }
    }
}

pub(super) fn set_run_in_node(
    node: &mut Node,
    index: usize,
    target_raw: f64,
    is_root: bool,
) -> (f64, Option<Node>) {
    match node {
        Node::Leaf { summary, runs } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < runs.len() && acc + runs[i].count <= index {
                acc += runs[i].count;
                i += 1;
            }
            let orig = runs[i];
            let local = index - acc;
            debug_assert!(local < orig.count);
            if orig.extent.to_bits() == target_raw.to_bits() {
                return (orig.extent, None);
            }
            if orig.count == 1 {
                runs[i].extent = target_raw;
                if i + 1 < runs.len()
                    && runs[i].same_extent(runs[i + 1])
                    && (is_root || runs.len() > MIN_LEAF)
                {
                    let c = runs.remove(i + 1).count;
                    runs[i].count += c;
                }
                if i > 0
                    && runs[i - 1].same_extent(runs[i])
                    && (is_root || runs.len() > MIN_LEAF)
                {
                    let c = runs.remove(i).count;
                    runs[i - 1].count += c;
                }
            } else if local == 0 {
                runs[i].count -= 1;
                if i > 0 && runs[i - 1].extent.to_bits() == target_raw.to_bits() {
                    runs[i - 1].count += 1;
                } else {
                    runs.insert(i, Run { count: 1, extent: target_raw });
                }
            } else if local + 1 == orig.count {
                runs[i].count -= 1;
                if i + 1 < runs.len() && runs[i + 1].extent.to_bits() == target_raw.to_bits() {
                    runs[i + 1].count += 1;
                } else {
                    runs.insert(i + 1, Run { count: 1, extent: target_raw });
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
            }
            if runs.len() > MAX_LEAF {
                let mid = runs.len() / 2;
                let right_runs = runs.split_off(mid);
                if runs.capacity() > MAX_LEAF {
                    runs.shrink_to(MAX_LEAF);
                }
                *summary = sum_runs(runs);
                return (orig.extent, Some(Node::leaf(right_runs)));
            }
            *summary = sum_runs(runs);
            (orig.extent, None)
        }
        Node::Internal { height, summary, children } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < children.len() && acc + children[i].summary().count <= index {
                acc += children[i].summary().count;
                i += 1;
            }
            let (old_raw, split) = set_run_in_node(&mut children[i], index - acc, target_raw, false);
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

pub(super) fn split_tree(node: Node, at: usize) -> (Option<Node>, Option<Node>) {
    let total = node.summary().count;
    if at == 0 {
        return (None, Some(node));
    }
    if at >= total {
        return (Some(node), None);
    }
    match node {
        Node::Leaf { mut runs, .. } => {
            let (mut acc, mut i) = (0usize, 0usize);
            while i + 1 < runs.len() && acc + runs[i].count <= at {
                acc += runs[i].count;
                i += 1;
            }
            let rem = at - acc;
            if rem == 0 {
                let right = runs.split_off(i);
                (Some(Node::leaf(runs)), Some(Node::leaf(right)))
            } else {
                let mut right = runs.split_off(i + 1);
                let orig = runs[i];
                runs[i] = Run { count: rem, extent: orig.extent };
                right.insert(0, Run { count: orig.count - rem, extent: orig.extent });
                (Some(Node::leaf(runs)), Some(Node::leaf(right)))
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

/// Concatenates two leaves, coalescing at most the single seam entry so non-root leaves kept at
/// `MIN_LEAF` (with uncoalesced interior neighbors) can never drop below `MIN_LEAF`.
fn merge_leaves(mut a_runs: Vec<Run>, b_runs: Vec<Run>) -> JoinPair {
    a_runs.reserve(b_runs.len());
    let mut iter = b_runs.into_iter();
    if let Some(first) = iter.next() {
        if let Some(last) = a_runs.last_mut()
            && last.same_extent(first)
        {
            last.count = checked_count_add(last.count, first.count);
        } else {
            a_runs.push(first);
        }
        a_runs.extend(iter);
    }
    if a_runs.len() <= MAX_LEAF {
        JoinPair::One(Node::leaf(a_runs))
    } else {
        let mid = a_runs.len() / 2;
        let right = a_runs.split_off(mid);
        if a_runs.capacity() > MAX_LEAF {
            a_runs.shrink_to(MAX_LEAF);
        }
        JoinPair::Two(Node::leaf(a_runs), Node::leaf(right))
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
        (Node::Leaf { runs: ar, .. }, Node::Leaf { runs: br, .. }) => merge_leaves(ar, br),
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
    let first = children.remove(0);
    match join_left(a, first) {
        JoinPair::One(m) => children.insert(0, m),
        JoinPair::Two(l, r) => {
            children.splice(0..0, [l, r]);
        }
    }
    split_or_wrap(height, children)
}

pub(super) fn join_opt(left: Option<Node>, right: Option<Node>) -> Option<Node> {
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