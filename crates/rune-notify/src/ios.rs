//! iOS notification backend built on `UNUserNotificationCenter` (`UserNotifications.framework`)
//! and `UIApplication` (`UIKit.framework`).
//!
//! Mirrors `mac.rs` using `rune-objc` directly with zero extra crate dependencies:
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

use std::ffi::{CStr, CString, c_char};
use std::ptr;
use std::sync::{Mutex, OnceLock};

use rune_objc::{
    AnyObject, BOOL, Block, RcBlock, Retained, autoreleasepool, class, from_objc_bool,
    lookup_class, msg_send, sel,
};

use super::ios_format::{self, ACTIONS_MAX, CATEGORIES_MAX, CategoryRing};
use super::{Action, Notification, Permission, PermissionOptions};

mod badge;
mod delegate;
mod delivered;
mod settings;

pub(super) use self::badge::{app_focused, set_badge};
pub(super) use self::delegate::install_delegate;
pub(super) use self::delivered::{delivered, remove_group};
pub(super) use self::settings::open_settings;

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {}

pub(super) fn bundled() -> bool {
    // SAFETY: `NSBundle.mainBundle`, `bundleIdentifier`, and `bundlePath` are thread-safe
    // Foundation getters; `string` checks for null before messaging.
    autoreleasepool(|| unsafe {
        let Some(bundle_cls) = lookup_class(c"NSBundle") else {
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
    done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` and a valid ObjC completion block
    // matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        let _: () = msg_send![
            center,
            requestAuthorizationWithOptions: options,
            completionHandler: done.as_ptr()
        ];
    }
}

unsafe fn get_notification_settings(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` and a valid ObjC completion block
    // matching `getNotificationSettingsWithCompletionHandler:`.
    unsafe {
        let _: () =
            msg_send![center, getNotificationSettingsWithCompletionHandler: done.as_ptr()];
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
    // Box so over-aligned captures stay within `rune-objc`'s 16-byte block alignment limit.
    let cb = Mutex::new(Some(Box::new(cb)));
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

pub(super) fn request_permission(
    options: PermissionOptions,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    if !crate::available() {
        cb(Permission::Unavailable);
        return;
    }
    // SAFETY: `request_permission` is gated on `crate::available()` (`bundled()`), so `center()`
    // returns the app's singleton `UNUserNotificationCenter` without throwing.
    unsafe { request_permission_on(center(), options, cb) };
}

unsafe fn request_permission_on(
    center: *mut AnyObject,
    options: PermissionOptions,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    if center.is_null() {
        cb(Permission::Unavailable);
        return;
    }
    let auth = ios_format::auth_options(options.has_sound());
    // Box so over-aligned captures stay within `rune-objc`'s 16-byte block alignment limit.
    let cb = Mutex::new(Some(Box::new(cb)));
    let done = RcBlock::new(move |granted: BOOL, _error: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = ios_format::permission_from_grant(from_objc_bool(granted));
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(status);
            }
        });
    });
    // SAFETY: `center` is non-null and live; `&done` is a valid ObjC completion block copied by
    // the notification center.
    unsafe {
        request_authorization_with_options(center, auth, &done);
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
    let done = RcBlock::new(move |granted: BOOL, _error: *mut AnyObject| {
        super::caught("a notification post callback", (), || {
            if from_objc_bool(granted) {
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
    autoreleasepool(|| unsafe {
        let content_raw: *mut AnyObject = msg_send![class!(UNMutableNotificationContent), new];
        let content = Retained::from_retained(content_raw)
            .expect("UNMutableNotificationContent new returned NULL");
        let content_ptr = content.as_ptr();
        let _: () = msg_send![content_ptr, setTitle: ns(&n.title)];
        let _: () = msg_send![content_ptr, setBody: ns(&n.body)];
        let _: () = msg_send![content_ptr, setUserInfo: dictionary(&n.info)];
        if n.sound {
            let sound: *mut AnyObject = msg_send![class!(UNNotificationSound), defaultSound];
            let _: () = msg_send![content_ptr, setSound: sound];
        }
        if let Some(group) = &n.group {
            let _: () = msg_send![content_ptr, setThreadIdentifier: ns(group)];
        }
        let supports_interruption: BOOL =
            msg_send![content_ptr, respondsToSelector: sel!(setInterruptionLevel:)];
        if from_objc_bool(supports_interruption) {
            let level = super::model::un_interruption_level(n.urgency);
            let _: () = msg_send![content_ptr, setInterruptionLevel: level];
        }
        if let Some(category) = category(&n.actions) {
            let _: () = msg_send![content_ptr, setCategoryIdentifier: ns(&category)];
        }
        crate::apple_media::attach_images(content_ptr, n);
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
    crate::apple_media::schedule_expiry(&n.id, n.expires_after, remove);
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
        let category_raw: *mut AnyObject = msg_send![
            class!(UNNotificationCategory),
            categoryWithIdentifier: ns(&id),
            actions: array,
            intentIdentifiers: empty,
            options: 0usize
        ];
        let category = Retained::retain_raw(category_raw)
            .expect("UNNotificationCategory returned NULL");
        if kept.insert(id.clone(), Kept(category)) {
            let all: Vec<*mut AnyObject> = kept.values().map(|k| k.0.as_ptr()).collect();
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
    crate::apple_media::cancel_expiry(ids);
    // SAFETY: gated on `bundled()` and wrapped in an autorelease pool; `items` holds `ids.len()`
    // live `NSString` pointers for `arrayWithObjects:count:`.
    autoreleasepool(|| unsafe {
        let items: Vec<*mut AnyObject> = ids.iter().map(|id| ns(id)).collect();
        let array: *mut AnyObject =
            msg_send![class!(NSArray), arrayWithObjects: items.as_ptr(), count: items.len()];
        let center = center();
        let _: () = msg_send![center, removeDeliveredNotificationsWithIdentifiers: array];
        let _: () = msg_send![center, removePendingNotificationRequestsWithIdentifiers: array];
    });
}
