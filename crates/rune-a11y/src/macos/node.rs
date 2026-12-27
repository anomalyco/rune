//! `PlatformNode` (`RuneA11yNode`) and `CustomActionTarget` (`RuneA11yCustomActionTarget`)
//! Objective-C classes implementing `NSAccessibilityElement` on macOS.

#![allow(non_upper_case_globals, unsafe_code)]

use std::cell::{RefCell, UnsafeCell};
use std::marker::{PhantomData, PhantomPinned};
use std::ptr;
use std::rc::{Rc, Weak};

use rune_core::fx::FxHashMap;
use rune_objc::app_kit::{NSAccessibilityOrientation, NSAccessibilityUnknownRole, NSView};
use rune_objc::foundation::{
    NSArray, NSInteger, NSNumber, NSObject, NSRange, NSRect, NSThread, NSURL,
};
use rune_objc::{
    AnyObject, NSString, ObjcObject, RefType, Retained, Sel, msg_send, msg_send_super,
};

use crate::{
    A11yTree, Action, ActionData, ActionRequest, FilterResult, NodeId, NodeRef, Orientation, Role,
    common_filter as filter,
};

use super::context::Context;
use super::roles::{
    AX_KEY_SHORTCUTS_VALUE, AX_MENU_ITEM_CMD_CHAR, AX_MENU_ITEM_CMD_GLYPH,
    AX_MENU_ITEM_CMD_MODIFIERS, NodeWrapper, ShortcutAttr, Value, aria_current_str,
    can_be_focused, can_be_selected_via_click, default_role_description, ns_role, ns_sub_role,
    shortcut_attr,
};
use super::table::{
    cell_range, container_rows, disclosed_by_row, disclosed_rows, disclosure_level,
    effective_clip_rect, is_disclosing_row, is_expandable_control, is_row_visible,
    is_visible_rows_container, row_index, supports_rows, table_header, table_headers_for_node,
};
use super::{is_kind_of, ns_str_eq, ns_string, retained_array};

mod actions;
mod class;
mod text;

use actions::selector_allowed;
use text::to_ns_rect;
pub(crate) use text::view_point_from_ns_point;

struct Once<F, T>(Option<F>, Option<T>);
trait ResolveCb { fn call(&mut self, node: &NodeRef<'_>, tree: &A11yTree, context: &Rc<Context>); }
impl<F: FnOnce(&NodeRef<'_>, &A11yTree, &Rc<Context>) -> T, T> ResolveCb for Once<F, T> {
    fn call(&mut self, node: &NodeRef<'_>, tree: &A11yTree, context: &Rc<Context>) {
        self.1 = Some(self.0.take().unwrap()(node, tree, context));
    }
}
trait ActionCb { fn call(&mut self, node: &NodeRef<'_>, tree: &A11yTree) -> Option<ActionRequest>; }
impl<F: FnOnce(&NodeRef<'_>, &A11yTree) -> Option<ActionRequest>> ActionCb for Option<F> {
    fn call(&mut self, node: &NodeRef<'_>, tree: &A11yTree) -> Option<ActionRequest> {
        self.take().unwrap()(node, tree)
    }
}

#[derive(Debug)]
pub(crate) struct PlatformNodeIvars {
    pub(super) context: Weak<Context>,
    pub(super) node_id: NodeId,
    pub(super) custom_action_targets: RefCell<FxHashMap<i32, Retained<NSObject>>>,
    #[cfg(test)]
    pub(super) owner_thread: std::thread::ThreadId,
}

/// Opaque Objective-C wrapper for the runtime-registered `RuneA11yNode`
/// (`NSAccessibilityElement` subclass).
#[repr(C)]
pub(crate) struct PlatformNode {
    _priv: [u8; 0],
    _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `PlatformNode` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for PlatformNode {}
// SAFETY: `PlatformNode` represents a live `RuneA11yNode` (`NSAccessibilityElement` subclass)
// instance whose pointer is ABI-compatible with `*mut AnyObject`.
unsafe impl ObjcObject for PlatformNode {}

#[inline]
fn view_accessibility_parent(view: &NSView) -> Option<Retained<AnyObject>> {
    // SAFETY: `view` is a live `NSView`; `accessibilityParent` returns a `+0` `id` or nil.
    let raw: *mut AnyObject = unsafe { msg_send![view, accessibilityParent] };
    // SAFETY: `raw` is null or a valid `+0` Objective-C object.
    unsafe { Retained::retain_raw(raw) }
}

#[inline]
fn view_accessibility_frame(view: &NSView) -> NSRect {
    // SAFETY: `view` is a live `NSView`; `accessibilityFrame` returns an `NSRect`
    // (dispatched via `objc_msgSend_stret` on `x86_64`).
    unsafe { msg_send![view, accessibilityFrame] }
}

impl PlatformNode {
    #[inline]
    pub(crate) const fn as_objc_ptr(&self) -> *mut AnyObject {
        ptr::from_ref(self).cast_mut().cast::<AnyObject>()
    }

    #[inline]
    pub(crate) fn as_any_object(&self) -> &AnyObject {
        // SAFETY: `PlatformNode` and `AnyObject` are both align-1 zero-sized opaque Objective-C
        // wrappers; `self` is a valid instance.
        unsafe { &*ptr::from_ref(self).cast::<AnyObject>() }
    }

    #[inline]
    pub(super) fn try_ivars(&self) -> Option<&PlatformNodeIvars> {
        let (_, offset) = class::class_and_offset();
        // SAFETY: `self` is a live `RuneA11yNode`; `_rune_ivars` holds either null or a valid
        // `Box<PlatformNodeIvars>` allocation alive until `-dealloc`.
        unsafe {
            let slot = ptr::from_ref(self)
                .cast::<u8>()
                .offset(offset)
                .cast::<*mut PlatformNodeIvars>();
            (*slot).as_ref()
        }
    }

    #[inline]
    pub(crate) fn ivars(&self) -> &PlatformNodeIvars {
        self.try_ivars().expect("uninitialized PlatformNode ivars")
    }

    pub(crate) fn new(context: Weak<Context>, node_id: NodeId) -> Retained<Self> {
        let (cls, offset) = class::class_and_offset();
        // SAFETY: `cls` is `RuneA11yNode`, a registered `NSAccessibilityElement` subclass.
        let raw: *mut AnyObject = unsafe {
            let allocated: *mut AnyObject = msg_send![cls, alloc];
            msg_send![allocated, init]
        };
        assert!(!raw.is_null(), "RuneA11yNode alloc/init returned nil");
        let ivars = Box::into_raw(Box::new(PlatformNodeIvars {
            context,
            node_id,
            custom_action_targets: RefCell::new(FxHashMap::default()),
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        }));
        // SAFETY: `raw` is a newly allocated, uniquely owned `RuneA11yNode` whose `_rune_ivars`
        // slot was zero-initialized by `alloc` and is freed once in `-dealloc`.
        unsafe {
            let slot = raw
                .cast::<u8>()
                .offset(offset)
                .cast::<*mut PlatformNodeIvars>();
            ptr::write(slot, ivars);
            Retained::from_retained(raw.cast::<Self>()).expect("non-null RuneA11yNode")
        }
    }

    pub(super) fn parent(&self) -> Option<Retained<AnyObject>> {
        enum Parent {
            Node(Retained<AnyObject>),
            FallbackView(Retained<NSView>),
        }
        let resolved = self
            .resolve_with_context(|node, _, context| {
                if let Some(parent) = node.filtered_parent(&filter) {
                    let parent_node = context.get_or_create_platform_node(parent.id());
                    // SAFETY: `PlatformNode` is an Objective-C `NSObject` subclass.
                    Some(Parent::Node(unsafe { parent_node.cast::<AnyObject>() }))
                } else {
                    context.view.load().map(Parent::FallbackView)
                }
            })
            .flatten();
        match resolved {
            Some(Parent::Node(obj)) => Some(obj),
            Some(Parent::FallbackView(view)) => view_accessibility_parent(&view),
            None => None,
        }
    }

    pub(super) fn window(&self) -> Option<Retained<AnyObject>> {
        self.resolve_with_context(|_, _, context| context.view.load())
            .flatten()
            .and_then(|view| view_accessibility_parent(&view))
    }

    pub(super) fn top_level(&self) -> Option<Retained<AnyObject>> {
        self.resolve_with_context(|_, _, context| context.view.load())
            .flatten()
            .and_then(|view| view_accessibility_parent(&view))
    }

    pub(super) fn children(&self) -> Option<Retained<NSArray>> {
        self.children_internal()
    }

    pub(super) fn children_in_navigation_order(&self) -> Option<Retained<NSArray>> {
        self.children_internal()
    }

    pub(super) fn selected_children(&self) -> Option<Retained<NSArray>> {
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
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn frame(&self) -> NSRect {
        let Some((view, bounds, is_root)) = self
            .resolve_with_context(|node, _, context| {
                let view = context.view.load()?;
                Some((view, node.bounding_box(), node.is_root()))
            })
            .flatten()
        else {
            return NSRect::default();
        };
        bounds.map_or_else(
            || {
                if is_root {
                    view_accessibility_frame(&view)
                } else {
                    NSRect::default()
                }
            },
            |rect| to_ns_rect(&view, rect),
        )
    }

    pub(super) fn role(&self) -> *const AnyObject {
        self.resolve(ns_role).unwrap_or_else(|| {
            // SAFETY: `NSAccessibilityUnknownRole` is an immutable AppKit string static.
            unsafe { NSAccessibilityUnknownRole }
        })
    }

    pub(super) fn sub_role(&self) -> Option<*const AnyObject> {
        self.resolve(ns_sub_role).flatten()
    }

    pub(super) fn role_description(&self) -> Option<NSString> {
        self.resolve_role_description(|| {
            // SAFETY: Forwards to `NSAccessibilityElement`'s default role description (`+0`)
            // outside `self.resolve` so re-entrant role lookups cannot block behind a tree writer.
            let raw: *const AnyObject = unsafe {
                msg_send_super![
                    self.as_objc_ptr(),
                    rune_objc::class!(NSAccessibilityElement),
                    accessibilityRoleDescription
                ]
            };
            // SAFETY: `raw` is null or a valid `+0` `NSString *`.
            unsafe { NSString::retain_ptr(raw) }
        })
    }

    fn resolve_role_description(
        &self,
        fallback: impl FnOnce() -> Option<NSString>,
    ) -> Option<NSString> {
        let description = self.resolve(|node| {
            node.role_description()
                .or_else(|| default_role_description(node.role()))
                .map(NSString::from_str)
        })?;
        description.or_else(fallback)
    }

    pub(super) fn identifier(&self) -> Option<NSString> {
        self.resolve(|node| node.author_id().map(NSString::from_str))
            .flatten()
    }

    pub(super) fn title(&self) -> Option<NSString> {
        self.resolve(|node| NodeWrapper(node).title().map(|t| NSString::from_str(&t)))
            .flatten()
    }

    pub(super) fn description(&self) -> Option<NSString> {
        self.resolve(|node| {
            NodeWrapper(node)
                .description()
                .map(|d| NSString::from_str(&d))
        })
        .flatten()
    }

    pub(super) fn placeholder(&self) -> Option<NSString> {
        self.resolve(|node| NodeWrapper(node).placeholder().map(NSString::from_str))
            .flatten()
    }

    pub(super) fn value(&self) -> Option<Retained<NSObject>> {
        self.resolve(|node| {
            NodeWrapper(node).value().map(|value| match value {
                Value::Bool(v) => {
                    // SAFETY: `NSNumber` subclasses `NSObject`.
                    unsafe { NSNumber::new_bool(v).cast::<NSObject>() }
                }
                Value::Number(v) => {
                    // SAFETY: `NSNumber` subclasses `NSObject`.
                    unsafe { NSNumber::new_f64(v).cast::<NSObject>() }
                }
                Value::String(v) => {
                    // SAFETY: `NSString` subclasses `NSObject` via CoreFoundation toll-free bridging.
                    unsafe { NSString::from_str(&v).into_retained().cast::<NSObject>() }
                }
            })
        })
        .flatten()
    }

    pub(super) fn set_value(&self, value: Option<&AnyObject>) {
        let Some(value) = value else {
            return;
        };
        let _ = self.resolve_action(|node, tree| {
            let data = if is_kind_of(value, rune_objc::class!(NSString)) {
                // SAFETY: Verified above via `isKindOfClass:` that `value` is an `NSString`.
                let s = unsafe { NSString::read_ptr(ptr::from_ref(value)) };
                ActionData::Value(s.into())
            } else if is_kind_of(value, rune_objc::class!(NSNumber)) {
                // SAFETY: Verified above via `isKindOfClass:` that `value` is an `NSNumber`.
                let number = unsafe { &*ptr::from_ref(value).cast::<NSNumber>() };
                ActionData::NumericValue(number.double_value())
            } else {
                return None;
            };
            let (target_node, target_tree) = tree.locate_node(node.id())?;
            Some(ActionRequest {
                action: Action::SetValue,
                target_tree,
                target_node,
                data: Some(data),
            })
        });
    }

    pub(super) fn min_value(&self) -> Option<Retained<NSNumber>> {
        self.resolve(|node| node.min_numeric_value().map(NSNumber::new_f64))
            .flatten()
    }

    pub(super) fn max_value(&self) -> Option<Retained<NSNumber>> {
        self.resolve(|node| node.max_numeric_value().map(NSNumber::new_f64))
            .flatten()
    }

    pub(super) fn url(&self) -> Option<Retained<NSURL>> {
        self.resolve(|node| {
            node.supports_url()
                .then(|| node.url())
                .flatten()
                .and_then(|url| {
                    let ns_string = NSString::from_str(url);
                    NSURL::with_string(&ns_string)
                })
        })
        .flatten()
    }

    pub(super) fn orientation(&self) -> NSAccessibilityOrientation {
        self.resolve(|node| match node.orientation() {
            Some(Orientation::Horizontal) => NSAccessibilityOrientation::Horizontal,
            Some(Orientation::Vertical) => NSAccessibilityOrientation::Vertical,
            None => NSAccessibilityOrientation::Unknown,
        })
        .unwrap_or(NSAccessibilityOrientation::Unknown)
    }

    pub(super) fn is_accessibility_element(&self) -> bool {
        self.resolve(|node| filter(node) == FilterResult::Include)
            .unwrap_or(false)
    }

    pub(super) fn is_focused(&self) -> bool {
        self.resolve(|node| node.is_focused() && can_be_focused(node))
            .unwrap_or(false)
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.resolve(|node| !node.is_disabled()).unwrap_or(false)
    }

    pub(super) fn set_focused(&self, focused: bool) {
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

    pub(super) fn press(&self) -> bool {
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

    pub(super) fn increment(&self) -> bool {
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

    pub(super) fn decrement(&self) -> bool {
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

    pub(super) fn notifies_when_destroyed(&self) -> bool {
        true
    }

    pub(super) fn is_required(&self) -> bool {
        self.resolve(|node| node.is_required()).unwrap_or(false)
    }

    pub(super) fn is_selected(&self) -> bool {
        self.resolve(|node| {
            NodeWrapper(node).is_item_like()
                && node.is_selectable()
                && node.is_selected().unwrap_or(false)
        })
        .unwrap_or(false)
    }

    pub(super) fn set_selected(&self, selected: bool) {
        let _ = self.resolve_action(|node, tree| {
            if !can_be_selected_via_click(node) || node.is_selected() == Some(selected) {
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

    pub(super) fn accessibility_attribute_value(
        &self,
        attr: *const AnyObject,
    ) -> Option<Retained<NSObject>> {
        let str_obj = |s: NSString| {
            // SAFETY: `NSString` subclasses `NSObject` via CoreFoundation toll-free bridging.
            unsafe { s.into_retained().cast::<NSObject>() }
        };
        let is_attr = |name| {
            // SAFETY: `attr` is null or a valid Objective-C object from `accessibilityAttributeValue:`;
            // `name` is a process-lifetime cached `NSString *`.
            unsafe { ns_str_eq(attr, name) }
        };
        self.resolve(|node| {
            if is_attr(ns_string!("AXARIACurrent")) {
                return aria_current_str(node).map(NSString::from_str).map(str_obj);
            }
            if is_attr(ns_string!("AXLanguage")) {
                return node.language().map(NSString::from_str).map(str_obj);
            }
            match shortcut_attr(node)? {
                ShortcutAttr::MenuCmd(cmd) => {
                    if is_attr(ns_string!(AX_MENU_ITEM_CMD_CHAR)) {
                        Some(str_obj(NSString::from_str(&cmd.cmd_char)))
                    } else if is_attr(ns_string!(AX_MENU_ITEM_CMD_MODIFIERS)) {
                        // SAFETY: `NSNumber` subclasses `NSObject`.
                        Some(unsafe { NSNumber::new_u32(cmd.modifiers).cast::<NSObject>() })
                    } else if is_attr(ns_string!(AX_MENU_ITEM_CMD_GLYPH)) {
                        // SAFETY: `NSNumber` subclasses `NSObject`.
                        cmd.glyph.map(|g| unsafe { NSNumber::new_i32(g).cast::<NSObject>() })
                    } else {
                        None
                    }
                }
                ShortcutAttr::KeyShortcuts(s) => {
                    is_attr(ns_string!(AX_KEY_SHORTCUTS_VALUE))
                        .then(|| str_obj(NSString::from_str(&s)))
                }
            }
        })
        .flatten()
    }

    pub(super) fn row_index_range(&self) -> NSRange {
        self.resolve(|node| cell_range(node, true))
            .flatten()
            .unwrap_or(NSRange::new(0, 0))
    }

    pub(super) fn column_index_range(&self) -> NSRange {
        self.resolve(|node| cell_range(node, false))
            .flatten()
            .unwrap_or(NSRange::new(0, 0))
    }

    pub(super) fn column_header_ui_elements(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let headers = table_headers_for_node(node, Role::ColumnHeader)?;
            let platform_nodes = headers
                .into_iter()
                .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn row_header_ui_elements(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let headers = table_headers_for_node(node, Role::RowHeader)?;
            let platform_nodes = headers
                .into_iter()
                .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn header(&self) -> Option<Retained<PlatformNode>> {
        self.resolve_with_context(|node, _, context| {
            table_header(node).map(|hdr| context.get_or_create_platform_node(hdr.id()))
        })
        .flatten()
    }

    pub(super) fn row_index(&self) -> NSInteger {
        self.resolve(row_index).flatten().unwrap_or(0)
    }

    pub(super) fn disclosure_level(&self) -> NSInteger {
        self.resolve(disclosure_level).flatten().unwrap_or(0)
    }

    pub(super) fn is_disclosed(&self) -> bool {
        self.resolve(|node| is_disclosing_row(node) && node.data().is_expanded().unwrap_or(false))
            .unwrap_or(false)
    }

    pub(super) fn set_disclosed(&self, disclosed: bool) {
        let _ = self.resolve_action(|node, tree| {
            if !is_disclosing_row(node) || node.data().is_expanded() == Some(disclosed) {
                return None;
            }
            let action = if disclosed {
                Action::Expand
            } else {
                Action::Collapse
            };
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

    pub(super) fn disclosed_rows(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let platform_nodes = disclosed_rows(node)?
                .into_iter()
                .map(|row| context.get_or_create_platform_node(row.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn disclosed_by_row(&self) -> Option<Retained<PlatformNode>> {
        self.resolve_with_context(|node, _, context| {
            disclosed_by_row(node).map(|row| context.get_or_create_platform_node(row.id()))
        })
        .flatten()
    }

    pub(super) fn is_expanded(&self) -> bool {
        self.resolve(|node| {
            is_expandable_control(node) && node.data().is_expanded().unwrap_or(false)
        })
        .unwrap_or(false)
    }

    pub(super) fn rows(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            if !supports_rows(node) {
                return None;
            }
            let platform_nodes = container_rows(node)
                .into_iter()
                .map(|child| context.get_or_create_platform_node(child.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn visible_rows(&self) -> Option<Retained<NSArray>> {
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
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn selected_rows(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            if !NodeWrapper(node).is_container_with_selectable_children() {
                return None;
            }
            let platform_nodes = container_rows(node)
                .into_iter()
                .filter(|item| item.is_selected() == Some(true))
                .map(|child| context.get_or_create_platform_node(child.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn pick(&self) -> bool {
        self.resolve_action(|node, tree| {
            if !can_be_selected_via_click(node) {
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

    pub(super) fn linked_ui_elements(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let platform_nodes: Vec<Retained<PlatformNode>> = node
                .controls()
                .filter(|controlled| filter(controlled) == FilterResult::Include)
                .map(|controlled| context.get_or_create_platform_node(controlled.id()))
                .collect();
            (!platform_nodes.is_empty()).then(|| retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn tabs(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            if node.role() != Role::TabList {
                return None;
            }
            let platform_nodes = node
                .filtered_children(filter)
                .filter(|child| child.role() == Role::Tab)
                .map(|tab| context.get_or_create_platform_node(tab.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }

    pub(super) fn is_modal(&self) -> bool {
        self.resolve(|node| node.is_modal()).unwrap_or(false)
    }

    pub(super) fn is_selector_allowed(&self, selector: Sel) -> bool {
        self.resolve(|node| selector_allowed(node, selector))
            .unwrap_or(false)
    }

    #[inline]
    pub(super) fn on_main_thread(&self) -> bool {
        #[cfg(not(test))]
        {
            NSThread::is_main_thread()
        }
        #[cfg(test)]
        {
            NSThread::is_main_thread()
                || self
                    .try_ivars()
                    .is_some_and(|ivars| std::thread::current().id() == ivars.owner_thread)
        }
    }

    #[inline]
    pub(super) fn resolve_with_context<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef<'_>, &A11yTree, &Rc<Context>) -> T,
    {
        let mut state = Once(Some(f), None);
        if self.resolve_with_context_dyn(&mut state) { state.1 } else { None }
    }

    #[inline(never)]
    fn resolve_with_context_dyn(&self, cb: &mut dyn ResolveCb) -> bool {
        if !self.on_main_thread() {
            return false;
        }
        matches!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let ivars = self.try_ivars()?;
                let context = ivars.context.upgrade()?;
                super::adapter::note_ax_query(&context.last_ax_query_ms);
                let tree = context.read_tree();
                let node = tree.node_by_id(ivars.node_id)?;
                cb.call(&node, &tree, &context);
                Some(())
            })),
            Ok(Some(()))
        )
    }

    #[inline]
    pub(super) fn resolve<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef<'_>) -> T,
    { self.resolve_with_context(|node, _, _| f(node)) }

    /// Resolves an [`ActionRequest`] under the tree read lock, drops the guard, and dispatches
    /// the action callback lock-free inside `catch_unwind` so re-entrant handlers mutating
    /// [`crate::SharedA11yTree`] cannot deadlock and panics cannot unwind across Objective-C FFI.
    #[inline]
    pub(super) fn resolve_action<F>(&self, f: F) -> bool
    where
        F: FnOnce(&NodeRef<'_>, &A11yTree) -> Option<ActionRequest>,
    { self.resolve_action_dyn(&mut Some(f)) }

    #[inline(never)]
    fn resolve_action_dyn(&self, cb: &mut dyn ActionCb) -> bool {
        let Some((context, request)) = self
            .resolve_with_context(|node, tree, context| {
                cb.call(node, tree).map(|req| (Rc::clone(context), req))
            })
            .flatten()
        else {
            return false;
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            context.do_action(request);
        }))
        .is_ok()
    }

    fn children_internal(&self) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let platform_nodes = node
                .filtered_children(filter)
                .map(|child| context.get_or_create_platform_node(child.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            retained_array(&platform_nodes)
        })
    }
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "disclosure_tests.rs"]
mod disclosure_tests;
