#![forbid(unsafe_code)]

use std::collections::VecDeque;

use crate::filter::FilterResult;
use crate::model::NodeId;

use super::NodeRef;
use super::TreeView;

// Lazy double-ended filtered child and sibling iterators.
pub(super) struct FilteredChildren<'a, F> {
    tree: TreeView<'a>,
    filter: F,
    front_stack: Vec<(NodeId, &'a [NodeId], usize)>,
    back_stack: Vec<(NodeId, &'a [NodeId], usize)>,
    done: bool,
    front_anchor: Option<(NodeId, usize)>,
    back_anchor: Option<(NodeId, usize)>,
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> FilteredChildren<'a, F> {
    pub(super) fn new(parent: NodeRef<'a>, filter: F) -> Self {
        let kids = parent.node.children();
        Self {
            tree: parent.tree,
            filter,
            front_stack: vec![(parent.id, kids, 0)],
            back_stack: vec![(parent.id, kids, kids.len())],
            done: kids.is_empty(),
            front_anchor: None,
            back_anchor: None,
        }
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> Iterator for FilteredChildren<'a, F> {
    type Item = NodeRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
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
            match (self.filter)(&node) {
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
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> DoubleEndedIterator for FilteredChildren<'a, F> {
    fn next_back(&mut self) -> Option<Self::Item> {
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
            match (self.filter)(&node) {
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

pub(super) struct FilteredSiblings<'a, F> {
    tree: TreeView<'a>,
    filter: F,
    forward: bool,
    stack: Vec<(NodeId, &'a [NodeId], usize, usize)>,
    ancestors: Vec<NodeRef<'a>>,
    collected_back: Option<VecDeque<NodeRef<'a>>>,
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> FilteredSiblings<'a, F> {
    pub(super) fn following(node: NodeRef<'a>, filter: F) -> Self {
        let mut this = Self {
            tree: node.tree,
            filter,
            forward: true,
            stack: Vec::new(),
            ancestors: Vec::new(),
            collected_back: None,
        };
        this.push_parent_slices(node);
        this
    }

    pub(super) fn preceding(node: NodeRef<'a>, filter: F) -> Self {
        let mut this = Self {
            tree: node.tree,
            filter,
            forward: false,
            stack: Vec::new(),
            ancestors: Vec::new(),
            collected_back: None,
        };
        this.push_parent_slices(node);
        this
    }

    fn push_parent_slices(&mut self, start: NodeRef<'a>) {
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
            if (self.filter)(&parent) == FilterResult::Include {
                break;
            }
            cur = parent;
        }
        self.stack.reverse();
    }

    fn step(&mut self) -> Option<NodeRef<'a>> {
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
            match (self.filter)(&node) {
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
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> Iterator for FilteredSiblings<'a, F> {
    type Item = NodeRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(buf) = self.collected_back.as_mut() {
            return buf.pop_front();
        }
        self.step()
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> DoubleEndedIterator for FilteredSiblings<'a, F> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.collected_back.is_none() {
            let mut rest = VecDeque::new();
            while let Some(item) = self.step() {
                rest.push_back(item);
            }
            self.collected_back = Some(rest);
        }
        self.collected_back.as_mut()?.pop_back()
    }
}

#[cfg(test)]
#[path = "iter_tests.rs"]
mod tests;
