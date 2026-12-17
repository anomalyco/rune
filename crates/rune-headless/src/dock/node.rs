//! Iterative [`DockNode`] traversals, mutations, [`Clone`], [`PartialEq`], and drop helper.

use super::{DockAxis, DockBranch, DockEdge, DockNode, clamp_dock_ratio, wrap_split};

struct IterDropNodes<Id>(Vec<DockNode<Id>>);

impl<Id> IterDropNodes<Id> {
    fn drain_all(&mut self) {
        while let Some(node) = self.0.pop() {
            if let DockNode::Split { first, second, .. } = node {
                self.0.push(*second);
                self.0.push(*first);
            }
        }
    }
}

impl<Id> Drop for IterDropNodes<Id> {
    fn drop(&mut self) {
        self.drain_all();
    }
}

/// Drops `root` and all descendants iteratively in left-to-right order without call-stack
/// recursion, including while unwinding if a leaf destructor panics.
pub(super) fn drop_node_iter<Id>(root: DockNode<Id>) {
    let mut stack = IterDropNodes(vec![root]);
    stack.drain_all();
}

enum CloneStep<'a, Id> {
    Visit(&'a DockNode<Id>),
    Combine { axis: DockAxis, ratio: f32 },
}

impl<Id: Clone> Clone for DockNode<Id> {
    fn clone(&self) -> Self {
        let mut work = vec![CloneStep::Visit(self)];
        let mut values: Vec<Self> = Vec::new();
        while let Some(step) = work.pop() {
            match step {
                CloneStep::Visit(Self::Leaf(id)) => values.push(Self::Leaf(id.clone())),
                CloneStep::Visit(Self::Split { axis, ratio, first, second }) => {
                    work.push(CloneStep::Combine { axis: *axis, ratio: *ratio });
                    work.push(CloneStep::Visit(second));
                    work.push(CloneStep::Visit(first));
                }
                CloneStep::Combine { axis, ratio } => {
                    let second = Box::new(values.pop().expect("clone second child"));
                    let first = Box::new(values.pop().expect("clone first child"));
                    values.push(Self::Split { axis, ratio, first, second });
                }
            }
        }
        values.pop().expect("clone root")
    }
}

impl<Id: PartialEq> PartialEq for DockNode<Id> {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((lhs, rhs)) = stack.pop() {
            match (lhs, rhs) {
                (Self::Leaf(a), Self::Leaf(b)) => {
                    if a != b { return false; }
                }
                (
                    Self::Split { axis: aa, ratio: ra, first: fa, second: sa },
                    Self::Split { axis: ab, ratio: rb, first: fb, second: sb },
                ) => {
                    if aa != ab || ra != rb { return false; }
                    stack.push((sa.as_ref(), sb.as_ref()));
                    stack.push((fa.as_ref(), fb.as_ref()));
                }
                _ => return false,
            }
        }
        true
    }
}

struct ParentSplit<Id> {
    axis: DockAxis,
    ratio: f32,
    branch: DockBranch,
    sibling: Box<DockNode<Id>>,
}

fn rebuild_path<Id>(mut child: Option<DockNode<Id>>, mut parents: Vec<ParentSplit<Id>>) -> Option<DockNode<Id>> {
    while let Some(p) = parents.pop() {
        child = Some(match child {
            Some(node) => match p.branch {
                DockBranch::First => DockNode::Split {
                    axis: p.axis,
                    ratio: p.ratio,
                    first: Box::new(node),
                    second: p.sibling,
                },
                DockBranch::Second => DockNode::Split {
                    axis: p.axis,
                    ratio: p.ratio,
                    first: p.sibling,
                    second: Box::new(node),
                },
            },
            None => *p.sibling,
        });
    }
    child
}

impl<Id> DockNode<Id> {
    /// Returns the total number of leaves in this subtree.
    pub fn pane_count(&self) -> usize {
        let mut count = 0usize;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf(_) => count += 1,
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
        count
    }

    /// Appends references to all leaves in left-to-right / top-to-bottom order.
    pub fn visit_panes<'a>(&'a self, out: &mut Vec<&'a Id>) {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf(id) => out.push(id),
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
    }

    /// Appends `(leaf_id, [x, y, w, h])` for each leaf subdivided inside `bounds`.
    pub fn leaf_rects<'a>(&'a self, bounds: [f32; 4], out: &mut Vec<(&'a Id, [f32; 4])>) {
        let mut stack = vec![(self, bounds)];
        while let Some((node, [x, y, raw_w, raw_h])) = stack.pop() {
            let w = if raw_w.is_finite() { raw_w.max(0.0) } else { 0.0 };
            let h = if raw_h.is_finite() { raw_h.max(0.0) } else { 0.0 };
            match node {
                Self::Leaf(id) => out.push((id, [x, y, w, h])),
                Self::Split { axis, ratio, first, second } => {
                    let r = clamp_dock_ratio(*ratio, 0.0, 1.0);
                    let (a, b) = match axis {
                        DockAxis::Horizontal => ([x, y, w * r, h], [x + w * r, y, (w - w * r).max(0.0), h]),
                        DockAxis::Vertical => ([x, y, w, h * r], [x, y + h * r, w, (h - h * r).max(0.0)]),
                    };
                    stack.push((second.as_ref(), b));
                    stack.push((first.as_ref(), a));
                }
            }
        }
    }

    /// Returns `true` when `id` appears as a leaf in this subtree.
    pub fn contains(&self, id: &Id) -> bool where Id: PartialEq {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf(leaf) => if leaf == id { return true; },
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
        false
    }

    pub(super) fn clamp_ratios(&mut self, min: f32, max: f32) {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if let Self::Split { ratio, first, second, .. } = node {
                *ratio = clamp_dock_ratio(*ratio, min, max);
                stack.push(second);
                stack.push(first);
            }
        }
    }

    pub(super) fn at_path_mut(&mut self, path: &[DockBranch]) -> Option<&mut Self> {
        let mut cur = self;
        for branch in path {
            let Self::Split { first, second, .. } = cur else { return None };
            cur = match branch {
                DockBranch::First => first,
                DockBranch::Second => second,
            };
        }
        Some(cur)
    }

    pub(super) fn find_path(&self, id: &Id, out: &mut Vec<DockBranch>) -> bool where Id: PartialEq {
        enum Step<'a, Id> {
            Visit(&'a DockNode<Id>),
            Enter(DockBranch, &'a DockNode<Id>),
            Pop,
        }
        let mut stack = vec![Step::Visit(self)];
        while let Some(step) = stack.pop() {
            let node = match step {
                Step::Visit(n) => n,
                Step::Enter(branch, n) => {
                    out.push(branch);
                    n
                }
                Step::Pop => {
                    out.pop();
                    continue;
                }
            };
            match node {
                Self::Leaf(leaf) => if leaf == id { return true; },
                Self::Split { first, second, .. } => {
                    stack.push(Step::Pop);
                    stack.push(Step::Enter(DockBranch::Second, second));
                    stack.push(Step::Pop);
                    stack.push(Step::Enter(DockBranch::First, first));
                }
            }
        }
        false
    }

    pub(super) fn leaf_mut(&mut self, id: &Id) -> Option<&mut Id> where Id: PartialEq {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            match node {
                Self::Leaf(leaf) => if leaf == id { return Some(leaf); },
                Self::Split { first, second, .. } => {
                    stack.push(second);
                    stack.push(first);
                }
            }
        }
        None
    }

    pub(super) fn swap_leaves(&mut self, a: &Id, b: &Id) -> bool where Id: PartialEq {
        let mut path_a = Vec::new();
        if !self.find_path(a, &mut path_a) { return false; }
        let mut path_b = Vec::new();
        if !self.find_path(b, &mut path_b) { return false; }
        let mut lca = 0usize;
        while lca < path_a.len() && lca < path_b.len() && path_a[lca] == path_b[lca] {
            lca += 1;
        }
        if lca == path_a.len() || lca == path_b.len() { return false; }
        let Some(Self::Split { first, second, .. }) = self.at_path_mut(&path_a[..lca]) else {
            return false;
        };
        let (slot_a, slot_b) = match path_a[lca] {
            DockBranch::First => (first.at_path_mut(&path_a[lca + 1..]), second.at_path_mut(&path_b[lca + 1..])),
            DockBranch::Second => (second.at_path_mut(&path_a[lca + 1..]), first.at_path_mut(&path_b[lca + 1..])),
        };
        match (slot_a, slot_b) {
            (Some(Self::Leaf(pa)), Some(Self::Leaf(pb))) => {
                std::mem::swap(pa, pb);
                true
            }
            _ => false,
        }
    }

    pub(super) fn split_leaf(self, target: &Id, incoming: Id, edge: DockEdge, ratio_in: f32) -> Result<Self, (Self, Id)>
    where
        Id: PartialEq,
    {
        let mut path = Vec::new();
        if !self.find_path(target, &mut path) {
            return Err((self, incoming));
        }
        let mut parents = Vec::with_capacity(path.len());
        let mut cur = self;
        for branch in path {
            match cur {
                Self::Split { axis, ratio, first, second } => {
                    let (next, sibling) = match branch {
                        DockBranch::First => (*first, second),
                        DockBranch::Second => (*second, first),
                    };
                    parents.push(ParentSplit { axis, ratio, branch, sibling });
                    cur = next;
                }
                leaf @ Self::Leaf(_) => {
                    let restored = rebuild_path(Some(leaf), parents).expect("non-empty path");
                    return Err((restored, incoming));
                }
            }
        }
        let wrapped = wrap_split(cur, incoming, edge, ratio_in);
        Ok(rebuild_path(Some(wrapped), parents).expect("non-empty path"))
    }

    pub(super) fn remove_leaf(self, id: &Id) -> (Option<Self>, bool) where Id: PartialEq {
        let mut path = Vec::new();
        if !self.find_path(id, &mut path) {
            return (Some(self), false);
        }
        let mut parents = Vec::with_capacity(path.len());
        let mut cur = self;
        for branch in path {
            match cur {
                Self::Split { axis, ratio, first, second } => {
                    let (next, sibling) = match branch {
                        DockBranch::First => (*first, second),
                        DockBranch::Second => (*second, first),
                    };
                    parents.push(ParentSplit { axis, ratio, branch, sibling });
                    cur = next;
                }
                leaf @ Self::Leaf(_) => {
                    return (rebuild_path(Some(leaf), parents), false);
                }
            }
        }
        drop(cur);
        (rebuild_path(None, parents), true)
    }

    pub(super) fn retain_leaves<F: FnMut(&Id) -> bool>(self, keep: &mut F) -> (Option<Self>, usize) {
        enum Step<Id> {
            Visit(DockNode<Id>),
            Combine { axis: DockAxis, ratio: f32 },
        }
        struct WorkGuard<Id>(Vec<Step<Id>>);
        impl<Id> Drop for WorkGuard<Id> {
            fn drop(&mut self) {
                while let Some(step) = self.0.pop() {
                    if let Step::Visit(node) = step {
                        drop_node_iter(node);
                    }
                }
            }
        }
        struct ResultsGuard<Id>(Vec<Option<DockNode<Id>>>);
        impl<Id> Drop for ResultsGuard<Id> {
            fn drop(&mut self) {
                while let Some(entry) = self.0.pop() {
                    if let Some(node) = entry {
                        drop_node_iter(node);
                    }
                }
            }
        }
        let mut work = WorkGuard(vec![Step::Visit(self)]);
        let mut results = ResultsGuard(Vec::new());
        let mut dropped = 0usize;
        while let Some(step) = work.0.pop() {
            match step {
                Step::Visit(Self::Leaf(id)) => {
                    if keep(&id) {
                        results.0.push(Some(Self::Leaf(id)));
                    } else {
                        dropped += 1;
                        results.0.push(None);
                    }
                }
                Step::Visit(Self::Split { axis, ratio, first, second }) => {
                    work.0.push(Step::Combine { axis, ratio });
                    work.0.push(Step::Visit(*second));
                    work.0.push(Step::Visit(*first));
                }
                Step::Combine { axis, ratio } => {
                    let second = results.0.pop().expect("retain second child");
                    let first = results.0.pop().expect("retain first child");
                    let combined = match (first, second) {
                        (Some(f), Some(s)) => Some(Self::Split {
                            axis,
                            ratio,
                            first: Box::new(f),
                            second: Box::new(s),
                        }),
                        (Some(only), None) | (None, Some(only)) => Some(only),
                        (None, None) => None,
                    };
                    results.0.push(combined);
                }
            }
        }
        (results.0.pop().unwrap_or(None), dropped)
    }
}
