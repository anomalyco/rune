//! Native macOS `NSAccessibility` bridge built directly on [`crate::A11yTree`] and
//! [`crate::long_text`].

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ptr;

use rune_objc::{AnyObject, BOOL, Class, ObjcObject, class, from_objc_bool, msg_send};

mod adapter;
mod context;
mod event;
mod node;
mod roles;
mod table;
mod text_change;

#[cfg(test)]
mod shortcut_tests;

pub use adapter::{Adapter, DeactivatedContext, QueryContext, in_internal_notification};
pub use event::{MacEventDiff, MacEventSpec, MacNotificationKind, QueuedEvents};
pub use rune_objc::Retained;
pub use rune_objc::app_kit::NSView;
pub use rune_objc::foundation::{NSArray, NSObject, NSPoint};

/// Process-lifetime immutable `NSString` stored inside a `OnceLock`.
pub(crate) struct StaticNSString(rune_objc::NSString);

// SAFETY: `NSString::from_str` creates an immutable `CFString` via `CFStringCreateWithBytes`
// that is never released for the lifetime of the process; immutable `NSString` / `CFString`
// instances are safe to share across threads per Apple documentation.
unsafe impl Send for StaticNSString {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for StaticNSString {}

impl StaticNSString {
    #[inline]
    pub(crate) fn new(s: &str) -> Self {
        Self(rune_objc::NSString::from_str(s))
    }

    #[inline]
    pub(crate) const fn as_ptr(&self) -> *const AnyObject {
        self.0.as_objc_ptr()
    }
}

macro_rules! ns_string {
    ($s:expr) => {{
        static CELL: ::std::sync::OnceLock<$crate::macos::StaticNSString> =
            ::std::sync::OnceLock::new();
        CELL.get_or_init(|| $crate::macos::StaticNSString::new($s))
            .as_ptr()
    }};
}
pub(crate) use ns_string;

#[inline]
pub(crate) fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
    // SAFETY: `obj` is a valid Objective-C object responding to `isKindOfClass:`, and `cls` is
    // a valid registered `Class`.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    from_objc_bool(ok)
}

#[inline]
pub(crate) unsafe fn ns_str_eq(a: *const AnyObject, b: *const AnyObject) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    if ptr::eq(a, b) {
        return true;
    }
    // SAFETY: `a` is non-null and guaranteed by the caller to be a valid Objective-C object.
    if !is_kind_of(unsafe { &*a }, class!(NSString)) {
        return false;
    }
    // SAFETY: `a` was verified to be an `NSString` and `b` is a valid non-null `NSString *`.
    let ok: BOOL = unsafe { msg_send![a, isEqualToString: b] };
    from_objc_bool(ok)
}

#[inline]
pub(crate) fn retained_array<T: ObjcObject>(items: &[Retained<T>]) -> Retained<NSArray> {
    let ptrs: Vec<*const AnyObject> = items
        .iter()
        .map(|item| item.as_ptr().cast_const().cast())
        .collect();
    // SAFETY: Every pointer in `ptrs` references a live `Retained<T>` borrowed from `items`
    // for the duration of `NSArray::from_ptrs`, which retains each element before returning.
    unsafe { NSArray::from_ptrs(&ptrs) }
}