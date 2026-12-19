//! Helpers for extracting UIKit-authenticated paste and Writing Tools elements from
//! `UIEditMenuInteractionDelegate`'s `suggestedActions` array (`NSArray<UIMenuElement *> *`).

use rune_objc::foundation::NSArray;
use rune_objc::{AnyObject, Retained, Sel, class, msg_send, sel};

use crate::platform::ios::host::objc::{downcast_ref, read_nsstring_if_kind, responds_to};

use super::{is_writing_tools_menu_identifier, is_writing_tools_selector};

const MAX_SUGGESTED_DEPTH: usize = 8;
const MAX_WRITING_TOOLS_ITEMS: usize = 16;

/// Recursively scans UIKit's `suggestedActions` (`NSArray<UIMenuElement *> *`) and nested
/// `UIMenu.children` for the system-authenticated `paste:` `UICommand` so iOS 16+ preserves
/// paste authorization without triggering the "Allow Paste" alert.
pub(super) unsafe fn find_suggested_paste_command(
    elements: *mut AnyObject,
    depth: usize,
) -> Option<Retained<AnyObject>> {
    if elements.is_null() || depth >= MAX_SUGGESTED_DEPTH {
        return None;
    }
    // SAFETY: UIKit delivers `NSArray<UIMenuElement *> *` on the main thread.
    let arr = unsafe {
        elements
            .as_ref()
            .and_then(|o| downcast_ref::<NSArray>(o, class!(NSArray)))
    }?;
    for idx in 0..arr.count() {
        let Some(elem) = arr.object_at_index(idx) else {
            continue;
        };
        // SAFETY: guarded selector check on a live main-thread `UIMenuElement`.
        if unsafe { responds_to(elem.as_ptr(), sel!(action)) } {
            // SAFETY: `action` returns a nullable `SEL`.
            let action: Option<Sel> = unsafe { msg_send![&*elem, action] };
            if action == Some(sel!(paste:)) {
                return Some(elem);
            }
        }
        // SAFETY: guarded selector check for nested `UIMenu.children`.
        if unsafe { responds_to(elem.as_ptr(), sel!(children)) } {
            // SAFETY: `children` returns a `+0` `NSArray<UIMenuElement *> *` or nil.
            let children: *mut AnyObject = unsafe { msg_send![&*elem, children] };
            // SAFETY: `children` is null or UIKit's live `NSArray<UIMenuElement *> *`.
            if let Some(found) = unsafe { find_suggested_paste_command(children, depth + 1) } {
                return Some(found);
            }
        }
    }
    None
}

unsafe fn collect_writing_tools_inner(
    elements: *mut AnyObject,
    depth: usize,
    out: &mut Vec<Retained<AnyObject>>,
) {
    if elements.is_null() || depth >= MAX_SUGGESTED_DEPTH || out.len() >= MAX_WRITING_TOOLS_ITEMS {
        return;
    }
    // SAFETY: UIKit delivers `NSArray<UIMenuElement *> *` on the main thread.
    let Some(arr) = (unsafe {
        elements
            .as_ref()
            .and_then(|o| downcast_ref::<NSArray>(o, class!(NSArray)))
    }) else {
        return;
    };
    for idx in 0..arr.count() {
        if out.len() >= MAX_WRITING_TOOLS_ITEMS {
            break;
        }
        let Some(elem) = arr.object_at_index(idx) else {
            continue;
        };
        // SAFETY: guarded selector checks on a live main-thread `UIMenuElement`.
        let has_children = unsafe { responds_to(elem.as_ptr(), sel!(children)) };
        // SAFETY: guarded selector check for `UIMenu.identifier`.
        if has_children && unsafe { responds_to(elem.as_ptr(), sel!(identifier)) } {
            // SAFETY: `identifier` returns a `+0` `NSString *` (`UIMenuIdentifier`) or nil.
            let ident_raw: *mut AnyObject = unsafe { msg_send![&*elem, identifier] };
            // SAFETY: `ident_raw` is null or a live Objective-C object on the main thread.
            let is_wt_menu = unsafe { ident_raw.as_ref() }
                .and_then(|o| {
                    // SAFETY: `o` is a live Objective-C object on the main thread.
                    unsafe { read_nsstring_if_kind(o) }
                })
                .is_some_and(|id| is_writing_tools_menu_identifier(&id));
            if is_wt_menu {
                out.push(elem);
                continue;
            }
        }
        // SAFETY: guarded selector check for `UICommand.action`.
        if unsafe { responds_to(elem.as_ptr(), sel!(action)) } {
            // SAFETY: `action` returns a nullable `SEL`.
            let action: Option<Sel> = unsafe { msg_send![&*elem, action] };
            if action.is_some_and(|s| s.name().to_str().is_ok_and(is_writing_tools_selector)) {
                out.push(elem);
                continue;
            }
        }
        if has_children {
            // SAFETY: `children` returns a `+0` `NSArray<UIMenuElement *> *` or nil.
            let children: *mut AnyObject = unsafe { msg_send![&*elem, children] };
            // SAFETY: `children` is null or a live `NSArray` on the main thread.
            unsafe { collect_writing_tools_inner(children, depth + 1, out) };
        }
    }
}

/// Recursively collects UIKit's Writing Tools `UIMenu` / `UICommand` elements from
/// `suggestedActions` without duplicating surrounding standard editing menus.
pub(super) unsafe fn collect_writing_tools_actions(
    elements: *mut AnyObject,
) -> Vec<Retained<AnyObject>> {
    let mut out = Vec::new();
    // SAFETY: caller guarantees `elements` is null or a live `NSArray` on the main thread.
    unsafe { collect_writing_tools_inner(elements, 0, &mut out) };
    out
}

/// Appends every element in `elements` to the live `NSMutableArray` `arr`.
pub(super) unsafe fn append_menu_elements(arr: &AnyObject, elements: &[Retained<AnyObject>]) {
    for elem in elements {
        // SAFETY: `arr` is a live `NSMutableArray` and `elem` is a live `UIMenuElement`.
        let (): () = unsafe { msg_send![arr, addObject: elem.as_ptr()] };
    }
}
