//! App icon badge updates through `UNUserNotificationCenter` or `UIApplication`, and foreground
//! state.

use std::ffi::c_void;
use std::ptr;

use rune_objc::{
    AnyObject, BOOL, Block, autoreleasepool, class, from_objc_bool, lookup_class, msg_send, sel,
};

use crate::ios_format::{self, BadgeStrategy};

use super::{bundled, center};

unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(
        queue: *const u8,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

/// Schedules `work(ctx)` asynchronously on libdispatch's main queue.
pub(super) unsafe fn dispatch_to_main(ctx: *mut c_void, work: extern "C" fn(*mut c_void)) {
    // SAFETY: `_dispatch_main_q` is libdispatch's static main queue; caller guarantees `ctx` and
    // `work` obey `dispatch_async_f`'s ownership and lifetime contract.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, ctx, work);
    }
}

pub(crate) fn set_badge(count: u32) -> bool {
    if !bundled() {
        return false;
    }
    // SAFETY: gated on `bundled()`, so `center()` returns the app's singleton
    // `UNUserNotificationCenter` without throwing.
    autoreleasepool(|| unsafe { set_badge_on(center(), count) })
}

unsafe fn set_badge_on(center: *mut AnyObject, count: u32) -> bool {
    if center.is_null() {
        return false;
    }
    let ns_count = ios_format::badge_count_to_nsinteger(count);
    // SAFETY: `center` is a live `UNUserNotificationCenter`, and `NSThread.isMainThread` is
    // thread-safe.
    let (supports_un, is_main): (bool, bool) = unsafe {
        let supports: BOOL =
            msg_send![center, respondsToSelector: sel!(setBadgeCount:withCompletionHandler:)];
        let main: BOOL = msg_send![class!(NSThread), isMainThread];
        (from_objc_bool(supports), from_objc_bool(main))
    };
    match ios_format::select_badge_strategy(supports_un, is_main) {
        BadgeStrategy::UserNotificationCenter => {
            // SAFETY: verified `respondsToSelector:` for iOS 16+
            // `setBadgeCount:withCompletionHandler:`, which accepts a nullable completion block
            // and is safe to call from any thread.
            unsafe {
                let _: () = msg_send![
                    center,
                    setBadgeCount: ns_count,
                    withCompletionHandler: ptr::null::<Block<dyn Fn(*mut AnyObject)>>()
                ];
            }
            true
        }
        BadgeStrategy::UiApplicationMainThread => {
            // SAFETY: verified `NSThread.isMainThread == true`.
            unsafe { set_ui_application_badge(ns_count) }
        }
        BadgeStrategy::UiApplicationDispatchMain => {
            let ctx = Box::into_raw(Box::new(ns_count)).cast::<c_void>();
            // SAFETY: `_dispatch_main_q` is libdispatch's static main queue; `ctx` is a heap
            // allocation reclaimed once by `apply_ui_application_badge`.
            unsafe {
                dispatch_async_f(&raw const _dispatch_main_q, ctx, apply_ui_application_badge);
            }
            true
        }
    }
}

extern "C" fn apply_ui_application_badge(ctx: *mut c_void) {
    crate::caught("an iOS badge callback", (), || {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` was produced by `Box::into_raw(Box::new(ns_count))` in `set_badge_on`, and
        // libdispatch runs this callback on UIKit's main thread.
        let ns_count = unsafe { *Box::from_raw(ctx.cast::<isize>()) };
        // SAFETY: executing on UIKit's main queue.
        let _applied = unsafe { set_ui_application_badge(ns_count) };
    });
}

unsafe fn set_ui_application_badge(ns_count: isize) -> bool {
    let Some(app_cls) = lookup_class(c"UIApplication") else {
        return false;
    };
    // SAFETY: caller guarantees execution on UIKit's main thread; `sharedApplication` returns the
    // singleton `UIApplication` or null before `UIApplicationMain`.
    unsafe {
        let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
        if app.is_null() {
            return false;
        }
        let _: () = msg_send![app, setApplicationIconBadgeNumber: ns_count];
        true
    }
}

pub(crate) fn app_focused() -> bool {
    if !bundled() {
        return false;
    }
    // SAFETY: `NSThread.isMainThread` is thread-safe; `UIApplication.sharedApplication` and
    // `applicationState` are only queried on UIKit's main thread.
    unsafe {
        let is_main: BOOL = msg_send![class!(NSThread), isMainThread];
        if !from_objc_bool(is_main) {
            return false;
        }
        let Some(app_cls) = lookup_class(c"UIApplication") else {
            return false;
        };
        let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
        if app.is_null() {
            return false;
        }
        let state: isize = msg_send![app, applicationState];
        ios_format::is_app_active(state)
    }
}
