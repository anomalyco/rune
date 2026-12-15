//! `CustomActionTarget` and `isAccessibilitySelectorAllowed:` gating for [`PlatformNode`].

#![allow(unsafe_code)]

use std::rc::Weak;

use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
use objc2_app_kit::NSAccessibilityCustomAction;
use objc2_foundation::{NSArray, NSCopying, NSObject, NSString, ns_string};

use crate::long_text::long_text;
use crate::{Action, ActionData, ActionRequest, NodeId, NodeRef, Role, ScrollUnit, common_filter as filter};

use super::super::context::Context;
use super::super::roles::{
    NodeWrapper, SCROLL_TO_VISIBLE_ACTION, aria_current_str, scroll_page_actions,
    supports_scroll_page_action,
};
use super::super::table::{
    cell_range, disclosure_level, is_disclosing_row, is_expandable_control,
    is_visible_rows_container, row_index, supports_disclosing_action, supports_rows,
    supports_table_headers, table_header,
};

pub(super) struct CustomActionTargetIvars {
    context: Weak<Context>,
    node_id: NodeId,
    action_id: i32,
    #[cfg(test)]
    owner_thread: std::thread::ThreadId,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneA11yCustomActionTarget"]
    #[ivars = CustomActionTargetIvars]
    pub(super) struct CustomActionTarget;

    impl CustomActionTarget {
        #[unsafe(method(performCustomAction))]
        fn perform_custom_action(&self) -> bool {
            if !self.on_main_thread() {
                false
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let ivars = self.ivars();
                    let Some(context) = ivars.context.upgrade() else {
                        return false;
                    };
                    super::super::subclass::note_ax_query(&context.last_ax_query_ms);
                    let tree = context.tree.borrow();
                    let Some(node) = tree.node_by_id(ivars.node_id) else {
                        return false;
                    };
                    if !node.supports_action(Action::CustomAction, &filter) {
                        return false;
                    }
                    let Some((target_node, target_tree)) = tree.locate_node(node.id()) else {
                        return false;
                    };
                    drop(tree);
                    context.do_action(ActionRequest {
                        action: Action::CustomAction,
                        target_tree,
                        target_node,
                        data: Some(ActionData::CustomAction(ivars.action_id)),
                    });
                    true
                }))
                .unwrap_or(false)
            }
        }
    }
);

impl CustomActionTarget {
    pub(super) fn new(context: Weak<Context>, node_id: NodeId, action_id: i32) -> Retained<Self> {
        let this = Self::alloc().set_ivars(CustomActionTargetIvars {
            context,
            node_id,
            action_id,
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        });
        // SAFETY: `this` is a freshly allocated `NSObject` subclass initialized with `init`.
        unsafe { msg_send![super(this), init] }
    }

    #[inline]
    fn on_main_thread(&self) -> bool {
        #[cfg(not(test))]
        {
            MainThreadMarker::new().is_some()
        }
        #[cfg(test)]
        {
            MainThreadMarker::new().is_some()
                || std::thread::current().id() == self.ivars().owner_thread
        }
    }
}



pub(super) fn selector_allowed(node: &NodeRef<'_>, selector: Sel) -> bool {
    if selector == sel!(setAccessibilityFocused:) {
        return node.is_focusable(&filter);
    }
    if selector == sel!(accessibilityPerformPress) {
        return node.is_clickable(&filter);
    }
    if selector == sel!(accessibilityPerformIncrement) {
        return node.supports_increment(&filter);
    }
    if selector == sel!(accessibilityPerformDecrement) {
        return node.supports_decrement(&filter);
    }
    if selector == sel!(accessibilityNumberOfCharacters)
        || selector == sel!(accessibilitySelectedText)
        || selector == sel!(accessibilitySelectedTextRange)
        || selector == sel!(accessibilityInsertionPointLineNumber)
        || selector == sel!(accessibilityRangeForLine:)
        || selector == sel!(accessibilityRangeForPosition:)
        || selector == sel!(accessibilityStringForRange:)
        || selector == sel!(accessibilityAttributedStringForRange:)
        || selector == sel!(accessibilityFrameForRange:)
        || selector == sel!(accessibilityLineForIndex:)
        || selector == sel!(accessibilityRangeForIndex:)
        || selector == sel!(accessibilityStyleRangeForIndex:)
        || selector == sel!(setAccessibilitySelectedTextRange:)
    {
        return node.supports_text_ranges() || long_text(node).is_some();
    }
    if selector == sel!(setAccessibilityValue:) {
        return (node.supports_text_ranges() && !node.is_read_only())
            || node.supports_action(Action::SetValue, &filter);
    }
    if selector == sel!(isAccessibilitySelected) {
        return NodeWrapper(node).is_item_like();
    }
    if selector == sel!(accessibilityRows) {
        return supports_rows(node);
    }
    if selector == sel!(accessibilityVisibleRows) {
        return is_visible_rows_container(node);
    }
    if selector == sel!(accessibilitySelectedRows) {
        return NodeWrapper(node).is_container_with_selectable_children();
    }
    if selector == sel!(accessibilityIndex) {
        return row_index(node).is_some();
    }
    if selector == sel!(accessibilityDisclosureLevel) {
        return disclosure_level(node).is_some();
    }
    if selector == sel!(isAccessibilityDisclosed) {
        return is_disclosing_row(node);
    }
    if selector == sel!(setAccessibilityDisclosed:) {
        return supports_disclosing_action(node);
    }
    if selector == sel!(isAccessibilityExpanded) {
        return is_expandable_control(node);
    }
    if selector == sel!(setAccessibilitySelected:) || selector == sel!(accessibilityPerformPick) {
        return node.is_clickable(&filter)
            && NodeWrapper(node).is_item_like()
            && node.is_selectable();
    }
    if selector == sel!(accessibilityTabs) {
        return node.role() == Role::TabList;
    }
    if selector == sel!(isAccessibilityModal) {
        return node.is_dialog();
    }
    if selector == sel!(accessibilityAttributeValue:) {
        return node.has_braille_label()
            || node.has_braille_role_description()
            || node.has_html_id()
            || aria_current_str(node).is_some();
    }
    if selector == sel!(accessibilityURL) {
        return node.supports_url();
    }
    if selector == sel!(accessibilityCustomActions) {
        return node.supports_action(Action::CustomAction, &filter)
            && !node.data().custom_actions().is_empty();
    }
    if selector == sel!(accessibilityRowIndexRange) {
        return cell_range(node, true).is_some();
    }
    if selector == sel!(accessibilityColumnIndexRange) {
        return cell_range(node, false).is_some();
    }
    if selector == sel!(accessibilityColumnHeaderUIElements)
        || selector == sel!(accessibilityRowHeaderUIElements)
    {
        return supports_table_headers(node);
    }
    if selector == sel!(accessibilityHeader) {
        return table_header(node).is_some();
    }
    selector == sel!(accessibilityParent)
        || selector == sel!(accessibilityChildren)
        || selector == sel!(accessibilityChildrenInNavigationOrder)
        || selector == sel!(accessibilitySelectedChildren)
        || selector == sel!(accessibilityFrame)
        || selector == sel!(accessibilityRole)
        || selector == sel!(accessibilitySubrole)
        || selector == sel!(isAccessibilityEnabled)
        || selector == sel!(accessibilityWindow)
        || selector == sel!(accessibilityTopLevelUIElement)
        || selector == sel!(accessibilityLinkedUIElements)
        || selector == sel!(accessibilityRoleDescription)
        || selector == sel!(accessibilityIdentifier)
        || selector == sel!(accessibilityTitle)
        || selector == sel!(accessibilityHelp)
        || selector == sel!(accessibilityPlaceholderValue)
        || selector == sel!(accessibilityValue)
        || selector == sel!(accessibilityMinValue)
        || selector == sel!(accessibilityMaxValue)
        || selector == sel!(isAccessibilityRequired)
        || selector == sel!(accessibilityOrientation)
        || selector == sel!(isAccessibilityElement)
        || selector == sel!(isAccessibilityFocused)
        || selector == sel!(accessibilityNotifiesWhenDestroyed)
        || selector == sel!(isAccessibilitySelectorAllowed:)
        || selector == sel!(accessibilityActionNames)
        || selector == sel!(accessibilityPerformAction:)
}


impl super::PlatformNode {
    pub(super) fn actions_custom_actions(
        &self,
    ) -> Option<Retained<NSArray<NSAccessibilityCustomAction>>> {
        self.resolve(|node| {
            let custom_actions = node.data().custom_actions();
            if !node.supports_action(Action::CustomAction, &filter) || custom_actions.is_empty() {
                if let Ok(mut targets) = self.ivars().custom_action_targets.try_borrow_mut() {
                    targets.clear();
                }
                return None;
            }
            let mut actions = Vec::with_capacity(custom_actions.len());
            let Ok(mut stored) = self.ivars().custom_action_targets.try_borrow_mut() else {
                return None;
            };
            stored.retain(|id, _| custom_actions.iter().any(|ca| ca.id == *id));
            for ca in custom_actions {
                let target_obj = stored.entry(ca.id).or_insert_with(|| {
                    Retained::into_super(CustomActionTarget::new(
                        self.ivars().context.clone(),
                        self.ivars().node_id,
                        ca.id,
                    ))
                });
                let name = NSString::from_str(&ca.description);
                // SAFETY: `target_obj` is retained in `custom_action_targets` and implements
                // `performCustomAction`.
                let action = unsafe {
                    NSAccessibilityCustomAction::initWithName_target_selector(
                        NSAccessibilityCustomAction::alloc(),
                        &name,
                        ProtocolObject::from_ref(&**target_obj),
                        sel!(performCustomAction),
                    )
                };
                actions.push(action);
            }
            Some(NSArray::from_retained_slice(&actions))
        })
        .flatten()
    }

    pub(super) fn actions_names(&self) -> Retained<NSArray<NSString>> {
        let mut result = vec![];
        self.resolve(|node| {
            if node.supports_action(Action::ScrollIntoView, &filter) {
                result.push(ns_string!(SCROLL_TO_VISIBLE_ACTION).copy());
            }
            for (name, action) in scroll_page_actions() {
                if supports_scroll_page_action(node, action) {
                    result.push(name.copy());
                }
            }
        });
        NSArray::from_retained_slice(&result)
    }

    pub(super) fn actions_perform(&self, action: &NSString) {
        self.resolve_with_context(|node, tree, context| {
            if action == ns_string!(SCROLL_TO_VISIBLE_ACTION) {
                if let Some((target_node, target_tree)) = tree.locate_node(node.id()) {
                    context.do_action(ActionRequest {
                        action: Action::ScrollIntoView,
                        target_tree,
                        target_node,
                        data: None,
                    });
                }
            } else if let Some((_, ak_action)) = scroll_page_actions()
                .into_iter()
                .find(|(name, _)| action == *name)
                && supports_scroll_page_action(node, ak_action)
                && let Some((target_node, target_tree)) = tree.locate_node(node.id())
            {
                context.do_action(ActionRequest {
                    action: ak_action,
                    target_tree,
                    target_node,
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                });
            }
        });
    }
}
