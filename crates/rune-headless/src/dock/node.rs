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

struct RetainGuard<Id>(Vec<Option<DockNode<Id>>>);

impl<Id> Drop for RetainGuard<Id> {
    fn drop(&mut self) {
        while let Some(entry) = self.0.pop() {
            if let Some(node) = entry { drop_node_iter(node); }
        }
    }
}

#[inline(never)]
fn run_postorder_walk(step: &mut dyn FnMut(Option<(DockAxis, f32)>) -> Option<(DockAxis, f32)>) {
    let mut ops: Vec<Option<(DockAxis, f32)>> = vec![None];
    while let Some(op) = ops.pop() {
        if let Some(split) = step(op) {
            ops.push(Some(split));
            ops.push(None);
            ops.push(None);
        }
    }
}

#[inline(never)]
fn leaf_rects_inner(bounds: [f32; 4], step: &mut dyn FnMut([f32; 4]) -> Option<(DockAxis, f32)>) {
    let mut rects = vec![bounds];
    while let Some([x, y, raw_w, raw_h]) = rects.pop() {
        let w = if raw_w.is_finite() { raw_w.max(0.0) } else { 0.0 };
        let h = if raw_h.is_finite() { raw_h.max(0.0) } else { 0.0 };
        if let Some((axis, ratio)) = step([x, y, w, h]) {
            let r = clamp_dock_ratio(ratio, 0.0, 1.0);
            let (a, b) = match axis {
                DockAxis::Horizontal => ([x, y, w * r, h], [x + w * r, y, (w - w * r).max(0.0), h]),
                DockAxis::Vertical => ([x, y, w, h * r], [x, y + h * r, w, (h - h * r).max(0.0)]),
            };
            rects.push(b);
            rects.push(a);
        }
    }
}

enum FindStep {
    Visit,
    Enter(DockBranch),
    Pop,
}

enum FindOutcome {
    Match,
    Miss,
    Split,
}

#[inline(never)]
fn find_path_inner(out: &mut Vec<DockBranch>, next_node: &mut dyn FnMut() -> FindOutcome) -> bool {
    let mut stack = vec![FindStep::Visit];
    while let Some(step) = stack.pop() {
        match step {
            FindStep::Visit => {}
            FindStep::Enter(branch) => out.push(branch),
            FindStep::Pop => {
                out.pop();
                continue;
            }
        }
        match next_node() {
            FindOutcome::Match => return true,
            FindOutcome::Miss => {}
            FindOutcome::Split => {
                stack.push(FindStep::Pop);
                stack.push(FindStep::Enter(DockBranch::Second));
                stack.push(FindStep::Pop);
                stack.push(FindStep::Enter(DockBranch::First));
            }
        }
    }
    false
}

#[inline(never)]
fn diverging_branch_index(path_a: &[DockBranch], path_b: &[DockBranch]) -> Option<usize> {
    let mut lca = 0usize;
    while lca < path_a.len() && lca < path_b.len() && path_a[lca] == path_b[lca] {
        lca += 1;
    }
    (lca < path_a.len() && lca < path_b.len()).then_some(lca)
}

#[inline(never)]
fn walk_preorder<'a, Id>(root: &'a DockNode<Id>, on_leaf: &mut dyn FnMut(&'a Id) -> bool) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            DockNode::Leaf(id) => if !on_leaf(id) { return false; }
            DockNode::Split { first, second, .. } => { stack.push(second); stack.push(first); }
        }
    }
    true
}

impl<Id: Clone> Clone for DockNode<Id> {
    fn clone(&self) -> Self {
        let mut work = vec![self];
        let mut values: Vec<Self> = Vec::new();
        run_postorder_walk(&mut |op| match op {
            None => match work.pop()? {
                Self::Leaf(id) => { values.push(Self::Leaf(id.clone())); None }
                Self::Split { axis, ratio, first, second } => {
                    work.push(second);
                    work.push(first);
                    Some((*axis, *ratio))
                }
            },
            Some((axis, ratio)) => {
                let second = Box::new(values.pop().expect("clone second child"));
                let first = Box::new(values.pop().expect("clone first child"));
                values.push(Self::Split { axis, ratio, first, second });
                None
            }
        });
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
        walk_preorder(self, &mut |_| { count += 1; true });
        count
    }

    /// Appends references to all leaves in left-to-right / top-to-bottom order.
    pub fn visit_panes<'a>(&'a self, out: &mut Vec<&'a Id>) {
        walk_preorder(self, &mut |id| { out.push(id); true });
    }

    /// Appends `(leaf_id, [x, y, w, h])` for each leaf subdivided inside `bounds`.
    #[inline]
    pub fn leaf_rects<'a>(&'a self, bounds: [f32; 4], out: &mut Vec<(&'a Id, [f32; 4])>) {
        let mut nodes = vec![self];
        leaf_rects_inner(bounds, &mut |rect| match nodes.pop()? {
            Self::Leaf(id) => { out.push((id, rect)); None }
            Self::Split { axis, ratio, first, second } => {
                nodes.push(second);
                nodes.push(first);
                Some((*axis, *ratio))
            }
        });
    }

    /// Returns `true` when `id` appears as a leaf in this subtree.
    pub fn contains(&self, id: &Id) -> bool where Id: PartialEq {
        !walk_preorder(self, &mut |leaf| leaf != id)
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
        let mut nodes = vec![self];
        find_path_inner(out, &mut || match nodes.pop() {
            Some(Self::Leaf(leaf)) if leaf == id => FindOutcome::Match,
            Some(Self::Split { first, second, .. }) => {
                nodes.push(second);
                nodes.push(first);
                FindOutcome::Split
            }
            Some(Self::Leaf(_)) | None => FindOutcome::Miss,
        })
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
        let Some(lca) = diverging_branch_index(&path_a, &path_b) else { return false; };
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

    fn take_path(self, target: &Id) -> Result<(Self, Vec<ParentSplit<Id>>), Self> where Id: PartialEq {
        let mut path = Vec::new();
        if !self.find_path(target, &mut path) {
            return Err(self);
        }
        let mut parents = Vec::with_capacity(path.len());
        let mut cur = self;
        for branch in path {
            let Self::Split { axis, ratio, first, second } = cur else {
                return Err(rebuild_path(Some(cur), parents).expect("non-empty path"));
            };
            let (next, sibling) = match branch {
                DockBranch::First => (*first, second),
                DockBranch::Second => (*second, first),
            };
            parents.push(ParentSplit { axis, ratio, branch, sibling });
            cur = next;
        }
        Ok((cur, parents))
    }

    pub(super) fn split_leaf(self, target: &Id, incoming: Id, edge: DockEdge, ratio_in: f32) -> Result<Self, (Self, Id)>
    where
        Id: PartialEq,
    {
        let (cur, parents) = match self.take_path(target) {
            Ok(found) => found,
            Err(restored) => return Err((restored, incoming)),
        };
        Ok(rebuild_path(Some(wrap_split(cur, incoming, edge, ratio_in)), parents).expect("non-empty path"))
    }

    pub(super) fn remove_leaf(self, id: &Id) -> (Option<Self>, bool) where Id: PartialEq {
        let (cur, parents) = match self.take_path(id) {
            Ok(found) => found,
            Err(restored) => return (Some(restored), false),
        };
        drop(cur);
        (rebuild_path(None, parents), true)
    }

    #[inline]
    pub(super) fn retain_leaves<F: FnMut(&Id) -> bool>(self, keep: &mut F) -> (Option<Self>, usize) {
        self.retain_leaves_dyn(keep)
    }

    fn retain_leaves_dyn(self, keep: &mut dyn FnMut(&Id) -> bool) -> (Option<Self>, usize) {
        let mut work = IterDropNodes(vec![self]);
        let mut results = RetainGuard(Vec::new());
        let mut dropped = 0usize;
        run_postorder_walk(&mut |op| match op {
            None => match work.0.pop()? {
                Self::Leaf(id) => {
                    let kept = if keep(&id) { Some(Self::Leaf(id)) } else { dropped += 1; None };
                    results.0.push(kept);
                    None
                }
                Self::Split { axis, ratio, first, second } => {
                    work.0.push(*second);
                    work.0.push(*first);
                    Some((axis, ratio))
                }
            },
            Some((axis, ratio)) => {
                let second = results.0.pop().expect("retain second child");
                let first = results.0.pop().expect("retain first child");
                results.0.push(match (first, second) {
                    (Some(f), Some(s)) => Some(Self::Split { axis, ratio, first: Box::new(f), second: Box::new(s) }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                });
                None
            }
        });
        (results.0.pop().unwrap_or(None), dropped)
    }
}
