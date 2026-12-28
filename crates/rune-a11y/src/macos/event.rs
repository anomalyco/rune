//! Queued macOS `NSAccessibility` notifications, [`MacEventDiff`], and [`EventGenerator`].

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::rc::Rc;

use rune_core::SmallBuf;
use rune_core::fx::FxHashSet;
use rune_objc::app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityFocusedUIElementChangedNotification, NSAccessibilityPostNotification,
    NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
    NSAccessibilityPriorityLevel, NSAccessibilityRowCollapsedNotification,
    NSAccessibilityRowExpandedNotification, NSAccessibilitySelectedRowsChangedNotification,
    NSAccessibilitySelectedTextChangedNotification, NSAccessibilityTitleChangedNotification,
    NSAccessibilityUIElementDestroyedNotification, NSAccessibilityValueChangedNotification,
};
use rune_objc::foundation::{NSMutableDictionary, NSNumber};
use rune_objc::{AnyObject, NSString};

use crate::long_text::long_text;
use crate::{
    BridgeChangeHandler, ChangeFlags, FilterResult, Live, NodeId, NodeRef, Role,
    common_filter as filter,
};

use super::context::Context;
use super::ns_string;
use super::roles::{NodeWrapper, Value};
use super::text_change::{
    TextSelectionChange, build_text_selection_user_info, derive_text_selection_change,
};

/// `Send`able discriminant for immutable AppKit `NSAccessibility` notification name statics.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacNotificationKind {
    FocusedUIElementChanged = 0,
    ValueChanged = 1,
    TitleChanged = 2,
    SelectedRowsChanged = 3,
    RowExpanded = 4,
    RowCollapsed = 5,
    MenuOpened = 6,
    MenuClosed = 7,
}

impl MacNotificationKind {
    #[inline]
    pub(crate) fn as_ns_notification(self) -> *const AnyObject {
        // SAFETY: every variant resolves to an immutable AppKit `NSString *` static or a
        // process-lifetime `OnceLock`-cached `NSString *`.
        unsafe {
            match self {
                Self::FocusedUIElementChanged => {
                    NSAccessibilityFocusedUIElementChangedNotification
                }
                Self::ValueChanged => NSAccessibilityValueChangedNotification,
                Self::TitleChanged => NSAccessibilityTitleChangedNotification,
                Self::SelectedRowsChanged => NSAccessibilitySelectedRowsChangedNotification,
                Self::RowExpanded => NSAccessibilityRowExpandedNotification,
                Self::RowCollapsed => NSAccessibilityRowCollapsedNotification,
                Self::MenuOpened => ns_string!("AXMenuOpened"),
                Self::MenuClosed => ns_string!("AXMenuClosed"),
            }
        }
    }
}

pub(crate) enum QueuedEvent {
    Generic {
        node_id: NodeId,
        notification: MacNotificationKind,
    },
    TextSelectionChanged {
        node_id: NodeId,
        change: TextSelectionChange,
    },
    NodeDestroyed(NodeId),
    Announcement {
        text: String,
        priority: NSAccessibilityPriorityLevel,
    },
}

/// `Send`able macOS `NSAccessibility` notification descriptor emitted off the main thread by
/// [`MacEventDiff`] and wrapped into [`QueuedEvents`] on the main thread for posting.
pub struct MacEventSpec(pub(crate) QueuedEvent);

impl QueuedEvent {
    fn live_region_announcement(text: String, live: Live) -> Self {
        Self::Announcement {
            text,
            priority: if live == Live::Assertive {
                NSAccessibilityPriorityLevel::High
            } else {
                NSAccessibilityPriorityLevel::Medium
            },
        }
    }

    fn raise(self, context: &Rc<Context>) {
        match self {
            Self::Generic {
                node_id,
                notification,
            } => {
                let platform_node = context.get_or_create_platform_node(node_id);
                // SAFETY: called on the main thread with a valid `PlatformNode` and AppKit static.
                unsafe {
                    NSAccessibilityPostNotification(
                        platform_node.as_objc_ptr(),
                        notification.as_ns_notification(),
                    );
                }
            }
            Self::TextSelectionChanged { node_id, change } => {
                let platform_node = context.get_or_create_platform_node(node_id);
                let user_info = build_text_selection_user_info(&platform_node, change);
                // SAFETY: called on the main thread with a valid `PlatformNode` and userInfo map.
                unsafe {
                    NSAccessibilityPostNotificationWithUserInfo(
                        platform_node.as_objc_ptr(),
                        NSAccessibilitySelectedTextChangedNotification,
                        user_info.as_objc_ptr(),
                    );
                }
            }
            Self::NodeDestroyed(node_id) => {
                if let Some(platform_node) = context.remove_platform_node(node_id) {
                    // SAFETY: called on the main thread with a valid `PlatformNode`.
                    unsafe {
                        NSAccessibilityPostNotification(
                            platform_node.as_objc_ptr(),
                            NSAccessibilityUIElementDestroyedNotification,
                        );
                    }
                }
            }
            Self::Announcement { text, priority } => {
                let Some(view) = context.view.load() else { return };
                let Some(window) = view.window() else { return };

                let user_info = NSMutableDictionary::with_capacity(2);
                let text = NSString::from_str(&text).into_retained();
                let priority = NSNumber::new_isize(priority.0);
                // SAFETY: `NSAccessibilityAnnouncementKey`, `NSAccessibilityPriorityKey`, and
                // `NSAccessibilityAnnouncementRequestedNotification` are immutable AppKit statics.
                unsafe {
                    user_info.set_object_for_key(&text, NSAccessibilityAnnouncementKey);
                    user_info.set_object_for_key(
                        priority.as_any_object(),
                        NSAccessibilityPriorityKey,
                    );
                    NSAccessibilityPostNotificationWithUserInfo(
                        window.as_objc_ptr(),
                        NSAccessibilityAnnouncementRequestedNotification,
                        user_info.as_objc_ptr(),
                    );
                }
            }
        }
    }
}

/// Notifications generated by a tree update; callers must raise them outside adapter borrows.
#[must_use = "events must be explicitly raised"]
pub struct QueuedEvents {
    context: Rc<Context>,
    events: Vec<QueuedEvent>,
    retired: Option<super::adapter::DeactivatedContext>,
}

impl QueuedEvents {
    pub(crate) fn new(context: Rc<Context>, events: Vec<QueuedEvent>) -> Self {
        Self {
            context,
            events,
            retired: None,
        }
    }

    pub(crate) fn with_retired(
        context: Rc<Context>,
        events: Vec<QueuedEvent>,
        retired: super::adapter::DeactivatedContext,
    ) -> Self {
        Self {
            context,
            events,
            retired: Some(retired),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_retired(&self) -> bool {
        self.retired.is_some()
    }

    pub fn raise(mut self) {
        // Drop any retired placeholder context first (under `InternalNotificationGuard` via
        // `DeactivatedContext::drop`) before posting notifications for the newly active tree.
        drop(self.retired.take());
        for event in self.events {
            event.raise(&self.context);
        }
    }
}

pub(crate) fn focus_event(node_id: NodeId) -> QueuedEvent {
    QueuedEvent::Generic {
        node_id,
        notification: MacNotificationKind::FocusedUIElementChanged,
    }
}

/// `Send`able [`BridgeChangeHandler`] that collects [`MacEventSpec`] notifications on a worker
/// thread without holding `Rc<Context>` or calling AppKit.
#[derive(Default)]
pub struct MacEventDiff {
    /// Prepended events stored in push order (popped LIFO to match `Vec::insert(0, _)`).
    front: SmallBuf<QueuedEvent, 2>,
    events: SmallBuf<QueuedEvent, 4>,
    text_changed: FxHashSet<NodeId>,
    selected_rows_changed: FxHashSet<NodeId>,
    menu_opened: FxHashSet<NodeId>,
    menu_closed: FxHashSet<NodeId>,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<MacNotificationKind>();
    assert_send::<MacEventSpec>();
    assert_send::<MacEventDiff>();
};

impl MacEventDiff {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Consumes the collected diff into an inline-buffered `SmallBuf<MacEventSpec, 4>` ready to
    /// queue for main-thread delivery.
    pub fn into_specs(mut self) -> SmallBuf<MacEventSpec, 4> {
        let mut out = SmallBuf::new();
        while let Some(ev) = self.front.pop() {
            out.push(MacEventSpec(ev));
        }
        for ev in self.events {
            out.push(MacEventSpec(ev));
        }
        out
    }

    pub(crate) fn into_vec(mut self) -> Vec<QueuedEvent> {
        if self.front.is_empty() {
            return self.events.into_vec();
        }
        let mut out = Vec::with_capacity(self.front.len() + self.events.len());
        while let Some(ev) = self.front.pop() {
            out.push(ev);
        }
        out.extend(self.events);
        out
    }

    fn enqueue_menu_opened(&mut self, node_id: NodeId) {
        if self.menu_opened.insert(node_id) {
            self.events.push(QueuedEvent::Generic {
                node_id,
                notification: MacNotificationKind::MenuOpened,
            });
        }
    }

    fn enqueue_menu_closed(&mut self, node_id: NodeId) {
        if self.menu_closed.insert(node_id) {
            self.events.push(QueuedEvent::Generic {
                node_id,
                notification: MacNotificationKind::MenuClosed,
            });
        }
    }

    fn open_menus_in_subtree(&mut self, node: &NodeRef<'_>) {
        let mut to_visit = VecDeque::new();
        to_visit.push_back(*node);
        while let Some(cur) = to_visit.pop_front() {
            if cur.role() == Role::Menu && filter(&cur) == FilterResult::Include {
                self.enqueue_menu_opened(cur.id());
            }
            for child in cur.filtered_children(&filter) {
                to_visit.push_back(child);
            }
        }
    }

    fn remove_subtree(&mut self, node: &NodeRef<'_>) {
        let mut to_remove = VecDeque::new();
        to_remove.push_back(*node);
        while let Some(cur) = to_remove.pop_front() {
            for child in cur.filtered_children(&filter) {
                to_remove.push_back(child);
            }
            if cur.role() == Role::Menu && filter(&cur) == FilterResult::Include {
                self.enqueue_menu_closed(cur.id());
            }
            self.events.push(QueuedEvent::NodeDestroyed(cur.id()));
        }
    }

    fn insert_text_change_if_needed_parent(&mut self, node: NodeRef<'_>) {
        if !node.supports_text_ranges() {
            return;
        }
        let id = node.id();
        if !self.text_changed.insert(id) {
            return;
        }
        self.front.push(QueuedEvent::Generic {
            node_id: id,
            notification: MacNotificationKind::ValueChanged,
        });
    }

    fn insert_text_change_if_needed(&mut self, node: &NodeRef<'_>) {
        if node.role() != Role::TextRun {
            return;
        }
        if let Some(parent) = node.filtered_parent(&filter) {
            self.insert_text_change_if_needed_parent(parent);
        }
    }

    fn enqueue_selected_rows_change_if_needed_parent(&mut self, node: NodeRef<'_>) {
        let id = node.id();
        if !self.selected_rows_changed.insert(id) {
            return;
        }
        self.events.push(QueuedEvent::Generic {
            node_id: id,
            notification: MacNotificationKind::SelectedRowsChanged,
        });
    }

    fn enqueue_selected_rows_change_if_needed(&mut self, node: &NodeRef<'_>) {
        if !NodeWrapper(node).is_item_like() {
            return;
        }
        if let Some(container) = node.selection_container(&filter) {
            self.enqueue_selected_rows_change_if_needed_parent(container);
        }
    }
}

impl BridgeChangeHandler for MacEventDiff {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.insert_text_change_if_needed(node);
        if filter(node) != FilterResult::Include {
            return;
        }
        if node.role() == Role::Menu {
            self.enqueue_menu_opened(node.id());
        }
        if node.is_selected() == Some(true) {
            self.enqueue_selected_rows_change_if_needed(node);
        }
        if let Some(label) = NodeWrapper(node).label()
            && node.live() != Live::Off
        {
            self.events
                .push(QueuedEvent::live_region_announcement(label, node.live()));
        }
    }

    fn node_updated(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        _flags: ChangeFlags,
    ) {
        if old_node.raw_value() != new_node.raw_value() {
            self.insert_text_change_if_needed(new_node);
        }
        let old_filter_result = filter(old_node);
        let new_filter_result = filter(new_node);
        if new_filter_result != FilterResult::Include {
            if old_filter_result == FilterResult::Include && old_node.is_selected() == Some(true) {
                self.enqueue_selected_rows_change_if_needed(old_node);
            }
            if new_filter_result == FilterResult::ExcludeSubtree {
                self.remove_subtree(old_node);
            } else {
                if old_filter_result == FilterResult::Include && old_node.role() == Role::Menu {
                    self.enqueue_menu_closed(new_node.id());
                } else if old_filter_result == FilterResult::ExcludeSubtree {
                    self.open_menus_in_subtree(new_node);
                }
                self.events.push(QueuedEvent::NodeDestroyed(new_node.id()));
            }
            return;
        }
        let node_id = new_node.id();
        if old_filter_result == FilterResult::ExcludeSubtree {
            self.open_menus_in_subtree(new_node);
        } else if new_node.role() == Role::Menu
            && (old_filter_result != FilterResult::Include || old_node.role() != Role::Menu)
        {
            self.enqueue_menu_opened(node_id);
        } else if old_filter_result == FilterResult::Include
            && old_node.role() == Role::Menu
            && new_node.role() != Role::Menu
        {
            self.enqueue_menu_closed(node_id);
        }
        let old_wrapper = NodeWrapper(old_node);
        let new_wrapper = NodeWrapper(new_node);
        if old_wrapper.title() != new_wrapper.title() {
            self.events.push(QueuedEvent::Generic {
                node_id,
                notification: MacNotificationKind::TitleChanged,
            });
        }
        let new_value = new_wrapper.value();
        if old_wrapper.value() != new_value {
            let ev = QueuedEvent::Generic {
                node_id,
                notification: MacNotificationKind::ValueChanged,
            };
            if !new_node.is_focused() && new_value.is_some_and(|v| matches!(v, Value::Bool(_))) {
                self.front.push(ev);
            } else {
                self.events.push(ev);
            }
        }
        if (old_wrapper.supports_text_ranges() || long_text(old_node).is_some())
            && (new_wrapper.supports_text_ranges() || long_text(new_node).is_some())
            && old_wrapper.raw_text_selection() != new_wrapper.raw_text_selection()
        {
            let change = derive_text_selection_change(
                old_node,
                new_node,
                self.text_changed.contains(&node_id),
            );
            self.events
                .push(QueuedEvent::TextSelectionChanged { node_id, change });
        }
        if let Some(new_label) = new_wrapper.label()
            && new_node.live() != Live::Off
            && (Some(&new_label) != old_wrapper.label().as_ref()
                || new_node.live() != old_node.live()
                || old_filter_result != FilterResult::Include)
        {
            self.events.push(QueuedEvent::live_region_announcement(
                new_label,
                new_node.live(),
            ));
        }
        if new_node.is_selected() != old_node.is_selected()
            || (old_filter_result != FilterResult::Include && new_node.is_selected() == Some(true))
        {
            self.enqueue_selected_rows_change_if_needed(new_node);
        }
        if old_filter_result == FilterResult::Include
            && matches!(new_node.role(), Role::TreeItem | Role::Row)
        {
            match (
                old_node.data().is_expanded(),
                new_node.data().is_expanded(),
            ) {
                (Some(false), Some(true)) => self.events.push(QueuedEvent::Generic {
                    node_id,
                    notification: MacNotificationKind::RowExpanded,
                }),
                (Some(true), Some(false)) => self.events.push(QueuedEvent::Generic {
                    node_id,
                    notification: MacNotificationKind::RowCollapsed,
                }),
                _ => {}
            }
        }
    }

    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        if let Some(new_node) = new_node
            && filter(new_node) == FilterResult::Include
        {
            self.events.push(focus_event(new_node.id()));
        }
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.insert_text_change_if_needed(node);
        if node.is_selected() == Some(true) {
            self.enqueue_selected_rows_change_if_needed(node);
        }
        if filter(node) == FilterResult::Include && node.role() == Role::Menu {
            self.enqueue_menu_closed(node.id());
        }
        self.events.push(QueuedEvent::NodeDestroyed(node.id()));
    }
}

pub(crate) struct EventGenerator {
    context: Rc<Context>,
    diff: MacEventDiff,
}

impl EventGenerator {
    pub(crate) fn new(context: Rc<Context>) -> Self {
        Self {
            context,
            diff: MacEventDiff::new(),
        }
    }

    pub(crate) fn into_result(self) -> QueuedEvents {
        QueuedEvents::new(self.context, self.diff.into_vec())
    }
}

impl BridgeChangeHandler for EventGenerator {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.diff.node_added(node);
    }

    fn node_updated(
        &mut self,
        old_node: &NodeRef<'_>,
        new_node: &NodeRef<'_>,
        flags: ChangeFlags,
    ) {
        self.diff.node_updated(old_node, new_node, flags);
    }

    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        self.diff.focus_moved(old_node, new_node);
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.diff.node_removed(node);
    }
}

#[cfg(test)]
#[path = "event_tests.rs"]
mod tests;