//! UIKit `UIAccessibilityContainerTypeSemanticGroup` container assembly for labelled non-root
//! scroll views and groups ([`IosGroup`]).

#![allow(unsafe_code)]

use std::ptr;

use rune_core::fx::FxHashSet;
use rune_objc::foundation::{NSMutableArray, NSString};
use rune_objc::{AnyObject, NO, Retained, lookup_class, msg_send, sel};

use crate::a11y::ios::{IosElement, IosFrame, IosGroup};
use crate::platform::ios::host::objc::responds_to;
use crate::runtime::HashMap;

use super::element::cg_rect;

/// `UIAccessibilityContainerTypeSemanticGroup` (`NS_ENUM(NSInteger, UIAccessibilityContainerType)`).
const UI_ACCESSIBILITY_CONTAINER_TYPE_SEMANTIC_GROUP: isize = 4;

struct OpenGroup {
    obj: Retained<AnyObject>,
    children: Retained<NSMutableArray>,
    frame: IosFrame,
    end: usize,
}

/// Clears `accessibilityElements` on a retired group container.
pub(super) unsafe fn retire_group(group: &AnyObject) {
    let nil: *const AnyObject = ptr::null();
    // SAFETY: `group` is a live `UIAccessibilityElement` on the UIKit main thread.
    unsafe {
        let _: () = msg_send![group, setAccessibilityElements: nil];
    }
}

/// Builds the top-level `accessibilityElements` array for `view`, nesting elements inside retained
/// plain `UIAccessibilityElement` semantic-group containers for each [`IosGroup`].
///
/// Each grouped child's `accessibilityContainer` is set to its enclosing group and its
/// `accessibilityFrameInContainerSpace` is expressed relative to that group's frame.
pub(super) unsafe fn assemble_elements(
    view: &AnyObject,
    descs: &[IosElement],
    groups: &[IosGroup],
    elements_by_node: &HashMap<u64, Retained<AnyObject>>,
    groups_by_node: &mut HashMap<u64, Retained<AnyObject>>,
) -> Retained<AnyObject> {
    let had_groups = !groups_by_node.is_empty();
    let root_children = NSMutableArray::with_capacity(descs.len());

    if groups.is_empty() {
        for desc in descs {
            if let Some(el) = elements_by_node.get(&desc.node_id.0) {
                if had_groups {
                    // SAFETY: `el` and `view` are live UIKit objects on the main thread.
                    unsafe { set_container_and_frame(el, ptr::from_ref(view), desc.frame) };
                }
                root_children.add_object(el);
            }
        }
        if had_groups {
            for group in groups_by_node.values() {
                // SAFETY: `group` is a live `UIAccessibilityElement` being retired on the main thread.
                unsafe { retire_group(group) };
            }
            groups_by_node.clear();
        }
        // SAFETY: `NSMutableArray` is a valid Objective-C object (`AnyObject`).
        return unsafe { root_children.cast::<AnyObject>() };
    }

    let mut live_groups = FxHashSet::default();
    live_groups.reserve(groups.len());
    let mut open: Vec<OpenGroup> = Vec::new();
    let mut g_idx = 0usize;

    for (idx, desc) in descs.iter().enumerate() {
        while open.last().is_some_and(|g| g.end <= idx) {
            if let Some(done) = open.pop() {
                // SAFETY: `done.obj` and `done.children` are live UIKit objects on the main thread.
                unsafe { finish_group(done) };
            }
        }
        while g_idx < groups.len() && groups[g_idx].range.start == idx {
            let g = &groups[g_idx];
            g_idx += 1;
            if g.range.is_empty() || g.range.end > descs.len() {
                continue;
            }
            let (parent_ptr, parent_origin) = match open.last() {
                Some(top) => (top.obj.as_ptr().cast_const(), (top.frame.x, top.frame.y)),
                None => (ptr::from_ref(view), (0.0, 0.0)),
            };
            // SAFETY: `parent_ptr` points to a live `RuneView` or enclosing group on the main thread.
            if let Some(obj) = unsafe { get_or_configure_group(groups_by_node, g, parent_ptr, parent_origin) } {
                live_groups.insert(g.node_id.0);
                match open.last() {
                    Some(top) => top.children.add_object(&obj),
                    None => root_children.add_object(&obj),
                }
                open.push(OpenGroup {
                    obj,
                    children: NSMutableArray::with_capacity(g.range.len()),
                    frame: g.frame,
                    end: g.range.end,
                });
            }
        }
        if let Some(el) = elements_by_node.get(&desc.node_id.0) {
            match open.last() {
                Some(top) => {
                    let rel = relative_frame(desc.frame, (top.frame.x, top.frame.y));
                    // SAFETY: `el` and `top.obj` are live UIKit objects on the main thread.
                    unsafe { set_container_and_frame(el, top.obj.as_ptr().cast_const(), rel) };
                    top.children.add_object(el);
                }
                None => {
                    if had_groups {
                        // SAFETY: `el` and `view` are live UIKit objects on the main thread.
                        unsafe { set_container_and_frame(el, ptr::from_ref(view), desc.frame) };
                    }
                    root_children.add_object(el);
                }
            }
        }
    }
    while let Some(done) = open.pop() {
        // SAFETY: `done.obj` and `done.children` are live UIKit objects on the main thread.
        unsafe { finish_group(done) };
    }

    groups_by_node.retain(|id, group| {
        let keep = live_groups.contains(id);
        if !keep {
            // SAFETY: `group` is a live `UIAccessibilityElement` being retired on the main thread.
            unsafe { retire_group(group) };
        }
        keep
    });

    // SAFETY: `NSMutableArray` is a valid Objective-C object (`AnyObject`).
    unsafe { root_children.cast::<AnyObject>() }
}

#[inline]
fn relative_frame(frame: IosFrame, origin: (f64, f64)) -> IosFrame {
    IosFrame::new(frame.x - origin.0, frame.y - origin.1, frame.width, frame.height)
}

unsafe fn set_container_and_frame(
    element: &AnyObject,
    container: *const AnyObject,
    frame: IosFrame,
) {
    let rect = cg_rect(frame);
    // SAFETY: `element` is a live `UIAccessibilityElement` and `container` is a live UIKit
    // container on the main thread.
    unsafe {
        let _: () = msg_send![element, setAccessibilityContainer: container];
        let _: () = msg_send![element, setAccessibilityFrameInContainerSpace: rect];
    }
}

unsafe fn finish_group(done: OpenGroup) {
    // SAFETY: `done.children` is a valid `NSMutableArray` and `done.obj` is a live
    // `UIAccessibilityElement` on the main thread.
    unsafe {
        let arr = done.children.cast::<AnyObject>();
        let _: () = msg_send![&*done.obj, setAccessibilityElements: arr.as_ptr()];
    }
}

unsafe fn get_or_configure_group(
    groups_by_node: &mut HashMap<u64, Retained<AnyObject>>,
    group: &IosGroup,
    parent: *const AnyObject,
    parent_origin: (f64, f64),
) -> Option<Retained<AnyObject>> {
    let obj = if let Some(existing) = groups_by_node.get(&group.node_id.0) {
        existing.clone()
    } else {
        let cls = lookup_class(c"UIAccessibilityElement")?;
        // SAFETY: `initWithAccessibilityContainer:` returns a +1 owned `UIAccessibilityElement`.
        let fresh = unsafe {
            let allocated: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![allocated, initWithAccessibilityContainer: parent];
            Retained::from_retained(raw)?
        };
        groups_by_node.insert(group.node_id.0, fresh.clone());
        fresh
    };
    let label = NSString::from_str(&group.label);
    let rect = cg_rect(relative_frame(group.frame, parent_origin));
    // SAFETY: `obj` is a live `UIAccessibilityElement` and `parent` is a live container on the
    // UIKit main thread.
    unsafe {
        let _: () = msg_send![&*obj, setAccessibilityContainer: parent];
        let _: () = msg_send![&*obj, setIsAccessibilityElement: NO];
        let _: () = msg_send![&*obj, setAccessibilityLabel: label.as_objc_ptr()];
        match group.identifier.as_deref() {
            Some(id) => {
                let ns = NSString::from_str(id);
                let _: () = msg_send![&*obj, setAccessibilityIdentifier: ns.as_objc_ptr()];
            }
            None => {
                let nil: *const AnyObject = ptr::null();
                let _: () = msg_send![&*obj, setAccessibilityIdentifier: nil];
            }
        }
        if responds_to(obj.as_ptr().cast_const(), sel!(setAccessibilityContainerType:)) {
            let _: () = msg_send![
                &*obj,
                setAccessibilityContainerType: UI_ACCESSIBILITY_CONTAINER_TYPE_SEMANTIC_GROUP
            ];
        }
        let _: () = msg_send![&*obj, setAccessibilityFrameInContainerSpace: rect];
    }
    Some(obj)
}
