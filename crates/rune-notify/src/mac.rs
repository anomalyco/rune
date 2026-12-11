//! `UNUserNotificationCenter`. macOS only shows notifications for a bundled, signed app, so
//! outside one (`cargo run`, tests) nothing posts. The first post asks the person for
//! permission; until they allow it, posts are dropped. A notification's buttons and text box are a
//! category of its own (one per set of actions, registered with the center before the post); a
//! press comes back as the click, with the action and the words typed, without the app coming
//! forward (the actions don't ask for the foreground).

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use super::dispatch::PendingGenerations;
use super::{Action, Click, Notification, Permission};
use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

// UNAuthorizationOptionBadge | UNAuthorizationOptionAlert: banners and Dock icon badges.
// Notifications themselves never set `content.badge`; including the badge option keeps macOS from
// suppressing `NSDockTile.badgeLabel` (`WindowHandle::set_taskbar`) and exposes the "Badge
// application icon" toggle in System Settings. UNAuthorizationOptionSound is added only when a
// notification opts in via `Notification::sound(true)`.
const AUTH_OPTIONS: usize = (1 << 0) | (1 << 2);
const AUTH_SOUND: usize = 1 << 1;
// UNNotificationPresentationOptionList | Banner: shown even while the app is in front.
const PRESENT_LIST_BANNER: usize = (1 << 3) | (1 << 4);
const PRESENT_SOUND: usize = 1 << 1;

pub(super) fn auth_options(sound: bool) -> usize {
    if sound { AUTH_OPTIONS | AUTH_SOUND } else { AUTH_OPTIONS }
}

pub(super) fn bundled() -> bool {
    // SAFETY: `NSBundle.mainBundle`, `bundleIdentifier`, and `bundlePath` are thread-safe
    // Foundation getters; `string` checks for null.
    unsafe {
        let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
        let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
        let path: *mut AnyObject = msg_send![bundle, bundlePath];
        !id.is_null() && string(path).is_some_and(|p| p.ends_with(".app"))
    }
}

unsafe fn center() -> *mut AnyObject {
    // SAFETY: callers gate on `bundled()`, so `currentNotificationCenter` returns the app's
    // singleton `UNUserNotificationCenter` without throwing.
    unsafe { msg_send![class!(UNUserNotificationCenter), currentNotificationCenter] }
}

pub(super) unsafe fn ns(s: &str) -> *mut AnyObject {
    let c = if s.as_bytes().contains(&0) {
        std::ffi::CString::new(s.replace('\0', ""))
    } else {
        std::ffi::CString::new(s)
    }
    .unwrap_or_default();
    // SAFETY: `c` is a NUL-terminated UTF-8 C string that outlives the call; caller holds an
    // autorelease pool for the returned autoreleased `NSString`.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

pub(super) unsafe fn string(s: *mut AnyObject) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: caller guarantees non-null `s` is a live `NSString`; `UTF8String` returns a
    // NUL-terminated buffer valid for `s`'s lifetime (or null).
    let utf8: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
    // SAFETY: `utf8` is checked non-null and points to a NUL-terminated C string owned by `s`.
    (!utf8.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(utf8) }.to_string_lossy().into_owned())
}

pub(super) unsafe fn request_authorization(center: *mut AnyObject, done: &Block<dyn Fn(Bool, *mut AnyObject)>) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe { request_authorization_with_options(center, AUTH_OPTIONS, done) }
}

pub(super) unsafe fn request_authorization_with_options(
    center: *mut AnyObject,
    options: usize,
    done: &Block<dyn Fn(Bool, *mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        let _: () = msg_send![center, requestAuthorizationWithOptions: options, completionHandler: done];
    }
}

pub(super) unsafe fn get_notification_settings(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `getNotificationSettingsWithCompletionHandler:`.
    unsafe {
        let _: () = msg_send![center, getNotificationSettingsWithCompletionHandler: done];
    }
}

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    // SAFETY: `permission` is gated on `bundled()`, so `center()` returns the app's singleton
    // `UNUserNotificationCenter` without throwing.
    unsafe { permission_on(center(), cb) };
}

pub(super) unsafe fn permission_on(
    center: *mut AnyObject,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    let cb = std::sync::Mutex::new(Some(cb));
    let done = RcBlock::new(move |settings: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = if settings.is_null() {
                Permission::Unavailable
            } else {
                // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationSettings` (or
                // test stand-in) whose `authorizationStatus` returns `UNAuthorizationStatus`.
                let raw: isize = unsafe { msg_send![settings, authorizationStatus] };
                super::permission_from_un_authorization_status(raw)
            };
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(status);
            }
        });
    });
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // `&done` is a valid ObjC completion block copied by the center.
    unsafe {
        get_notification_settings(center, &done);
    }
}

pub(super) fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    // SAFETY: `request_permission` is gated on `bundled()`, so `center()` returns the app's
    // singleton `UNUserNotificationCenter` without throwing.
    unsafe { request_permission_on(center(), cb) };
}

pub(super) unsafe fn request_permission_on(
    center: *mut AnyObject,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    let cb = std::sync::Mutex::new(Some(cb));
    let done = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = if granted.as_bool() {
                Permission::Allowed
            } else {
                Permission::Denied
            };
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(status);
            }
        });
    });
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // `&done` is a valid ObjC completion block copied by the center.
    unsafe {
        request_authorization(center, &done);
    }
}

/// Tracks the latest in-flight post generation per notification identifier and serializes
/// `post_on` submissions with `remove_on`, so a `remove(id)` or newer `post(id)` racing with
/// `requestAuthorizationWithOptions:completionHandler:` never lets a stale
/// `addNotificationRequest:` land after `remove` has already cleared the center.
///
/// Lock order is strictly `pending_posts` -> `categories`; `UNUserNotificationCenter` calls are
/// async XPC and never re-enter `pending_posts`.
fn pending_posts() -> &'static Mutex<PendingGenerations> {
    static PENDING: OnceLock<Mutex<PendingGenerations>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(PendingGenerations::default()))
}

pub(super) fn post(n: Notification) {
    // SAFETY: `post` is gated on `bundled()`, and `add` runs inside its own autorelease pool.
    unsafe { post_on(center(), n, add) };
}

unsafe fn post_on(center: *mut AnyObject, n: Notification, add_fn: unsafe fn(&Notification)) {
    let options = auth_options(n.sound);
    let seq = pending_posts().lock().unwrap_or_else(|e| e.into_inner()).post(&n.id);
    let done = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
        super::caught("a notification post callback", (), || {
            // Hold `pending_posts` across both `complete` and `add_fn` so a concurrent `remove`
            // cannot clear the center between checking `complete` and submitting
            // `addNotificationRequest:`. Panics inside `add_fn` drop this guard inside `caught`,
            // and callers recover cleanly via `into_inner()`.
            let mut pending = pending_posts().lock().unwrap_or_else(|e| e.into_inner());
            let current = pending.complete(&n.id, seq);
            if granted.as_bool() && current {
                // SAFETY: caller guarantees `add_fn` is valid when authorization is granted.
                unsafe { add_fn(&n) };
            }
            drop(pending);
        });
    });
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // `&done` is a valid ObjC block copied by the center.
    unsafe {
        request_authorization_with_options(center, options, &done);
    }
}

unsafe fn add(n: &Notification) {
    // SAFETY: invoked inside an autorelease pool for a bundled app; every Foundation and
    // `UNUserNotificationCenter` message matches its selector and signature.
    objc2::rc::autoreleasepool(|_| unsafe {
        let content: Retained<AnyObject> = msg_send![class!(UNMutableNotificationContent), new];
        let content = Retained::as_ptr(&content).cast_mut();
        let _: () = msg_send![content, setTitle: ns(&n.title)];
        let _: () = msg_send![content, setBody: ns(&n.body)];
        let _: () = msg_send![content, setUserInfo: dictionary(&n.info)];
        if n.sound {
            let sound: *mut AnyObject = msg_send![class!(UNNotificationSound), defaultSound];
            let _: () = msg_send![content, setSound: sound];
        }
        if let Some(category) = category(&n.actions) {
            let _: () = msg_send![content, setCategoryIdentifier: ns(&category)];
        }
        let request: *mut AnyObject = msg_send![
            class!(UNNotificationRequest),
            requestWithIdentifier: ns(&n.id),
            content: content,
            trigger: std::ptr::null::<AnyObject>()
        ];
        let _: () = msg_send![center(), addNotificationRequest: request, withCompletionHandler: std::ptr::null::<Block<dyn Fn(*mut AnyObject)>>()];
    });
}

/// How many categories this process keeps. The center holds one set, replaced whole, so every
/// category made this run is sent again with each new one; past this many the oldest goes, and a
/// notification still in Notification Center whose actions were evicted keeps its title and body
/// without its buttons.
const CATEGORIES_MAX: usize = 64;

/// A registered `UNNotificationCategory`, kept for the process.
struct Kept(Retained<AnyObject>);

// SAFETY: the object is immutable once made, and it is only messaged by the center's
// `setNotificationCategories:` (documented as thread-safe) under this table's lock; the center's
// set holds its own reference, so dropping ours on any thread only hands back a reference.
unsafe impl Send for Kept {}

/// The categories registered this run, by identifier: the center keeps one set, replaced whole, so
/// it is process-wide rather than per thread (`add` runs on the center's own completion queues).
fn categories() -> &'static Mutex<VecDeque<(String, Kept)>> {
    static CATEGORIES: OnceLock<Mutex<VecDeque<(String, Kept)>>> = OnceLock::new();
    CATEGORIES.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// The category for `actions` (made and registered the first time): None without actions.
unsafe fn category(actions: &[Action]) -> Option<String> {
    if actions.is_empty() {
        return None;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{actions:?}").hash(&mut h);
    let id = format!("rune.{:016x}", h.finish());
    // Held across making the category and the center's update: the set is replaced whole, so two
    // threads adding at once would otherwise each send a set without the other's category.
    let mut kept = categories().lock().unwrap_or_else(|e| e.into_inner());
    if kept.iter().any(|(k, _)| *k == id) {
        return Some(id);
    }
    // SAFETY: called from `add` inside an autorelease pool for a bundled app; `made` and `all`
    // stay live for `arrayWithObjects:count:` / `setWithObjects:count:`, and `kept` retains every
    // `UNNotificationCategory` object this process made.
    unsafe {
        let made: Vec<*mut AnyObject> = actions.iter().take(10).map(|a| match a {
            // Options 0: no foreground, no authentication, not destructive.
            Action::Button { id, label } => msg_send![class!(UNNotificationAction), actionWithIdentifier: ns(id), title: ns(label), options: 0usize],
            Action::Reply { id, placeholder, label } => msg_send![class!(UNTextInputNotificationAction), actionWithIdentifier: ns(id), title: ns(label), options: 0usize, textInputButtonTitle: ns(label), textInputPlaceholder: ns(placeholder)],
        }).collect();
        let array: *mut AnyObject = msg_send![class!(NSArray), arrayWithObjects: made.as_ptr(), count: made.len()];
        let empty: *mut AnyObject = msg_send![class!(NSArray), array];
        let category: Retained<AnyObject> = msg_send![class!(UNNotificationCategory), categoryWithIdentifier: ns(&id), actions: array, intentIdentifiers: empty, options: 0usize];
        if kept.len() >= CATEGORIES_MAX {
            kept.pop_front();
        }
        kept.push_back((id.clone(), Kept(category)));
        let all: Vec<*mut AnyObject> = kept.iter().map(|(_, k)| Retained::as_ptr(&k.0).cast_mut()).collect();
        let set: *mut AnyObject = msg_send![class!(NSSet), setWithObjects: all.as_ptr(), count: all.len()];
        let _: () = msg_send![center(), setNotificationCategories: set];
    }
    Some(id)
}

pub(super) unsafe fn dictionary(info: &[(String, String)]) -> *mut AnyObject {
    // SAFETY: caller holds an autorelease pool; `keys` and `values` both hold `info.len()` live
    // `NSString` pointers for `dictionaryWithObjects:forKeys:count:`.
    unsafe {
        let keys: Vec<*mut AnyObject> = info.iter().map(|(k, _)| ns(k)).collect();
        let values: Vec<*mut AnyObject> = info.iter().map(|(_, v)| ns(v)).collect();
        msg_send![class!(NSDictionary), dictionaryWithObjects: values.as_ptr(), forKeys: keys.as_ptr(), count: info.len()]
    }
}

pub(super) fn remove(ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    // SAFETY: `remove` is gated on `bundled()`, so `center()` returns the app's singleton
    // `UNUserNotificationCenter` without throwing.
    unsafe { remove_on(center(), ids) };
}

unsafe fn remove_on(center: *mut AnyObject, ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    // Hold `pending_posts` across both cancelling in-flight generations and issuing the center's
    // removal calls so a concurrent `post_on` completion cannot submit `addNotificationRequest:`
    // after `remove` has already cleared the center.
    let mut pending = pending_posts().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        pending.remove(id);
    }
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // wrapped in an autorelease pool where `items` holds `ids.len()` live `NSString` pointers for
    // `arrayWithObjects:count:`.
    objc2::rc::autoreleasepool(|_| unsafe {
        let items: Vec<*mut AnyObject> = ids.iter().map(|id| ns(id)).collect();
        let array: *mut AnyObject = msg_send![class!(NSArray), arrayWithObjects: items.as_ptr(), count: items.len()];
        let _: () = msg_send![center, removePendingNotificationRequestsWithIdentifiers: array];
        let _: () = msg_send![center, removeDeliveredNotificationsWithIdentifiers: array];
    });
    drop(pending);
}

/// The click's notification id and string user info, from a `UNNotificationResponse`.
pub(super) unsafe fn click(response: *mut AnyObject) -> Click {
    // SAFETY: caller passes a live `UNNotificationResponse` inside an autorelease pool; keys and
    // values are checked with `isKindOfClass:` before `string`, and `userText` is read only when
    // `response` is a `UNTextInputNotificationResponse`.
    unsafe {
        let notification: *mut AnyObject = msg_send![response, notification];
        let request: *mut AnyObject = msg_send![notification, request];
        let id = string(msg_send![request, identifier]).unwrap_or_default();
        let content: *mut AnyObject = msg_send![request, content];
        let info: *mut AnyObject = msg_send![content, userInfo];
        let mut pairs = Vec::new();
        if !info.is_null() {
            let keys: *mut AnyObject = msg_send![info, allKeys];
            let n: usize = msg_send![keys, count];
            for i in 0..n {
                let key: *mut AnyObject = msg_send![keys, objectAtIndex: i];
                let value: *mut AnyObject = msg_send![info, objectForKey: key];
                let is_string = |o: *mut AnyObject| -> bool { msg_send![o, isKindOfClass: class!(NSString)] };
                if is_string(key) && !value.is_null() && is_string(value) {
                    pairs.push((string(key).unwrap_or_default(), string(value).unwrap_or_default()));
                }
            }
            pairs.sort_unstable();
        }
        // A button: its identifier (not the notification's own default or dismiss action), and a
        // text box's words.
        let action = string(msg_send![response, actionIdentifier]).filter(|a| !a.starts_with("com.apple.UNNotification"));
        if let Some(action) = action {
            let typed: bool = msg_send![response, isKindOfClass: class!(UNTextInputNotificationResponse)];
            if typed && let Some(text) = string(msg_send![response, userText]) {
                pairs.push((format!("{}{action}", super::INPUT), text));
            }
            pairs.push((super::ACTION.to_owned(), action));
        }
        Click { id, info: pairs }
    }
}

pub(super) extern "C" fn did_receive(_this: *mut AnyObject, _cmd: Sel, _center: *mut AnyObject, response: *mut AnyObject, done: &Block<dyn Fn()>) {
    // The center calls this from its own queues: a panic (from `click` or from the app's handler)
    // must not unwind through this `extern "C"` frame, and the completion handler still runs.
    super::caught("a notification callback", (), || {
        // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationResponse` for this
        // callback, and `click` runs inside this autorelease pool.
        let click = objc2::rc::autoreleasepool(|_| unsafe { click(response) });
        super::deliver(click);
    });
    done.call(());
}

extern "C" fn will_present(_this: *mut AnyObject, _cmd: Sel, _center: *mut AnyObject, notification: *mut AnyObject, done: &Block<dyn Fn(usize)>) {
    // The center calls this from its own queues (and synthetic callers pass null): a panic must not
    // unwind through this `extern "C"` frame, and a notification that cannot be inspected presents
    // without sound.
    let has_sound = super::caught("a notification presentation callback", false, || {
        // SAFETY: `UNUserNotificationCenter` passes a live `UNNotification` (or null in synthetic
        // calls); each pointer is checked for null before messaging.
        unsafe {
            if notification.is_null() {
                false
            } else {
                let request: *mut AnyObject = msg_send![notification, request];
                let content: *mut AnyObject = if request.is_null() { std::ptr::null_mut() } else { msg_send![request, content] };
                let sound: *mut AnyObject = if content.is_null() { std::ptr::null_mut() } else { msg_send![content, sound] };
                !sound.is_null()
            }
        }
    });
    let options = if has_sound { PRESENT_LIST_BANNER | PRESENT_SOUND } else { PRESENT_LIST_BANNER };
    done.call((options,));
}

pub(super) fn delegate_class() -> &'static AnyClass {
    const NAME: &std::ffi::CStr = c"RuneMacNotificationDelegate";
    if let Some(c) = AnyClass::get(NAME) {
        return c;
    }
    let mut b = ClassBuilder::new(NAME, class!(NSObject)).expect("delegate class");
    if let Some(p) = AnyProtocol::get(c"UNUserNotificationCenterDelegate") {
        b.add_protocol(p);
    }
    // SAFETY: both `did_receive` and `will_present` match the Objective-C ABI and parameter types
    // of `UNUserNotificationCenterDelegate`'s selectors.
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
}

pub(super) fn install_delegate() {
    static DELEGATE: std::sync::Once = std::sync::Once::new();
    // SAFETY: `install_delegate` is gated on `bundled()`; `new` allocates a retained delegate
    // kept alive for the process because the center holds its delegate weakly.
    DELEGATE.call_once(|| unsafe {
        // The center holds its delegate weakly: this one lives as long as the process.
        let delegate: *mut AnyObject = msg_send![delegate_class(), new];
        let _: () = msg_send![center(), setDelegate: delegate];
    });
}

pub(super) fn app_focused() -> bool {
    // SAFETY: standard AppKit `NSApplication` queries (`sharedApplication`, `isActive`, `keyWindow`)
    // on the UI thread; `key` is only tested for null.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let active: bool = msg_send![app, isActive];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        active && !key.is_null()
    }
}

pub(super) fn bring_to_front() {
    // SAFETY: called on the AppKit main thread (`poll`); `objectAtIndex: 0` is guarded by `n > 0`,
    // and window messages are sent only when `w` is non-null.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let mut w: *mut AnyObject = msg_send![app, mainWindow];
        if w.is_null() {
            let windows: *mut AnyObject = msg_send![app, windows];
            let n: usize = msg_send![windows, count];
            if n > 0 {
                w = msg_send![windows, objectAtIndex: 0usize];
            }
        }
        if !w.is_null() {
            let _: () = msg_send![w, deminiaturize: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![w, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
        }
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    static UNWOUND: AtomicBool = AtomicBool::new(false);

    extern "C" fn get_settings_catching(_this: *mut AnyObject, _cmd: Sel, done: &Block<dyn Fn(*mut AnyObject)>) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            done.call((std::ptr::null_mut(),));
        }));
        if res.is_err() {
            UNWOUND.store(true, Ordering::SeqCst);
        }
    }

    extern "C" fn request_auth_catching(
        _this: *mut AnyObject,
        _cmd: Sel,
        _options: usize,
        done: &Block<dyn Fn(Bool, *mut AnyObject)>,
    ) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            done.call((Bool::YES, std::ptr::null_mut()));
        }));
        if res.is_err() {
            UNWOUND.store(true, Ordering::SeqCst);
        }
    }

    fn panic_center_class() -> &'static AnyClass {
        const NAME: &std::ffi::CStr = c"RuneMacPanicCompletionCenter";
        if let Some(cls) = AnyClass::get(NAME) {
            return cls;
        }
        let mut b = ClassBuilder::new(NAME, class!(NSObject)).expect("panic test center class");
        // SAFETY: both methods match the Objective-C ABI of UNUserNotificationCenter's selectors.
        unsafe {
            b.add_method(
                sel!(getNotificationSettingsWithCompletionHandler:),
                get_settings_catching as extern "C" fn(_, _, _),
            );
            b.add_method(
                sel!(requestAuthorizationWithOptions:completionHandler:),
                request_auth_catching as extern "C" fn(_, _, _, _),
            );
        }
        b.register()
    }

    #[test]
    fn panicking_completion_callbacks_do_not_unwind_across_objc_blocks() {
        let cls = panic_center_class();
        UNWOUND.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `getNotificationSettingsWithCompletionHandler:` and invokes the
        // block synchronously inside this autorelease pool.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            permission_on(Retained::as_ptr(&center).cast_mut(), |_| {
                panic!("permission callback panic");
            });
        });
        assert!(
            !UNWOUND.load(Ordering::SeqCst),
            "permission_on completion block unwound across ObjC FFI boundary"
        );

        UNWOUND.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            request_permission_on(Retained::as_ptr(&center).cast_mut(), |_| {
                panic!("request_permission callback panic");
            });
        });
        assert!(
            !UNWOUND.load(Ordering::SeqCst),
            "request_permission_on completion block unwound across ObjC FFI boundary"
        );

        unsafe fn panic_add(_: &Notification) {
            panic!("post add callback panic");
        }
        UNWOUND.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            post_on(
                Retained::as_ptr(&center).cast_mut(),
                Notification::new("n-panic", "Title"),
                panic_add,
            );
        });
        assert!(
            !UNWOUND.load(Ordering::SeqCst),
            "post completion block unwound across ObjC FFI boundary"
        );
    }

    #[test]
    fn post_on_skips_add_when_cancelled_or_superseded_before_auth_completes() {
        use std::sync::atomic::AtomicU8;

        const MODE_DELIVER: u8 = 0;
        const MODE_CANCEL: u8 = 1;
        const MODE_SUPERSEDE: u8 = 2;

        static MODE: AtomicU8 = AtomicU8::new(MODE_DELIVER);
        static ADD_CALLED: AtomicBool = AtomicBool::new(false);

        extern "C" fn request_auth_race(
            _this: *mut AnyObject,
            _cmd: Sel,
            _options: usize,
            done: &Block<dyn Fn(Bool, *mut AnyObject)>,
        ) {
            match MODE.load(Ordering::SeqCst) {
                MODE_CANCEL => {
                    pending_posts()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove("n-race");
                }
                MODE_SUPERSEDE => {
                    let seq = pending_posts()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .post("n-race");
                    assert_ne!(seq, 0);
                }
                _ => {}
            }
            done.call((Bool::YES, std::ptr::null_mut()));
        }

        unsafe fn record_add(_: &Notification) {
            ADD_CALLED.store(true, Ordering::SeqCst);
        }

        const NAME: &std::ffi::CStr = c"RuneMacRaceCompletionCenter";
        let cls = AnyClass::get(NAME).unwrap_or_else(|| {
            let mut b = ClassBuilder::new(NAME, class!(NSObject)).expect("race test center class");
            // SAFETY: `request_auth_race` matches `requestAuthorizationWithOptions:completionHandler:`.
            unsafe {
                b.add_method(
                    sel!(requestAuthorizationWithOptions:completionHandler:),
                    request_auth_race as extern "C" fn(_, _, _, _),
                );
            }
            b.register()
        });

        MODE.store(MODE_DELIVER, Ordering::SeqCst);
        ADD_CALLED.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            post_on(
                Retained::as_ptr(&center).cast_mut(),
                Notification::new("n-race", "Deliver"),
                record_add,
            );
        });
        assert!(ADD_CALLED.load(Ordering::SeqCst), "uncancelled post must invoke add");

        MODE.store(MODE_CANCEL, Ordering::SeqCst);
        ADD_CALLED.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            post_on(
                Retained::as_ptr(&center).cast_mut(),
                Notification::new("n-race", "Cancelled"),
                record_add,
            );
        });
        assert!(!ADD_CALLED.load(Ordering::SeqCst), "cancelled post must not invoke add");

        MODE.store(MODE_SUPERSEDE, Ordering::SeqCst);
        ADD_CALLED.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        objc2::rc::autoreleasepool(|_| unsafe {
            let center: Retained<AnyObject> = msg_send![cls, new];
            post_on(
                Retained::as_ptr(&center).cast_mut(),
                Notification::new("n-race", "Superseded"),
                record_add,
            );
        });
        assert!(!ADD_CALLED.load(Ordering::SeqCst), "superseded post must not invoke add");
        pending_posts().lock().unwrap_or_else(|e| e.into_inner()).remove("n-race");
    }

    #[test]
    fn post_on_and_remove_on_serialize_under_pending_posts_lock() {
        use std::sync::mpsc::{self, Receiver, SyncSender};
        use std::time::Duration;

        static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        static ADD_ENTERED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
        static REMOVE_STARTING_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);
        static AUTH_STARTED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
        static AUTH_GATE_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);
        static REMOVE_ENTERED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
        static HOLD_REMOVE_PENDING: AtomicBool = AtomicBool::new(false);

        fn record(event: &'static str) {
            EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(event);
        }
        fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
            slot.lock().unwrap_or_else(|e| e.into_inner()).take()
        }
        fn set<T>(slot: &Mutex<Option<T>>, value: Option<T>) {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = value;
        }
        extern "C" fn request_auth_serialize(_: *mut AnyObject, _: Sel, _: usize, done: &Block<dyn Fn(Bool, *mut AnyObject)>) {
            if let Some(tx) = take(&AUTH_STARTED_TX) { tx.send(()).expect("signal auth started"); }
            if let Some(rx) = take(&AUTH_GATE_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("remove_on must enter center removal"); }
            done.call((Bool::YES, std::ptr::null_mut()));
        }
        extern "C" fn remove_pending_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
            record("remove_pending");
            if let Some(tx) = take(&REMOVE_ENTERED_TX) { tx.send(()).expect("signal remove_pending entered"); }
            if HOLD_REMOVE_PENDING.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(25)); }
        }
        extern "C" fn remove_delivered_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
            record("remove_delivered");
        }
        unsafe fn slow_add(_: &Notification) {
            record("add_enter");
            if let Some(tx) = take(&ADD_ENTERED_TX) { tx.send(()).expect("signal add_fn entered"); }
            if let Some(rx) = take(&REMOVE_STARTING_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("remover thread must start racing"); }
            std::thread::sleep(Duration::from_millis(25));
            record("add_exit");
        }
        fn run_post(cls: &'static AnyClass, id: &str, title: &str) {
            // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
            objc2::rc::autoreleasepool(|_| unsafe {
                let c: Retained<AnyObject> = msg_send![cls, new];
                post_on(Retained::as_ptr(&c).cast_mut(), Notification::new(id, title), slow_add);
            });
        }
        fn run_remove(cls: &'static AnyClass, id: &str) {
            // SAFETY: `cls` implements both remove selectors inside this autorelease pool.
            objc2::rc::autoreleasepool(|_| unsafe {
                let c: Retained<AnyObject> = msg_send![cls, new];
                remove_on(Retained::as_ptr(&c).cast_mut(), &[id]);
            });
        }

        static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
        let cls = *CLASS.get_or_init(|| {
            const NAME: &std::ffi::CStr = c"RuneMacSerializeCenter";
            if let Some(cls) = AnyClass::get(NAME) {
                return cls;
            }
            let mut b = ClassBuilder::new(NAME, class!(NSObject)).expect("serialize test center class");
            // SAFETY: all three methods match UNUserNotificationCenter's Objective-C selector ABIs.
            unsafe {
                b.add_method(sel!(requestAuthorizationWithOptions:completionHandler:), request_auth_serialize as extern "C" fn(_, _, _, _));
                b.add_method(sel!(removePendingNotificationRequestsWithIdentifiers:), remove_pending_serialize as extern "C" fn(_, _, _));
                b.add_method(sel!(removeDeliveredNotificationsWithIdentifiers:), remove_delivered_serialize as extern "C" fn(_, _, _));
            }
            b.register()
        });

        // Case 1: `remove_on` races with an in-progress `add_fn`; it must linearize strictly AFTER `add_fn`.
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        HOLD_REMOVE_PENDING.store(false, Ordering::SeqCst);
        let (add_entered_tx, add_entered_rx) = mpsc::sync_channel::<()>(1);
        let (remove_starting_tx, remove_starting_rx) = mpsc::sync_channel::<()>(1);
        set(&ADD_ENTERED_TX, Some(add_entered_tx));
        set(&REMOVE_STARTING_RX, Some(remove_starting_rx));
        set(&AUTH_STARTED_TX, None);
        set(&AUTH_GATE_RX, None);
        set(&REMOVE_ENTERED_TX, None);

        let remover = std::thread::spawn(move || {
            add_entered_rx.recv_timeout(Duration::from_secs(5)).expect("post_on must enter add_fn");
            remove_starting_tx.send(()).expect("signal remover is calling remove_on");
            run_remove(cls, "n-serialize-race");
        });
        run_post(cls, "n-serialize-race", "In-progress");
        remover.join().expect("remover thread must not panic");
        assert_eq!(
            std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
            ["add_enter", "add_exit", "remove_pending", "remove_delivered"],
            "remove_on must linearize strictly after an in-progress add_fn finishes"
        );

        // Case 2: `remove_on` wins `pending_posts` first; `post_on` must wait and cancel before `add_fn`.
        HOLD_REMOVE_PENDING.store(true, Ordering::SeqCst);
        let (auth_started_tx, auth_started_rx) = mpsc::sync_channel::<()>(1);
        let (remove_entered_tx, remove_entered_rx) = mpsc::sync_channel::<()>(1);
        set(&ADD_ENTERED_TX, None);
        set(&REMOVE_STARTING_RX, None);
        set(&AUTH_STARTED_TX, Some(auth_started_tx));
        set(&AUTH_GATE_RX, Some(remove_entered_rx));
        set(&REMOVE_ENTERED_TX, Some(remove_entered_tx));

        let remover = std::thread::spawn(move || {
            auth_started_rx.recv_timeout(Duration::from_secs(5)).expect("post_on must start auth");
            run_remove(cls, "n-serialize-cancel");
        });
        run_post(cls, "n-serialize-cancel", "Cancelled");
        remover.join().expect("remover thread must not panic");
        assert_eq!(
            std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
            ["remove_pending", "remove_delivered"],
            "remove_on winning pending_posts must cancel post_on before add_fn starts"
        );
    }
}
