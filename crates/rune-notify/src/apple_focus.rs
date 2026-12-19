//! Shared Apple (`macOS` and `iOS`) Focus status lookup via the public `Intents.framework`
//! `INFocusStatusCenter` API (macOS 12+ / iOS 15+).
//!
//! `Intents.framework` is loaded lazily with `dlopen` and every selector is checked with
//! `respondsToSelector:` so older OS versions, unbundled processes, and apps without Focus Status
//! authorization or entitlements cleanly return `None` without prompting or using private APIs.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

use rune_objc::{
    AnyObject, BOOL, Class, NSInteger, autoreleasepool, from_objc_bool, lookup_class, msg_send, sel,
};

use crate::interruptions::{apple_focus_authorized, from_apple_focus_status};

const INTENTS_FRAMEWORK_PATH: &CStr = c"/System/Library/Frameworks/Intents.framework/Intents";

/// Darwin `<dlfcn.h>` constants (resolved from `libSystem.B.dylib`, always linked on Apple).
const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
}

fn focus_status_center_class() -> Option<&'static Class> {
    static CLASS: OnceLock<Option<&'static Class>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        if let Some(cls) = lookup_class(c"INFocusStatusCenter") {
            return Some(cls);
        }
        // SAFETY: `INTENTS_FRAMEWORK_PATH` is a static NUL-terminated path to Apple's public
        // `Intents.framework`. `RTLD_LAZY | RTLD_LOCAL` loads it without polluting the global
        // symbol table, and the handle is intentionally kept open for the process lifetime to
        // match the Objective-C runtime's non-unloading class table.
        let handle = unsafe { dlopen(INTENTS_FRAMEWORK_PATH.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        lookup_class(c"INFocusStatusCenter")
    })
}

/// Reads `INFocusStatusCenter.defaultCenter` on the calling thread without requesting permission.
/// Returns `None` outside a `.app` bundle, when `INFocusStatusCenter` is absent, when
/// authorization is not `Authorized`, or when `focusStatus.isFocused` is `nil`.
pub(crate) fn interruptions_allowed() -> Option<bool> {
    if !crate::apple::bundled() {
        return None;
    }
    let cls = focus_status_center_class()?;
    autoreleasepool(|| {
        // SAFETY: `cls` is the loaded `INFocusStatusCenter` class descriptor; `+respondsToSelector:`
        // is a standard `NSObject` class method.
        let has_default: BOOL = unsafe { msg_send![cls, respondsToSelector: sel!(defaultCenter)] };
        if !from_objc_bool(has_default) {
            return None;
        }
        // SAFETY: verified `INFocusStatusCenter` responds to `+defaultCenter`, which returns a
        // non-owning `INFocusStatusCenter*` (or `nil`).
        let center: *mut AnyObject = unsafe { msg_send![cls, defaultCenter] };
        if center.is_null() {
            return None;
        }
        // SAFETY: `center` is a non-null `INFocusStatusCenter`; guard both public selectors before
        // sending them.
        let has_auth: BOOL =
            unsafe { msg_send![center, respondsToSelector: sel!(authorizationStatus)] };
        // SAFETY: `center` is a non-null `INFocusStatusCenter`; `respondsToSelector:` is valid on
        // any `NSObject`.
        let has_status: BOOL = unsafe { msg_send![center, respondsToSelector: sel!(focusStatus)] };
        if !from_objc_bool(has_auth) || !from_objc_bool(has_status) {
            return None;
        }
        // SAFETY: `center` responds to `authorizationStatus`, returning
        // `INFocusStatusAuthorizationStatus` (`NSInteger`).
        let auth_status: NSInteger = unsafe { msg_send![center, authorizationStatus] };
        if !apple_focus_authorized(auth_status) {
            return None;
        }
        // SAFETY: `center` responds to `focusStatus`, returning an autoreleased `INFocusStatus*`
        // (or `nil`) drained by the enclosing `autoreleasepool`.
        let status: *mut AnyObject = unsafe { msg_send![center, focusStatus] };
        if status.is_null() {
            return None;
        }
        // SAFETY: `status` is a non-null `INFocusStatus`; verify `isFocused` before messaging.
        let has_focused: BOOL = unsafe { msg_send![status, respondsToSelector: sel!(isFocused)] };
        if !from_objc_bool(has_focused) {
            return None;
        }
        // SAFETY: in Objective-C, `INFocusStatus.isFocused` is declared `NSNumber * _Nullable`
        // (autoreleased, drained by the enclosing `autoreleasepool`), not a bare `BOOL`.
        let is_focused_num: *mut AnyObject = unsafe { msg_send![status, isFocused] };
        let is_focused = if is_focused_num.is_null() {
            None
        } else {
            // SAFETY: `is_focused_num` is a non-null `NSNumber`; check `boolValue` before calling.
            let has_bool: BOOL =
                unsafe { msg_send![is_focused_num, respondsToSelector: sel!(boolValue)] };
            if !from_objc_bool(has_bool) {
                return None;
            }
            // SAFETY: `is_focused_num` responds to `boolValue`, returning Objective-C `BOOL`.
            let raw: BOOL = unsafe { msg_send![is_focused_num, boolValue] };
            Some(from_objc_bool(raw))
        };
        from_apple_focus_status(auth_status, is_focused)
    })
}
