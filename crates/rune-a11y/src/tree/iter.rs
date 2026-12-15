#![forbid(unsafe_code)]

use crate::filter::FilterResult;
use crate::model::NodeId;

use super::NodeRef;
use super::TreeView;

// Lazy double-ended filtered child and sibling iterators.
pub(super) struct FilteredChildren<'a, F> {
    tree: TreeView<'a>,
    filter: F,
    front_stack: Vec<(&'a [NodeId], usize)>,
    back_stack: Vec<(&'a [NodeId], usize)>,
    done: bool,
    front_anchor: Option<NodeId>,
    back_anchor: Option<NodeId>,
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> FilteredChildren<'a, F> {
    pub(super) fn new(parent: NodeRef<'a>, filter: F) -> Self {
        let kids = parent.node.children();
        Self {
            tree: parent.tree,
            filter,
            front_stack: vec![(kids, 0)],
            back_stack: vec![(kids, kids.len())],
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
        while let Some((slice, idx)) = self.front_stack.last_mut() {
            if *idx >= slice.len() {
                self.front_stack.pop();
                continue;
            }
            let id = slice[*idx];
            *idx += 1;
            if self.back_anchor == Some(id) {
                self.done = true;
                return None;
            }
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            match (self.filter)(&node) {
                FilterResult::Include => {
                    self.front_anchor = Some(id);
                    return Some(node);
                }
                FilterResult::ExcludeNode => {
                    if !node.node.children().is_empty() {
                        self.front_stack.push((node.node.children(), 0));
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
        while let Some((slice, idx)) = self.back_stack.last_mut() {
            if *idx == 0 {
                self.back_stack.pop();
                continue;
            }
            *idx -= 1;
            let id = slice[*idx];
            if self.front_anchor == Some(id) {
                self.done = true;
                return None;
            }
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            match (self.filter)(&node) {
                FilterResult::Include => {
                    self.back_anchor = Some(id);
                    return Some(node);
                }
                FilterResult::ExcludeNode => {
                    let kids = node.node.children();
                    if !kids.is_empty() {
                        self.back_stack.push((kids, kids.len()));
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
    stack: Vec<(&'a [NodeId], usize)>,
    ancestors: Vec<NodeRef<'a>>,
    collected_back: Option<Vec<NodeRef<'a>>>,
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
            if self.forward {
                let tail = &kids[idx + 1..];
                if !tail.is_empty() {
                    self.ancestors.push(parent);
                    self.stack.push((tail, 0));
                }
            } else {
                let head = &kids[..idx];
                if !head.is_empty() {
                    self.ancestors.push(parent);
                    self.stack.push((head, head.len()));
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
        while let Some((slice, idx)) = self.stack.last_mut() {
            let id = if self.forward {
                if *idx >= slice.len() {
                    self.stack.pop();
                    continue;
                }
                let id = slice[*idx];
                *idx += 1;
                id
            } else {
                if *idx == 0 {
                    self.stack.pop();
                    continue;
                }
                *idx -= 1;
                slice[*idx]
            };
            let Some(node) = self.tree.node_by_id(id) else {
                continue;
            };
            match (self.filter)(&node) {
                FilterResult::Include => return Some(node),
                FilterResult::ExcludeNode => {
                    let kids = node.node.children();
                    if !kids.is_empty() {
                        let start = if self.forward { 0 } else { kids.len() };
                        self.stack.push((kids, start));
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
            return (!buf.is_empty()).then(|| buf.remove(0));
        }
        self.step()
    }
}

impl<'a, F: Fn(&NodeRef<'_>) -> FilterResult> DoubleEndedIterator for FilteredSiblings<'a, F> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.collected_back.is_none() {
            let mut rest = Vec::new();
            while let Some(item) = self.step() {
                rest.push(item);
            }
            self.collected_back = Some(rest);
        }
        self.collected_back.as_mut()?.pop()
    }
}
