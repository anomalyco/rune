// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Role, TreeId,
    TreeInfo, TreeUpdate,
};
use accesskit_consumer::{FilterResult, FullNodeId, NodeRef, Tree, TreeChangeHandler, TreeState};
use hashbrown::{HashMap, HashSet};
use std::fmt::{Debug, Formatter};
use std::sync::{Arc, OnceLock, atomic::Ordering};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{BSTR, ComObject, HRESULT, Interface, Result as WinResult, s, w},
};

use crate::{
    context::{
        ActionBatchHandler, ActionHandlerNoMut, ActionHandlerWrapper, Context, PartialScrollOffset,
        ScrollOffsetHandler,
    },
    filters::filter,
    long_text::long_text,
    node::{NodeWrapper, PlatformNode},
    util::{QueuedEvent, StringBuffer, WideString, trim_notification_wide},
    window_handle::WindowHandle,
};

// Rune (vendor/accesskit_windows.patch): raise UIA `UiaRaiseNotificationEvent` (Windows 10 1709+)
// for `Tx::announce` and live-region updates, falling back cleanly at runtime to legacy
// `UIA_LiveRegionChangedEventId` when `UiaRaiseNotificationEvent` is unavailable.
type UiaRaiseNotificationEventFn = unsafe extern "system" fn(
    provider: *mut core::ffi::c_void,
    notification_kind: NotificationKind,
    notification_processing: NotificationProcessing,
    display_string: *mut core::ffi::c_void,
    activity_id: *mut core::ffi::c_void,
) -> HRESULT;

const LIVE_NOTIFICATION_KIND: NotificationKind = NotificationKind_Other;

/// Rune (vendor/accesskit_windows.patch): shortened idle-deactivation grace for bare root-only
/// `WM_GETOBJECT` probes (Windows Shell, Taskbar, Snap Assist, PowerToys) that never traversed
/// children, hit-tested, inspected non-root nodes, or invoked actions/patterns.
const PROBE_DEACTIVATE_GRACE: Duration = Duration::from_secs(2);

fn notification_processing_for_live(live: Live) -> Option<NotificationProcessing> {
    match live {
        Live::Off => None,
        Live::Polite => Some(NotificationProcessing_All),
        Live::Assertive => Some(NotificationProcessing_ImportantMostRecent),
    }
}

fn notification_display_string(wide: &[u16]) -> Option<BSTR> {
    let trimmed = trim_notification_wide(wide);
    if trimmed.is_empty() {
        return None;
    }
    Some(BSTR::from_wide(trimmed))
}

fn notification_activity_id(node_id: FullNodeId) -> BSTR {
    static_assertions::assert_eq_size!(FullNodeId, u128);
    let raw: u128 = node_id.into();
    BSTR::from(format!("accesskit.live.{raw:032x}"))
}

#[inline]
fn bstr_abi(value: &BSTR) -> *mut core::ffi::c_void {
    static_assertions::assert_eq_size!(BSTR, *mut core::ffi::c_void);
    // SAFETY: `windows::core::BSTR` is `#[repr(transparent)]` over `*const u16` (either a
    // `SysAllocStringLen`-allocated BSTR pointer or null when empty). Copying the raw pointer
    // keeps ownership with `value` so `BSTR::drop` calls `SysFreeString` when it drops.
    unsafe { core::mem::transmute_copy(value) }
}

fn resolve_uia_raise_notification_event() -> Option<UiaRaiseNotificationEventFn> {
    static PROC: OnceLock<Option<UiaRaiseNotificationEventFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        // Ensure `uiautomationcore.dll` is initialized and loaded before probing exports.
        init_uia();
        // SAFETY: `uiautomationcore.dll` is statically imported by this crate and stays loaded
        // for the process lifetime; `GetModuleHandleW` does not increment its refcount.
        // `UiaRaiseNotificationEvent` (Windows 10 1709+) matches `UiaRaiseNotificationEventFn`.
        unsafe {
            let module = GetModuleHandleW(w!("uiautomationcore.dll")).ok()?;
            let proc = GetProcAddress(module, s!("UiaRaiseNotificationEvent"))?;
            Some(core::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                UiaRaiseNotificationEventFn,
            >(proc))
        }
    })
}

fn raise_notification_with(
    element: &IRawElementProviderSimple,
    kind: NotificationKind,
    processing: NotificationProcessing,
    display_string: &BSTR,
    activity_id: &BSTR,
    raise_notification: Option<UiaRaiseNotificationEventFn>,
    raise_fallback: impl FnOnce(&IRawElementProviderSimple, UIA_EVENT_ID) -> WinResult<()>,
) -> WinResult<()> {
    if let Some(raise_fn) = raise_notification {
        // SAFETY: `element` is a live COM `IRawElementProviderSimple`; `display_string` and
        // `activity_id` are owned `BSTR`s kept alive across the synchronous FFI call and freed
        // by `BSTR::drop` (`SysFreeString`) once dropped by the caller.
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
        if hr != E_NOTIMPL {
            return hr.ok();
        }
    }
    raise_fallback(element, UIA_LiveRegionChangedEventId)
}

// Rune (vendor/accesskit_windows.patch): returns true when every descendant text child keeps
// identical role, value, label, selection, character metrics, and children so a moved
// `supports_text_ranges()` node can take the bounds-only fast path safely.
fn text_children_unchanged(old_node: &NodeRef, new_node: &NodeRef) -> bool {
    if old_node.data().children() != new_node.data().children() {
        return false;
    }
    let mut old_children = old_node.children();
    let mut new_children = new_node.children();
    loop {
        match (old_children.next(), new_children.next()) {
            (Some(oc), Some(nc)) => {
                let od = oc.data();
                let nd = nc.data();
                if std::ptr::eq(od, nd) {
                    if od.children().is_empty() || text_children_unchanged(&oc, &nc) {
                        continue;
                    }
                    return false;
                }
                if od.role() != nd.role()
                    || od.value() != nd.value()
                    || od.label() != nd.label()
                    || od.text_selection() != nd.text_selection()
                    || od.character_lengths() != nd.character_lengths()
                    || od.character_positions() != nd.character_positions()
                    || od.character_widths() != nd.character_widths()
                    || !text_children_unchanged(&oc, &nc)
                {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

// Rune (vendor/accesskit_windows.patch): returns true only when `old_node` and `new_node` agree
// on every non-bounds/non-transform field, share the same focus and parent, are outside any
// active live region (direct or inherited), keep unchanged text/selection/character metrics on
// any `supports_text_ranges()` subtree, do not derive names from relations, and (for ScrollPattern
// nodes) keep identical viewport dimensions.
fn is_bounds_or_transform_only_update(old_node: &NodeRef, new_node: &NodeRef) -> bool {
    if old_node.is_focused() != new_node.is_focused()
        || old_node.parent_id() != new_node.parent_id()
    {
        return false;
    }
    // Live-region nodes (direct or inherited from an ancestor) and live-ancestry transitions must
    // always take the full path so UIA live notifications are never suppressed.
    if old_node.live() != Live::Off || new_node.live() != Live::Off {
        return false;
    }
    let old_text_ranges = old_node.supports_text_ranges();
    let new_text_ranges = new_node.supports_text_ranges();
    if old_text_ranges != new_text_ranges {
        return false;
    }
    let old_data = old_node.data();
    let new_data = new_node.data();
    if new_text_ranges {
        if old_node.raw_text_selection() != new_node.raw_text_selection()
            || !text_children_unchanged(old_node, new_node)
        {
            return false;
        }
    }
    if old_node.label_comes_from_value() != new_node.label_comes_from_value()
        || (!new_text_ranges && new_node.label_comes_from_value() && !new_data.children().is_empty())
    {
        return false;
    }
    if !old_data.controls().is_empty()
        || !new_data.controls().is_empty()
        || !old_data.labelled_by().is_empty()
        || !new_data.labelled_by().is_empty()
        || !old_data.described_by().is_empty()
        || !new_data.described_by().is_empty()
    {
        return false;
    }
    if (new_data.scroll_x_max().is_some() || new_data.scroll_y_max().is_some())
        && old_data.bounds().map(|r| (r.width(), r.height()))
            != new_data.bounds().map(|r| (r.width(), r.height()))
    {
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
    old_data.role() == new_data.role()
        && old_data.children() == new_data.children()
        && old_data.controls() == new_data.controls()
        && old_data.details() == new_data.details()
        && old_data.described_by() == new_data.described_by()
        && old_data.flow_to() == new_data.flow_to()
        && old_data.labelled_by() == new_data.labelled_by()
        && old_data.owns() == new_data.owns()
        && old_data.radio_group() == new_data.radio_group()
        && old_data.active_descendant() == new_data.active_descendant()
        && old_data.error_message() == new_data.error_message()
        && old_data.in_page_link_target() == new_data.in_page_link_target()
        && old_data.member_of() == new_data.member_of()
        && old_data.next_on_line() == new_data.next_on_line()
        && old_data.previous_on_line() == new_data.previous_on_line()
        && old_data.popup_for() == new_data.popup_for()
        && old_data.tree_id() == new_data.tree_id()
        && old_data.is_hidden() == new_data.is_hidden()
        && old_data.is_multiselectable() == new_data.is_multiselectable()
        && old_data.is_required() == new_data.is_required()
        && old_data.is_visited() == new_data.is_visited()
        && old_data.is_busy() == new_data.is_busy()
        && old_data.is_live_atomic() == new_data.is_live_atomic()
        && old_data.is_modal() == new_data.is_modal()
        && old_data.is_touch_transparent() == new_data.is_touch_transparent()
        && old_data.is_read_only() == new_data.is_read_only()
        && old_data.is_disabled() == new_data.is_disabled()
        && old_data.is_italic() == new_data.is_italic()
        && old_data.clips_children() == new_data.clips_children()
        && old_data.is_line_breaking_object() == new_data.is_line_breaking_object()
        && old_data.is_page_breaking_object() == new_data.is_page_breaking_object()
        && old_data.is_spelling_error() == new_data.is_spelling_error()
        && old_data.is_grammar_error() == new_data.is_grammar_error()
        && old_data.is_search_match() == new_data.is_search_match()
        && old_data.is_suggestion() == new_data.is_suggestion()
        && old_data.is_expanded() == new_data.is_expanded()
        && old_data.is_selected() == new_data.is_selected()
        && old_node.is_focusable(&filter) == new_node.is_focusable(&filter)
        && old_node.is_invocable(&filter) == new_node.is_invocable(&filter)
        && old_node.supports_expand_collapse() == new_node.supports_expand_collapse()
        && old_node.supports_action(Action::ScrollIntoView, &filter)
            == new_node.supports_action(Action::ScrollIntoView, &filter)
        && old_node.supports_action(Action::ScrollLeft, &filter)
            == new_node.supports_action(Action::ScrollLeft, &filter)
        && old_node.supports_action(Action::ScrollRight, &filter)
            == new_node.supports_action(Action::ScrollRight, &filter)
        && old_node.supports_action(Action::ScrollUp, &filter)
            == new_node.supports_action(Action::ScrollUp, &filter)
        && old_node.supports_action(Action::ScrollDown, &filter)
            == new_node.supports_action(Action::ScrollDown, &filter)
        && old_node.supports_action(Action::SetScrollOffset, &filter)
            == new_node.supports_action(Action::SetScrollOffset, &filter)
        && old_data.label() == new_data.label()
        && old_data.description() == new_data.description()
        && old_data.value() == new_data.value()
        && old_data.access_key() == new_data.access_key()
        && old_data.author_id() == new_data.author_id()
        && old_data.class_name() == new_data.class_name()
        && old_data.font_family() == new_data.font_family()
        && old_data.html_id() == new_data.html_id()
        && old_data.html_tag() == new_data.html_tag()
        && old_data.inner_html() == new_data.inner_html()
        && old_data.keyboard_shortcut() == new_data.keyboard_shortcut()
        && old_data.language() == new_data.language()
        && old_data.placeholder() == new_data.placeholder()
        && old_data.role_description() == new_data.role_description()
        && old_data.state_description() == new_data.state_description()
        && old_data.tooltip() == new_data.tooltip()
        && old_data.url() == new_data.url()
        && old_data.row_index_text() == new_data.row_index_text()
        && old_data.column_index_text() == new_data.column_index_text()
        && old_data.braille_label() == new_data.braille_label()
        && old_data.braille_role_description() == new_data.braille_role_description()
        && old_data.scroll_x() == new_data.scroll_x()
        && old_data.scroll_x_min() == new_data.scroll_x_min()
        && old_data.scroll_x_max() == new_data.scroll_x_max()
        && old_data.scroll_y() == new_data.scroll_y()
        && old_data.scroll_y_min() == new_data.scroll_y_min()
        && old_data.scroll_y_max() == new_data.scroll_y_max()
        && old_data.numeric_value() == new_data.numeric_value()
        && old_data.min_numeric_value() == new_data.min_numeric_value()
        && old_data.max_numeric_value() == new_data.max_numeric_value()
        && old_data.numeric_value_step() == new_data.numeric_value_step()
        && old_data.numeric_value_jump() == new_data.numeric_value_jump()
        && old_data.font_size() == new_data.font_size()
        && old_data.font_weight() == new_data.font_weight()
        && old_data.row_count() == new_data.row_count()
        && old_data.column_count() == new_data.column_count()
        && old_data.row_index() == new_data.row_index()
        && old_data.column_index() == new_data.column_index()
        && old_data.row_span() == new_data.row_span()
        && old_data.column_span() == new_data.column_span()
        && old_data.level() == new_data.level()
        && old_data.size_of_set() == new_data.size_of_set()
        && old_data.position_in_set() == new_data.position_in_set()
        && old_data.color_value() == new_data.color_value()
        && old_data.background_color() == new_data.background_color()
        && old_data.foreground_color() == new_data.foreground_color()
        && old_data.overline() == new_data.overline()
        && old_data.strikethrough() == new_data.strikethrough()
        && old_data.underline() == new_data.underline()
        && old_data.character_lengths() == new_data.character_lengths()
        && old_data.word_starts() == new_data.word_starts()
        && old_data.character_positions() == new_data.character_positions()
        && old_data.character_widths() == new_data.character_widths()
        && old_data.invalid() == new_data.invalid()
        && old_data.toggled() == new_data.toggled()
        && old_data.live() == new_data.live()
        && old_data.text_direction() == new_data.text_direction()
        && old_data.orientation() == new_data.orientation()
        && old_data.sort_direction() == new_data.sort_direction()
        && old_data.aria_current() == new_data.aria_current()
        && old_data.auto_complete() == new_data.auto_complete()
        && old_data.has_popup() == new_data.has_popup()
        && old_data.list_style() == new_data.list_style()
        && old_data.text_align() == new_data.text_align()
        && old_data.vertical_offset() == new_data.vertical_offset()
        && old_data.text_selection() == new_data.text_selection()
        && old_data.custom_actions() == new_data.custom_actions()
}

fn focus_event(context: &Arc<Context>, node_id: FullNodeId) -> QueuedEvent {
    let platform_node = context.get_or_create_platform_node(node_id);
    let element: IRawElementProviderSimple = platform_node.into_interface();
    QueuedEvent::Simple {
        element,
        event_id: UIA_AutomationFocusChangedEventId,
    }
}

struct AdapterChangeHandler<'a> {
    context: &'a Arc<Context>,
    queue: Vec<QueuedEvent>,
    text_changed: HashSet<FullNodeId>,
    selection_changed: HashMap<FullNodeId, SelectionChanges>,
}

impl<'a> AdapterChangeHandler<'a> {
    fn new(context: &'a Arc<Context>) -> Self {
        Self {
            context,
            queue: Vec::new(),
            text_changed: HashSet::new(),
            selection_changed: HashMap::new(),
        }
    }
}

impl AdapterChangeHandler<'_> {
    fn insert_text_change_if_needed_parent(&mut self, node: NodeRef) {
        if !node.supports_text_ranges() && long_text(&node).is_none() {
            return;
        }
        let id = node.id();
        if self.text_changed.contains(&id) {
            return;
        }
        let platform_node = self.context.get_or_create_platform_node(node.id());
        let element: IRawElementProviderSimple = platform_node.into_interface();
        // Text change events must come before selection change
        // events. It doesn't matter if text change events come
        // before other events.
        self.queue.insert(
            0,
            QueuedEvent::Simple {
                element,
                event_id: UIA_Text_TextChangedEventId,
            },
        );
        self.text_changed.insert(id);
    }

    fn enqueue_live_notification(
        &mut self,
        node_id: FullNodeId,
        live: Live,
        name: &WideString<'_>,
        element: Option<IRawElementProviderSimple>,
    ) {
        let Some(processing) = notification_processing_for_live(live) else {
            return;
        };
        let Some(display_string) = notification_display_string(name.as_slice()) else {
            return;
        };
        let element = element.unwrap_or_else(|| {
            self.context
                .get_or_create_platform_node(node_id)
                .into_interface()
        });
        self.queue.push(QueuedEvent::Notification {
            element,
            kind: LIVE_NOTIFICATION_KIND,
            processing,
            display_string,
            activity_id: notification_activity_id(node_id),
        });
    }

    fn insert_text_change_if_needed(&mut self, node: &NodeRef) {
        // Rune: a long field's text is its value.
        if long_text(node).is_some() {
            return self.insert_text_change_if_needed_parent(*node);
        }
        if node.role() != Role::TextRun {
            return;
        }
        if let Some(node) = node.filtered_parent(&filter) {
            self.insert_text_change_if_needed_parent(node);
        }
    }

    fn element_for_possibly_removed_node(
        &self,
        tree_state: &TreeState,
        id: FullNodeId,
    ) -> IRawElementProviderSimple {
        if tree_state.node_by_id(id).is_some() {
            self.context
                .get_or_create_platform_node(id)
                .into_interface()
        } else {
            PlatformNode::new(self.context, id).into_interface()
        }
    }

    fn handle_selection_state_change(&mut self, node: &NodeRef, is_selected: bool) {
        // If `node` belongs to a selection container, then map the events with the
        // selection container as the key because |FinalizeSelectionEvents| needs to
        // determine whether or not there is only one element selected in order to
        // optimize what platform events are sent.
        let key = if let Some(container) = node.selection_container(&filter) {
            container.id()
        } else {
            node.id()
        };

        let changes = self
            .selection_changed
            .entry(key)
            .or_insert_with(|| SelectionChanges {
                added_items: HashSet::new(),
                removed_items: HashSet::new(),
            });
        if is_selected {
            changes.added_items.insert(node.id());
        } else {
            changes.removed_items.insert(node.id());
        }
    }

    fn enqueue_selection_changes(&mut self, tree: &Tree) {
        let tree_state = tree.state();
        for (id, changes) in self.selection_changed.iter() {
            let Some(node) = tree_state.node_by_id(*id) else {
                continue;
            };
            // Determine if `node` is a selection container with one selected child in
            // order to optimize what platform events are sent.
            let mut container = None;
            let mut only_selected_child = None;
            if node.is_container_with_selectable_children() {
                container = Some(node);
                for child in node.filtered_children(filter) {
                    if let Some(true) = child.is_selected() {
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
                self.queue.push(QueuedEvent::Simple {
                    element: self
                        .context
                        .get_or_create_platform_node(only_selected_child.id())
                        .into_interface(),
                    event_id: UIA_SelectionItem_ElementSelectedEventId,
                });
                self.queue.push(QueuedEvent::PropertyChanged {
                    element: self
                        .context
                        .get_or_create_platform_node(only_selected_child.id())
                        .into_interface(),
                    property_id: UIA_SelectionItemIsSelectedPropertyId,
                    old_value: false.into(),
                    new_value: true.into(),
                });
                for child_id in changes.removed_items.iter() {
                    let element = self.element_for_possibly_removed_node(tree_state, *child_id);
                    self.queue.push(QueuedEvent::PropertyChanged {
                        element,
                        property_id: UIA_SelectionItemIsSelectedPropertyId,
                        old_value: true.into(),
                        new_value: false.into(),
                    });
                }
            } else {
                // Per UIA documentation, beyond the "invalidate limit" we're supposed to
                // fire a 'SelectionInvalidated' event.  The exact value isn't specified,
                // but System.Windows.Automation.Provider uses a value of 20.
                const INVALIDATE_LIMIT: usize = 20;
                if let Some(container) = container.filter(|_| {
                    changes.added_items.len() + changes.removed_items.len() > INVALIDATE_LIMIT
                }) {
                    let platform_node = self.context.get_or_create_platform_node(container.id());
                    self.queue.push(QueuedEvent::Simple {
                        element: platform_node.into_interface(),
                        event_id: UIA_Selection_InvalidatedEventId,
                    });
                } else {
                    let container_is_multiselectable =
                        container.is_some_and(|c| c.is_multiselectable());
                    for added_id in changes.added_items.iter() {
                        self.queue.push(QueuedEvent::Simple {
                            element: self
                                .context
                                .get_or_create_platform_node(*added_id)
                                .into_interface(),
                            event_id: match container_is_multiselectable {
                                true => UIA_SelectionItem_ElementAddedToSelectionEventId,
                                false => UIA_SelectionItem_ElementSelectedEventId,
                            },
                        });
                        self.queue.push(QueuedEvent::PropertyChanged {
                            element: self
                                .context
                                .get_or_create_platform_node(*added_id)
                                .into_interface(),
                            property_id: UIA_SelectionItemIsSelectedPropertyId,
                            old_value: false.into(),
                            new_value: true.into(),
                        });
                    }
                    for removed_id in changes.removed_items.iter() {
                        let element =
                            self.element_for_possibly_removed_node(tree_state, *removed_id);
                        self.queue.push(QueuedEvent::Simple {
                            element: element.clone(),
                            event_id: UIA_SelectionItem_ElementRemovedFromSelectionEventId,
                        });
                        self.queue.push(QueuedEvent::PropertyChanged {
                            element,
                            property_id: UIA_SelectionItemIsSelectedPropertyId,
                            old_value: true.into(),
                            new_value: false.into(),
                        });
                    }
                }
            }
        }
    }
}

struct SelectionChanges {
    added_items: HashSet<FullNodeId>,
    removed_items: HashSet<FullNodeId>,
}

impl TreeChangeHandler for AdapterChangeHandler<'_> {
    fn node_added(&mut self, node: &NodeRef) {
        self.insert_text_change_if_needed(node);
        if filter(node) != FilterResult::Include {
            return;
        }
        let mut buffer = StringBuffer::acquire();
        let mut wrapper = NodeWrapper {
            node,
            string_buffer: &mut buffer,
        };
        if node.is_dialog() {
            let platform_node = self.context.get_or_create_platform_node(node.id());
            let element: IRawElementProviderSimple = platform_node.into_interface();
            self.queue.push(QueuedEvent::Simple {
                element,
                event_id: UIA_Window_WindowOpenedEventId,
            });
        }
        if node.live() != Live::Off {
            if let Some(name) = wrapper.name() {
                self.enqueue_live_notification(node.id(), node.live(), &name, None);
            }
        }
        if wrapper.is_selection_item_pattern_supported() && wrapper.is_selected() {
            self.handle_selection_state_change(node, true);
        }
    }

    fn node_updated(&mut self, old_node: &NodeRef, new_node: &NodeRef) {
        if old_node.raw_value() != new_node.raw_value() {
            self.insert_text_change_if_needed(new_node);
        }
        let old_node_was_filtered_out = filter(old_node) != FilterResult::Include;
        if filter(new_node) != FilterResult::Include {
            if !old_node_was_filtered_out {
                if old_node.is_dialog() {
                    let platform_node = self.context.get_or_create_platform_node(old_node.id());
                    let element: IRawElementProviderSimple = platform_node.into_interface();
                    self.queue.push(QueuedEvent::Simple {
                        element,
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
            }
            return;
        }
        // Rune (vendor/accesskit_windows.patch): UIA has no property-changed event for
        // BoundingRectangle, so skip creating a COM PlatformNode and diffing every UIA property
        // when only bounds or transform moved (unless a ScrollPattern viewport changed size,
        // which can affect HorizontalViewSize / VerticalViewSize).
        if !old_node_was_filtered_out && is_bounds_or_transform_only_update(old_node, new_node) {
            return;
        }
        let platform_node = self.context.get_or_create_platform_node(new_node.id());
        let element: IRawElementProviderSimple = platform_node.into_interface();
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
            if let Some(ref name) = new_name {
                if new_node.live() != old_node.live()
                    || old_node_was_filtered_out
                    || new_name != old_wrapper.name()
                {
                    self.enqueue_live_notification(
                        new_node.id(),
                        new_node.live(),
                        name,
                        Some(element),
                    );
                }
            }
        }
        if old_node_was_filtered_out && new_node.is_dialog() {
            let platform_node = self.context.get_or_create_platform_node(new_node.id());
            let element: IRawElementProviderSimple = platform_node.into_interface();
            self.queue.push(QueuedEvent::Simple {
                element,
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

    fn focus_moved(&mut self, _old_node: Option<&NodeRef>, new_node: Option<&NodeRef>) {
        if let Some(new_node) = new_node {
            self.queue.push(focus_event(self.context, new_node.id()));
        }
    }

    fn node_removed(&mut self, node: &NodeRef) {
        self.insert_text_change_if_needed(node);
        self.context.remove_platform_node(node.id());
        if filter(node) != FilterResult::Include {
            return;
        }
        if node.is_dialog() {
            let platform_node = PlatformNode::new(self.context, node.id());
            let element: IRawElementProviderSimple = platform_node.into_interface();
            self.queue.push(QueuedEvent::Simple {
                element,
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

    // TODO: handle other events (#20)
}

const PLACEHOLDER_ROOT_ID: NodeId = NodeId(0);

enum State {
    Inactive {
        hwnd: WindowHandle,
        is_window_focused: bool,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    },
    Placeholder {
        context: Arc<Context>,
        activated_at: Instant,
    },
    Active {
        context: Arc<Context>,
        activated_at: Instant,
    },
}

impl Debug for State {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            State::Inactive {
                hwnd,
                is_window_focused,
                action_handler: _,
            } => f
                .debug_struct("Inactive")
                .field("hwnd", hwnd)
                .field("is_window_focused", is_window_focused)
                .field("action_handler", &"ActionHandler")
                .finish(),
            State::Placeholder { context, .. } => {
                f.debug_tuple("Placeholder").field(context).finish()
            }
            State::Active { context, .. } => f.debug_tuple("Active").field(context).finish(),
        }
    }
}

#[derive(Debug)]
pub struct Adapter {
    state: State,
    scroll_offset_handler: Option<ScrollOffsetHandler>,
    action_batch_handler: Option<ActionBatchHandler>,
}

impl Adapter {
    /// Creates a new Windows platform adapter.
    ///
    /// The action handler may or may not be called on the thread that owns
    /// the window.
    ///
    /// This must not be called while handling the `WM_GETOBJECT` message,
    /// because this function must initialize UI Automation before
    /// that message is handled. This is necessary to prevent a race condition
    /// that leads to nested `WM_GETOBJECT` messages and, in some cases,
    /// assistive technologies not realizing that the window natively implements.
    /// UIA. See [AccessKit issue #37](https://github.com/AccessKit/accesskit/issues/37)
    /// for more details.
    pub fn new(
        hwnd: HWND,
        is_window_focused: bool,
        action_handler: impl 'static + ActionHandler + Send,
    ) -> Self {
        Self::with_wrapped_action_handler(
            hwnd,
            is_window_focused,
            Arc::new(ActionHandlerWrapper::new(action_handler)),
        )
    }

    // Currently required by the test infrastructure
    pub(crate) fn with_wrapped_action_handler(
        hwnd: HWND,
        is_window_focused: bool,
        action_handler: Arc<dyn ActionHandlerNoMut + Send + Sync>,
    ) -> Self {
        init_uia();

        let state = State::Inactive {
            hwnd: hwnd.into(),
            is_window_focused,
            action_handler,
        };
        Self {
            state,
            scroll_offset_handler: None,
            action_batch_handler: None,
        }
    }

    /// Rune (vendor/accesskit_windows.patch): install a per-axis scroll-offset handler for
    /// `IScrollProvider::SetScrollPercent` calls carrying `UIA_ScrollPatternNoScroll` (`-1.0`)
    /// on one axis, so the host runtime leaves the untouched axis at its live offset instead of
    /// writing back a stale AccessKit snapshot coordinate.
    pub fn with_scroll_offset_handler(
        mut self,
        handler: impl Fn(PartialScrollOffset) + Send + Sync + 'static,
    ) -> Self {
        self.scroll_offset_handler = Some(ScrollOffsetHandler::new(handler));
        self
    }

    /// Rune (vendor/accesskit_windows.patch): install a batch action handler for multi-action UIA
    /// calls (such as two-axis `IScrollProvider::Scroll`) so all generated `ActionRequest`s are
    /// enqueued atomically before waking the host thread, letting one frame drain both axes.
    pub fn with_action_batch_handler(
        mut self,
        handler: impl Fn(Vec<ActionRequest>) + Send + Sync + 'static,
    ) -> Self {
        self.action_batch_handler = Some(ActionBatchHandler::new(handler));
        self
    }

    /// If and only if the tree has been initialized, call the provided function
    /// and apply the resulting update. Note: If the caller's implementation of
    /// [`ActivationHandler::request_initial_tree`] initially returned `None`,
    /// the [`TreeUpdate`] returned by the provided function must contain
    /// a full tree.
    ///
    /// If a [`QueuedEvents`] instance is returned, the caller must call
    /// [`QueuedEvents::raise`] on it.
    ///
    /// This method may be safely called on any thread, but refer to
    /// [`QueuedEvents::raise`] for restrictions on the context in which
    /// it should be called.
    pub fn update_if_active(
        &mut self,
        update_factory: impl FnOnce() -> TreeUpdate,
    ) -> Option<QueuedEvents> {
        match &self.state {
            State::Inactive { .. } => None,
            State::Placeholder {
                context,
                activated_at,
            } => {
                let activated_at = *activated_at;
                let is_window_focused = context.read_tree().state().is_host_focused();
                let tree = Tree::new(update_factory(), is_window_focused);
                *context.tree.write().unwrap_or_else(|e| e.into_inner()) = tree;
                context.clear_pending_scroll_offsets();
                context.is_placeholder.store(false, Ordering::SeqCst);
                let result = context
                    .read_tree()
                    .state()
                    .focus()
                    .map(|node| QueuedEvents(vec![focus_event(context, node.id())]));
                let context = Arc::clone(context);
                self.state = State::Active {
                    context,
                    activated_at,
                };
                result
            }
            State::Active { context, .. } => {
                let mut handler = AdapterChangeHandler::new(context);
                let mut tree = context.tree.write().unwrap_or_else(|e| e.into_inner());
                tree.update_and_process_changes(update_factory(), &mut handler);
                context.clear_pending_scroll_offsets();
                handler.enqueue_selection_changes(&tree);
                Some(QueuedEvents(handler.queue))
            }
        }
    }

    /// Update the tree state based on whether the window is focused.
    ///
    /// If a [`QueuedEvents`] instance is returned, the caller must call
    /// [`QueuedEvents::raise`] on it.
    ///
    /// This method may be safely called on any thread, but refer to
    /// [`QueuedEvents::raise`] for restrictions on the context in which
    /// it should be called.
    pub fn update_window_focus_state(&mut self, is_focused: bool) -> Option<QueuedEvents> {
        match &mut self.state {
            State::Inactive {
                is_window_focused, ..
            } => {
                *is_window_focused = is_focused;
                None
            }
            State::Placeholder { context, .. } => {
                let mut handler = AdapterChangeHandler::new(context);
                let mut tree = context.tree.write().unwrap_or_else(|e| e.into_inner());
                tree.update_host_focus_state_and_process_changes(is_focused, &mut handler);
                Some(QueuedEvents(handler.queue))
            }
            State::Active { context, .. } => {
                let mut handler = AdapterChangeHandler::new(context);
                let mut tree = context.tree.write().unwrap_or_else(|e| e.into_inner());
                tree.update_host_focus_state_and_process_changes(is_focused, &mut handler);
                Some(QueuedEvents(handler.queue))
            }
        }
    }

    /// Handle the `WM_GETOBJECT` window message. The accessibility tree
    /// is lazily initialized if necessary using the provided
    /// [`ActivationHandler`] implementation.
    ///
    /// This returns an `Option` so the caller can pass the message
    /// to `DefWindowProc` if AccessKit decides not to handle it.
    /// The optional value is an `Into<LRESULT>` rather than simply an `LRESULT`
    /// so the necessary call to UIA, which may lead to a nested `WM_GETOBJECT`
    /// message, can be done outside of any lock that the caller might hold
    /// on the `Adapter` or window state, while still abstracting away
    /// the details of that call to UIA.
    pub fn handle_wm_getobject<H: ActivationHandler + ?Sized>(
        &mut self,
        wparam: WPARAM,
        lparam: LPARAM,
        activation_handler: &mut H,
    ) -> Option<impl Into<LRESULT> + use<H>> {
        // Don't bother with MSAA object IDs that are asking for something other
        // than the client area of the window. DefWindowProc can handle those.
        // First, cast the lparam to i32, to handle inconsistent conversion
        // behavior in senders.
        let objid = normalize_objid(lparam);
        if objid < 0 && objid != UiaRootObjectId && objid != OBJID_CLIENT.0 {
            return None;
        }

        let now = Instant::now();
        let (hwnd, platform_node) = match &mut self.state {
            State::Inactive {
                hwnd,
                is_window_focused,
                action_handler,
            } => match activation_handler.request_initial_tree() {
                Some(initial_state) => {
                    let hwnd = *hwnd;
                    let tree = Tree::new(initial_state, *is_window_focused);
                    let context = Context::new_with_handlers(
                        hwnd,
                        tree,
                        Arc::clone(action_handler),
                        self.scroll_offset_handler.clone(),
                        self.action_batch_handler.clone(),
                        false,
                    );
                    let node_id = context.read_tree().state().root_id();
                    let platform_node = context.get_or_create_platform_node(node_id);
                    self.state = State::Active {
                        context,
                        activated_at: now,
                    };
                    (hwnd, platform_node)
                }
                None => {
                    let hwnd = *hwnd;
                    let placeholder_update = TreeUpdate {
                        nodes: vec![(PLACEHOLDER_ROOT_ID, Node::new(Role::Window))],
                        tree: Some(TreeInfo::new(PLACEHOLDER_ROOT_ID)),
                        tree_id: TreeId::ROOT,
                        focus: PLACEHOLDER_ROOT_ID,
                    };
                    let placeholder_tree = Tree::new(placeholder_update, *is_window_focused);
                    let context = Context::new_with_handlers(
                        hwnd,
                        placeholder_tree,
                        Arc::clone(action_handler),
                        self.scroll_offset_handler.clone(),
                        self.action_batch_handler.clone(),
                        true,
                    );
                    let platform_node = context.get_or_create_placeholder_root();
                    self.state = State::Placeholder {
                        context,
                        activated_at: now,
                    };
                    (hwnd, platform_node)
                }
            },
            State::Placeholder {
                context,
                activated_at,
            } => {
                *activated_at = now;
                (context.hwnd, context.get_or_create_placeholder_root())
            }
            State::Active {
                context,
                activated_at,
            } => {
                *activated_at = now;
                let node_id = context.read_tree().state().root_id();
                (context.hwnd, context.get_or_create_platform_node(node_id))
            }
        };
        let el: IRawElementProviderSimple = platform_node.into_interface();
        Some(WmGetObjectResult {
            hwnd,
            wparam,
            lparam,
            el,
        })
    }

    /// Returns whether this adapter currently holds a `Placeholder` or `Active` UIA tree context.
    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Inactive { .. })
    }

    /// Returns whether this adapter is waiting for a full initial tree (`State::Placeholder`).
    pub fn is_placeholder(&self) -> bool {
        matches!(self.state, State::Placeholder { .. })
    }

    /// Returns whether a UIA client has traversed children, hit-tested, inspected non-root nodes,
    /// or invoked actions/patterns on the active UIA context (as opposed to a bare root-only
    /// `WM_GETOBJECT` shell probe).
    pub fn has_tree_traversed(&self) -> bool {
        match &self.state {
            State::Inactive { .. } => false,
            State::Placeholder { context, .. } | State::Active { context, .. } => {
                context.has_tree_traversed()
            }
        }
    }

    /// Deterministic test seam marking the active UIA context as traversed without requiring a
    /// real Win32 HWND for `UiaReturnRawElementProvider`.
    #[doc(hidden)]
    pub fn mark_tree_traversed_for_test(&self) {
        if let State::Placeholder { context, .. } | State::Active { context, .. } = &self.state {
            context.mark_tree_traversed();
        }
    }

    /// Returns the number of cached COM `PlatformNode`s currently held by this adapter.
    #[doc(hidden)]
    pub fn cached_platform_node_count(&self) -> usize {
        match &self.state {
            State::Inactive { .. } => 0,
            State::Placeholder { context, .. } | State::Active { context, .. } => {
                context.platform_node_count()
            }
        }
    }

    /// If the adapter is `Placeholder` or `Active` with no live UI Automation clients listening,
    /// at least `min_idle` elapsed since the most recent `WM_GETOBJECT` activation or probe, and
    /// no external COM reference or uncached provider remains live, resets to `Inactive` and
    /// returns a cleanup thunk that disconnects each extracted provider via
    /// `UiaDisconnectProvider`.
    ///
    /// Invoke the returned closure **after** releasing any lock or `RefCell` borrow guarding
    /// `self`, because `UiaDisconnectProvider` may re-enter window messages.
    pub fn try_deactivate_idle(&mut self, min_idle: Duration) -> Option<impl FnOnce() + use<>> {
        let nodes = self.take_idle_nodes(Instant::now(), min_idle, || {
            // SAFETY: queries UI Automation's process-wide client-listener flag; takes no arguments.
            unsafe { UiaClientsAreListening() }.as_bool()
        })?;
        Some(move || {
            for node in nodes {
                disconnect_platform_node(node);
            }
        })
    }

    /// Deterministic seam for headless tests (avoids wall-clock sleeps and host UIA client state).
    #[doc(hidden)]
    pub fn try_deactivate_idle_at(
        &mut self,
        now: Instant,
        min_idle: Duration,
        clients_listening: bool,
    ) -> Option<impl FnOnce() + use<>> {
        let nodes = self.take_idle_nodes(now, min_idle, || clients_listening)?;
        Some(move || {
            for node in nodes {
                disconnect_platform_node(node);
            }
        })
    }

    fn take_idle_nodes(
        &mut self,
        now: Instant,
        min_idle: Duration,
        clients_listening: impl FnOnce() -> bool,
    ) -> Option<Vec<ComObject<PlatformNode>>> {
        let (State::Placeholder {
            context,
            activated_at,
        }
        | State::Active {
            context,
            activated_at,
        }) = &self.state
        else {
            return None;
        };
        let elapsed = now.saturating_duration_since(*activated_at);
        let nodes = if !context.has_tree_traversed() {
            if elapsed < min_idle.min(PROBE_DEACTIVATE_GRACE) {
                return None;
            }
            match context.try_take_if_unreferenced_when(false) {
                Some(nodes) => nodes,
                None => {
                    // Abort unless a concurrent AT traversal flipped `tree_traversed` to `true`
                    // before disconnect committed; if it did, fall through to the full `min_idle`
                    // + `UiaClientsAreListening()` path.
                    if !context.has_tree_traversed() || elapsed < min_idle || clients_listening() {
                        return None;
                    }
                    context.try_take_if_unreferenced()?
                }
            }
        } else {
            if elapsed < min_idle || clients_listening() {
                return None;
            }
            context.try_take_if_unreferenced()?
        };
        let hwnd = context.hwnd;
        let is_window_focused = context.read_tree().state().is_host_focused();
        let action_handler = Arc::clone(&context.action_handler);
        self.state = State::Inactive {
            hwnd,
            is_window_focused,
            action_handler,
        };
        Some(nodes)
    }
}

fn disconnect_platform_node(node: ComObject<PlatformNode>) {
    let el: IRawElementProviderSimple = node.into_interface();
    // SAFETY: `el` is a live COM `IRawElementProviderSimple` backed by `PlatformNode`, and no
    // `Context` mutex or tree lock is held while UI Automation disconnects it.
    unsafe {
        let _ = UiaDisconnectProvider(&el);
    }
}

// Rune (vendor/accesskit_windows.patch): detach the HWND and disconnect cached UIA COM providers
// (including the cached placeholder root) when an adapter drops, following Microsoft's UI
// Automation window-destroy guidance (`UiaReturnRawElementProvider(hwnd, 0, 0, NULL)` and
// `UiaDisconnectProvider`). Keeping the single cached placeholder root alive until drop (rather
// than disconnecting it on `Placeholder` -> `Active`) preserves AccessKit's `unspecified_root`
// handoff for clients that queried the window before the initial tree arrived, while avoiding
// `UiaDisconnectProvider` inside `update_if_active` where callers may hold borrows.
impl Drop for Adapter {
    fn drop(&mut self) {
        let (State::Placeholder { context, .. } | State::Active { context, .. }) = &self.state
        else {
            return;
        };
        context.mark_disconnected();
        let placeholder = context.take_placeholder_root();
        let nodes = context.take_platform_nodes();
        // SAFETY: `IsWindow` accepts any handle; `UiaReturnRawElementProvider` with a null
        // provider is only called while the HWND is still live, on the window's owning thread,
        // with no adapter, context, or tree lock held.
        unsafe {
            if IsWindow(Some(context.hwnd.0)).as_bool() {
                let _ = UiaReturnRawElementProvider(
                    context.hwnd.0,
                    WPARAM(0),
                    LPARAM(0),
                    None::<&IRawElementProviderSimple>,
                );
            }
        }
        if let Some(root) = placeholder {
            disconnect_platform_node(root);
        }
        for node in nodes {
            disconnect_platform_node(node);
        }
        // Drain any nodes created by an in-flight UIA call that upgraded the context just before
        // `mark_disconnected` and finished while its parent provider was being disconnected above.
        for node in context.take_platform_nodes() {
            disconnect_platform_node(node);
        }
    }
}

fn init_uia() {
    // `UiaLookupId` is a cheap way of forcing UIA to initialize itself.
    unsafe {
        UiaLookupId(
            AutomationIdentifierType_Property,
            &ControlType_Property_GUID,
        )
    };
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn normalize_objid(lparam: LPARAM) -> i32 {
    (lparam.0 & 0xFFFFFFFF) as _
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn normalize_objid(lparam: LPARAM) -> i32 {
    lparam.0 as _
}

struct WmGetObjectResult {
    hwnd: WindowHandle,
    wparam: WPARAM,
    lparam: LPARAM,
    el: IRawElementProviderSimple,
}

impl From<WmGetObjectResult> for LRESULT {
    fn from(this: WmGetObjectResult) -> Self {
        unsafe { UiaReturnRawElementProvider(this.hwnd.0, this.wparam, this.lparam, &this.el) }
    }
}

/// Events generated by a tree update.
#[must_use = "events must be explicitly raised"]
pub struct QueuedEvents(Vec<QueuedEvent>);

impl QueuedEvents {
    /// Raise all queued events synchronously.
    ///
    /// The window may receive `WM_GETOBJECT` messages during this call.
    /// This means that any locks required by the `WM_GETOBJECT` handler
    /// must not be held when this method is called.
    ///
    /// This method should be called on the thread that owns the window.
    /// It's not clear whether this is a strict requirement of UIA itself,
    /// but based on the known behavior of UIA, MSAA, and some ATs,
    /// it's strongly recommended.
    pub fn raise(self) {
        for event in self.0 {
            match event {
                QueuedEvent::Simple { element, event_id } => {
                    unsafe { UiaRaiseAutomationEvent(&element, event_id) }.unwrap();
                }
                QueuedEvent::PropertyChanged {
                    element,
                    property_id,
                    old_value,
                    new_value,
                } => {
                    unsafe {
                        UiaRaiseAutomationPropertyChangedEvent(
                            &element,
                            property_id,
                            &old_value,
                            &new_value,
                        )
                    }
                    .unwrap();
                }
                QueuedEvent::Notification {
                    element,
                    kind,
                    processing,
                    display_string,
                    activity_id,
                } => {
                    raise_notification_with(
                        &element,
                        kind,
                        processing,
                        &display_string,
                        &activity_id,
                        resolve_uia_raise_notification_event(),
                        |el, event_id| {
                            // SAFETY: `el` is a live `IRawElementProviderSimple` and `event_id` is
                            // `UIA_LiveRegionChangedEventId`.
                            unsafe { UiaRaiseAutomationEvent(el, event_id) }
                        },
                    )
                    .unwrap();
                }
            }
        }
    }
}

// We explicitly want to allow the queued events to be sent to the UI thread,
// so implement Send even though windows-rs doesn't implement it for all
// contained types. This is safe because we're not using COM threading.
unsafe impl Send for QueuedEvents {}

#[cfg(test)]
mod notification_tests {
    use super::*;
    use accesskit::ActionRequest;
    use std::mem::ManuallyDrop;
    use std::sync::Mutex;

    struct DummyActionHandler;

    impl ActionHandlerNoMut for DummyActionHandler {
        fn do_action(&self, _request: ActionRequest) {}
    }

    fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = Tree::new(update, false);
        Context::new(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(DummyActionHandler),
            false,
        )
    }

    fn apply_update(context: &Arc<Context>, update: TreeUpdate) -> Vec<QueuedEvent> {
        let mut handler = AdapterChangeHandler::new(context);
        let mut tree = context.tree.write().unwrap_or_else(|e| e.into_inner());
        tree.update_and_process_changes(update, &mut handler);
        handler.queue
    }

    fn notifications_in(events: &[QueuedEvent]) -> Vec<(NotificationKind, NotificationProcessing, String, String)> {
        events
            .iter()
            .filter_map(|event| match event {
                QueuedEvent::Notification {
                    kind,
                    processing,
                    display_string,
                    activity_id,
                    ..
                } => Some((
                    *kind,
                    *processing,
                    String::try_from(display_string).unwrap(),
                    String::try_from(activity_id).unwrap(),
                )),
                _ => None,
            })
            .collect()
    }

    fn has_legacy_live_region_event(events: &[QueuedEvent]) -> bool {
        events.iter().any(|event| {
            matches!(
                event,
                QueuedEvent::Simple {
                    event_id: UIA_LiveRegionChangedEventId,
                    ..
                }
            )
        })
    }

    #[test]
    fn live_politeness_maps_to_expected_notification_processing() {
        assert_eq!(notification_processing_for_live(Live::Off), None);
        assert_eq!(
            notification_processing_for_live(Live::Polite),
            Some(NotificationProcessing_All)
        );
        assert_eq!(
            notification_processing_for_live(Live::Assertive),
            Some(NotificationProcessing_ImportantMostRecent)
        );
    }

    #[test]
    fn notification_display_string_trims_zwsp_whitespace_and_rejects_blank() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(notification_display_string(&[]), None);
        assert_eq!(notification_display_string(&wide("   \t\r\n ")), None);
        assert_eq!(notification_display_string(&wide("\u{200B}")), None);
        assert_eq!(notification_display_string(&wide(" \u{200B}\u{200B} ")), None);

        let saved = notification_display_string(&wide("Save failed\u{200B}")).unwrap();
        assert_eq!(String::try_from(&saved).unwrap(), "Save failed");
        assert!(!bstr_abi(&saved).is_null());
        // SAFETY: `saved` is a valid non-empty BSTR allocated by `BSTR::from_wide`.
        assert_eq!(unsafe { SysStringLen(&saved) } as usize, saved.len());

        let padded = notification_display_string(&wide("\u{00A0}  Synced 3 notes \u{200B}\u{3000}")).unwrap();
        assert_eq!(String::try_from(&padded).unwrap(), "Synced 3 notes");

        let emoji = notification_display_string(&wide("😀 Done\u{200B}")).unwrap();
        assert_eq!(String::try_from(&emoji).unwrap(), "😀 Done");

        assert!(bstr_abi(&BSTR::new()).is_null());
    }

    #[test]
    fn notification_activity_id_is_non_empty_stable_and_distinct_per_node() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(3), NodeId(10)]);
        let context = make_context(vec![
            (NodeId(0), root),
            (NodeId(3), Node::new(Role::Status)),
            (NodeId(10), Node::new(Role::Alert)),
        ]);
        let tree = context.read_tree();
        let ids: Vec<FullNodeId> = tree.state().root().children().map(|n| n.id()).collect();
        assert_eq!(ids.len(), 2);

        let a1 = notification_activity_id(ids[0]);
        let a2 = notification_activity_id(ids[0]);
        let b = notification_activity_id(ids[1]);

        let a1_str = String::try_from(&a1).unwrap();
        let b_str = String::try_from(&b).unwrap();
        assert!(a1_str.starts_with("accesskit.live."));
        assert_eq!(a1_str.len(), "accesskit.live.".len() + 32);
        assert_eq!(a1, a2);
        assert_ne!(a1_str, b_str);
        assert!(!bstr_abi(&a1).is_null());
        // SAFETY: `a1` is a valid non-empty BSTR allocated by `BSTR::from`.
        assert_eq!(unsafe { SysStringLen(&a1) } as usize, a1.len());
    }

    #[test]
    fn live_region_inserts_and_updates_queue_uia_notifications_with_politeness() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(3), NodeId(4)]);
        let mut announcer = Node::new(Role::Status);
        announcer.set_live(Live::Polite);
        let mut static_label = Node::new(Role::Label);
        static_label.set_label("Ready");
        static_label.set_live(Live::Off);

        let context = make_context(vec![
            (NodeId(0), root.clone()),
            (NodeId(3), announcer),
            (NodeId(4), static_label),
        ]);

        // 1. Assertive announcement update on ANNOUNCER.
        let mut ann1 = Node::new(Role::Status);
        ann1.set_live(Live::Assertive);
        ann1.set_label("Disk full");
        let ev1 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![(NodeId(3), ann1)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        assert!(!has_legacy_live_region_event(&ev1));
        let n1 = notifications_in(&ev1);
        assert_eq!(n1.len(), 1);
        assert_eq!(n1[0].0, NotificationKind_Other);
        assert_eq!(n1[0].1, NotificationProcessing_ImportantMostRecent);
        assert_eq!(n1[0].2, "Disk full");
        let announcer_activity = n1[0].3.clone();
        assert!(announcer_activity.starts_with("accesskit.live."));

        // 2. Identical repeat with trailing ZWSP still queues notification with clean text.
        let mut ann2 = Node::new(Role::Status);
        ann2.set_live(Live::Assertive);
        ann2.set_label("Disk full\u{200B}");
        let ev2 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![(NodeId(3), ann2)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        let n2 = notifications_in(&ev2);
        assert_eq!(n2.len(), 1);
        assert_eq!(n2[0].1, NotificationProcessing_ImportantMostRecent);
        assert_eq!(n2[0].2, "Disk full");
        assert_eq!(n2[0].3, announcer_activity);

        // 3. Switch ANNOUNCER to Polite.
        let mut ann3 = Node::new(Role::Status);
        ann3.set_live(Live::Polite);
        ann3.set_label("Draft synced");
        let ev3 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![(NodeId(3), ann3)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        let n3 = notifications_in(&ev3);
        assert_eq!(n3.len(), 1);
        assert_eq!(n3[0].1, NotificationProcessing_All);
        assert_eq!(n3[0].2, "Draft synced");
        assert_eq!(n3[0].3, announcer_activity);

        // 4. Unrelated update with identical label and live setting emits no notification.
        let mut ann4 = Node::new(Role::Status);
        ann4.set_live(Live::Polite);
        ann4.set_label("Draft synced");
        ann4.set_bounds(accesskit::Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 2.0,
            y1: 2.0,
        });
        let ev4 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![(NodeId(3), ann4)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        assert!(notifications_in(&ev4).is_empty());

        // 5. Newly inserted Alert live node, blank live node, and Live::Off node.
        let mut root_updated = Node::new(Role::Window);
        root_updated.set_children(vec![NodeId(3), NodeId(4), NodeId(10), NodeId(11), NodeId(12)]);
        let mut alert = Node::new(Role::Alert);
        alert.set_live(Live::Assertive);
        alert.set_label("Connection lost");
        let mut blank_live = Node::new(Role::Status);
        blank_live.set_live(Live::Polite);
        blank_live.set_label(" \u{200B} ");
        let mut off_node = Node::new(Role::Label);
        off_node.set_live(Live::Off);
        off_node.set_label("Static note");
        let ev5 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root_updated),
                    (NodeId(10), alert),
                    (NodeId(11), blank_live),
                    (NodeId(12), off_node),
                ],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        assert!(!has_legacy_live_region_event(&ev5));
        let n5 = notifications_in(&ev5);
        assert_eq!(n5.len(), 1);
        assert_eq!(n5[0].0, NotificationKind_Other);
        assert_eq!(n5[0].1, NotificationProcessing_ImportantMostRecent);
        assert_eq!(n5[0].2, "Connection lost");
        assert_ne!(n5[0].3, announcer_activity);

        // 6. Existing node turning from Live::Off -> Live::Polite with unchanged label queues.
        let mut now_live = Node::new(Role::Label);
        now_live.set_label("Ready");
        now_live.set_live(Live::Polite);
        let ev6 = apply_update(
            &context,
            TreeUpdate {
                nodes: vec![(NodeId(4), now_live)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
        );
        let n6 = notifications_in(&ev6);
        assert_eq!(n6.len(), 1);
        assert_eq!(n6[0].1, NotificationProcessing_All);
        assert_eq!(n6[0].2, "Ready");
    }

    #[test]
    fn raise_notification_with_uses_uia_api_and_falls_back_when_unavailable_or_unimplemented() {
        struct Captured {
            provider: usize,
            kind: NotificationKind,
            processing: NotificationProcessing,
            display: String,
            activity: String,
        }

        static CAPTURED: Mutex<Option<Captured>> = Mutex::new(None);

        unsafe extern "system" fn mock_ok(
            provider: *mut core::ffi::c_void,
            kind: NotificationKind,
            processing: NotificationProcessing,
            display_string: *mut core::ffi::c_void,
            activity_id: *mut core::ffi::c_void,
        ) -> HRESULT {
            // SAFETY: caller owns both non-null BSTR handles for the duration of the call;
            // `ManuallyDrop` borrows them without invoking `SysFreeString`.
            let display = ManuallyDrop::new(unsafe { BSTR::from_raw(display_string as *const u16) });
            let activity = ManuallyDrop::new(unsafe { BSTR::from_raw(activity_id as *const u16) });
            *CAPTURED.lock().unwrap() = Some(Captured {
                provider: provider as usize,
                kind,
                processing,
                display: String::try_from(&*display).unwrap(),
                activity: String::try_from(&*activity).unwrap(),
            });
            S_OK
        }

        unsafe extern "system" fn mock_not_impl(
            _provider: *mut core::ffi::c_void,
            _kind: NotificationKind,
            _processing: NotificationProcessing,
            _display_string: *mut core::ffi::c_void,
            _activity_id: *mut core::ffi::c_void,
        ) -> HRESULT {
            E_NOTIMPL
        }

        unsafe extern "system" fn mock_fail(
            _provider: *mut core::ffi::c_void,
            _kind: NotificationKind,
            _processing: NotificationProcessing,
            _display_string: *mut core::ffi::c_void,
            _activity_id: *mut core::ffi::c_void,
        ) -> HRESULT {
            E_FAIL
        }

        let context = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
        let root_id = context.read_tree().state().root_id();
        let element: IRawElementProviderSimple =
            context.get_or_create_platform_node(root_id).into_interface();
        let display = BSTR::from("Saved");
        let activity = notification_activity_id(root_id);

        // 1. Primary path: UiaRaiseNotificationEvent succeeds -> fallback is NOT invoked.
        *CAPTURED.lock().unwrap() = None;
        let mut fallback_called = false;
        raise_notification_with(
            &element,
            NotificationKind_Other,
            NotificationProcessing_ImportantMostRecent,
            &display,
            &activity,
            Some(mock_ok),
            |_, _| {
                fallback_called = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(!fallback_called);
        let captured = CAPTURED.lock().unwrap().take().expect("mock_ok called");
        assert_eq!(captured.provider, element.as_raw() as usize);
        assert_eq!(captured.kind, NotificationKind_Other);
        assert_eq!(captured.processing, NotificationProcessing_ImportantMostRecent);
        assert_eq!(captured.display, "Saved");
        assert_eq!(captured.activity, String::try_from(&activity).unwrap());

        // 2. Older Windows fallback: symbol missing (None) -> UIA_LiveRegionChangedEventId.
        let mut fallback_event = None;
        raise_notification_with(
            &element,
            NotificationKind_Other,
            NotificationProcessing_All,
            &display,
            &activity,
            None,
            |el, event_id| {
                assert_eq!(el.as_raw(), element.as_raw());
                fallback_event = Some(event_id);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(fallback_event, Some(UIA_LiveRegionChangedEventId));

        // 3. Stubbed UIA fallback: E_NOTIMPL -> UIA_LiveRegionChangedEventId.
        let mut fallback_event = None;
        raise_notification_with(
            &element,
            NotificationKind_Other,
            NotificationProcessing_All,
            &display,
            &activity,
            Some(mock_not_impl),
            |_, event_id| {
                fallback_event = Some(event_id);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(fallback_event, Some(UIA_LiveRegionChangedEventId));

        // 4. Unexpected HRESULT error propagates without silently masking via fallback.
        let mut fallback_called = false;
        let err = raise_notification_with(
            &element,
            NotificationKind_Other,
            NotificationProcessing_All,
            &display,
            &activity,
            Some(mock_fail),
            |_, _| {
                fallback_called = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(!fallback_called);
        assert_eq!(err.code(), E_FAIL);

        // 5. Runtime probe resolves UiaRaiseNotificationEvent on Windows 10 1709+.
        assert!(
            resolve_uia_raise_notification_event().is_some(),
            "uiautomationcore.dll on Windows 10 1709+ must export UiaRaiseNotificationEvent"
        );
    }

    #[test]
    fn platform_nodes_shrinks_with_2x_hysteresis_after_removals() {
        let mut root = Node::new(Role::Window);
        let child_ids: Vec<NodeId> = (1..=256).map(NodeId).collect();
        root.set_children(child_ids.clone());
        let mut nodes = Vec::with_capacity(257);
        nodes.push((NodeId(0), root));
        for &id in &child_ids {
            nodes.push((id, Node::new(Role::Label)));
        }
        let context = make_context(nodes);
        let full_ids: Vec<FullNodeId> = {
            let tree = context.read_tree();
            tree.state().root().children().map(|n| n.id()).collect()
        };
        for &id in &full_ids {
            let _ = context.get_or_create_platform_node(id);
        }
        let peak_cap = context.platform_nodes_capacity();
        assert!(peak_cap >= 256, "expected peak capacity >= 256, got {peak_cap}");

        // Removing 250 of 256 entries drops len to 6, triggering 2x hysteresis shrink toward floor 64.
        for &id in &full_ids[..250] {
            context.remove_platform_node(id);
        }
        let shrunk_cap = context.platform_nodes_capacity();
        assert!(
            shrunk_cap < peak_cap && shrunk_cap >= 64,
            "expected shrunk capacity in [64, {peak_cap}), got {shrunk_cap}",
        );
    }

    #[test]
    fn try_deactivate_idle_respects_grace_listener_com_refs_and_reactivates() {
        struct AsyncActivation;
        impl ActivationHandler for AsyncActivation {
            fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
                None
            }
        }

        let mut adapter = Adapter::with_wrapped_action_handler(
            HWND::default(),
            true,
            Arc::new(DummyActionHandler),
        );
        let grace = Duration::from_secs(10);
        let now = Instant::now();
        assert!(!adapter.is_active());
        assert!(adapter.try_deactivate_idle_at(now + grace, grace, false).is_none());

        // 1. WM_GETOBJECT transitions Inactive -> Placeholder; drop WmGetObjectResult so no
        //    external COM ref remains on placeholder_root. Mark tree traversed to exercise the
        //    real-AT 10 s grace and UiaClientsAreListening() protection.
        let mut act = AsyncActivation;
        let res = adapter.handle_wm_getobject(WPARAM(0), LPARAM(OBJID_CLIENT.0 as isize), &mut act);
        assert!(res.is_some());
        drop(res);
        assert!(adapter.is_active());
        assert!(!adapter.has_tree_traversed());
        adapter.mark_tree_traversed_for_test();
        assert!(adapter.has_tree_traversed());

        // 2. Before grace period: must refuse deactivation even when no UIA clients listen.
        let before_grace = Instant::now() + Duration::from_secs(5);
        assert!(adapter.try_deactivate_idle_at(before_grace, grace, false).is_none());
        assert!(adapter.is_active());

        // 3. After grace period while a UIA client listens: must refuse deactivation.
        let after_grace = Instant::now() + Duration::from_secs(15);
        assert!(adapter.try_deactivate_idle_at(after_grace, grace, true).is_none());
        assert!(adapter.is_active());

        // 4. Transition Placeholder -> Active and hold an external COM ref to root via WM_GETOBJECT.
        drop(adapter.update_if_active(|| TreeUpdate {
            nodes: vec![(NodeId(0), Node::new(Role::Window))],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        }));
        let held = adapter.handle_wm_getobject(WPARAM(0), LPARAM(OBJID_CLIENT.0 as isize), &mut act);
        assert!(held.is_some());
        let after_held = Instant::now() + Duration::from_secs(20);
        assert!(
            adapter.try_deactivate_idle_at(after_held, grace, false).is_none(),
            "held external COM ref must block idle deactivation",
        );
        assert!(adapter.is_active());

        // 5. Drop the external COM ref -> idle deactivation succeeds, resets to Inactive, and
        //    preserves host-focus state across subsequent re-activation.
        drop(held);
        let disconnect = adapter
            .try_deactivate_idle_at(after_held, grace, false)
            .expect("unreferenced idle adapter must deactivate");
        assert!(!adapter.is_active());
        disconnect();

        // 6. Subsequent WM_GETOBJECT cleanly re-activates Inactive -> Placeholder -> Active.
        let res2 = adapter.handle_wm_getobject(WPARAM(0), LPARAM(OBJID_CLIENT.0 as isize), &mut act);
        assert!(res2.is_some());
        drop(res2);
        assert!(adapter.is_active());
        let dbg = format!("{adapter:?}");
        assert!(dbg.contains("is_host_focused: true"), "focus preserved across reactivation: {dbg}");
    }

    #[test]
    fn root_only_probe_deactivates_at_2s_while_traversed_client_stays_active() {
        struct AsyncActivation;
        impl ActivationHandler for AsyncActivation {
            fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
                None
            }
        }

        // 1. Bare root probes (ProviderOptions, root GetPropertyValue, root GetPatternProvider,
        //    GetFocus, Navigate(Parent)) must leave has_tree_traversed() == false, whereas
        //    Navigate(FirstChild) / ElementProviderFromPoint / non-root queries mark it true.
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut btn = Node::new(Role::Button);
        btn.set_label("Run");
        btn.set_bounds(accesskit::Rect::new(0.0, 0.0, 80.0, 24.0));
        let context = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn.clone())]);
        let root_id = context.read_tree().state().root_id();
        let root_simple: IRawElementProviderSimple =
            context.get_or_create_platform_node(root_id).into_interface();
        let root_frag: IRawElementProviderFragment = root_simple.cast().unwrap();
        let root_froot: IRawElementProviderFragmentRoot = root_simple.cast().unwrap();
        // SAFETY: calling our in-process COM provider methods directly in a unit test.
        unsafe {
            let _ = root_simple.ProviderOptions().unwrap();
            let _ = root_simple.GetPropertyValue(UIA_NamePropertyId).unwrap();
            let _ = root_simple.GetPatternProvider(UIA_WindowPatternId);
            let _ = root_froot.GetFocus();
            let _ = root_frag.Navigate(NavigateDirection_Parent);
            let _ = root_frag.BoundingRectangle().unwrap();
        }
        assert!(
            !context.has_tree_traversed(),
            "bare root probes (including root BoundingRectangle) must not mark tree_traversed",
        );

        // Navigating to FirstChild marks tree_traversed == true.
        // SAFETY: calling our in-process COM provider method directly in a unit test.
        let child = unsafe { root_frag.Navigate(NavigateDirection_FirstChild) }.unwrap();
        assert!(context.has_tree_traversed());
        drop(child);

        // ElementProviderFromPoint on a fresh context also marks tree_traversed == true.
        let ctx_hit = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn.clone())]);
        let hit_root_id = ctx_hit.read_tree().state().root_id();
        let hit_froot: IRawElementProviderFragmentRoot = ctx_hit
            .get_or_create_platform_node(hit_root_id)
            .into_interface::<IRawElementProviderSimple>()
            .cast()
            .unwrap();
        // SAFETY: calling our in-process COM provider method directly in a unit test.
        let _ = unsafe { hit_froot.ElementProviderFromPoint(10.0, 10.0) };
        assert!(ctx_hit.has_tree_traversed());

        // Non-root BoundingRectangle and GetPropertyValue mark tree_traversed == true.
        let ctx_bounds = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn.clone())]);
        let child_id = ctx_bounds.read_tree().state().root().children().next().unwrap().id();
        let child_frag: IRawElementProviderFragment = ctx_bounds
            .get_or_create_platform_node(child_id)
            .into_interface::<IRawElementProviderSimple>()
            .cast()
            .unwrap();
        // SAFETY: calling our in-process COM provider method directly in a unit test.
        let _ = unsafe { child_frag.BoundingRectangle() }.unwrap();
        assert!(ctx_bounds.has_tree_traversed());
        drop(child_frag);
        // Probe-only try_take_if_unreferenced_when(false) must refuse without disconnecting!
        assert!(ctx_bounds.try_take_if_unreferenced_when(false).is_none());
        assert!(ctx_bounds.try_take_if_unreferenced().is_some());

        // Generated scroll-pattern getter marks tree_traversed == true (even on root).
        let mut scroll_root = Node::new(Role::ScrollView);
        scroll_root.set_bounds(accesskit::Rect::new(0.0, 0.0, 200.0, 100.0));
        scroll_root.set_scroll_y(10.0);
        scroll_root.set_scroll_y_min(0.0);
        scroll_root.set_scroll_y_max(100.0);
        let ctx_scroll = make_context(vec![(NodeId(0), scroll_root)]);
        let sroot_id = ctx_scroll.read_tree().state().root_id();
        let scroll_prov: IScrollProvider = ctx_scroll
            .get_or_create_platform_node(sroot_id)
            .into_interface::<IRawElementProviderSimple>()
            .cast()
            .unwrap();
        // SAFETY: calling our in-process COM provider method directly in a unit test.
        let _ = unsafe { scroll_prov.VerticalScrollPercent() }.unwrap();
        assert!(ctx_scroll.has_tree_traversed());

        // Non-root GetPropertyValue on a fresh context also marks tree_traversed == true.
        let ctx_prop = make_context(vec![(NodeId(0), root), (NodeId(1), btn)]);
        let prop_child_id = ctx_prop.read_tree().state().root().children().next().unwrap().id();
        let child_simple: IRawElementProviderSimple =
            ctx_prop.get_or_create_platform_node(prop_child_id).into_interface();
        // SAFETY: calling our in-process COM provider method directly in a unit test.
        let _ = unsafe { child_simple.GetPropertyValue(UIA_NamePropertyId) }.unwrap();
        assert!(ctx_prop.has_tree_traversed());

        // 2. Untraversed root-only probe on Adapter: stays active at +1 s, disconnects at +2 s
        //    even when clients_listening == true (process-wide UIA flag ignored for root probes).
        let mut adapter = Adapter::with_wrapped_action_handler(
            HWND::default(),
            true,
            Arc::new(DummyActionHandler),
        );
        let mut act = AsyncActivation;
        let grace = Duration::from_secs(10);
        let res = adapter.handle_wm_getobject(WPARAM(0), LPARAM(OBJID_CLIENT.0 as isize), &mut act);
        assert!(res.is_some());
        drop(res);
        assert!(adapter.is_active());
        assert!(!adapter.has_tree_traversed());

        let t_1s = Instant::now() + Duration::from_secs(1);
        assert!(
            adapter.try_deactivate_idle_at(t_1s, grace, true).is_none(),
            "root-only probe must wait PROBE_DEACTIVATE_GRACE (2 s)",
        );
        let t_2s = Instant::now() + PROBE_DEACTIVATE_GRACE + Duration::from_millis(50);
        let disconnect = adapter
            .try_deactivate_idle_at(t_2s, grace, true)
            .expect("untraversed root-only probe must deactivate at +2 s even with clients_listening = true");
        assert!(!adapter.is_active());
        disconnect();

        // 3. Traversed client: stays active across +15 s when clients_listening == true.
        let res2 = adapter.handle_wm_getobject(WPARAM(0), LPARAM(OBJID_CLIENT.0 as isize), &mut act);
        assert!(res2.is_some());
        drop(res2);
        adapter.mark_tree_traversed_for_test();
        let t_15s = Instant::now() + Duration::from_secs(15);
        assert!(
            adapter.try_deactivate_idle_at(t_15s, grace, true).is_none(),
            "traversed AT client with clients_listening = true must stay active across +15 s",
        );
        assert!(adapter.is_active());
    }

    #[test]
    fn text_children_unchanged_detects_grandchild_edit_under_unchanged_container() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut field = Node::new(Role::MultilineTextInput);
        field.set_bounds(accesskit::Rect::new(0.0, 0.0, 200.0, 60.0));
        field.set_children(vec![NodeId(2)]);

        let mut heading = Node::new(Role::Heading);
        heading.set_children(vec![NodeId(3)]);

        let mut run = Node::new(Role::TextRun);
        run.set_value("hello");
        run.set_character_lengths(vec![1; 5]);
        run.set_character_positions(vec![0.0, 8.0, 16.0, 24.0, 32.0]);
        run.set_character_widths(vec![8.0; 5]);

        let mut tree = Tree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), field.clone()),
                    (NodeId(2), heading),
                    (NodeId(3), run.clone()),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
            false,
        );
        let field_id = tree.state().root().children().next().unwrap().id();

        struct Probe {
            target: FullNodeId,
            children_unchanged: Option<bool>,
            bounds_only: Option<bool>,
        }
        impl TreeChangeHandler for Probe {
            fn node_added(&mut self, _node: &NodeRef) {}
            fn node_updated(&mut self, old_node: &NodeRef, new_node: &NodeRef) {
                if new_node.id() == self.target {
                    self.children_unchanged = Some(text_children_unchanged(old_node, new_node));
                    self.bounds_only = Some(is_bounds_or_transform_only_update(old_node, new_node));
                }
            }
            fn focus_moved(&mut self, _old_node: Option<&NodeRef>, _new_node: Option<&NodeRef>) {}
            fn node_removed(&mut self, _node: &NodeRef) {}
        }

        // 1. Move outer text field while leaving intermediate Heading untouched and editing only
        //    its grandchild TextRun: must not falsely skip descendant checks.
        let mut moved_field = field.clone();
        moved_field.set_bounds(accesskit::Rect::new(0.0, 10.0, 200.0, 70.0));
        let mut edited_run = run;
        edited_run.set_value("world");
        let mut probe = Probe {
            target: field_id,
            children_unchanged: None,
            bounds_only: None,
        };
        tree.update_and_process_changes(
            TreeUpdate {
                nodes: vec![(NodeId(1), moved_field.clone()), (NodeId(3), edited_run)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
            &mut probe,
        );
        assert_eq!(probe.children_unchanged, Some(false));
        assert_eq!(probe.bounds_only, Some(false));

        // 2. Move outer text field again with unchanged Heading and grandchild TextRun:
        //    bounds-only fast path still accepts.
        let mut moved_again = moved_field;
        moved_again.set_bounds(accesskit::Rect::new(0.0, 20.0, 200.0, 80.0));
        let mut probe2 = Probe {
            target: field_id,
            children_unchanged: None,
            bounds_only: None,
        };
        tree.update_and_process_changes(
            TreeUpdate {
                nodes: vec![(NodeId(1), moved_again)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
            },
            &mut probe2,
        );
        assert_eq!(probe2.children_unchanged, Some(true));
        assert_eq!(probe2.bounds_only, Some(true));
    }
}
