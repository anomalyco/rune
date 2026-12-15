//! `PlatformNode` (`RuneA11yNode`) and `CustomActionTarget` (`RuneA11yCustomActionTarget`)
//! Objective-C classes implementing `NSAccessibilityElement` on macOS.

#![allow(non_upper_case_globals, unsafe_code)]

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_app_kit::*;
use objc2_foundation::{
    NSArray, NSAttributedString, NSCopying, NSInteger, NSNumber, NSObject, NSPoint, NSRange,
    NSRect, NSString, NSURL, ns_string,
};
use rune_core::fx::FxHashMap;

use crate::{
    A11yTree, Action, ActionData, ActionRequest, FilterResult, NodeId, NodeRef, Orientation, Role,
    common_filter as filter,
};

use super::context::Context;
mod actions;
mod text;

use actions::selector_allowed;
pub(crate) use text::view_point_from_ns_point;
use text::to_ns_rect;
use super::roles::{
    NodeWrapper, Value, aria_current_str, can_be_focused, default_role_description, ns_role,
    ns_sub_role,
};
use super::table::{
    cell_range, container_rows, disclosure_level, effective_clip_rect, is_disclosing_row,
    is_expandable_control, is_row_visible, is_visible_rows_container, row_index,
    supports_rows, table_header, table_headers_for_node,
};

#[derive(Debug)]
pub(crate) struct PlatformNodeIvars {
    pub(super) context: Weak<Context>,
    pub(super) node_id: NodeId,
    pub(super) custom_action_targets: RefCell<FxHashMap<i32, Retained<NSObject>>>,
    #[cfg(test)]
    owner_thread: std::thread::ThreadId,
}

define_class!(
    #[unsafe(super(NSAccessibilityElement, NSObject))]
    #[name = "RuneA11yNode"]
    #[ivars = PlatformNodeIvars]
    #[derive(Debug)]
    pub(crate) struct PlatformNode;

    impl PlatformNode {
        #[unsafe(method_id(accessibilityParent))]
        fn parent(&self) -> Option<Retained<AnyObject>> {
            enum Parent {
                Node(Retained<AnyObject>),
                FallbackView(Retained<NSView>),
            }
            let resolved = self
                .resolve_with_context(|node, _, context| {
                    if let Some(parent) = node.filtered_parent(&filter) {
                        Some(Parent::Node(Retained::into_super(Retained::into_super(
                            Retained::into_super(context.get_or_create_platform_node(parent.id())),
                        ))))
                    } else {
                        context.view.load().map(Parent::FallbackView)
                    }
                })
                .flatten();
            match resolved {
                Some(Parent::Node(obj)) => Some(obj),
                Some(Parent::FallbackView(view)) => NSAccessibility::accessibilityParent(&*view),
                None => None,
            }
        }

        #[unsafe(method_id(accessibilityWindow))]
        fn window(&self) -> Option<Retained<AnyObject>> {
            self.resolve_with_context(|_, _, context| context.view.load())
                .flatten()
                .and_then(|view| NSAccessibility::accessibilityParent(&*view))
        }

        #[unsafe(method_id(accessibilityTopLevelUIElement))]
        fn top_level(&self) -> Option<Retained<AnyObject>> {
            self.resolve_with_context(|_, _, context| context.view.load())
                .flatten()
                .and_then(|view| NSAccessibility::accessibilityParent(&*view))
        }

        #[unsafe(method_id(accessibilityChildren))]
        fn children(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.children_internal()
        }

        #[unsafe(method_id(accessibilityChildrenInNavigationOrder))]
        fn children_in_navigation_order(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.children_internal()
        }

        #[unsafe(method_id(accessibilitySelectedChildren))]
        fn selected_children(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let wrapper = NodeWrapper(node);
                if !wrapper.is_container_with_selectable_children() {
                    return None;
                }
                let platform_nodes = node
                    .items(filter)
                    .filter(|item| item.is_selected() == Some(true))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(accessibilityFrame))]
        fn frame(&self) -> NSRect {
            let Some((view, bounds, is_root)) = self
                .resolve_with_context(|node, _, context| {
                    let view = context.view.load()?;
                    Some((view, node.bounding_box(), node.is_root()))
                })
                .flatten()
            else {
                return NSRect::ZERO;
            };
            bounds.map_or_else(
                || {
                    if is_root {
                        NSAccessibility::accessibilityFrame(&*view)
                    } else {
                        NSRect::ZERO
                    }
                },
                |rect| to_ns_rect(&view, rect),
            )
        }

        #[unsafe(method_id(accessibilityRole))]
        fn role(&self) -> Retained<NSAccessibilityRole> {
            // SAFETY: `NSAccessibilityUnknownRole` is an immutable AppKit string static.
            self.resolve(ns_role)
                .unwrap_or(unsafe { NSAccessibilityUnknownRole })
                .copy()
        }

        #[unsafe(method_id(accessibilitySubrole))]
        fn sub_role(&self) -> Option<Retained<NSAccessibilitySubrole>> {
            self.resolve(|node| ns_sub_role(node).map(|sub_role| sub_role.copy()))
                .flatten()
        }

        #[unsafe(method_id(accessibilityRoleDescription))]
        fn role_description(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if let Some(role_description) = node
                    .role_description()
                    .or_else(|| default_role_description(node.role()))
                {
                    Some(NSString::from_str(role_description))
                } else {
                    // SAFETY: forwards to `NSAccessibilityElement`'s default role description.
                    unsafe { msg_send![super(self), accessibilityRoleDescription] }
                }
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityIdentifier))]
        fn identifier(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| node.author_id().map(NSString::from_str))
                .flatten()
        }

        #[unsafe(method_id(accessibilityTitle))]
        fn title(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| NodeWrapper(node).title().map(|t| NSString::from_str(&t)))
                .flatten()
        }

        #[unsafe(method_id(accessibilityHelp))]
        fn description(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| NodeWrapper(node).description().map(|d| NSString::from_str(&d)))
                .flatten()
        }

        #[unsafe(method_id(accessibilityPlaceholderValue))]
        fn placeholder(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| NodeWrapper(node).placeholder().map(NSString::from_str))
                .flatten()
        }

        #[unsafe(method_id(accessibilityValue))]
        fn value(&self) -> Option<Retained<NSObject>> {
            self.resolve(|node| {
                NodeWrapper(node).value().map(|value| match value {
                    Value::Bool(v) => {
                        Retained::into_super(Retained::into_super(NSNumber::new_bool(v)))
                    }
                    Value::Number(v) => {
                        Retained::into_super(Retained::into_super(NSNumber::new_f64(v)))
                    }
                    Value::String(v) => Retained::into_super(NSString::from_str(&v)),
                })
            })
            .flatten()
        }

        #[unsafe(method(setAccessibilityValue:))]
        fn set_value(&self, value: Option<&AnyObject>) {
            let Some(value) = value else { return; };
            if let Some(string) = value.downcast_ref::<NSString>() {
                let s = string.to_string();
                let _ = self.resolve_action(|node, tree| {
                    let (target_node, target_tree) = tree.locate_node(node.id())?;
                    Some(ActionRequest {
                        action: Action::SetValue,
                        target_tree,
                        target_node,
                        data: Some(ActionData::Value(s.into())),
                    })
                });
            } else if let Some(number) = value.downcast_ref::<NSNumber>() {
                let n = number.doubleValue();
                let _ = self.resolve_action(|node, tree| {
                    let (target_node, target_tree) = tree.locate_node(node.id())?;
                    Some(ActionRequest {
                        action: Action::SetValue,
                        target_tree,
                        target_node,
                        data: Some(ActionData::NumericValue(n)),
                    })
                });
            }
        }

        #[unsafe(method_id(accessibilityMinValue))]
        fn min_value(&self) -> Option<Retained<NSNumber>> {
            self.resolve(|node| node.min_numeric_value().map(NSNumber::new_f64))
                .flatten()
        }

        #[unsafe(method_id(accessibilityMaxValue))]
        fn max_value(&self) -> Option<Retained<NSNumber>> {
            self.resolve(|node| node.max_numeric_value().map(NSNumber::new_f64))
                .flatten()
        }

        #[unsafe(method_id(accessibilityURL))]
        fn url(&self) -> Option<Retained<NSURL>> {
            self.resolve(|node| {
                node.supports_url().then(|| node.url()).flatten().and_then(|url| {
                    let ns_string = NSString::from_str(url);
                    NSURL::URLWithString(&ns_string)
                })
            })
            .flatten()
        }

        #[unsafe(method(accessibilityOrientation))]
        fn orientation(&self) -> NSAccessibilityOrientation {
            self.resolve(|node| match node.orientation() {
                Some(Orientation::Horizontal) => NSAccessibilityOrientation::Horizontal,
                Some(Orientation::Vertical) => NSAccessibilityOrientation::Vertical,
                None => NSAccessibilityOrientation::Unknown,
            })
            .unwrap_or(NSAccessibilityOrientation::Unknown)
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            self.resolve(|node| filter(node) == FilterResult::Include)
                .unwrap_or(false)
        }

        #[unsafe(method(isAccessibilityFocused))]
        fn is_focused(&self) -> bool {
            self.resolve(|node| node.is_focused() && can_be_focused(node))
                .unwrap_or(false)
        }

        #[unsafe(method(isAccessibilityEnabled))]
        fn is_enabled(&self) -> bool {
            self.resolve(|node| !node.is_disabled()).unwrap_or(false)
        }

        #[unsafe(method(setAccessibilityFocused:))]
        fn set_focused(&self, focused: bool) {
            let _ = self.resolve_action(|node, tree| {
                let target = if focused { *node } else { tree.root() };
                if !target.is_focusable(&filter) {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(target.id())?;
                Some(ActionRequest {
                    action: Action::Focus,
                    target_tree,
                    target_node,
                    data: None,
                })
            });
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn press(&self) -> bool {
            self.resolve_action(|node, tree| {
                if !node.is_clickable(&filter) {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::Click,
                    target_tree,
                    target_node,
                    data: None,
                })
            })
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn increment(&self) -> bool {
            self.resolve_action(|node, tree| {
                if !node.supports_increment(&filter) {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::Increment,
                    target_tree,
                    target_node,
                    data: None,
                })
            })
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn decrement(&self) -> bool {
            self.resolve_action(|node, tree| {
                if !node.supports_decrement(&filter) {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::Decrement,
                    target_tree,
                    target_node,
                    data: None,
                })
            })
        }

        #[unsafe(method(accessibilityNotifiesWhenDestroyed))]
        fn notifies_when_destroyed(&self) -> bool {
            true
        }

        // Text and attributed-string selectors (implemented in `node_text.rs`).
        #[unsafe(method(accessibilityNumberOfCharacters))]
        fn number_of_characters(&self) -> NSInteger {
            self.text_number_of_characters()
        }

        #[unsafe(method_id(accessibilitySelectedText))]
        fn selected_text(&self) -> Option<Retained<NSString>> {
            self.text_selected_text()
        }

        #[unsafe(method(accessibilitySelectedTextRange))]
        fn selected_text_range(&self) -> NSRange {
            self.text_selected_text_range()
        }

        #[unsafe(method(accessibilityInsertionPointLineNumber))]
        fn insertion_point_line_number(&self) -> NSInteger {
            self.text_insertion_point_line_number()
        }

        #[unsafe(method(accessibilityRangeForLine:))]
        fn range_for_line(&self, line_index: NSInteger) -> NSRange {
            self.text_range_for_line(line_index)
        }

        #[unsafe(method(accessibilityRangeForPosition:))]
        fn range_for_position(&self, point: NSPoint) -> NSRange {
            self.text_range_for_position(point)
        }

        #[unsafe(method_id(accessibilityStringForRange:))]
        fn string_for_range(&self, range: NSRange) -> Option<Retained<NSString>> {
            self.text_string_for_range(range)
        }

        #[unsafe(method_id(accessibilityAttributedStringForRange:))]
        fn attributed_string_for_range(&self, range: NSRange) -> Option<Retained<NSAttributedString>> {
            self.text_attributed_string_for_range(range)
        }

        #[unsafe(method(accessibilityFrameForRange:))]
        fn frame_for_range(&self, range: NSRange) -> NSRect {
            self.text_frame_for_range(range)
        }

        #[unsafe(method(accessibilityLineForIndex:))]
        fn line_for_index(&self, index: NSInteger) -> NSInteger {
            self.text_line_for_index(index)
        }

        #[unsafe(method(accessibilityRangeForIndex:))]
        fn range_for_index(&self, index: NSInteger) -> NSRange {
            self.text_range_for_index(index)
        }

        #[unsafe(method(accessibilityStyleRangeForIndex:))]
        fn style_range_for_index(&self, index: NSInteger) -> NSRange {
            self.text_style_range_for_index(index)
        }

        #[unsafe(method(setAccessibilitySelectedTextRange:))]
        fn set_selected_text_range(&self, range: NSRange) {
            self.text_set_selected_text_range(range);
        }

        #[unsafe(method(isAccessibilityRequired))]
        fn is_required(&self) -> bool {
            self.resolve(|node| node.is_required()).unwrap_or(false)
        }

        #[unsafe(method(isAccessibilitySelected))]
        fn is_selected(&self) -> bool {
            self.resolve(|node| {
                NodeWrapper(node).is_item_like()
                    && node.is_selectable()
                    && node.is_selected().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method(setAccessibilitySelected:))]
        fn set_selected(&self, selected: bool) {
            let _ = self.resolve_action(|node, tree| {
                if !node.is_clickable(&filter)
                    || !NodeWrapper(node).is_item_like()
                    || !node.is_selectable()
                    || node.is_selected() == Some(selected)
                {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::Click,
                    target_tree,
                    target_node,
                    data: None,
                })
            });
        }

        #[unsafe(method_id(accessibilityAttributeValue:))]
        fn accessibility_attribute_value(&self, attr: &NSString) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if attr == ns_string!("AXBrailleLabel") && node.has_braille_label() {
                    return node.braille_label().map(NSString::from_str);
                } else if attr == ns_string!("AXBrailleRoleDescription")
                    && node.has_braille_role_description()
                {
                    return node.braille_role_description().map(NSString::from_str);
                } else if attr == ns_string!("AXDOMIdentifier") && node.has_html_id() {
                    return node.html_id().map(NSString::from_str);
                } else if attr == ns_string!("AXARIACurrent") {
                    return aria_current_str(node).map(NSString::from_str);
                }
                None
            })
            .flatten()
        }

        #[unsafe(method(accessibilityRowIndexRange))]
        fn row_index_range(&self) -> NSRange {
            self.resolve(|node| cell_range(node, true))
                .flatten()
                .unwrap_or(NSRange::new(0, 0))
        }

        #[unsafe(method(accessibilityColumnIndexRange))]
        fn column_index_range(&self) -> NSRange {
            self.resolve(|node| cell_range(node, false))
                .flatten()
                .unwrap_or(NSRange::new(0, 0))
        }

        #[unsafe(method_id(accessibilityColumnHeaderUIElements))]
        fn column_header_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let headers = table_headers_for_node(node, Role::ColumnHeader)?;
                let platform_nodes = headers
                    .into_iter()
                    .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityRowHeaderUIElements))]
        fn row_header_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let headers = table_headers_for_node(node, Role::RowHeader)?;
                let platform_nodes = headers
                    .into_iter()
                    .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityHeader))]
        fn header(&self) -> Option<Retained<PlatformNode>> {
            self.resolve_with_context(|node, _, context| {
                table_header(node).map(|hdr| context.get_or_create_platform_node(hdr.id()))
            })
            .flatten()
        }

        #[unsafe(method(accessibilityIndex))]
        fn row_index(&self) -> NSInteger {
            self.resolve(row_index).flatten().unwrap_or(0)
        }

        #[unsafe(method(accessibilityDisclosureLevel))]
        fn disclosure_level(&self) -> NSInteger {
            self.resolve(disclosure_level).flatten().unwrap_or(0)
        }

        #[unsafe(method(isAccessibilityDisclosed))]
        fn is_disclosed(&self) -> bool {
            self.resolve(|node| {
                is_disclosing_row(node) && node.data().is_expanded().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method(setAccessibilityDisclosed:))]
        fn set_disclosed(&self, disclosed: bool) {
            let _ = self.resolve_action(|node, tree| {
                if !is_disclosing_row(node) || node.data().is_expanded() == Some(disclosed) {
                    return None;
                }
                let action = if disclosed { Action::Expand } else { Action::Collapse };
                if !node.supports_action(action, &filter) {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action,
                    target_tree,
                    target_node,
                    data: None,
                })
            });
        }

        #[unsafe(method(isAccessibilityExpanded))]
        fn is_expanded(&self) -> bool {
            self.resolve(|node| {
                is_expandable_control(node) && node.data().is_expanded().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method_id(accessibilityRows))]
        fn rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if !supports_rows(node) {
                    return None;
                }
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityVisibleRows))]
        fn visible_rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if !is_visible_rows_container(node) {
                    return None;
                }
                let clip = effective_clip_rect(node);
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .filter(|row| is_row_visible(row, clip))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilitySelectedRows))]
        fn selected_rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if !NodeWrapper(node).is_container_with_selectable_children() {
                    return None;
                }
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .filter(|item| item.is_selected() == Some(true))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(accessibilityPerformPick))]
        fn pick(&self) -> bool {
            self.resolve_action(|node, tree| {
                let selectable = node.is_clickable(&filter)
                    && NodeWrapper(node).is_item_like()
                    && node.is_selectable();
                if !selectable {
                    return None;
                }
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::Click,
                    target_tree,
                    target_node,
                    data: None,
                })
            })
        }

        #[unsafe(method_id(accessibilityLinkedUIElements))]
        fn linked_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let platform_nodes: Vec<Retained<PlatformNode>> = node
                    .controls()
                    .filter(|controlled| filter(controlled) == FilterResult::Include)
                    .map(|controlled| context.get_or_create_platform_node(controlled.id()))
                    .collect();
                (!platform_nodes.is_empty()).then(|| NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityTabs))]
        fn tabs(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if node.role() != Role::TabList {
                    return None;
                }
                let platform_nodes = node
                    .filtered_children(filter)
                    .filter(|child| child.role() == Role::Tab)
                    .map(|tab| context.get_or_create_platform_node(tab.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(isAccessibilityModal))]
        fn is_modal(&self) -> bool {
            self.resolve(|node| node.is_modal()).unwrap_or(false)
        }

        #[unsafe(method_id(accessibilityCustomActions))]
        fn custom_actions(&self) -> Option<Retained<NSArray<NSAccessibilityCustomAction>>> {
            self.actions_custom_actions()
        }

        #[unsafe(method_id(accessibilityActionNames))]
        fn action_names(&self) -> Retained<NSArray<NSString>> {
            self.actions_names()
        }

        #[unsafe(method(accessibilityPerformAction:))]
        fn perform_action(&self, action: &NSString) {
            self.actions_perform(action);
        }

        #[unsafe(method(isAccessibilitySelectorAllowed:))]
        fn is_selector_allowed(&self, selector: Sel) -> bool {
            self.resolve(|node| selector_allowed(node, selector))
                .unwrap_or(false)
        }
    }
);

impl PlatformNode {
    pub(crate) fn new(context: Weak<Context>, node_id: NodeId) -> Retained<Self> {
        let this = Self::alloc().set_ivars(PlatformNodeIvars {
            context,
            node_id,
            custom_action_targets: RefCell::new(FxHashMap::default()),
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        });
        // SAFETY: `this` is a freshly allocated `NSAccessibilityElement` subclass initialized with `init`.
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

    pub(super) fn resolve_with_context<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef<'_>, &A11yTree, &Rc<Context>) -> T,
    {
        if !self.on_main_thread() {
            return None;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.ivars().context.upgrade()?;
            super::adapter::note_ax_query(&context.last_ax_query_ms);
            let tree = context.read_tree();
            let node = tree.node_by_id(self.ivars().node_id)?;
            Some(f(&node, &tree, &context))
        }))
        .ok()
        .flatten()
    }

    pub(super) fn resolve<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef<'_>) -> T,
    {
        self.resolve_with_context(|node, _, _| f(node))
    }

    /// Resolves an [`ActionRequest`] under the tree read lock, drops the guard, and dispatches
    /// the action callback lock-free so re-entrant handlers reading [`crate::SharedA11yTree`]
    /// cannot deadlock.
    pub(super) fn resolve_action<F>(&self, f: F) -> bool
    where
        F: FnOnce(&NodeRef<'_>, &A11yTree) -> Option<ActionRequest>,
    {
        let Some((context, request)) = self
            .resolve_with_context(|node, tree, context| {
                f(node, tree).map(|req| (Rc::clone(context), req))
            })
            .flatten()
        else {
            return false;
        };
        context.do_action(request);
        true
    }

    fn children_internal(&self) -> Option<Retained<NSArray<PlatformNode>>> {
        self.resolve_with_context(|node, _, context| {
            let platform_nodes = node
                .filtered_children(filter)
                .map(|child| context.get_or_create_platform_node(child.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            NSArray::from_retained_slice(&platform_nodes)
        })
    }
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;