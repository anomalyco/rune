//! Scoped AT-SPI2 `Hypertext` and `Hyperlink` resolution using Unicode scalar (`char`) offsets
//! matching `node_text` (`org.a11y.atspi.Text`).

use std::collections::HashMap;

use crate::filter::{FilterResult, common_filter as filter};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::NodeRef;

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
    let mut outermost_link = None;
    let mut cur = run.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            return outermost_link;
        }
        if is_text_boundary(&ancestor) || NodeWrapper(&ancestor).supports_text() {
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

#[inline]
fn extend_span(slot: &mut Option<(usize, usize)>, start: usize, end: usize) {
    match slot {
        Some((s, e)) => {
            *s = (*s).min(start);
            *e = (*e).max(end);
        }
        None => *slot = Some((start, end)),
    }
}

/// Computes `(link_id, Option<(start_usv, end_usv)>)` in document order. Links without owned
/// `Role::TextRun` descendants (such as leaf sibling links or links inside a `long_text` field)
/// are retained for `GetNLinks`/`GetLink` with `None` spans (`StartIndex`/`EndIndex == -1`).
fn collect_link_spans(container: NodeRef<'_>) -> Vec<(NodeId, Option<(usize, usize)>)> {
    let root_id = container.id();
    let mut entries: Vec<(NodeId, Option<(usize, usize)>)> = container
        .filtered_children(move |n| hypertext_link_filter(root_id, n))
        .map(|n| (n.id(), None))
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
            extend_span(&mut entries[idx].1, run_start, run_end);
        }
    }
    entries
}

pub(crate) fn link_index_at(container: NodeRef<'_>, character_offset: i32) -> i32 {
    let Ok(offset) = usize::try_from(character_offset) else {
        return -1;
    };
    let spans = collect_link_spans(container);
    for (idx, (_, span)) in spans.into_iter().enumerate() {
        if let Some((start, end)) = span
            && offset >= start
            && offset < end
        {
            return i32::try_from(idx).unwrap_or(-1);
        }
    }
    -1
}

pub(crate) fn hyperlink_span(link: NodeRef<'_>) -> Option<(i32, i32)> {
    let container = enclosing_hypertext(link)?;
    if !container.supports_text_ranges() {
        return None;
    }
    let root_id = container.id();
    let target_id = link.id();
    let is_masked = container.text_runs_need_masking();
    let mut cursor = 0usize;
    let mut span: Option<(usize, usize)> = None;
    for run in container.text_runs() {
        let run_len = run_usv_len(&run, is_masked);
        let Some(run_end) = cursor.checked_add(run_len) else {
            break;
        };
        let run_start = cursor;
        cursor = run_end;

        if owning_link_in_scope(run, root_id) == Some(target_id) {
            extend_span(&mut span, run_start, run_end);
        }
    }
    let (start, end) = span?;
    Some((i32::try_from(start).ok()?, i32::try_from(end).ok()?))
}
