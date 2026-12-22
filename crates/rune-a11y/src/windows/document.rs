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
use crate::{Action, ActionRequest, FilterResult, NodeId, NodeRef, Rect, Role, common_filter as filter};

use super::com::{
    IRawElementProviderSimple, IRawElementProviderSimpleVtbl, ITextChildProviderVtbl,
    ITextRangeProvider, agile_iunknown_vtbl_for_slot,
};
use super::node::{PlatformNode, PlatformNodeCom, VTBL_SIMPLE, com_out_ptr};
use super::table_scroll::providers_safe_array;
use super::text::PlatformRange;
use super::embedded::{
    DocEndpoint, EpKey, ResolvedEp, child_embedded_span, is_embedded_object, is_textless_embedded,
    next_preorder,
};
use super::text_move::{State, uia_catch};
use super::util::{element_not_available, element_not_enabled, invalid_arg, safe_array_from_com_slice};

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

fn range_state_from_child(
    tree: &crate::A11yTree,
    root: NodeRef<'_>,
    child: &NodeRef<'_>,
) -> ComResult<State> {
    if long_text(&root).is_some() {
        return Err(invalid_arg());
    }
    let is_self_doc =
        child.id() == root.id() && matches!(root.role(), Role::Document | Role::RootWebArea);
    if !is_self_doc && !is_strict_descendant_in_text_scope(child, root.id()) {
        return Err(invalid_arg());
    }
    if !root.supports_text_ranges() {
        return Err(element_not_available());
    }
    if is_self_doc {
        return Ok(super::embedded::document_range_state(tree, root));
    }
    let text_span = child_text_run_span(root.id(), child);
    if let Some((first, last)) = text_span {
        if let Some(st) = super::embedded_unit::container_range_state(tree, root, child, Some((first, last)))? {
            return Ok(st);
        }
        Ok(State::Runs(span_range(root, first, last).downgrade()))
    } else if super::embedded::is_embedded_object(&root, child) {
        Ok(State::Mixed {
            root: root.id(),
            start: DocEndpoint::Embedded { child: child.id(), offset: 0 },
            end: DocEndpoint::Embedded { child: child.id(), offset: 1 },
            empty_runs: false,
        })
    } else if !is_text_boundary(child)
        && let Some(st) = super::embedded_unit::container_range_state(tree, root, child, None)?
    {
        Ok(st)
    } else {
        let range = insertion_range(root, child).ok_or_else(element_not_available)?;
        Ok(State::Runs(range.downgrade()))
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

pub(super) fn is_strict_descendant_in_text_scope(node: &NodeRef<'_>, root_id: NodeId) -> bool {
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

pub(super) fn child_text_run_span<'a>(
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

pub(super) fn insertion_range<'a>(root: NodeRef<'a>, child: &NodeRef<'a>) -> Option<TextRange<'a>> {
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
        .or_else(|| {
            matches!(root.role(), Role::Document | Role::RootWebArea)
                .then(|| root.document_range())
        })
}

pub(super) fn included_ancestors_to_root(run: &NodeRef<'_>, root_id: NodeId) -> Vec<NodeId> {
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

pub(super) use crate::filter::{VisibleClip, visible_clip_rect};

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
            let state = range_state_from_child(tree, root, &child_ref)?;
            Ok(PlatformRange::new_state(&self.context, state).into_com())
        })
    }
}

const MAX_WRAPPER_DEPTH: usize = 8;
const MAX_FOCUS_ANCESTOR_DEPTH: usize = 4096;

/// If `node` is a non-disabled `Role::ScrollView` or `Role::Pane` that exclusively wraps a single
/// focusable, included `Role::Document` or `Role::RootWebArea` (ignoring `Role::ScrollBar`
/// siblings and passive `Group` / `Region` / `Main` / `Section` wrappers), returns that document.
///
/// Prevents bare scroll viewports and pane wrappers (`ScrollView -> Document`,
/// `Pane -> RootWebArea`) from trapping assistive-technology focus above the document while
/// leaving standalone scrollable panes untouched.
pub(super) fn primary_focusable_document_child<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    if !matches!(node.role(), Role::ScrollView | Role::Pane) || node.is_disabled() {
        return None;
    }
    let mut cur = *node;
    for _ in 0..MAX_WRAPPER_DEPTH {
        let mut children = cur
            .filtered_children(&filter)
            .filter(|child| child.role() != Role::ScrollBar);
        let first = children.next()?;
        if children.next().is_some() {
            return None;
        }
        match first.role() {
            Role::Document | Role::RootWebArea => {
                return (!first.is_disabled() && first.is_focusable(&filter)).then_some(first);
            }
            Role::Group | Role::Region | Role::Main | Role::Section
                if !first.is_focusable(&filter)
                    && !first.is_clickable(&filter)
                    && !first.is_text_input()
                    && !first.is_dialog() =>
            {
                cur = first;
            }
            _ => return None,
        }
    }
    None
}

fn node_is_within(node: &NodeRef<'_>, ancestor_id: NodeId) -> bool {
    let mut cur = Some(*node);
    for _ in 0..MAX_FOCUS_ANCESTOR_DEPTH {
        let Some(n) = cur else {
            return false;
        };
        if n.id() == ancestor_id {
            return true;
        }
        cur = n.parent();
    }
    false
}

/// Returns `true` when a `ScrollView` / `Pane` wrapping a focusable document should not emit a
/// focus event because focus already sits inside (or just moved upward from) that document.
pub(super) fn should_suppress_focus_event(
    old_node: Option<&NodeRef<'_>>,
    new_node: &NodeRef<'_>,
) -> bool {
    let Some(doc) = primary_focusable_document_child(new_node) else {
        return false;
    };
    doc.tree
        .focus()
        .is_some_and(|focused| node_is_within(&focused, doc.id()))
        || old_node.is_some_and(|old| node_is_within(old, doc.id()))
}

impl PlatformNode {
    pub(super) fn set_focus(&self) -> ComResult<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let (target_node, target_tree) = match primary_focusable_document_child(&node) {
                Some(doc) => {
                    if doc
                        .tree
                        .focus()
                        .is_some_and(|focused| node_is_within(&focused, doc.id()))
                    {
                        return Ok(None);
                    }
                    doc.locate()
                }
                None => (target_node, target_tree),
            };
            Ok(Some(ActionRequest {
                action: Action::Focus,
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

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
        self.with_tree_and_context(|tree, context| {
            context.mark_tree_traversed();
            let node = self.node(tree)?;
            let Some(container) = enclosing_text_container(&node) else {
                return Ok(ptr::null_mut());
            };
            let state = range_state_from_child(tree, container, &node)?;
            Ok(PlatformRange::new_state(&self.context, state).into_com().into_raw())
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
        if let Some(res) = self.mixed_enclosing() {
            return res;
        }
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
        if let Some(res) = self.mixed_children() {
            return res;
        }
        if self.is_long() {
            return safe_array_from_com_slice(&[]);
        }
        uia_catch(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            let range = self.upgrade_for_read(&tree)?;
            get_children_for_range(&tree, &range, &context)
        })
    }
}

pub(super) fn get_children_for_range(
    tree: &crate::A11yTree,
    range: &TextRange<'_>,
    context: &Arc<super::context::Context>,
) -> ComResult<*mut SAFEARRAY> {
    if range.is_degenerate() {
        return safe_array_from_com_slice(&[]);
    }
    let root = *range.node();
    let root_id = root.id();
    let enclosing_id = enclosing_element_id(range);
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
            let c_end = (last.relative_index_path(root_id), last.data().character_lengths().len());
            if c_start < c_end {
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
    providers_safe_array(context, ids)
}

fn resolved_ancestors(root_id: NodeId, ep: &ResolvedEp<'_>, is_end: bool, deg: bool) -> Vec<NodeId> {
    match ep {
        ResolvedEp::DocStart(_) | ResolvedEp::DocEnd(_) => vec![root_id],
        ResolvedEp::Embedded { child, .. } => {
            let mut v = Vec::new();
            if filter(child) == FilterResult::Include { v.push(child.id()); }
            v.extend(included_ancestors_to_root(child, root_id));
            v
        }
        ResolvedEp::Text(p) => {
            let run = if deg { *p.inner_node() }
                else if is_end { *p.biased_to_end().inner_node() }
                else { *p.biased_to_start().inner_node() };
            included_ancestors_to_root(&run, root_id)
        }
    }
}

fn merge_lca(lca: &mut Option<Vec<NodeId>>, chain: Vec<NodeId>) {
    match lca {
        None => *lca = Some(chain),
        Some(prev) => prev.retain(|id| chain.contains(id)),
    }
}

/// Lowest common included ancestor of every text run and textless embedded control covered by
/// `[rs, re)` (returning `root` whenever either bound is `DocStart` / `DocEnd`).
pub(super) fn mixed_enclosing_id<'a>(
    tree: &'a crate::A11yTree,
    root: NodeRef<'a>,
    rs: &ResolvedEp<'a>,
    re: &ResolvedEp<'a>,
    sk: &EpKey,
    ek: &EpKey,
) -> NodeId {
    let root_id = root.id();
    if matches!(rs, ResolvedEp::DocStart(_) | ResolvedEp::DocEnd(_))
        || matches!(re, ResolvedEp::DocStart(_) | ResolvedEp::DocEnd(_))
    {
        return root_id;
    }
    if sk >= ek {
        return resolved_ancestors(root_id, rs, false, true).first().copied().unwrap_or(root_id);
    }
    let pos_of = |ep: &ResolvedEp<'a>| match ep {
        ResolvedEp::DocStart(p) | ResolvedEp::DocEnd(p) | ResolvedEp::Text(p)
        | ResolvedEp::Embedded { anchor: p, .. } => *p,
    };
    let mut lca: Option<Vec<NodeId>> = None;
    let (sp, ep) = (pos_of(rs), pos_of(re));
    if sp.partial_cmp(&ep) == Some(core::cmp::Ordering::Less) {
        let (first, last) = (*sp.biased_to_start().inner_node(), *ep.biased_to_end().inner_node());
        merge_lca(&mut lca, included_ancestors_to_root(&first, root_id));
        if first.id() != last.id() {
            merge_lca(&mut lca, included_ancestors_to_root(&last, root_id));
        }
    }
    if matches!(root.role(), Role::Document | Role::RootWebArea)
        && lca.as_ref().is_none_or(|v| v.len() > 1)
    {
        let mut cur = match rs {
            ResolvedEp::Embedded { child, .. } => Some(*child),
            ResolvedEp::Text(p) => {
                let n = *p.inner_node();
                next_preorder(tree, root_id, n, n.id() == root_id)
            }
            _ => None,
        };
        while let Some(node) = cur {
            if lca.as_ref().is_some_and(|v| v.len() <= 1) { break; }
            let np = node.relative_index_path(root_id);
            if np > ek.1 { break; }
            if is_textless_embedded(&root, &node) {
                let cs = (0i8, np.clone(), 0usize, 0u8);
                let ce = (0i8, np.clone(), 0usize, 1u8);
                if &cs < ek && &ce > sk {
                    let mut ch = vec![node.id()];
                    ch.extend(included_ancestors_to_root(&node, root_id));
                    merge_lca(&mut lca, ch);
                }
            }
            if np == ek.1 && ek.2 == 0 && ek.3 == 0 { break; }
            cur = next_preorder(tree, root_id, node, true);
        }
    }
    if lca.is_none() {
        merge_lca(&mut lca, resolved_ancestors(root_id, rs, false, false));
        merge_lca(&mut lca, resolved_ancestors(root_id, re, true, false));
    }
    lca.and_then(|v| v.into_iter().next()).unwrap_or(root_id)
}

/// Direct included children of `enclosing_id` overlapping the mixed range `[start_key, end_key)`,
/// including control-only documents and embedded controls adjacent to or after text runs.
pub(super) fn get_children_for_keys<'a>(
    tree: &'a crate::A11yTree,
    root: NodeRef<'a>,
    enclosing_id: NodeId,
    start_key: &EpKey,
    end_key: &EpKey,
    context: &Arc<super::context::Context>,
) -> ComResult<*mut SAFEARRAY> {
    let root_id = root.id();
    let enclosing = tree.node_by_id(enclosing_id).unwrap_or(root);
    let mut ids = Vec::new();
    for child in enclosing.filtered_children(&filter) {
        let cid = child.id();
        if cid == root_id || cid == enclosing_id || child.role() == Role::TextRun {
            continue;
        }
        let text_span = child_text_run_span(root_id, &child).map(|(first, last)| {
            (
                (0i8, first.relative_index_path(root_id), 0usize, 0u8),
                (0i8, last.relative_index_path(root_id), last.data().character_lengths().len(), 0u8),
            )
        });
        let emb_span = if text_span.is_none() && is_embedded_object(&root, &child) {
            let p = child.relative_index_path(root_id);
            Some(((0i8, p.clone(), 0usize, 0u8), (0i8, p, 0usize, 1u8)))
        } else {
            child_embedded_span(tree, &root, &child).map(|(fe, le)| {
                (
                    (0i8, fe.relative_index_path(root_id), 0usize, 0u8),
                    (0i8, le.relative_index_path(root_id), 0usize, 1u8),
                )
            })
        };
        let included = match (text_span, emb_span) {
            (Some((ts, te)), Some((es, ee))) => &ts.min(es) < end_key && &te.max(ee) > start_key,
            (Some((cs, ce)), None) => {
                if cs < ce { &cs < end_key && &ce > start_key } else { start_key <= &cs && &cs <= end_key }
            }
            (None, Some((cs, ce))) => &cs < end_key && &ce > start_key,
            (None, None) => {
                let cp = (0i8, child.relative_index_path(root_id), 0usize, 0u8);
                start_key < &cp && &cp < end_key
            }
        };
        if included {
            ids.push(cid);
        }
    }
    providers_safe_array(context, ids)
}
