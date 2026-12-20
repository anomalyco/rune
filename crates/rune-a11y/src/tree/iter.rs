#![forbid(unsafe_code)]

use std::collections::VecDeque;

use crate::filter::FilterResult;
use crate::model::NodeId;

use super::NodeRef;
use super::TreeView;

// Lazy double-ended filtered child and sibling iterators backed by non-generic traversal cores.
struct FilteredChildrenCore<'a> {
    tree: TreeView<'a>,
    front_stack: Vec<(NodeId, &'a [NodeId], usize)>,
    back_stack: Vec<(NodeId, &'a [NodeId], usize)>,
    done: bool,
    front_anchor: Option<(NodeId, usize)>,
    back_anchor: Option<(NodeId, usize)>,
}

impl<'a> FilteredChildrenCore<'a> {
    #[inline(never)]
    fn new(parent: NodeRef<'a>) -> Self {
        let kids = parent.node.children();
        Self {
            tree: parent.tree,
            front_stack: vec![(parent.id, kids, 0)],
            back_stack: vec![(parent.id, kids, kids.len())],
            done: kids.is_empty(),
            front_anchor: None,
            back_anchor: None,
        }
    }

    #[inline(never)]
    fn next_front(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        if self.done {
            return None;
        }
        while let Some((frame_parent_id, slice, idx)) = self.front_stack.last_mut() {
            if *idx >= slice.len() {
                self.front_stack.pop();
                continue;
            }
            let frame_parent_id = *frame_parent_id;
            let slot_idx = *idx;
            let id = slice[slot_idx];
            *idx += 1;
            let edge = Some((frame_parent_id, slot_idx));
            if self.back_anchor == edge {
                self.done = true;
                return None;
            }
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            if node.parent != edge {
                continue;
            }
            match filter(&node) {
                FilterResult::Include => {
                    self.front_anchor = edge;
                    return Some(node);
                }
                FilterResult::ExcludeNode => {
                    let kids = node.node.children();
                    if !kids.is_empty() {
                        self.front_stack.push((node.id, kids, 0));
                    }
                }
                FilterResult::ExcludeSubtree => {}
            }
        }
        self.done = true;
        None
    }

    #[inline(never)]
    fn next_back(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        if self.done {
            return None;
        }
        while let Some((frame_parent_id, slice, idx)) = self.back_stack.last_mut() {
            if *idx == 0 {
                self.back_stack.pop();
                continue;
            }
            *idx -= 1;
            let frame_parent_id = *frame_parent_id;
            let slot_idx = *idx;
            let id = slice[slot_idx];
            let edge = Some((frame_parent_id, slot_idx));
            if self.front_anchor == edge {
                self.done = true;
                return None;
            }
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            if node.parent != edge {
                continue;
            }
            match filter(&node) {
                FilterResult::Include => {
                    self.back_anchor = edge;
                    return Some(node);
                }
                FilterResult::ExcludeNode => {
                    let kids = node.node.children();
                    if !kids.is_empty() {
                        self.back_stack.push((node.id, kids, kids.len()));
                    }
                }
                FilterResult::ExcludeSubtree => {}
            }
        }
        self.done = true;
        None
    }
}

pub(super) struct FilteredChildren<'a, F> {
    core: FilteredChildrenCore<'a>,
    filter: F,
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> FilteredChildren<'a, F> {
    #[inline]
    pub(super) fn new(parent: NodeRef<'a>, filter: F) -> Self {
        Self {
            core: FilteredChildrenCore::new(parent),
            filter,
        }
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> Iterator for FilteredChildren<'a, F> {
    type Item = NodeRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.core.next_front(&self.filter)
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> DoubleEndedIterator for FilteredChildren<'a, F> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.core.next_back(&self.filter)
    }
}

struct FilteredSiblingsCore<'a> {
    tree: TreeView<'a>,
    forward: bool,
    stack: Vec<(NodeId, &'a [NodeId], usize, usize)>,
    ancestors: Vec<NodeRef<'a>>,
    collected_back: Option<VecDeque<NodeRef<'a>>>,
}

impl<'a> FilteredSiblingsCore<'a> {
    #[inline(never)]
    fn new(
        start: NodeRef<'a>,
        forward: bool,
        filter: &dyn Fn(&NodeRef<'_>) -> FilterResult,
    ) -> Self {
        let mut this = Self {
            tree: start.tree,
            forward,
            stack: Vec::new(),
            ancestors: Vec::new(),
            collected_back: None,
        };
        this.push_parent_slices(start, filter);
        this
    }

    fn push_parent_slices(
        &mut self,
        start: NodeRef<'a>,
        filter: &dyn Fn(&NodeRef<'_>) -> FilterResult,
    ) {
        let mut cur = start;
        while let Some((parent, idx)) = cur.parent_and_index() {
            let kids = parent.node.children();
            if kids.get(idx) != Some(&cur.id) {
                break;
            }
            if self.forward {
                let tail = &kids[idx + 1..];
                if !tail.is_empty() {
                    self.ancestors.push(parent);
                    self.stack.push((parent.id, tail, idx + 1, 0));
                }
            } else {
                let head = &kids[..idx];
                if !head.is_empty() {
                    self.ancestors.push(parent);
                    self.stack.push((parent.id, head, 0, head.len()));
                }
            }
            if filter(&parent) == FilterResult::Include {
                break;
            }
            cur = parent;
        }
        self.stack.reverse();
    }

    fn step(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        while let Some((frame_parent_id, slice, base_idx, idx)) = self.stack.last_mut() {
            let local_idx = if self.forward {
                if *idx >= slice.len() {
                    self.stack.pop();
                    continue;
                }
                let local = *idx;
                *idx += 1;
                local
            } else {
                if *idx == 0 {
                    self.stack.pop();
                    continue;
                }
                *idx -= 1;
                *idx
            };
            let frame_parent_id = *frame_parent_id;
            let slot_idx = *base_idx + local_idx;
            let id = slice[local_idx];
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            if node.parent != Some((frame_parent_id, slot_idx)) {
                continue;
            }
            match filter(&node) {
                FilterResult::Include => return Some(node),
                FilterResult::ExcludeNode => {
                    let kids = node.node.children();
                    if !kids.is_empty() {
                        let start = if self.forward { 0 } else { kids.len() };
                        self.stack.push((node.id, kids, 0, start));
                    }
                }
                FilterResult::ExcludeSubtree => {}
            }
        }
        None
    }

    #[inline(never)]
    fn next_front(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        if let Some(buf) = self.collected_back.as_mut() {
            return buf.pop_front();
        }
        self.step(filter)
    }

    #[inline(never)]
    fn next_back(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        if self.collected_back.is_none() {
            let mut rest = VecDeque::new();
            while let Some(item) = self.step(filter) {
                rest.push_back(item);
            }
            self.collected_back = Some(rest);
        }
        self.collected_back.as_mut()?.pop_back()
    }
}

pub(super) struct FilteredSiblings<'a, F> {
    core: FilteredSiblingsCore<'a>,
    filter: F,
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> FilteredSiblings<'a, F> {
    #[inline]
    pub(super) fn following(node: NodeRef<'a>, filter: F) -> Self {
        let core = FilteredSiblingsCore::new(node, true, &filter);
        Self { core, filter }
    }

    #[inline]
    pub(super) fn preceding(node: NodeRef<'a>, filter: F) -> Self {
        let core = FilteredSiblingsCore::new(node, false, &filter);
        Self { core, filter }
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> Iterator for FilteredSiblings<'a, F> {
    type Item = NodeRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.core.next_front(&self.filter)
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> DoubleEndedIterator for FilteredSiblings<'a, F> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.core.next_back(&self.filter)
    }
}

#[cfg(test)]
#[path = "iter_tests.rs"]
mod tests;
