#![forbid(unsafe_code)]

use crate::filter::FilterResult;
use crate::model::NodeId;

use super::NodeRef;
use super::TreeView;

/// Small LIFO stack storing up to two traversal frames inline before spilling to a `Vec`.
///
/// Invariant: `spill` is non-empty only when `inline_len == 2`, and the logical sequence from
/// bottom to top is `slots[..inline_len]` followed by `spill[..]`.
struct InlineFrames<T> {
    slots: [Option<T>; 2],
    inline_len: u8,
    spill: Vec<T>,
}

impl<T> InlineFrames<T> {
    #[inline]
    const fn new() -> Self {
        Self {
            slots: [None, None],
            inline_len: 0,
            spill: Vec::new(),
        }
    }

    #[cfg(test)]
    #[inline]
    fn is_empty(&self) -> bool {
        self.inline_len == 0 && self.spill.is_empty()
    }

    #[inline]
    fn push(&mut self, val: T) {
        if self.inline_len < 2 && self.spill.is_empty() {
            self.slots[usize::from(self.inline_len)] = Some(val);
            self.inline_len += 1;
        } else {
            self.spill.push(val);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if let Some(val) = self.spill.pop() {
            return Some(val);
        }
        if self.inline_len == 0 {
            return None;
        }
        self.inline_len -= 1;
        self.slots[usize::from(self.inline_len)].take()
    }

    #[inline]
    fn last_mut(&mut self) -> Option<&mut T> {
        if let Some(val) = self.spill.last_mut() {
            return Some(val);
        }
        if self.inline_len == 0 {
            return None;
        }
        self.slots[usize::from(self.inline_len - 1)].as_mut()
    }

    #[cfg(test)]
    #[inline]
    fn clear(&mut self) {
        self.spill.clear();
        self.slots[0] = None;
        self.slots[1] = None;
        self.inline_len = 0;
    }

    #[inline]
    fn reverse(&mut self) {
        match self.spill.as_mut_slice() {
            [] => {
                if self.inline_len == 2 {
                    self.slots.swap(0, 1);
                }
            }
            [only] => {
                if let Some(first) = self.slots[0].as_mut() {
                    core::mem::swap(first, only);
                }
            }
            spill => {
                spill.reverse();
                if let Some(first) = self.slots[0].as_mut() {
                    core::mem::swap(first, &mut spill[0]);
                }
                if let Some(second) = self.slots[1].as_mut() {
                    core::mem::swap(second, &mut spill[1]);
                }
                spill.swap(0, 1);
                spill.rotate_left(2);
            }
        }
    }
}

// Lazy double-ended filtered child and sibling iterators backed by non-generic traversal cores.
struct FilteredChildrenCore<'a> {
    tree: TreeView<'a>,
    front_stack: InlineFrames<(NodeId, &'a [NodeId], usize)>,
    back_stack: InlineFrames<(NodeId, &'a [NodeId], usize)>,
    done: bool,
    front_anchor: Option<(NodeId, usize)>,
    back_anchor: Option<(NodeId, usize)>,
}

impl<'a> FilteredChildrenCore<'a> {
    #[inline(never)]
    fn new(parent: NodeRef<'a>) -> Self {
        let kids = parent.node.children();
        let done = kids.is_empty();
        let mut front_stack = InlineFrames::new();
        let mut back_stack = InlineFrames::new();
        if !done {
            front_stack.push((parent.id, kids, 0));
            back_stack.push((parent.id, kids, kids.len()));
        }
        Self {
            tree: parent.tree,
            front_stack,
            back_stack,
            done,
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
    stack: InlineFrames<(NodeId, &'a [NodeId], usize, usize)>,
    collected_back: Option<(Vec<NodeRef<'a>>, usize)>,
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
            stack: InlineFrames::new(),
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
                    self.stack.push((parent.id, tail, idx + 1, 0));
                }
            } else {
                let head = &kids[..idx];
                if !head.is_empty() {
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
        if let Some((items, head)) = self.collected_back.as_mut() {
            let item = items.get(*head).copied()?;
            *head += 1;
            return Some(item);
        }
        self.step(filter)
    }

    #[inline(never)]
    fn next_back(&mut self, filter: &dyn Fn(&NodeRef<'_>) -> FilterResult) -> Option<NodeRef<'a>> {
        if self.collected_back.is_none() {
            let mut rest = Vec::new();
            while let Some(item) = self.step(filter) {
                rest.push(item);
            }
            self.collected_back = Some((rest, 0));
        }
        let (items, head) = self.collected_back.as_mut()?;
        if items.len() <= *head {
            return None;
        }
        items.pop()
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

#[cfg(test)]
#[path = "iter_fast_tests.rs"]
mod fast_tests;
