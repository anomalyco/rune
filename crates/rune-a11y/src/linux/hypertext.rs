//! Scoped AT-SPI2 `Hypertext` and `Hyperlink` resolution using Unicode scalar (`char`) offsets
//! matching `node_text` (`org.a11y.atspi.Text`).

use std::collections::{HashMap, HashSet};

use crate::filter::{FilterResult, common_filter as filter};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::NodeRef;

use super::wire::{Interface, InterfaceSet};
use super::wrapper::NodeWrapper;

#[inline]
fn is_text_boundary(node: &NodeRef<'_>) -> bool {
    node.is_text_input()
        || matches!(
            node.role(),
            Role::Document | Role::RootWebArea | Role::Terminal
        )
}

/// Keeps each included `Role::Link` owned by its single nearest enclosing `Text` container (and
/// never crosses nested text boundaries or descends into nested links), ensuring `Hyperlink`
/// `StartIndex`/`EndIndex` always match the owning container's `Hypertext::GetLinkIndex`.
fn hypertext_link_filter(root_id: NodeId, node: &NodeRef<'_>) -> FilterResult {
    if node.id() == root_id {
        return FilterResult::ExcludeNode;
    }
    if is_text_boundary(node) || NodeWrapper(node).supports_text() {
        return FilterResult::ExcludeSubtree;
    }
    match filter(node) {
        FilterResult::ExcludeSubtree => FilterResult::ExcludeSubtree,
        FilterResult::Include if node.role() == Role::Link => FilterResult::Include,
        FilterResult::Include | FilterResult::ExcludeNode => FilterResult::ExcludeNode,
    }
}

pub(crate) fn has_links(node: &NodeRef<'_>) -> bool {
    let root_id = node.id();
    node.filtered_children(move |n| hypertext_link_filter(root_id, n))
        .next()
        .is_some()
}

pub(crate) fn n_links(node: NodeRef<'_>) -> i32 {
    let root_id = node.id();
    let count = node
        .filtered_children(move |n| hypertext_link_filter(root_id, n))
        .count();
    i32::try_from(count).unwrap_or(i32::MAX)
}

pub(crate) fn link_at(node: NodeRef<'_>, index: i32) -> Option<NodeId> {
    let idx = usize::try_from(index).ok()?;
    let root_id = node.id();
    node.filtered_children(move |n| hypertext_link_filter(root_id, n))
        .nth(idx)
        .map(|n| n.id())
}

fn enclosing_hypertext<'a>(link: NodeRef<'a>) -> Option<NodeRef<'a>> {
    if link.role() != Role::Link || filter(&link) != FilterResult::Include {
        return None;
    }
    let mut cur = link.parent();
    while let Some(ancestor) = cur {
        if filter(&ancestor) == FilterResult::ExcludeSubtree {
            return None;
        }
        if NodeWrapper(&ancestor).supports_text() {
            return Some(ancestor);
        }
        if is_text_boundary(&ancestor) || ancestor.role() == Role::Link {
            return None;
        }
        cur = ancestor.parent();
    }
    None
}

fn owning_link_in_scope(run: NodeRef<'_>, root_id: NodeId) -> Option<NodeId> {
    if filter(&run) == FilterResult::ExcludeSubtree {
        return None;
    }
    let mut outermost_link = None;
    let mut cur = run.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            return outermost_link;
        }
        if is_text_boundary(&ancestor)
            || NodeWrapper(&ancestor).supports_text()
            || filter(&ancestor) == FilterResult::ExcludeSubtree
        {
            return None;
        }
        if ancestor.role() == Role::Link {
            outermost_link = Some(ancestor.id());
        }
        cur = ancestor.parent();
    }
    None
}

#[inline]
fn run_usv_len(run: &NodeRef<'_>, is_masked: bool) -> usize {
    if is_masked {
        run.data().character_lengths().len()
    } else {
        run.data().value().unwrap_or_default().chars().count()
    }
}

/// Appends `[start, end)`, coalescing only strictly adjacent runs so excluded nested text
/// (such as `Label(B)` or a hidden subtree between `A` and `C`) is never bridged.
#[inline]
fn push_owned_range(ranges: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some((_, prev_end)) = ranges.last_mut()
        && *prev_end == start
    {
        *prev_end = end;
    } else {
        ranges.push((start, end));
    }
}

/// Computes `(link_id, owned_ranges)` in document order. Links without owned `Role::TextRun`
/// descendants (such as leaf sibling links or links inside a `long_text` field) are retained
/// for `GetNLinks`/`GetLink` with empty ranges (`StartIndex`/`EndIndex == -1`).
fn collect_link_ranges(container: NodeRef<'_>) -> Vec<(NodeId, Vec<(usize, usize)>)> {
    let root_id = container.id();
    let mut entries: Vec<(NodeId, Vec<(usize, usize)>)> = container
        .filtered_children(move |n| hypertext_link_filter(root_id, n))
        .map(|n| (n.id(), Vec::new()))
        .collect();
    if entries.is_empty() || !container.supports_text_ranges() {
        return entries;
    }

    let index_by_id: HashMap<NodeId, usize> = entries
        .iter()
        .enumerate()
        .map(|(idx, (id, _))| (*id, idx))
        .collect();
    let is_masked = container.text_runs_need_masking();
    let mut cursor = 0usize;
    for run in container.text_runs() {
        let run_len = run_usv_len(&run, is_masked);
        let Some(run_end) = cursor.checked_add(run_len) else {
            break;
        };
        let run_start = cursor;
        cursor = run_end;

        if let Some(link_id) = owning_link_in_scope(run, root_id)
            && let Some(&idx) = index_by_id.get(&link_id)
        {
            push_owned_range(&mut entries[idx].1, run_start, run_end);
        }
    }
    entries
}

pub(crate) fn link_index_at(container: NodeRef<'_>, character_offset: i32) -> i32 {
    let Ok(offset) = usize::try_from(character_offset) else {
        return -1;
    };
    for (idx, (_, ranges)) in collect_link_ranges(container).into_iter().enumerate() {
        if ranges
            .iter()
            .any(|&(start, end)| offset >= start && offset < end)
        {
            return i32::try_from(idx).unwrap_or(-1);
        }
    }
    -1
}

/// Returns the link's single contiguous `(start, end)` Unicode-scalar span inside its owning
/// `Text` container, or `None` when it owns no runs or its owned runs are split across excluded
/// nested text (so `StartIndex`/`EndIndex` never bridge non-link characters).
pub(crate) fn hyperlink_span(link: NodeRef<'_>) -> Option<(i32, i32)> {
    let container = enclosing_hypertext(link)?;
    if !container.supports_text_ranges() {
        return None;
    }
    let root_id = container.id();
    let target_id = link.id();
    let is_masked = container.text_runs_need_masking();
    let mut cursor = 0usize;
    let mut ranges = Vec::new();
    for run in container.text_runs() {
        let run_len = run_usv_len(&run, is_masked);
        let Some(run_end) = cursor.checked_add(run_len) else {
            break;
        };
        let run_start = cursor;
        cursor = run_end;

        if owning_link_in_scope(run, root_id) == Some(target_id) {
            push_owned_range(&mut ranges, run_start, run_end);
        }
    }
    match ranges.as_slice() {
        &[(start, end)] => Some((i32::try_from(start).ok()?, i32::try_from(end).ok()?)),
        _ => None,
    }
}

fn is_exposed(node: &NodeRef<'_>) -> bool {
    if filter(node) != FilterResult::Include {
        return false;
    }
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if filter(&ancestor) == FilterResult::ExcludeSubtree {
            return false;
        }
        cur = ancestor.parent();
    }
    true
}

/// Tracks enclosing `Text` ancestors across old and new parent chains during a tree update so
/// unchanged containers (e.g. `Document` above a mutated `Paragraph`) gain or lose
/// `Interface::Hypertext` on D-Bus without duplicating directly-updated nodes.
#[derive(Default)]
pub(crate) struct HypertextTracker {
    candidates: HashMap<NodeId, (Option<bool>, Option<bool>)>,
    handled: HashSet<NodeId>,
}

impl HypertextTracker {
    pub(crate) fn mark_handled(&mut self, id: NodeId) {
        self.handled.insert(id);
    }

    pub(crate) fn record_old(&mut self, node: &NodeRef<'_>) {
        self.record_chain(node, false);
    }

    pub(crate) fn record_new(&mut self, node: &NodeRef<'_>) {
        self.record_chain(node, true);
    }

    fn record_chain(&mut self, node: &NodeRef<'_>, is_new: bool) {
        let mut cur = node.parent();
        while let Some(ancestor) = cur {
            if NodeWrapper(&ancestor).supports_text() {
                let entry = self.candidates.entry(ancestor.id()).or_default();
                let slot = if is_new { &mut entry.1 } else { &mut entry.0 };
                if slot.is_none() {
                    *slot = Some(is_exposed(&ancestor) && has_links(&ancestor));
                }
            }
            cur = ancestor.parent();
        }
    }

    pub(crate) fn reconcile(
        &mut self,
        added: &HashSet<NodeId>,
        removed: &HashSet<NodeId>,
        mut register: impl FnMut(NodeId, InterfaceSet),
        mut unregister: impl FnMut(NodeId, InterfaceSet),
    ) {
        let iface = InterfaceSet::new(Interface::Hypertext);
        for (id, (old, new)) in self.candidates.drain() {
            if added.contains(&id) || removed.contains(&id) || self.handled.contains(&id) {
                continue;
            }
            match (old.unwrap_or(false), new.unwrap_or(false)) {
                (false, true) => register(id, iface),
                (true, false) => unregister(id, iface),
                _ => {}
            }
        }
    }
}
