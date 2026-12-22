//! Change-diffing bridge handler (`AdapterChangeHandler`) translating `A11yTree` deltas into
//! queued UIA automation, property-changed, selection, and `UiaRaiseNotificationEvent` events.

use std::sync::{Arc, OnceLock};

use rune_core::com::{BStr, ComPtr, ComResult, HResult, Variant as ComVariant};
use rune_core::fx::FxHashSet;
use rune_win32::Win32::{
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    UI::Accessibility::*,
};

use crate::long_text::long_text;
use crate::{
    A11yTree, BridgeChangeHandler, ChangeFlags, FilterResult, Live, NodeId, NodeRef, Role,
    common_filter as filter,
};

use super::adapter::init_uia;
use super::com::IRawElementProviderSimple;
use super::context::Context;
use super::document::{
    VisibleClip, is_text_boundary, primary_focusable_document_child, should_suppress_focus_event,
    visible_clip_rect,
};
use super::node::PlatformNode;
use super::structure::WindowsChangeScratchGuard;
use super::util::{QueuedEvent, StringBuffer, WideString, trim_notification_wide};
use super::wrapper::NodeWrapper;

/// Function pointer for `UiaRaiseNotificationEvent` (Windows 10 1709+), dynamically resolved
/// from `uiautomationcore.dll` with runtime fallback to `UIA_LiveRegionChangedEventId`.
pub(crate) type UiaRaiseNotificationEventFn = unsafe extern "system" fn(
    provider: *mut core::ffi::c_void,
    notification_kind: NotificationKind,
    notification_processing: NotificationProcessing,
    display_string: *mut core::ffi::c_void,
    activity_id: *mut core::ffi::c_void,
) -> HResult;

pub(crate) const LIVE_NOTIFICATION_KIND: NotificationKind = NotificationKind_Other;

pub(crate) fn notification_processing_for_live(live: Live) -> Option<NotificationProcessing> {
    match live {
        Live::Off => None,
        Live::Polite => Some(NotificationProcessing_All),
        Live::Assertive => Some(NotificationProcessing_ImportantMostRecent),
    }
}

pub(crate) fn notification_display_string(wide: &[u16]) -> Option<BStr> {
    let trimmed = trim_notification_wide(wide);
    if trimmed.is_empty() {
        return None;
    }
    BStr::from_wide(trimmed).ok()
}

const ACTIVITY_ID_PREFIX: &[u8; 15] = b"rune.a11y.live.";
const ACTIVITY_ID_HEX_LEN: usize = 16;
const ACTIVITY_ID_LEN: usize = ACTIVITY_ID_PREFIX.len() + ACTIVITY_ID_HEX_LEN;
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

const _: () = assert!(ACTIVITY_ID_LEN == 31);

#[inline]
fn notification_activity_id_wide(node_id: NodeId) -> [u16; ACTIVITY_ID_LEN] {
    let mut buf = [0u16; ACTIVITY_ID_LEN];
    for (slot, &byte) in buf.iter_mut().zip(ACTIVITY_ID_PREFIX) {
        *slot = u16::from(byte);
    }
    for (nibble, slot) in buf[ACTIVITY_ID_PREFIX.len()..].iter_mut().enumerate() {
        let shift = (ACTIVITY_ID_HEX_LEN - 1 - nibble) * 4;
        *slot = u16::from(HEX_LOWER[((node_id.0 >> shift) & 0xF) as usize]);
    }
    buf
}

pub(crate) fn notification_activity_id(node_id: NodeId) -> BStr {
    let buf = notification_activity_id_wide(node_id);
    BStr::from_wide(&buf).unwrap_or_default()
}

#[inline]
pub(crate) fn bstr_abi(value: &BStr) -> *mut core::ffi::c_void {
    value.as_raw().cast::<core::ffi::c_void>().cast_mut()
}

pub(crate) fn resolve_uia_raise_notification_event() -> Option<UiaRaiseNotificationEventFn> {
    static PROC: OnceLock<Option<UiaRaiseNotificationEventFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        // Ensure `uiautomationcore.dll` is initialized and loaded before probing exports.
        init_uia();
        // SAFETY: `uiautomationcore.dll` is statically imported by this crate and stays loaded
        // for the process lifetime; `GetModuleHandleW` does not increment its refcount.
        // `UiaRaiseNotificationEvent` (Windows 10 1709+) matches `UiaRaiseNotificationEventFn`.
        unsafe {
            let module = GetModuleHandleW(rune_win32::w!("uiautomationcore.dll"));
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, rune_win32::s!("UiaRaiseNotificationEvent"))?;
            Some(core::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                UiaRaiseNotificationEventFn,
            >(proc))
        }
    })
}

pub(crate) fn raise_notification_with(
    element: &ComPtr<IRawElementProviderSimple>,
    kind: NotificationKind,
    processing: NotificationProcessing,
    display_string: &BStr,
    activity_id: &BStr,
    raise_notification: Option<UiaRaiseNotificationEventFn>,
    mut should_stop: impl FnMut() -> bool,
    raise_fallback: impl FnOnce(&ComPtr<IRawElementProviderSimple>, UIA_EVENT_ID) -> ComResult<()>,
) -> ComResult<()> {
    if should_stop() {
        return Ok(());
    }
    if let Some(raise_fn) = raise_notification {
        // SAFETY: `element` is a live COM `IRawElementProviderSimple`; `display_string` and
        // `activity_id` are owned `BStr`s kept alive across the synchronous FFI call and freed
        // by `BStr::drop` (`SysFreeString`) once dropped by the caller.
        let hr = unsafe {
            raise_fn(
                element.as_raw(),
                kind,
                processing,
                bstr_abi(display_string),
                bstr_abi(activity_id),
            )
        };
        if hr.is_ok() {
            return Ok(());
        }
        if hr != HResult::E_NOTIMPL {
            return hr.ok();
        }
        if should_stop() {
            return Ok(());
        }
    }
    raise_fallback(element, UIA_LiveRegionChangedEventId)
}

/// Returns `true` when `node_updated` only changed geometry (`ChangeFlags::BOUNDS_OR_TRANSFORM`)
/// and no inherited, derived-text, relation, live-region, or scroll-viewport property can differ,
/// letting the adapter skip COM `PlatformNode` creation and property diffing in O(1).
pub(crate) fn is_bounds_or_transform_only(
    old_node: &NodeRef<'_>,
    new_node: &NodeRef<'_>,
    flags: ChangeFlags,
    dirty_text_ancestors: &FxHashSet<NodeId>,
) -> bool {
    let old_data = old_node.data();
    let new_data = new_node.data();
    if flags != ChangeFlags::BOUNDS_OR_TRANSFORM {
        let scroll_or_bounds =
            ChangeFlags::BOUNDS_OR_TRANSFORM.union(ChangeFlags::NUMERIC_OR_SCROLL);
        let has_scroll_or_num = old_data.scroll_x_max().is_some()
            || new_data.scroll_x_max().is_some()
            || old_data.scroll_y_max().is_some()
            || new_data.scroll_y_max().is_some()
            || old_data.numeric_value().is_some()
            || new_data.numeric_value().is_some();
        if flags != scroll_or_bounds
            || has_scroll_or_num
            || old_node.raw_text_selection() != new_node.raw_text_selection()
        {
            return false;
        }
    }
    if old_node.is_focused() != new_node.is_focused()
        || old_node.parent_id() != new_node.parent_id()
        || old_node.live() != Live::Off
        || new_node.live() != Live::Off
        || dirty_text_ancestors.contains(&new_node.id())
        || matches!(visible_clip_rect(old_node), VisibleClip::Hidden)
            != matches!(visible_clip_rect(new_node), VisibleClip::Hidden)
    {
        return false;
    }
    if (new_data.scroll_x_max().is_some() || new_data.scroll_y_max().is_some())
        && old_data.bounds().map(|r| (r.width(), r.height()))
            != new_data.bounds().map(|r| (r.width(), r.height()))
    {
        return false;
    }
    if !new_data.controls().is_empty() || !new_data.labelled_by().is_empty() {
        return false;
    }
    if (new_node.is_item_like() || new_node.role() == Role::Row)
        && new_data.size_of_set().is_none()
        && old_node.size_of_set_from_container(&filter)
            != new_node.size_of_set_from_container(&filter)
    {
        return false;
    }
    if matches!(
        new_node.role(),
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    ) && old_node
        .filtered_parent(&filter)
        .and_then(|p| p.data().row_index())
        != new_node
            .filtered_parent(&filter)
            .and_then(|p| p.data().row_index())
    {
        return false;
    }
    old_node.is_focusable(&filter) == new_node.is_focusable(&filter)
        && primary_focusable_document_child(old_node).is_none()
            == primary_focusable_document_child(new_node).is_none()
        && old_node.is_invocable(&filter) == new_node.is_invocable(&filter)
}

pub(crate) fn focus_event(context: &Arc<Context>, node_id: NodeId) -> Option<QueuedEvent> {
    let platform_node = context.get_or_create_platform_node(node_id).ok()?;
    let element = platform_node.into_simple();
    Some(QueuedEvent::Simple {
        element,
        event_id: UIA_AutomationFocusChangedEventId,
    })
}

pub(crate) struct AdapterChangeHandler<'a> {
    context: &'a Arc<Context>,
    pub(crate) queue: Vec<QueuedEvent>,
    scratch: WindowsChangeScratchGuard,
}

impl<'a> AdapterChangeHandler<'a> {
    pub(crate) fn new(context: &'a Arc<Context>) -> Self {
        Self {
            context,
            queue: Vec::new(),
            scratch: WindowsChangeScratchGuard::take(),
        }
    }

    fn mark_dirty_text_ancestors(&mut self, node: &NodeRef<'_>) {
        if !matches!(node.role(), Role::TextRun | Role::Label) {
            return;
        }
        let mut parent = node.parent();
        while let Some(p) = parent {
            if !self.scratch.dirty_text_ancestors.insert(p.id()) {
                break;
            }
            parent = p.parent();
        }
    }

    fn insert_text_change_if_needed_parent(&mut self, node: NodeRef<'_>) {
        if !node.supports_text_ranges() && long_text(&node).is_none() {
            return;
        }
        let id = node.id();
        if self.scratch.removed_ids.contains(&id) || !self.scratch.text_changed.insert(id) {
            return;
        }
        self.scratch.pending_text_changed.push(id);
    }

    fn enqueue_live_notification(
        &mut self,
        node_id: NodeId,
        live: Live,
        name: &WideString<'_>,
        element: Option<ComPtr<IRawElementProviderSimple>>,
    ) {
        let Some(processing) = notification_processing_for_live(live) else {
            return;
        };
        let Some(display_string) = notification_display_string(name.as_slice()) else {
            return;
        };
        let element = match element {
            Some(el) => el,
            None => {
                let Ok(node) = self.context.get_or_create_platform_node(node_id) else {
                    return;
                };
                node.into_simple()
            }
        };
        self.queue.push(QueuedEvent::Notification {
            element,
            kind: LIVE_NOTIFICATION_KIND,
            processing,
            display_string,
            activity_id: notification_activity_id(node_id),
        });
    }

    fn bubble_text_change_to_document(&mut self, start: NodeRef<'_>) {
        // Stop at text-range boundaries (`is_text_input()`, `Role::Document`, `Role::Terminal`) so
        // nested inputs or inner documents never leak `TextChanged` into an outer `Role::Document`.
        if is_text_boundary(&start) {
            return;
        }
        let mut cur = start.parent();
        while let Some(ancestor) = cur {
            if matches!(ancestor.role(), Role::Document | Role::RootWebArea) {
                self.insert_text_change_if_needed_parent(ancestor);
                return;
            }
            if is_text_boundary(&ancestor) {
                return;
            }
            cur = ancestor.parent();
        }
    }

    fn insert_text_change_if_needed(&mut self, node: &NodeRef<'_>) {
        if long_text(node).is_some() {
            self.insert_text_change_if_needed_parent(*node);
            self.bubble_text_change_to_document(*node);
            return;
        }
        if node.role() != Role::TextRun {
            return;
        }
        if let Some(parent) = node.filtered_parent(&filter) {
            self.insert_text_change_if_needed_parent(parent);
        }
        // Walk raw ancestors independently of `filtered_parent` so an excluded (e.g. offscreen or
        // hidden) intermediate paragraph cannot suppress bubbling to an enclosing `Role::Document`.
        self.bubble_text_change_to_document(*node);
    }

    fn element_for_possibly_removed_node(
        &self,
        tree: &A11yTree,
        id: NodeId,
    ) -> ComPtr<IRawElementProviderSimple> {
        if tree.node_by_id(id).is_some()
            && let Ok(node) = self.context.get_or_create_platform_node(id)
        {
            return node.into_simple();
        }
        PlatformNode::new(self.context, id).into_simple()
    }

    /// Evicts removed nodes from `Context::platform_nodes`, prepends deferred
    /// `UIA_Text_TextChangedEventId` events only for surviving nodes, and flushes selection
    /// change events.
    pub(crate) fn finish(&mut self, tree: &A11yTree) {
        let scratch = &mut *self.scratch;
        for &id in &scratch.removed_ids {
            self.context.remove_platform_node(id);
        }
        let orig_len = self.queue.len();
        for id in scratch.pending_text_changed.drain(..) {
            if scratch.removed_ids.contains(&id) || tree.node_by_id(id).is_none() {
                continue;
            }
            if let Ok(platform_node) = self.context.get_or_create_platform_node(id) {
                self.queue.push(QueuedEvent::Simple {
                    element: platform_node.into_simple(),
                    event_id: UIA_Text_TextChangedEventId,
                });
            }
        }
        scratch.structure.take_events_into(
            self.context,
            tree,
            &scratch.removed_ids,
            &mut self.queue,
        );
        let prefix_len = self.queue.len() - orig_len;
        if orig_len > 0 && prefix_len > 0 {
            self.queue.rotate_right(prefix_len);
        }
        self.enqueue_selection_changes(tree);
    }

    fn handle_selection_state_change(&mut self, node: &NodeRef<'_>, is_selected: bool) {
        let key = if let Some(container) = node.selection_container(&filter) {
            container.id()
        } else {
            node.id()
        };

        let scratch = &mut *self.scratch;
        let pool = &mut scratch.selection_pool;
        let changes = scratch
            .selection_changed
            .entry(key)
            .or_insert_with(|| pool.pop().unwrap_or_default());
        if is_selected {
            changes.added_items.insert(node.id());
        } else {
            changes.removed_items.insert(node.id());
        }
    }

    pub(crate) fn enqueue_selection_changes(&mut self, tree: &A11yTree) {
        for (id, changes) in &self.scratch.selection_changed {
            let Some(node) = tree.node_by_id(*id) else {
                continue;
            };
            let mut container = None;
            let mut only_selected_child = None;
            if node.is_container_with_selectable_children() {
                container = Some(node);
                for child in node.filtered_children(filter) {
                    if child.is_selected() == Some(true) {
                        if only_selected_child.is_none() {
                            only_selected_child = Some(child);
                        } else {
                            only_selected_child = None;
                            break;
                        }
                    }
                }
            }

            if let Some(only_selected_child) = only_selected_child {
                if let Ok(node) = self
                    .context
                    .get_or_create_platform_node(only_selected_child.id())
                {
                    let element = node.into_simple();
                    self.queue.push(QueuedEvent::Simple {
                        element: element.clone(),
                        event_id: UIA_SelectionItem_ElementSelectedEventId,
                    });
                    self.queue.push(QueuedEvent::PropertyChanged {
                        element,
                        property_id: UIA_SelectionItemIsSelectedPropertyId,
                        old_value: ComVariant::from_bool(false),
                        new_value: ComVariant::from_bool(true),
                    });
                }
                for child_id in &changes.removed_items {
                    let element = self.element_for_possibly_removed_node(tree, *child_id);
                    self.queue.push(QueuedEvent::PropertyChanged {
                        element,
                        property_id: UIA_SelectionItemIsSelectedPropertyId,
                        old_value: ComVariant::from_bool(true),
                        new_value: ComVariant::from_bool(false),
                    });
                }
            } else {
                const INVALIDATE_LIMIT: usize = 20;
                if let Some(container) = container.filter(|_| {
                    changes.added_items.len() + changes.removed_items.len() > INVALIDATE_LIMIT
                }) {
                    if let Ok(platform_node) = self.context.get_or_create_platform_node(container.id()) {
                        self.queue.push(QueuedEvent::Simple {
                            element: platform_node.into_simple(),
                            event_id: UIA_Selection_InvalidatedEventId,
                        });
                    }
                } else {
                    let container_is_multiselectable =
                        container.is_some_and(|c| c.is_multiselectable());
                    for added_id in &changes.added_items {
                        if let Ok(node) = self.context.get_or_create_platform_node(*added_id) {
                            let element = node.into_simple();
                            self.queue.push(QueuedEvent::Simple {
                                element: element.clone(),
                                event_id: if container_is_multiselectable {
                                    UIA_SelectionItem_ElementAddedToSelectionEventId
                                } else {
                                    UIA_SelectionItem_ElementSelectedEventId
                                },
                            });
                            self.queue.push(QueuedEvent::PropertyChanged {
                                element,
                                property_id: UIA_SelectionItemIsSelectedPropertyId,
                                old_value: ComVariant::from_bool(false),
                                new_value: ComVariant::from_bool(true),
                            });
                        }
                    }
                    for removed_id in &changes.removed_items {
                        let element = self.element_for_possibly_removed_node(tree, *removed_id);
                        self.queue.push(QueuedEvent::Simple {
                            element: element.clone(),
                            event_id: UIA_SelectionItem_ElementRemovedFromSelectionEventId,
                        });
                        self.queue.push(QueuedEvent::PropertyChanged {
                            element,
                            property_id: UIA_SelectionItemIsSelectedPropertyId,
                            old_value: ComVariant::from_bool(true),
                            new_value: ComVariant::from_bool(false),
                        });
                    }
                }
            }
        }
    }
}

impl BridgeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.mark_dirty_text_ancestors(node);
        self.insert_text_change_if_needed(node);
        if filter(node) != FilterResult::Include {
            return;
        }
        self.scratch.structure.record_child_added(node);
        let mut buffer = StringBuffer::acquire();
        let mut wrapper = NodeWrapper {
            node,
            string_buffer: &mut buffer,
        };
        if node.is_dialog()
            && let Ok(platform_node) = self.context.get_or_create_platform_node(node.id())
        {
            self.queue.push(QueuedEvent::Simple {
                element: platform_node.into_simple(),
                event_id: UIA_Window_WindowOpenedEventId,
            });
        }
        if node.live() != Live::Off
            && let Some(name) = wrapper.name()
        {
            self.enqueue_live_notification(node.id(), node.live(), &name, None);
        }
        if wrapper.is_selection_item_pattern_supported() && wrapper.is_selected() {
            self.handle_selection_state_change(node, true);
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags) {
        if flags != ChangeFlags::BOUNDS_OR_TRANSFORM {
            self.mark_dirty_text_ancestors(new_node);
        }
        if old_node.raw_value() != new_node.raw_value() {
            self.insert_text_change_if_needed(new_node);
        }
        let old_filter = filter(old_node);
        let new_filter = filter(new_node);
        let old_node_was_filtered_out = old_filter != FilterResult::Include;
        if new_filter != FilterResult::Include {
            if !old_node_was_filtered_out {
                self.scratch
                    .structure
                    .record_became_excluded(old_node, new_filter);
                if old_node.is_dialog()
                    && let Ok(platform_node) = self.context.get_or_create_platform_node(old_node.id())
                {
                    self.queue.push(QueuedEvent::Simple {
                        element: platform_node.into_simple(),
                        event_id: UIA_Window_WindowClosedEventId,
                    });
                }
                let mut old_buffer = StringBuffer::acquire();
                let old_wrapper = NodeWrapper {
                    node: old_node,
                    string_buffer: &mut old_buffer,
                };
                if old_wrapper.is_selection_item_pattern_supported() && old_wrapper.is_selected() {
                    self.handle_selection_state_change(old_node, false);
                }
            } else if old_filter == FilterResult::ExcludeNode
                && new_filter == FilterResult::ExcludeNode
                && flags.contains(ChangeFlags::CHILDREN)
            {
                self.scratch
                    .structure
                    .record_excluded_children_diff(old_node, new_node);
            } else {
                self.scratch
                    .structure
                    .record_wrapper_visibility(old_node, new_node, old_filter, new_filter);
            }
            return;
        }
        // UIA has no property-changed event for `BoundingRectangle`: skip creating a COM
        // `PlatformNode` and diffing every UIA property when only bounds or transform changed.
        if !old_node_was_filtered_out
            && is_bounds_or_transform_only(
                old_node,
                new_node,
                flags,
                &self.scratch.dirty_text_ancestors,
            )
        {
            return;
        }
        if old_node_was_filtered_out {
            self.scratch
                .structure
                .record_became_included(old_filter, new_node);
        } else {
            if old_node.parent_id() != new_node.parent_id() {
                self.scratch
                    .structure
                    .record_reparented(old_node, new_node);
            }
            if flags.contains(ChangeFlags::CHILDREN) {
                self.scratch
                    .structure
                    .record_children_diff(old_node, new_node, new_node.id());
            }
        }
        let Ok(platform_node) = self.context.get_or_create_platform_node(new_node.id()) else {
            return;
        };
        let element = platform_node.into_simple();
        let mut old_buffer = StringBuffer::acquire();
        let mut old_wrapper = NodeWrapper {
            node: old_node,
            string_buffer: &mut old_buffer,
        };
        let mut new_buffer = StringBuffer::acquire();
        let mut new_wrapper = NodeWrapper {
            node: new_node,
            string_buffer: &mut new_buffer,
        };
        new_wrapper.enqueue_property_changes(
            &mut self.queue,
            self.context,
            &element,
            &mut old_wrapper,
        );
        if new_node.live() != Live::Off {
            let new_name = new_wrapper.name();
            if let Some(ref name) = new_name
                && (new_node.live() != old_node.live()
                    || old_node_was_filtered_out
                    || new_name != old_wrapper.name())
            {
                self.enqueue_live_notification(
                    new_node.id(),
                    new_node.live(),
                    name,
                    Some(element),
                );
            }
        }
        if old_node_was_filtered_out
            && new_node.is_dialog()
            && let Ok(platform_node) = self.context.get_or_create_platform_node(new_node.id())
        {
            self.queue.push(QueuedEvent::Simple {
                element: platform_node.into_simple(),
                event_id: UIA_Window_WindowOpenedEventId,
            });
        }
        if new_wrapper.is_selection_item_pattern_supported()
            && (new_wrapper.is_selected() != old_wrapper.is_selected()
                || (old_node_was_filtered_out && new_wrapper.is_selected()))
        {
            self.handle_selection_state_change(new_node, new_wrapper.is_selected());
        }
    }

    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        if let Some(new_node) = new_node
            && !should_suppress_focus_event(old_node, new_node)
            && let Some(ev) = focus_event(self.context, new_node.id())
        {
            self.queue.push(ev);
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.scratch.removed_ids.insert(node.id());
        self.mark_dirty_text_ancestors(node);
        self.insert_text_change_if_needed(node);
        if filter(node) != FilterResult::Include {
            return;
        }
        self.scratch.structure.record_child_removed(node);
        if node.is_dialog() {
            let platform_node = PlatformNode::new(self.context, node.id());
            self.queue.push(QueuedEvent::Simple {
                element: platform_node.into_simple(),
                event_id: UIA_Window_WindowClosedEventId,
            });
        }
        let mut buffer = StringBuffer::acquire();
        let wrapper = NodeWrapper {
            node,
            string_buffer: &mut buffer,
        };
        if wrapper.is_selection_item_pattern_supported() {
            self.handle_selection_state_change(node, false);
        }
    }
}

#[cfg(test)]
#[cfg(target_os = "windows")]
#[path = "changes_fast_tests.rs"]
mod changes_fast_tests;
