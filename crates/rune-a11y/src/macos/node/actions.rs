//! `CustomActionTarget` and `isAccessibilitySelectorAllowed:` gating for [`PlatformNode`].

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::CStr;
use std::marker::{PhantomData, PhantomPinned};
use std::mem;
use std::ptr;
use std::rc::Weak;
use std::sync::OnceLock;

use rune_objc::app_kit::NSAccessibilityCustomAction;
use rune_objc::foundation::{NSArray, NSObject, NSThread};
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, NSString, ObjcObject, RefType, Retained, Sel, class,
    ivar_offset, msg_send, msg_send_super, objc_bool, register_once, sel,
};

use crate::long_text::long_text;
use crate::{Action, ActionData, ActionRequest, NodeId, NodeRef, Orientation, Role, ScrollUnit, common_filter as filter};

use super::super::context::Context;
use super::super::roles::{
    NodeWrapper, SCROLL_TO_VISIBLE_ACTION, aria_current_str, can_be_selected_via_click,
    custom_attribute_names, scroll_page_actions, supports_scroll_page_action,
};
use super::super::table::{
    cell_range, disclosed_by_row, disclosure_level, is_disclosing_row, is_expandable_control,
    is_visible_rows_container, row_index, supports_disclosing_action, supports_rows,
    supports_table_headers, table_header,
};
use super::super::{ns_str_eq, ns_string, retained_array};
use super::class::{BOOL_ENC_RET, drop_ivars_on_main};

const TARGET_IVAR_NAME: &CStr = c"_rune_ivars";
const TARGET_CLASS_NAME: &CStr = c"RuneA11yCustomActionTarget";

static TARGET_RAW_CLASS: OnceLock<&'static Class> = OnceLock::new();
static TARGET_CLASS_AND_OFFSET: OnceLock<(&'static Class, isize)> = OnceLock::new();

pub(super) struct CustomActionTargetIvars {
    context: Weak<Context>,
    node_id: NodeId,
    action_id: i32,
    #[cfg(test)]
    owner_thread: std::thread::ThreadId,
}

#[repr(C)]
pub(super) struct CustomActionTarget {
    _priv: [u8; 0],
    _opaque: UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>,
}

// SAFETY: `CustomActionTarget` is a `#[repr(C)]` align-1 zero-sized opaque Objective-C wrapper.
unsafe impl RefType for CustomActionTarget {}
// SAFETY: `CustomActionTarget` represents a live `RuneA11yCustomActionTarget` (`NSObject`
// subclass) instance ABI-compatible with `*mut AnyObject`.
unsafe impl ObjcObject for CustomActionTarget {}

unsafe extern "C-unwind" fn perform_custom_action_imp(this: *mut AnyObject, _cmd: Sel) -> BOOL {
    if this.is_null() {
        return NO;
    }
    // SAFETY: `this` is a live `RuneA11yCustomActionTarget` dispatched by `objc_msgSend`.
    let target = unsafe { &*this.cast::<CustomActionTarget>() };
    objc_bool(target.perform_custom_action())
}

unsafe extern "C-unwind" fn dealloc_custom_action_target(this: *mut AnyObject, _cmd: Sel) {
    if this.is_null() {
        return;
    }
    let (_, offset) = CustomActionTarget::class_and_offset();
    // SAFETY: `_rune_ivars` is a declared `*mut CustomActionTargetIvars` ivar initialized by
    // `CustomActionTarget::new` (or zero-initialized to null by `alloc`). Replacing with null
    // prevents double-free or use-after-free during `-[NSObject dealloc]`.
    unsafe {
        let slot = this
            .cast::<u8>()
            .offset(offset)
            .cast::<*mut CustomActionTargetIvars>();
        let raw = ptr::replace(slot, ptr::null_mut());
        if !raw.is_null() {
            #[cfg(test)]
            if (*raw).owner_thread == std::thread::current().id() {
                drop(Box::from_raw(raw));
            } else {
                drop_ivars_on_main(raw);
            }
            #[cfg(not(test))]
            drop_ivars_on_main(raw);
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

impl CustomActionTarget {
    fn class_and_offset() -> (&'static Class, isize) {
        *TARGET_CLASS_AND_OFFSET.get_or_init(|| {
            let cls = register_once(
                &TARGET_RAW_CLASS,
                class!(NSObject),
                TARGET_CLASS_NAME,
                |b| {
                    // SAFETY: `^v` matches a single opaque `*mut CustomActionTargetIvars`.
                    let added =
                        unsafe { b.add_ivar::<*mut CustomActionTargetIvars>(TARGET_IVAR_NAME, c"^v") };
                    debug_assert!(added);
                    // SAFETY: `perform_custom_action_imp` matches `BOOL (*)(id, SEL)`.
                    let added = unsafe {
                        b.add_method(
                            sel!(performCustomAction),
                            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(
                                perform_custom_action_imp,
                            ),
                            BOOL_ENC_RET,
                        )
                    };
                    debug_assert!(added);
                    // SAFETY: `dealloc_custom_action_target` matches `void (*)(id, SEL)`.
                    let added = unsafe {
                        b.add_method(
                            sel!(dealloc),
                            mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                                dealloc_custom_action_target,
                            ),
                            c"v@:",
                        )
                    };
                    debug_assert!(added);
                },
            );
            let offset = ivar_offset(cls, TARGET_IVAR_NAME)
                .expect("RuneA11yCustomActionTarget missing _rune_ivars ivar");
            (cls, offset)
        })
    }

    pub(super) fn new(context: Weak<Context>, node_id: NodeId, action_id: i32) -> Retained<Self> {
        let (cls, offset) = Self::class_and_offset();
        // SAFETY: `cls` is `RuneA11yCustomActionTarget`, a registered `NSObject` subclass.
        let raw: *mut AnyObject = unsafe {
            let allocated: *mut AnyObject = msg_send![cls, alloc];
            msg_send![allocated, init]
        };
        assert!(
            !raw.is_null(),
            "RuneA11yCustomActionTarget alloc/init returned nil",
        );
        let ivars = Box::into_raw(Box::new(CustomActionTargetIvars {
            context,
            node_id,
            action_id,
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        }));
        // SAFETY: `raw` is a uniquely owned newly allocated instance whose `_rune_ivars` slot
        // was zero-initialized by `alloc` and is freed once in `-dealloc`.
        unsafe {
            let slot = raw
                .cast::<u8>()
                .offset(offset)
                .cast::<*mut CustomActionTargetIvars>();
            ptr::write(slot, ivars);
            Retained::from_retained(raw.cast::<Self>()).expect("non-null CustomActionTarget")
        }
    }

    #[inline]
    fn try_ivars(&self) -> Option<&CustomActionTargetIvars> {
        let (_, offset) = Self::class_and_offset();
        // SAFETY: `self` is a live `RuneA11yCustomActionTarget`; `_rune_ivars` holds either null
        // or a valid `Box<CustomActionTargetIvars>` alive until `-dealloc`.
        unsafe {
            let slot = ptr::from_ref(self)
                .cast::<u8>()
                .offset(offset)
                .cast::<*mut CustomActionTargetIvars>();
            (*slot).as_ref()
        }
    }

    #[inline]
    fn on_main_thread(&self) -> bool {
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

    fn perform_custom_action(&self) -> bool {
        if !self.on_main_thread() {
            return false;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ivars = self.try_ivars()?;
            let context = ivars.context.upgrade()?;
            super::super::adapter::note_ax_query(&context.last_ax_query_ms);
            let tree = context.read_tree();
            let node = tree.node_by_id(ivars.node_id)?;
            if !node.supports_action(Action::CustomAction, &filter) {
                return Some(false);
            }
            let (target_node, target_tree) = tree.locate_node(node.id())?;
            drop(tree);
            context.do_action(ActionRequest {
                action: Action::CustomAction,
                target_tree,
                target_node,
                data: Some(ActionData::CustomAction(ivars.action_id)),
            });
            Some(true)
        }))
        .ok()
        .flatten()
        .unwrap_or(false)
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
    if selector == sel!(accessibilitySelectedText)
        || selector == sel!(accessibilitySelectedTextRange)
    {
        return node.supports_text_ranges()
            || long_text(node).is_some()
            || node.text_selection().is_some();
    }
    if selector == sel!(setAccessibilitySelectedText:) {
        return !node.is_disabled()
            && !node.is_read_only()
            && node.supports_action(Action::ReplaceSelectedText, &filter);
    }
    if selector == sel!(accessibilityNumberOfCharacters)
        || selector == sel!(accessibilityVisibleCharacterRange)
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
    if selector == sel!(accessibilityDisclosedRows) {
        return is_disclosing_row(node);
    }
    if selector == sel!(accessibilityDisclosedByRow) {
        return disclosed_by_row(node).is_some();
    }
    if selector == sel!(isAccessibilityExpanded) {
        return is_expandable_control(node);
    }
    if selector == sel!(setAccessibilitySelected:) || selector == sel!(accessibilityPerformPick) {
        return can_be_selected_via_click(node);
    }
    if selector == sel!(accessibilityTabs) {
        return node.role() == Role::TabList;
    }
    if selector == sel!(accessibilityPreviousContents)
        || selector == sel!(accessibilityNextContents)
    {
        return node.role() == Role::Splitter;
    }
    if selector == sel!(isAccessibilityModal) {
        return node.is_dialog();
    }
    if selector == sel!(accessibilityAttributeValue:)
        || selector == sel!(accessibilityAttributeNames)
    {
        return aria_current_str(node).is_some() || node.language().is_some()
            || node.keyboard_shortcut().is_some();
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
    pub(super) fn accessibility_attribute_names(&self) -> Option<Retained<NSArray>> {
        let extras = self.resolve(custom_attribute_names)?;
        // SAFETY: Forwards to `NSAccessibilityElement`'s default attribute-name list (`+0`)
        // outside `self.resolve` so re-entrant `isAccessibilitySelectorAllowed:` queries never
        // overlap with holding the tree borrow.
        let raw_super: *mut NSArray = unsafe {
            msg_send_super![
                self.as_objc_ptr(),
                class!(NSAccessibilityElement),
                accessibilityAttributeNames
            ]
        };
        // SAFETY: `raw_super` is null or a valid `+0` `NSArray *`.
        let base = unsafe { Retained::retain_raw(raw_super) };
        if extras.is_empty() {
            return base;
        }
        let base_items = base.as_ref().map_or_else(Vec::new, |arr| arr.to_vec());
        let mut ptrs: Vec<*const AnyObject> = Vec::with_capacity(base_items.len() + extras.len());
        for item in &base_items {
            ptrs.push(item.as_ptr().cast_const());
        }
        for name in extras {
            // SAFETY: Every pointer in `ptrs` references a retained object in `base_items` or a
            // process-lifetime cached `NSString *`; `name` is a process-lifetime `NSString *`.
            if !ptrs.iter().any(|&p| unsafe { ns_str_eq(p, name) }) {
                ptrs.push(name);
            }
        }
        // SAFETY: Every pointer in `ptrs` is non-null and kept alive by `base_items` or
        // `ns_string!` for the duration of `NSArray::from_ptrs`.
        Some(unsafe { NSArray::from_ptrs(&ptrs) })
    }

    pub(super) fn actions_custom_actions(&self) -> Option<Retained<NSArray>> {
        self.resolve(|node| {
            let custom_actions = node.data().custom_actions();
            let ivars = self.ivars();
            if !node.supports_action(Action::CustomAction, &filter) || custom_actions.is_empty() {
                if let Ok(mut targets) = ivars.custom_action_targets.try_borrow_mut() {
                    targets.clear();
                }
                return None;
            }
            let mut actions = Vec::with_capacity(custom_actions.len());
            let Ok(mut stored) = ivars.custom_action_targets.try_borrow_mut() else {
                return None;
            };
            stored.retain(|id, _| custom_actions.iter().any(|ca| ca.id == *id));
            for ca in custom_actions {
                let target_obj = stored.entry(ca.id).or_insert_with(|| {
                    let target = CustomActionTarget::new(ivars.context.clone(), ivars.node_id, ca.id);
                    // SAFETY: `CustomActionTarget` (`RuneA11yCustomActionTarget`) subclasses `NSObject`.
                    unsafe { target.cast::<NSObject>() }
                });
                let name = NSString::from_str(&ca.description);
                // SAFETY: `target_obj` is retained in `custom_action_targets` and implements
                // `performCustomAction` returning `BOOL`.
                let action = unsafe {
                    NSAccessibilityCustomAction::with_name_target_selector(
                        &name,
                        target_obj.as_any_object(),
                        sel!(performCustomAction),
                    )
                };
                actions.push(action);
            }
            Some(retained_array(&actions))
        })
        .flatten()
    }

    pub(super) fn actions_names(&self) -> Retained<NSArray> {
        let mut result: Vec<*const AnyObject> = Vec::new();
        self.resolve(|node| {
            if node.supports_action(Action::ScrollIntoView, &filter) {
                result.push(ns_string!(SCROLL_TO_VISIBLE_ACTION));
            }
            for (name, action) in scroll_page_actions() {
                if supports_scroll_page_action(node, action) {
                    result.push(name);
                }
            }
        });
        // SAFETY: Every pointer in `result` is a process-lifetime cached `NSString *`.
        unsafe { NSArray::from_ptrs(&result) }
    }

    pub(super) fn actions_perform(&self, action: *const AnyObject) {
        if action.is_null() {
            return;
        }
        let _ = self.resolve_action(|node, tree| {
            // SAFETY: `action` is non-null and valid for the duration of this call;
            // `ns_string!` yields a process-lifetime `NSString *`.
            if unsafe { ns_str_eq(action, ns_string!(SCROLL_TO_VISIBLE_ACTION)) } {
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: Action::ScrollIntoView,
                    target_tree,
                    target_node,
                    data: None,
                })
            } else if let Some((_, ak_action)) = scroll_page_actions()
                .into_iter()
                // SAFETY: `action` is non-null and valid; `name` is a process-lifetime `NSString *`.
                .find(|(name, _)| unsafe { ns_str_eq(action, *name) })
                && supports_scroll_page_action(node, ak_action)
            {
                let (target_node, target_tree) = tree.locate_node(node.id())?;
                Some(ActionRequest {
                    action: ak_action,
                    target_tree,
                    target_node,
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                })
            } else {
                None
            }
        });
    }

    pub(super) fn previous_contents(&self) -> Option<Retained<NSArray>> {
        self.splitter_contents(true)
    }

    pub(super) fn next_contents(&self) -> Option<Retained<NSArray>> {
        self.splitter_contents(false)
    }

    fn splitter_contents(&self, previous: bool) -> Option<Retained<NSArray>> {
        self.resolve_with_context(|node, _, context| {
            let (prev, next) = splitter_neighbors(node);
            let target = if previous { prev } else { next }?;
            let platform_nodes = [context.get_or_create_platform_node(target)];
            Some(retained_array(&platform_nodes))
        })
        .flatten()
    }
}

fn axis_span(node: &NodeRef<'_>, vertical_splitter: bool) -> Option<(f64, f64)> {
    let b = node.bounding_box()?;
    let (lo, hi) = if vertical_splitter { (b.x0, b.x1) } else { (b.y0, b.y1) };
    (lo.is_finite() && hi.is_finite()).then_some((lo.min(hi), lo.max(hi)))
}

/// Resolves the panes immediately before and after a `Role::Splitter` for AppKit's
/// `accessibilityPreviousContents` / `accessibilityNextContents`.
///
/// Handles both sibling splitters (such as `SplitPane`, where the divider sits between two
/// sibling panes) and edge-pinned splitters nested inside one pane's container (such as
/// `SplitView`'s sidebar and inspector grips, including RTL layouts).
fn splitter_neighbors(node: &NodeRef<'_>) -> (Option<NodeId>, Option<NodeId>) {
    if node.role() != Role::Splitter {
        return (None, None);
    }
    let Some(parent) = node.filtered_parent(&filter) else {
        return (None, None);
    };
    let siblings: Vec<NodeRef<'_>> = parent.filtered_children(filter).collect();
    let Some(pos) = siblings.iter().position(|c| c.id() == node.id()) else {
        return (None, None);
    };
    let vertical = node.orientation() == Some(Orientation::Vertical);
    let prev_sib = siblings[..pos].iter().rev().find(|c| c.role() != Role::Splitter).copied();
    let next_sib = siblings[pos + 1..].iter().find(|c| c.role() != Role::Splitter).copied();
    if let (Some(prev), Some(next)) = (prev_sib, next_sib) {
        if let (Some((p0, p1)), Some((n0, n1))) =
            (axis_span(&prev, vertical), axis_span(&next, vertical))
            && (p0 + p1) > (n0 + n1)
        {
            return (Some(next.id()), Some(prev.id()));
        }
        return (Some(prev.id()), Some(next.id()));
    }
    // Edge-pinned grip inside a pane slot (e.g. `SplitView` sidebar/inspector): pair the pane's
    // inner content with the adjacent sibling of `parent` on the grip's pinned side.
    let inner = prev_sib.or(next_sib).map(|c| c.id());
    let Some(grandparent) = parent.filtered_parent(&filter) else {
        return (prev_sib.map(|c| c.id()), next_sib.map(|c| c.id()));
    };
    let gp_children: Vec<NodeRef<'_>> = grandparent.filtered_children(filter).collect();
    let Some(p_pos) = gp_children.iter().position(|c| c.id() == parent.id()) else {
        return (prev_sib.map(|c| c.id()), next_sib.map(|c| c.id()));
    };
    let parent_span = axis_span(&parent, vertical);
    let on_max_edge = match (axis_span(node, vertical), parent_span) {
        (Some((g0, g1)), Some((p0, p1))) => (g0 + g1) >= (p0 + p1),
        _ => prev_sib.is_some(),
    };
    let outer = if let Some((p0, p1)) = parent_span {
        let p_mid = 0.5 * (p0 + p1);
        let candidates = gp_children
            .iter()
            .filter(|c| c.id() != parent.id() && c.role() != Role::Splitter)
            .filter_map(|c| axis_span(c, vertical).map(|(lo, hi)| (c.id(), lo, hi)));
        if on_max_edge {
            candidates
                .filter(|&(_, lo, hi)| 0.5 * (lo + hi) > p_mid)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(id, _, _)| id)
        } else {
            candidates
                .filter(|&(_, lo, hi)| 0.5 * (lo + hi) < p_mid)
                .max_by(|a, b| a.2.total_cmp(&b.2))
                .map(|(id, _, _)| id)
        }
    } else {
        None
    }
    .or_else(|| {
        if on_max_edge {
            gp_children[p_pos + 1..].iter().find(|c| c.role() != Role::Splitter).map(|c| c.id())
        } else {
            gp_children[..p_pos].iter().rev().find(|c| c.role() != Role::Splitter).map(|c| c.id())
        }
    });
    if on_max_edge { (inner, outer) } else { (outer, inner) }
}

#[cfg(test)]
mod splitter_tests {
    use super::splitter_neighbors;
    use crate::{
        A11yTree, Node, NodeId, Orientation, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
    };

    fn pane(role: Role, label: &str, bounds: Rect) -> Node {
        let mut n = Node::new(role);
        n.set_label(label);
        n.set_bounds(bounds);
        n
    }

    fn splitter(orientation: Orientation, bounds: Rect) -> Node {
        let mut n = Node::new(Role::Splitter);
        n.set_orientation(orientation);
        n.set_bounds(bounds);
        n
    }

    fn make_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
        A11yTree::new(
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Full,
            },
            true,
        )
    }

    #[test]
    fn sibling_splitter_returns_adjacent_panes_in_visual_order() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
        let tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), pane(Role::Region, "First", Rect::new(300.0, 0.0, 600.0, 400.0))),
            (NodeId(2), splitter(Orientation::Vertical, Rect::new(294.0, 0.0, 300.0, 400.0))),
            (NodeId(3), pane(Role::Main, "Second", Rect::new(0.0, 0.0, 294.0, 400.0))),
        ]);
        let grip = tree.node_by_id(NodeId(2)).expect("splitter");
        assert_eq!(splitter_neighbors(&grip), (Some(NodeId(3)), Some(NodeId(1))));
    }

    #[test]
    fn edge_pinned_split_view_grips_resolve_sidebar_and_inspector_neighbors() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(4), NodeId(5)]);

        let mut sidebar = pane(Role::Region, "Sidebar", Rect::new(0.0, 0.0, 240.0, 600.0));
        sidebar.set_children(vec![NodeId(2), NodeId(3)]);

        let mut inspector = pane(Role::Region, "Inspector", Rect::new(800.0, 0.0, 1040.0, 600.0));
        inspector.set_children(vec![NodeId(6), NodeId(7)]);

        let tree = make_tree(vec![
            (NodeId(0), root),
            (NodeId(1), sidebar),
            (NodeId(2), pane(Role::Group, "Sidebar content", Rect::new(0.0, 0.0, 240.0, 600.0))),
            (NodeId(3), splitter(Orientation::Vertical, Rect::new(234.0, 0.0, 240.0, 600.0))),
            (NodeId(4), pane(Role::Main, "Main", Rect::new(240.0, 0.0, 800.0, 600.0))),
            (NodeId(5), inspector),
            (NodeId(6), pane(Role::Group, "Inspector content", Rect::new(800.0, 0.0, 1040.0, 600.0))),
            (NodeId(7), splitter(Orientation::Vertical, Rect::new(800.0, 0.0, 806.0, 600.0))),
        ]);
        let sidebar_grip = tree.node_by_id(NodeId(3)).expect("sidebar grip");
        assert_eq!(splitter_neighbors(&sidebar_grip), (Some(NodeId(2)), Some(NodeId(4))));

        let inspector_grip = tree.node_by_id(NodeId(7)).expect("inspector grip");
        assert_eq!(splitter_neighbors(&inspector_grip), (Some(NodeId(4)), Some(NodeId(6))));
    }
}
