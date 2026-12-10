//! iOS notification backend built on `UNUserNotificationCenter` (`UserNotifications.framework`)
//! and `UIApplication` (`UIKit.framework`).
//!
//! Mirrors `mac.rs` using `objc2` and `block2` directly with zero extra crate dependencies:
//! - Only a bundled `.app` with a non-empty bundle identifier reports [`bundled`] = `true`; bare
//!   test binaries return `false` so `currentNotificationCenter` never throws.
//! - `prepare` or `on_click` installs `RuneIosNotificationDelegate` (idempotently, retained for
//!   the process lifetime because `UNUserNotificationCenter.delegate` is weak). Call `prepare` (or
//!   `on_click`) before `App::run` so the delegate is registered before
//!   `application:didFinishLaunchingWithOptions:` returns, capturing cold-launch taps even on
//!   scene-based iOS 13+ apps whose `on_click` callback is installed later inside `on_ready`.
//! - Any tap arriving before `on_click` is installed is buffered in FIFO order (with bounded
//!   capacity and response timestamp deduplication) and drained as soon as `on_click` runs.
//! - `set_badge` uses `UNUserNotificationCenter.setBadgeCount:withCompletionHandler:` on iOS 16+
//!   and falls back to `UIApplication.sharedApplication.applicationIconBadgeNumber` on the main
//!   thread on iOS 15.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::sync::{Mutex, Once, OnceLock};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};

use super::ios_format::{
    self, ACTIONS_MAX, AUTH_OPTIONS, BadgeStrategy, CATEGORIES_MAX, CategoryRing,
};
use super::{Action, Click, Notification, Permission};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

unsafe extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(
        queue: *const u8,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

pub(super) fn bundled() -> bool {
    // SAFETY: `NSBundle.mainBundle`, `bundleIdentifier`, and `bundlePath` are thread-safe
    // Foundation getters; `string` checks for null before messaging.
    objc2::rc::autoreleasepool(|_| unsafe {
        let Some(bundle_cls) = AnyClass::get(c"NSBundle") else {
            return false;
        };
        let bundle: *mut AnyObject = msg_send![bundle_cls, mainBundle];
        if bundle.is_null() {
            return false;
        }
        let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
        let path: *mut AnyObject = msg_send![bundle, bundlePath];
        ios_format::is_bundled(string(id).as_deref(), string(path).as_deref())
    })
}

unsafe fn center() -> *mut AnyObject {
    // SAFETY: callers gate on `bundled()`, so `currentNotificationCenter` returns the app's
    // singleton `UNUserNotificationCenter` without throwing `NSInternalInconsistencyException`.
    unsafe { msg_send![class!(UNUserNotificationCenter), currentNotificationCenter] }
}

unsafe fn ns(s: &str) -> *mut AnyObject {
    let clean = ios_format::strip_interior_nuls(s);
    let c = CString::new(clean.as_ref()).unwrap_or_default();
    // SAFETY: `c` is a NUL-terminated UTF-8 C string that outlives the call; caller holds an
    // autorelease pool for the returned autoreleased `NSString`.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

unsafe fn string(s: *mut AnyObject) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: caller guarantees non-null `s` is a live `NSString`; `UTF8String` returns a
    // NUL-terminated UTF-8 buffer valid for `s`'s lifetime (or null).
    let utf8: *const c_char = unsafe { msg_send![s, UTF8String] };
    // SAFETY: `utf8` is checked non-null and points to a NUL-terminated C string owned by `s`.
    (!utf8.is_null()).then(|| unsafe { CStr::from_ptr(utf8) }.to_string_lossy().into_owned())
}

unsafe fn request_authorization_with_options(
    center: *mut AnyObject,
    options: usize,
    done: &Block<dyn Fn(Bool, *mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` and a valid ObjC completion block
    // matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        let _: () =
            msg_send![center, requestAuthorizationWithOptions: options, completionHandler: done];
    }
}

unsafe fn get_notification_settings(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` and a valid ObjC completion block
    // matching `getNotificationSettingsWithCompletionHandler:`.
    unsafe {
        let _: () = msg_send![center, getNotificationSettingsWithCompletionHandler: done];
    }
}

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    // SAFETY: `permission` is gated on `bundled()`, so `center()` returns the app's singleton
    // `UNUserNotificationCenter` without throwing.
    unsafe { permission_on(center(), cb) };
}

unsafe fn permission_on(center: *mut AnyObject, cb: impl FnOnce(Permission) + Send + 'static) {
    if center.is_null() {
        cb(Permission::Unavailable);
        return;
    }
    let cb = Mutex::new(Some(cb));
    let done = RcBlock::new(move |settings: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = if settings.is_null() {
                Permission::Unavailable
            } else {
                // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationSettings` whose
                // `authorizationStatus` returns `UNAuthorizationStatus` (`NSInteger`).
                let raw: isize = unsafe { msg_send![settings, authorizationStatus] };
                super::permission_from_un_authorization_status(raw)
            };
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(status);
            }
        });
    });
    // SAFETY: `center` is non-null and live; `&done` is a valid ObjC completion block copied by
    // the notification center.
    unsafe {
        get_notification_settings(center, &done);
    }
}

pub(super) fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    // SAFETY: `request_permission` is gated on `bundled()`, so `center()` returns the app's
    // singleton `UNUserNotificationCenter` without throwing.
    unsafe { request_permission_on(center(), cb) };
}

unsafe fn request_permission_on(
    center: *mut AnyObject,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    if center.is_null() {
        cb(Permission::Unavailable);
        return;
    }
    let cb = Mutex::new(Some(cb));
    let done = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = ios_format::permission_from_grant(granted.as_bool());
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(status);
            }
        });
    });
    // SAFETY: `center` is non-null and live; `&done` is a valid ObjC completion block copied by
    // the notification center.
    unsafe {
        request_authorization_with_options(center, AUTH_OPTIONS, &done);
    }
}

pub(super) fn post(n: Notification) {
    // SAFETY: `post` is gated on `bundled()`, and `add` runs inside its own autorelease pool.
    unsafe { post_on(center(), n, add) };
}

unsafe fn post_on(center: *mut AnyObject, n: Notification, add_fn: unsafe fn(&Notification)) {
    if center.is_null() {
        return;
    }
    let options = ios_format::auth_options(n.sound);
    let done = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
        super::caught("a notification post callback", (), || {
            if granted.as_bool() {
                // SAFETY: caller guarantees `add_fn` is valid when authorization is granted.
                unsafe { add_fn(&n) };
            }
        });
    });
    // SAFETY: `center` is non-null and live; `&done` is a valid ObjC completion block copied by
    // the notification center.
    unsafe {
        request_authorization_with_options(center, options, &done);
    }
}

unsafe fn add(n: &Notification) {
    // SAFETY: invoked inside an autorelease pool for a bundled app; every Foundation and
    // `UNUserNotificationCenter` message matches its Objective-C selector and signature.
    objc2::rc::autoreleasepool(|_| unsafe {
        let content: Retained<AnyObject> = msg_send![class!(UNMutableNotificationContent), new];
        let content_ptr = Retained::as_ptr(&content).cast_mut();
        let _: () = msg_send![content_ptr, setTitle: ns(&n.title)];
        let _: () = msg_send![content_ptr, setBody: ns(&n.body)];
        let _: () = msg_send![content_ptr, setUserInfo: dictionary(&n.info)];
        if n.sound {
            let sound: *mut AnyObject = msg_send![class!(UNNotificationSound), defaultSound];
            let _: () = msg_send![content_ptr, setSound: sound];
        }
        if let Some(category) = category(&n.actions) {
            let _: () = msg_send![content_ptr, setCategoryIdentifier: ns(&category)];
        }
        let request: *mut AnyObject = msg_send![
            class!(UNNotificationRequest),
            requestWithIdentifier: ns(&n.id),
            content: content_ptr,
            trigger: ptr::null::<AnyObject>()
        ];
        let _: () = msg_send![
            center(),
            addNotificationRequest: request,
            withCompletionHandler: ptr::null::<Block<dyn Fn(*mut AnyObject)>>()
        ];
    });
}

/// A registered `UNNotificationCategory`, retained for the process while in [`categories`].
struct Kept(Retained<AnyObject>);

// SAFETY: `UNNotificationCategory` is immutable once created and is only handed to
// `UNUserNotificationCenter.setNotificationCategories:` (documented as thread-safe) under the
// `CATEGORIES` mutex; the center retains its own copy.
unsafe impl Send for Kept {}

fn categories() -> &'static Mutex<CategoryRing<Kept>> {
    static CATEGORIES: OnceLock<Mutex<CategoryRing<Kept>>> = OnceLock::new();
    CATEGORIES.get_or_init(|| Mutex::new(CategoryRing::new(CATEGORIES_MAX)))
}

unsafe fn category(actions: &[Action]) -> Option<String> {
    let id = ios_format::category_id(actions)?;
    let mut kept = categories().lock().unwrap_or_else(|e| e.into_inner());
    if kept.contains(&id) {
        return Some(id);
    }
    // SAFETY: called from `add` inside an autorelease pool for a bundled app; `made` and `all`
    // hold live Objective-C pointers across `arrayWithObjects:count:` and `setWithObjects:count:`.
    unsafe {
        let made: Vec<*mut AnyObject> = actions
            .iter()
            .take(ACTIONS_MAX)
            .map(|a| match a {
                Action::Button { id, label } => msg_send![
                    class!(UNNotificationAction),
                    actionWithIdentifier: ns(id),
                    title: ns(label),
                    options: 0usize
                ],
                Action::Reply { id, placeholder, label } => msg_send![
                    class!(UNTextInputNotificationAction),
                    actionWithIdentifier: ns(id),
                    title: ns(label),
                    options: 0usize,
                    textInputButtonTitle: ns(label),
                    textInputPlaceholder: ns(placeholder)
                ],
            })
            .collect();
        let array: *mut AnyObject =
            msg_send![class!(NSArray), arrayWithObjects: made.as_ptr(), count: made.len()];
        let empty: *mut AnyObject = msg_send![class!(NSArray), array];
        let category: Retained<AnyObject> = msg_send![
            class!(UNNotificationCategory),
            categoryWithIdentifier: ns(&id),
            actions: array,
            intentIdentifiers: empty,
            options: 0usize
        ];
        if kept.insert(id.clone(), Kept(category)) {
            let all: Vec<*mut AnyObject> =
                kept.values().map(|k| Retained::as_ptr(&k.0).cast_mut()).collect();
            let set: *mut AnyObject =
                msg_send![class!(NSSet), setWithObjects: all.as_ptr(), count: all.len()];
            let _: () = msg_send![center(), setNotificationCategories: set];
        }
    }
    Some(id)
}

unsafe fn dictionary(info: &[(String, String)]) -> *mut AnyObject {
    // SAFETY: caller holds an autorelease pool; returns an empty `NSDictionary` without forming a
    // pointer from an empty `Vec`, or passes `info.len()` live `NSString` keys and values.
    unsafe {
        if info.is_empty() {
            return msg_send![class!(NSDictionary), dictionary];
        }
        let keys: Vec<*mut AnyObject> = info.iter().map(|(k, _)| ns(k)).collect();
        let values: Vec<*mut AnyObject> = info.iter().map(|(_, v)| ns(v)).collect();
        msg_send![
            class!(NSDictionary),
            dictionaryWithObjects: values.as_ptr(),
            forKeys: keys.as_ptr(),
            count: info.len()
        ]
    }
}

pub(super) fn remove(ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    // SAFETY: gated on `bundled()` and wrapped in an autorelease pool; `items` holds `ids.len()`
    // live `NSString` pointers for `arrayWithObjects:count:`.
    objc2::rc::autoreleasepool(|_| unsafe {
        let items: Vec<*mut AnyObject> = ids.iter().map(|id| ns(id)).collect();
        let array: *mut AnyObject =
            msg_send![class!(NSArray), arrayWithObjects: items.as_ptr(), count: items.len()];
        let center = center();
        let _: () = msg_send![center, removeDeliveredNotificationsWithIdentifiers: array];
        let _: () = msg_send![center, removePendingNotificationRequestsWithIdentifiers: array];
    });
}

/// Extracts a [`Click`] and optional response deduplication key from a `UNNotificationResponse`.
/// Returns `None` for dismiss actions or malformed null responses.
unsafe fn click_and_key(response: *mut AnyObject) -> Option<(Click, Option<String>)> {
    if response.is_null() {
        return None;
    }
    // SAFETY: caller passes a live `UNNotificationResponse` inside an autorelease pool; every
    // intermediate pointer is checked for null and `isKindOfClass:` guards `NSString` /
    // `UNTextInputNotificationResponse` accesses.
    unsafe {
        let notification: *mut AnyObject = msg_send![response, notification];
        if notification.is_null() {
            return None;
        }
        let request: *mut AnyObject = msg_send![notification, request];
        if request.is_null() {
            return None;
        }
        let id = string(msg_send![request, identifier]).unwrap_or_default();
        let date_secs: Option<f64> = {
            let has_date: bool = msg_send![notification, respondsToSelector: sel!(date)];
            if has_date {
                let date: *mut AnyObject = msg_send![notification, date];
                if date.is_null() {
                    None
                } else {
                    let t: f64 = msg_send![date, timeIntervalSinceReferenceDate];
                    Some(t)
                }
            } else {
                None
            }
        };
        let content: *mut AnyObject = msg_send![request, content];
        let info: *mut AnyObject =
            if content.is_null() { ptr::null_mut() } else { msg_send![content, userInfo] };
        let mut pairs = Vec::new();
        if !info.is_null() {
            let keys: *mut AnyObject = msg_send![info, allKeys];
            if !keys.is_null() {
                let n: usize = msg_send![keys, count];
                let str_cls = class!(NSString);
                for i in 0..n {
                    let key: *mut AnyObject = msg_send![keys, objectAtIndex: i];
                    if key.is_null() {
                        continue;
                    }
                    let key_is_str: bool = msg_send![key, isKindOfClass: str_cls];
                    if !key_is_str {
                        continue;
                    }
                    let value: *mut AnyObject = msg_send![info, objectForKey: key];
                    if value.is_null() {
                        continue;
                    }
                    let val_is_str: bool = msg_send![value, isKindOfClass: str_cls];
                    if val_is_str {
                        pairs.push((
                            string(key).unwrap_or_default(),
                            string(value).unwrap_or_default(),
                        ));
                    }
                }
            }
        }
        let action = string(msg_send![response, actionIdentifier]);
        let user_text = if action.as_deref().is_some_and(ios_format::is_custom_action) {
            AnyClass::get(c"UNTextInputNotificationResponse").and_then(|text_cls| {
                let typed: bool = msg_send![response, isKindOfClass: text_cls];
                if typed { string(msg_send![response, userText]) } else { None }
            })
        } else {
            None
        };
        let click = ios_format::build_click(id, pairs, action.as_deref(), user_text)?;
        let dedup_key = ios_format::response_dedup_key(&click.id, click.action(), date_secs);
        Some((click, dedup_key))
    }
}

extern "C" fn did_receive(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    response: *mut AnyObject,
    done: &Block<dyn Fn()>,
) {
    // Always invoke `done` even if parsing or the user's handler panics; iOS penalizes or kills
    // apps that abandon a notification response completion handler.
    super::caught("a notification callback", (), || {
        // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationResponse` (or null in
        // synthetic calls); `click_and_key` checks null and runs inside this autorelease pool.
        let parsed = objc2::rc::autoreleasepool(|_| unsafe { click_and_key(response) });
        if let Some((click, dedup_key)) = parsed {
            super::deliver_or_buffer(click, dedup_key);
        }
    });
    done.call(());
}

extern "C" fn will_present(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    notification: *mut AnyObject,
    done: &Block<dyn Fn(usize)>,
) {
    let (has_sound, has_badge) =
        super::caught("a notification presentation callback", (false, false), || {
            // SAFETY: `UNUserNotificationCenter` passes a live `UNNotification` (or null in
            // synthetic calls); every pointer is checked for null before messaging.
            unsafe {
                if notification.is_null() {
                    return (false, false);
                }
                let request: *mut AnyObject = msg_send![notification, request];
                if request.is_null() {
                    return (false, false);
                }
                let content: *mut AnyObject = msg_send![request, content];
                if content.is_null() {
                    return (false, false);
                }
                let sound: *mut AnyObject = msg_send![content, sound];
                let badge: *mut AnyObject = msg_send![content, badge];
                (!sound.is_null(), !badge.is_null())
            }
        });
    done.call((ios_format::presentation_options(has_sound, has_badge),));
}

fn delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneIosNotificationDelegate";
        if let Some(c) = AnyClass::get(NAME) {
            return c;
        }
        let Some(mut b) = ClassBuilder::new(NAME, class!(NSObject)) else {
            return AnyClass::get(NAME).unwrap_or_else(|| class!(NSObject));
        };
        if let Some(p) = AnyProtocol::get(c"UNUserNotificationCenterDelegate") {
            b.add_protocol(p);
        }
        // SAFETY: both `did_receive` and `will_present` match the Objective-C ABI and parameter
        // types of `UNUserNotificationCenterDelegate`'s optional selectors.
        unsafe {
            b.add_method(
                sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
                did_receive as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
                will_present as extern "C" fn(_, _, _, _, _),
            );
        }
        b.register()
    })
}

pub(super) fn install_delegate() {
    static DELEGATE: Once = Once::new();
    // SAFETY: `install_delegate` is gated on `bundled()`; `new` allocates a retained delegate
    // kept alive for the process lifetime because `UNUserNotificationCenter` holds its delegate
    // weakly.
    DELEGATE.call_once(|| unsafe {
        let delegate: *mut AnyObject = msg_send![delegate_class(), new];
        if !delegate.is_null() {
            let _: () = msg_send![center(), setDelegate: delegate];
        }
    });
}

pub(super) fn set_badge(count: u32) -> bool {
    if !bundled() {
        return false;
    }
    // SAFETY: gated on `bundled()`, so `center()` returns the app's singleton
    // `UNUserNotificationCenter` without throwing.
    objc2::rc::autoreleasepool(|_| unsafe { set_badge_on(center(), count) })
}

unsafe fn set_badge_on(center: *mut AnyObject, count: u32) -> bool {
    if center.is_null() {
        return false;
    }
    let ns_count = ios_format::badge_count_to_nsinteger(count);
    // SAFETY: `center` is a live `UNUserNotificationCenter`, and `NSThread.isMainThread` is
    // thread-safe.
    let (supports_un, is_main): (bool, bool) = unsafe {
        let supports: bool =
            msg_send![center, respondsToSelector: sel!(setBadgeCount:withCompletionHandler:)];
        let main: bool = msg_send![class!(NSThread), isMainThread];
        (supports, main)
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
    super::caught("an iOS badge callback", (), || {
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
    let Some(app_cls) = AnyClass::get(c"UIApplication") else {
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

pub(super) fn app_focused() -> bool {
    if !bundled() {
        return false;
    }
    // SAFETY: `NSThread.isMainThread` is thread-safe; `UIApplication.sharedApplication` and
    // `applicationState` are only queried on UIKit's main thread.
    unsafe {
        let is_main: bool = msg_send![class!(NSThread), isMainThread];
        if !is_main {
            return false;
        }
        let Some(app_cls) = AnyClass::get(c"UIApplication") else {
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
