//! Document-scoped Windows UI Automation `ITextProvider` / `ITextRangeProvider` helpers:
//! `GetEnclosingElement`, `GetChildren`, `RangeFromChild`, `GetVisibleRanges`, and the shared
//! text-range boundary predicate used by `changes.rs` for `TextChanged` bubbling.

use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{ComPtr, ComResult, HResult, IUnknown, base_from_slot};
use rune_win32::Win32::System::Com::SAFEARRAY;

use crate::long_text::{drawn_lines, long_text};
use crate::text::{InnerPosition, TextRange};
use crate::{FilterResult, NodeId, NodeRef, Rect, Role, common_filter as filter};

use super::com::{
    IRawElementProviderSimple, IRawElementProviderSimpleVtbl, ITextChildProviderVtbl,
    ITextRangeProvider, agile_iunknown_vtbl_for_slot,
};
use super::node::{PlatformNode, PlatformNodeCom, VTBL_SIMPLE, com_out_ptr};
use super::table_scroll::providers_safe_array;
use super::text::PlatformRange;
use super::text_move::uia_catch;
use super::util::{element_not_available, invalid_arg, safe_array_from_com_slice};

const _: () = assert!(offset_of!(PlatformNodeCom, vtbl_simple) == 0);

/// Matches `crate::text::range::text_node_filter`: nested text inputs, documents, and terminals
/// own their own `TextPattern` text ranges and do not merge into an enclosing `Role::Document`.
#[inline]
pub(super) fn is_text_boundary(node: &NodeRef<'_>) -> bool {
    node.is_text_input()
        || matches!(node.role(), Role::Document | Role::RootWebArea | Role::Terminal)
}

/// Returns the nearest strict ancestor text-range boundary supporting `TextPattern` (excluding
/// `long_text` fields, which own no `TextRun` subtree), stopping at intermediate boundaries so
/// descendants of an empty inner text input never leak into an outer container, and descendants
/// of an empty inner document stay scoped to that inner document.
pub(super) fn enclosing_text_container<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if is_text_boundary(&ancestor) {
            return (ancestor.supports_text_ranges() && long_text(&ancestor).is_none())
                .then_some(ancestor);
        }
        cur = ancestor.parent();
    }
    None
}

fn range_from_child_node<'a>(root: NodeRef<'a>, child: &NodeRef<'a>) -> ComResult<TextRange<'a>> {
    if long_text(&root).is_some() || !is_strict_descendant_in_text_scope(child, root.id()) {
        return Err(invalid_arg());
    }
    if !root.supports_text_ranges() {
        return Err(element_not_available());
    }
    // Per UIA `ITextProvider::RangeFromChild`, return a spanning range over the child's text runs,
    // or a degenerate range at its insertion point when it owns no text runs inside this provider.
    if let Some((first, last)) = child_text_run_span(root.id(), child) {
        Ok(span_range(root, first, last))
    } else {
        insertion_range(root, child).ok_or_else(element_not_available)
    }
}

#[inline]
fn text_run_filter(root_id: NodeId, node: &NodeRef<'_>) -> FilterResult {
    if node.id() == root_id || node.role() == Role::TextRun {
        FilterResult::Include
    } else if is_text_boundary(node) {
        FilterResult::ExcludeSubtree
    } else {
        FilterResult::ExcludeNode
    }
}

/// Checked 1-instruction static-vtable-pointer downcast rejecting null and any foreign
/// `IRawElementProviderSimple` implementation with `E_INVALIDARG`.
///
/// # Safety
/// If `*child` is non-null, it must point to a valid live COM interface whose first word is a
/// readable vtable pointer and remain alive for the duration of the returned borrow.
unsafe fn downcast_node(child: &*mut c_void) -> ComResult<&PlatformNode> {
    let raw = *child;
    if raw.is_null() {
        return Err(invalid_arg());
    }
    // SAFETY: Caller guarantees non-null `raw` is a live COM interface pointer.
    let vtbl = unsafe { *raw.cast::<*const IRawElementProviderSimpleVtbl>() };
    if !ptr::eq(vtbl, &raw const VTBL_SIMPLE) {
        return Err(invalid_arg());
    }
    // SAFETY: Matching `VTBL_SIMPLE` (and `offset_of!(PlatformNodeCom, vtbl_simple) == 0`) proves
    // `raw` points to a live `PlatformNodeCom` slot-0 pointer.
    Ok(unsafe { &(*raw.cast::<PlatformNodeCom>()).inner })
}

#[inline]
fn span_range<'a>(root: NodeRef<'a>, first: NodeRef<'a>, last: NodeRef<'a>) -> TextRange<'a> {
    let end_idx = last.data().character_lengths().len();
    TextRange {
        node: root,
        start: InnerPosition { node: first, character_index: 0 },
        end: InnerPosition { node: last, character_index: end_idx },
    }
}

#[inline]
fn degenerate_range<'a>(
    root: NodeRef<'a>,
    run: NodeRef<'a>,
    character_index: usize,
) -> TextRange<'a> {
    let pos = InnerPosition { node: run, character_index };
    TextRange { node: root, start: pos, end: pos }
}

fn is_strict_descendant_in_text_scope(node: &NodeRef<'_>, root_id: NodeId) -> bool {
    if node.id() == root_id {
        return false;
    }
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            return true;
        }
        if is_text_boundary(&ancestor) {
            return false;
        }
        cur = ancestor.parent();
    }
    false
}

fn child_text_run_span<'a>(
    root_id: NodeId,
    child: &NodeRef<'a>,
) -> Option<(NodeRef<'a>, NodeRef<'a>)> {
    if is_text_boundary(child) {
        return None;
    }
    if child.role() == Role::TextRun {
        return Some((*child, *child));
    }
    let mut runs = child.filtered_children(|n| text_run_filter(root_id, n));
    let first = runs.next()?;
    let last = runs.next_back().unwrap_or(first);
    Some((first, last))
}

fn container_text_run_span<'a>(
    root_id: NodeId,
    container: &NodeRef<'a>,
) -> Option<(NodeRef<'a>, NodeRef<'a>)> {
    let mut runs = container.filtered_children(|n| text_run_filter(root_id, n));
    let first = runs.next()?;
    let last = runs.next_back().unwrap_or(first);
    Some((first, last))
}

fn insertion_range<'a>(root: NodeRef<'a>, child: &NodeRef<'a>) -> Option<TextRange<'a>> {
    let root_id = root.id();
    let child_path = child.relative_index_path(root_id);
    let mut prev: Option<NodeRef<'a>> = None;
    for run in root.text_runs() {
        if run.relative_index_path(root_id) > child_path {
            return Some(degenerate_range(root, run, 0));
        }
        prev = Some(run);
    }
    prev.map(|run| degenerate_range(root, run, run.data().character_lengths().len()))
        .or_else(|| (root.role() == Role::Document).then(|| root.document_range()))
}

fn included_ancestors_to_root(run: &NodeRef<'_>, root_id: NodeId) -> Vec<NodeId> {
    if run.id() == root_id {
        return vec![root_id];
    }
    let mut out = Vec::new();
    let mut cur = run.parent();
    while let Some(node) = cur {
        let id = node.id();
        if id == root_id {
            out.push(id);
            break;
        }
        if filter(&node) == FilterResult::Include {
            out.push(id);
        }
        cur = node.parent();
    }
    out
}

fn enclosing_element_id(range: &TextRange<'_>) -> NodeId {
    let root_id = range.node().id();
    let (start_run, end_run) = if range.is_degenerate() {
        let run = *range.start().inner_node();
        (run, run)
    } else {
        (
            *range.start().biased_to_start().inner_node(),
            *range.end().biased_to_end().inner_node(),
        )
    };
    let start_ancestors = included_ancestors_to_root(&start_run, root_id);
    if start_run.id() == end_run.id() {
        return start_ancestors.first().copied().unwrap_or(root_id);
    }
    let end_ancestors = included_ancestors_to_root(&end_run, root_id);
    start_ancestors
        .into_iter()
        .find(|id| end_ancestors.contains(id))
        .unwrap_or(root_id)
}

pub(super) enum VisibleClip {
    Hidden,
    Unbounded,
    Rect(Rect),
}

pub(super) fn visible_clip_rect(node: &NodeRef<'_>) -> VisibleClip {
    if node.is_hidden() {
        return VisibleClip::Hidden;
    }
    let mut clip = node.bounding_box();
    if clip.is_some_and(|r| r.is_empty()) {
        return VisibleClip::Hidden;
    }
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if ancestor.is_hidden() {
            return VisibleClip::Hidden;
        }
        if (ancestor.clips_children() || ancestor.is_root())
            && let Some(bounds) = ancestor.bounding_box()
        {
            let next = match clip {
                Some(existing) => existing.intersect(bounds),
                None => bounds,
            };
            if next.is_empty() {
                return VisibleClip::Hidden;
            }
            clip = Some(next);
        }
        cur = ancestor.parent();
    }
    match clip {
        Some(rect) => VisibleClip::Rect(rect),
        None => VisibleClip::Unbounded,
    }
}

fn is_run_visible(run: &NodeRef<'_>, root_id: NodeId, doc_clip: Option<Rect>) -> bool {
    if run.is_hidden() {
        return false;
    }
    // Rune omits bounds for fully clipped runs; treat missing bounds as not visible rather than
    // inheriting a visible ancestor's rect.
    let Some(bounds) = run.bounding_box() else {
        return false;
    };
    if bounds.is_empty() {
        return false;
    }
    let mut visible = match doc_clip {
        Some(clip) => bounds.intersect(clip),
        None => bounds,
    };
    if visible.is_empty() {
        return false;
    }
    let mut cur = run.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            break;
        }
        if ancestor.is_hidden() {
            return false;
        }
        if ancestor.clips_children()
            && let Some(clip) = ancestor.bounding_box()
        {
            visible = visible.intersect(clip);
            if visible.is_empty() {
                return false;
            }
        }
        cur = ancestor.parent();
    }
    true
}

fn push_range(out: &mut Vec<ComPtr<IUnknown>>, range: ComPtr<ITextRangeProvider>) {
    // SAFETY: `ITextRangeProviderVtbl` embeds `IUnknownVtbl` at offset 0.
    out.push(unsafe { range.upcast() });
}

impl PlatformNode {
    pub(crate) fn text_get_visible_ranges(&self) -> ComResult<*mut SAFEARRAY> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            if let Some((text, _)) = long_text(&node) {
                if text.is_empty() {
                    return safe_array_from_com_slice(&[]);
                }
                let doc_clip = match visible_clip_rect(&node) {
                    VisibleClip::Hidden => return safe_array_from_com_slice(&[]),
                    VisibleClip::Unbounded => None,
                    VisibleClip::Rect(rect) => Some(rect),
                };
                let lines = drawn_lines(&node, text);
                if lines.is_empty() {
                    return safe_array_from_com_slice(&[]);
                }
                let root_id = node.id();
                let mut ranges: Vec<ComPtr<IUnknown>> = Vec::new();
                let mut current: Option<(usize, usize)> = None;
                for line in lines {
                    if line.start < line.end && is_run_visible(&line.node, root_id, doc_clip) {
                        match &mut current {
                            Some((_, end)) if *end == line.start => *end = line.end,
                            Some((start, end)) => {
                                push_range(
                                    &mut ranges,
                                    PlatformRange::new_long(&self.context, root_id, *start, *end)
                                        .into_com(),
                                );
                                *start = line.start;
                                *end = line.end;
                            }
                            None => current = Some((line.start, line.end)),
                        }
                    } else if let Some((start, end)) = current.take() {
                        push_range(
                            &mut ranges,
                            PlatformRange::new_long(&self.context, root_id, start, end).into_com(),
                        );
                    }
                }
                if let Some((start, end)) = current {
                    push_range(
                        &mut ranges,
                        PlatformRange::new_long(&self.context, root_id, start, end).into_com(),
                    );
                }
                return safe_array_from_com_slice(&ranges);
            }
            if !node.supports_text_ranges() {
                return safe_array_from_com_slice(&[]);
            }
            let doc_clip = match visible_clip_rect(&node) {
                VisibleClip::Hidden => return safe_array_from_com_slice(&[]),
                VisibleClip::Unbounded => None,
                VisibleClip::Rect(rect) => Some(rect),
            };
            let mut ranges: Vec<ComPtr<IUnknown>> = Vec::new();
            let mut current: Option<(NodeRef<'_>, NodeRef<'_>)> = None;
            let root_id = node.id();
            for run in node.text_runs() {
                if is_run_visible(&run, root_id, doc_clip) {
                    match &mut current {
                        Some((_, last)) => *last = run,
                        None => current = Some((run, run)),
                    }
                } else if let Some((first, last)) = current.take() {
                    push_range(
                        &mut ranges,
                        PlatformRange::new(&self.context, span_range(node, first, last)).into_com(),
                    );
                }
            }
            if let Some((first, last)) = current {
                push_range(
                    &mut ranges,
                    PlatformRange::new(&self.context, span_range(node, first, last)).into_com(),
                );
            }
            safe_array_from_com_slice(&ranges)
        })
    }

    /// # Safety
    /// If `child` is non-null, it must be a valid live `IRawElementProviderSimple` COM interface
    /// pointer for the duration of this call.
    pub(crate) unsafe fn text_range_from_child(
        &self,
        child: *mut c_void,
    ) -> ComResult<ComPtr<ITextRangeProvider>> {
        // SAFETY: Forwarded from this method's precondition.
        let child_node = unsafe { downcast_node(&child) }?;
        let child_ctx = child_node.upgrade_context().map_err(|_| invalid_arg())?;
        self.with_tree_and_context(|tree, context| {
            context.mark_tree_traversed();
            if !Arc::ptr_eq(context, &child_ctx) {
                return Err(invalid_arg());
            }
            let root = self.node(tree)?;
            let child_ref = child_node.node(tree).map_err(|_| invalid_arg())?;
            let range = range_from_child_node(root, &child_ref)?;
            Ok(PlatformRange::new(&self.context, range).into_com())
        })
    }
}

impl PlatformNode {
    pub(crate) fn text_child_container(&self) -> ComResult<*mut c_void> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            let Some(container) = enclosing_text_container(&node) else {
                return Ok(ptr::null_mut());
            };
            Ok(context.get_or_create_platform_node(container.id())?.into_simple().into_raw())
        })
    }

    pub(crate) fn text_child_range(&self) -> ComResult<*mut c_void> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            let Some(container) = enclosing_text_container(&node) else {
                return Ok(ptr::null_mut());
            };
            let range = range_from_child_node(container, &node)?;
            Ok(PlatformRange::new(&self.context, range).into_com().into_raw())
        })
    }
}

// Slot 18: ITextChildProvider
pub(crate) static VTBL_TEXT_CHILD: ITextChildProviderVtbl = ITextChildProviderVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 18>(),
    TextContainer: text_child_get_container,
    TextRange: text_child_get_range,
};

unsafe extern "system" fn text_child_get_container(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 18 of a live `PlatformNodeCom`.
        unsafe { &(*base_from_slot::<PlatformNodeCom, 18>(this)).inner }.text_child_container()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn text_child_get_range(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 18 of a live `PlatformNodeCom`.
        unsafe { &(*base_from_slot::<PlatformNodeCom, 18>(this)).inner }.text_child_range()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

impl PlatformRange {
    pub(super) fn get_enclosing_element(&self) -> ComResult<ComPtr<IRawElementProviderSimple>> {
        if self.is_long() {
            return self.long_read(|_, node, context, _, _| {
                Ok(context.get_or_create_platform_node(node.id())?.into_simple())
            });
        }
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let range = self.upgrade_for_read(&tree)?;
            let id = enclosing_element_id(&range);
            Ok(context.get_or_create_platform_node(id)?.into_simple())
        })
    }

    pub(super) fn get_children(&self) -> ComResult<*mut SAFEARRAY> {
        if self.is_long() {
            return safe_array_from_com_slice(&[]);
        }
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let range = self.upgrade_for_read(&tree)?;
            if range.is_degenerate() {
                return safe_array_from_com_slice(&[]);
            }
            let root = *range.node();
            let root_id = root.id();
            let enclosing_id = enclosing_element_id(&range);
            let enclosing = tree.node_by_id(enclosing_id).unwrap_or(root);
            let start_pos = range.start().biased_to_start();
            let end_pos = range.end().biased_to_end();
            let start_run = *start_pos.inner_node();
            let end_run = *end_pos.inner_node();
            let start_idx = start_pos.inner.character_index;
            let end_idx = end_pos.inner.character_index;
            let start_key = (start_run.relative_index_path(root_id), start_idx);
            let end_key = (end_run.relative_index_path(root_id), end_idx);
            if start_key >= end_key {
                return safe_array_from_com_slice(&[]);
            }
            let (at_start, at_end) =
                container_text_run_span(root_id, &enclosing).map_or((false, false), |(f, l)| {
                    (
                        start_run.id() == f.id() && start_idx == 0,
                        end_run.id() == l.id() && end_idx == l.data().character_lengths().len(),
                    )
                });
            let mut ids = Vec::new();
            for child in enclosing.filtered_children(&filter) {
                let cid = child.id();
                if cid == root_id || cid == enclosing_id || child.role() == Role::TextRun {
                    continue;
                }
                let included = if let Some((first, last)) = child_text_run_span(root_id, &child) {
                    let c_start = (first.relative_index_path(root_id), 0);
                    let c_end = (
                        last.relative_index_path(root_id),
                        last.data().character_lengths().len(),
                    );
                    if c_start < c_end {
                        // Per Win32 `ITextRangeProvider::GetChildren`, include child elements of
                        // the enclosing element partially or completely contained in the range.
                        start_key < end_key && c_start < end_key && c_end > start_key
                    } else {
                        start_key < end_key
                            && (at_start || start_key.0 <= c_start.0)
                            && (at_end || c_start.0 <= end_key.0)
                    }
                } else {
                    let c_path = child.relative_index_path(root_id);
                    (at_start || start_key.0 <= c_path) && (at_end || c_path <= end_key.0)
                };
                if included {
                    ids.push(cid);
                }
            }
            providers_safe_array(&context, ids)
        })
    }
}
