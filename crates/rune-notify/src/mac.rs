//! `UNUserNotificationCenter`. macOS only shows notifications for a bundled, signed app, so
//! outside one (`cargo run`, tests) nothing posts. The first post asks the person for
//! permission; until they allow it, posts are dropped. A notification's buttons and text box are a
//! category of its own (one per set of actions, registered with the center before the post); a
//! press comes back as the click, with the action and the words typed, without the app coming
//! forward (the actions don't ask for the foreground).
//!
//! Requests to the center run on one serial background queue (`queue`): they can block for as long
//! as the system's notification service does. Only the delegate is set on the calling thread, so it
//! is in place before the app finishes launching.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use super::dispatch::PendingGenerations;
mod delivered;
mod queue;

pub(super) use self::delivered::{delivered, remove_group};
pub(super) use self::queue::flush;
#[cfg(test)]
use self::delivered::{delivered_on, remove_group_on};
use super::{Action, Click, Notification, Permission, PermissionOptions};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Block, Class, ClassBuilder, Imp, RcBlock, Retained, Sel, YES, autoreleasepool,
    class, from_objc_bool, lookup_class, msg_send, sel,
};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

// UNAuthorizationOptionBadge | UNAuthorizationOptionAlert: banners and Dock icon badges.
// Notifications themselves never set `content.badge`; including the badge option keeps macOS from
// suppressing `NSDockTile.badgeLabel` (`WindowHandle::set_taskbar`) and exposes the "Badge
// application icon" toggle in System Settings. UNAuthorizationOptionSound is added only when a
// notification or permission request opts in via `Notification::sound(true)` or
// `PermissionOptions::sound(true)`.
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

#[cfg(test)]
pub(super) unsafe fn request_authorization(center: *mut AnyObject, done: &Block<dyn Fn(BOOL, *mut AnyObject)>) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe { request_authorization_with_options(center, AUTH_OPTIONS, done) }
}

pub(super) unsafe fn request_authorization_with_options(
    center: *mut AnyObject,
    options: usize,
    done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        let _: () = msg_send![center, requestAuthorizationWithOptions: options, completionHandler: done.as_ptr()];
    }
}

pub(super) unsafe fn get_notification_settings(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller passes a live `UNUserNotificationCenter` (or test stand-in) and a valid
    // ObjC completion block matching `getNotificationSettingsWithCompletionHandler:`.
    unsafe {
        let _: () = msg_send![center, getNotificationSettingsWithCompletionHandler: done.as_ptr()];
    }
}

pub(super) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    queue::run("a notification permission check", move || {
        // SAFETY: `permission` is gated on `bundled()`, so `center()` returns the app's singleton
        // `UNUserNotificationCenter` without throwing.
        unsafe { permission_on(center(), cb) };
    });
}

pub(super) unsafe fn permission_on(
    center: *mut AnyObject,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    // Box so over-aligned captures stay within `rune-objc`'s 16-byte block alignment limit.
    let cb = std::sync::Mutex::new(Some(Box::new(cb)));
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

pub(super) fn request_permission(
    options: PermissionOptions,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    if !crate::available() {
        cb(Permission::Unavailable);
        return;
    }
    queue::run("a notification permission request", move || {
        // SAFETY: `request_permission` is gated on `crate::available()` (`bundled()`), so
        // `center()` returns the app's singleton `UNUserNotificationCenter` without throwing.
        unsafe { request_permission_on(center(), options, cb) };
    });
}

pub(super) unsafe fn request_permission_on(
    center: *mut AnyObject,
    options: PermissionOptions,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    let auth = auth_options(options.has_sound());
    // Box so over-aligned captures stay within `rune-objc`'s 16-byte block alignment limit.
    let cb = std::sync::Mutex::new(Some(Box::new(cb)));
    let done = RcBlock::new(move |granted: BOOL, _error: *mut AnyObject| {
        super::caught("a notification permission callback", (), || {
            let status = if from_objc_bool(granted) {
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
        request_authorization_with_options(center, auth, &done);
    }
}

/// Tracks the latest in-flight post generation per notification identifier and serializes
/// `post_on` submissions with `remove_on`, so a `remove(id)` or newer `post(id)` racing with
/// `requestAuthorizationWithOptions:completionHandler:` never lets a stale
/// `addNotificationRequest:` land after `remove` has already cleared the center.
///
/// Lock order is strictly `pending_posts` -> `categories`. `UNUserNotificationCenter` calls made
/// under it can block on the notification service, so only the queue and the center's own
/// completion queues take it, never the app's calling thread.
fn pending_posts() -> &'static Mutex<PendingGenerations> {
    static PENDING: OnceLock<Mutex<PendingGenerations>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(PendingGenerations::default()))
}

pub(super) fn post(n: Notification) {
    queue::run("a notification post", move || {
        // SAFETY: `post` is gated on `bundled()`, and `add` runs inside its own autorelease pool.
        unsafe { post_on(center(), n, add) };
    });
}

unsafe fn post_on(center: *mut AnyObject, n: Notification, add_fn: unsafe fn(&Notification)) {
    let options = auth_options(n.sound);
    let seq = pending_posts().lock().unwrap_or_else(|e| e.into_inner()).post(&n.id);
    let done = RcBlock::new(move |granted: BOOL, _error: *mut AnyObject| {
        super::caught("a notification post callback", (), || {
            // Hold `pending_posts` across both `complete` and `add_fn` so a concurrent `remove`
            // cannot clear the center between checking `complete` and submitting
            // `addNotificationRequest:`. Panics inside `add_fn` drop this guard inside `caught`,
            // and callers recover cleanly via `into_inner()`.
            let mut pending = pending_posts().lock().unwrap_or_else(|e| e.into_inner());
            let current = pending.complete(&n.id, seq);
            if from_objc_bool(granted) && current {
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

unsafe fn configure_content(content: *mut AnyObject, n: &Notification) {
    // SAFETY: caller holds an autorelease pool and passes a live `UNMutableNotificationContent`.
    unsafe {
        let _: () = msg_send![content, setTitle: ns(&n.title)];
        let _: () = msg_send![content, setBody: ns(&n.body)];
        let _: () = msg_send![content, setUserInfo: dictionary(&n.info)];
        if n.sound {
            let sound: *mut AnyObject = msg_send![class!(UNNotificationSound), defaultSound];
            let _: () = msg_send![content, setSound: sound];
        }
        if let Some(group) = &n.group {
            let _: () = msg_send![content, setThreadIdentifier: ns(group)];
        }
        let supports_interruption: BOOL =
            msg_send![content, respondsToSelector: sel!(setInterruptionLevel:)];
        if from_objc_bool(supports_interruption) {
            let level = super::model::un_interruption_level(n.urgency);
            let _: () = msg_send![content, setInterruptionLevel: level];
        }
    }
}

unsafe fn add(n: &Notification) {
    // SAFETY: invoked inside an autorelease pool for a bundled app; every Foundation and
    // `UNUserNotificationCenter` message matches its selector and signature.
    autoreleasepool(|| unsafe {
        let content_raw: *mut AnyObject = msg_send![class!(UNMutableNotificationContent), new];
        let content_owned = Retained::from_retained(content_raw)
            .expect("UNMutableNotificationContent new returned NULL");
        let content = content_owned.as_ptr();
        configure_content(content, n);
        if let Some(category) = category(&n.actions) {
            let _: () = msg_send![content, setCategoryIdentifier: ns(&category)];
        }
        crate::apple_media::attach_images(content, n);
        let request: *mut AnyObject = msg_send![
            class!(UNNotificationRequest),
            requestWithIdentifier: ns(&n.id),
            content: content,
            trigger: std::ptr::null::<AnyObject>()
        ];
        let _: () = msg_send![center(), addNotificationRequest: request, withCompletionHandler: std::ptr::null::<Block<dyn Fn(*mut AnyObject)>>()];
    });
    crate::apple_media::schedule_expiry(&n.id, n.expires_after, remove);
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
        let category_raw: *mut AnyObject = msg_send![class!(UNNotificationCategory), categoryWithIdentifier: ns(&id), actions: array, intentIdentifiers: empty, options: 0usize];
        let category =
            Retained::retain_raw(category_raw).expect("UNNotificationCategory returned NULL");
        if kept.len() >= CATEGORIES_MAX {
            kept.pop_front();
        }
        kept.push_back((id.clone(), Kept(category)));
        let all: Vec<*mut AnyObject> = kept.iter().map(|(_, k)| k.0.as_ptr()).collect();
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
    remove_from(center, ids);
}

/// Queues the removal of `ids` from the center that `center` returns, which is asked for on the
/// queue. `remove` is gated on `bundled()`, so the app's own center is there without throwing.
fn remove_from(center: unsafe fn() -> *mut AnyObject, ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    queue::run("a notification removal", move || {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        // SAFETY: callers pass a function returning a live `UNUserNotificationCenter` (or test
        // stand-in).
        unsafe { remove_on(center(), &ids) };
    });
}

unsafe fn remove_on(center: *mut AnyObject, ids: &[&str]) {
    if ids.is_empty() {
        return;
    }
    crate::apple_media::cancel_expiry(ids);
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
    autoreleasepool(|| unsafe {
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
                let is_string = |o: *mut AnyObject| -> bool {
                    let ok: BOOL =
                        msg_send![o, isKindOfClass: std::ptr::from_ref(class!(NSString))];
                    from_objc_bool(ok)
                };
                if is_string(key) && !value.is_null() && is_string(value) {
                    pairs.push((string(key).unwrap_or_default(), string(value).unwrap_or_default()));
                }
            }
            rune_core::sort::small_sort_unstable_by(&mut pairs, |a, b| a < b);
        }
        // A button: its identifier (not the notification's own default or dismiss action), and a
        // text box's words.
        let action = string(msg_send![response, actionIdentifier]).filter(|a| !a.starts_with("com.apple.UNNotification"));
        if let Some(action) = action {
            let typed: BOOL = msg_send![
                response,
                isKindOfClass: std::ptr::from_ref(class!(UNTextInputNotificationResponse))
            ];
            if from_objc_bool(typed) && let Some(text) = string(msg_send![response, userText]) {
                pairs.push((format!("{}{action}", super::INPUT), text));
            }
            pairs.push((super::ACTION.to_owned(), action));
        }
        Click { id, info: pairs }
    }
}

pub(super) unsafe extern "C-unwind" fn did_receive(_this: *mut AnyObject, _cmd: Sel, _center: *mut AnyObject, response: *mut AnyObject, done: &Block<dyn Fn()>) {
    // The center calls this from its own queues: a panic (from `click` or from the app's handler)
    // must not unwind through this `extern "C-unwind"` frame, and the completion handler still runs.
    super::caught("a notification callback", (), || {
        // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationResponse` for this
        // callback, and `click` runs inside this autorelease pool.
        let click = autoreleasepool(|| unsafe { click(response) });
        super::deliver(click);
    });
    done.call(());
}

unsafe extern "C-unwind" fn will_present(_this: *mut AnyObject, _cmd: Sel, _center: *mut AnyObject, notification: *mut AnyObject, done: &Block<dyn Fn(usize)>) {
    // The center calls this from its own queues (and synthetic callers pass null): a panic must not
    // unwind through this `extern "C-unwind"` frame, and a notification that cannot be inspected presents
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

pub(super) fn delegate_class() -> &'static Class {
    const NAME: &std::ffi::CStr = c"RuneMacNotificationDelegate";
    if let Some(c) = lookup_class(NAME) {
        return c;
    }
    let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("delegate class");
    // SAFETY: `objc_getProtocol` accepts a NUL-terminated ASCII name and returns either null
    // or a process-global `Protocol` descriptor valid for `'static`.
    if let Some(p) =
        unsafe { objc_getProtocol(c"UNUserNotificationCenterDelegate".as_ptr()).as_ref() }
    {
        b.add_protocol(p);
    }
    type DidReceiveImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut AnyObject,
        &Block<dyn Fn()>,
    );
    type WillPresentImp = unsafe extern "C-unwind" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut AnyObject,
        &Block<dyn Fn(usize)>,
    );
    // SAFETY: both `did_receive` and `will_present` match the Objective-C ABI and parameter types
    // of `UNUserNotificationCenterDelegate`'s selectors.
    unsafe {
        b.add_method(
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            std::mem::transmute::<DidReceiveImp, Imp>(did_receive),
            c"v@:@@@?",
        );
        b.add_method(
            sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
            std::mem::transmute::<WillPresentImp, Imp>(will_present),
            c"v@:@@@?",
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
        let active: BOOL = msg_send![app, isActive];
        let key: *mut AnyObject = msg_send![app, keyWindow];
        from_objc_bool(active) && !key.is_null()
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
        let _: () = msg_send![app, activateIgnoringOtherApps: YES];
    }
}

fn bundle_identifier() -> Option<String> {
    // SAFETY: `NSBundle.mainBundle` and `bundleIdentifier` are thread-safe Foundation getters
    // invoked inside an autorelease pool; pointers are checked for null before messaging.
    autoreleasepool(|| unsafe {
        let bundle_cls = lookup_class(c"NSBundle")?;
        let bundle: *mut AnyObject = msg_send![bundle_cls, mainBundle];
        if bundle.is_null() {
            return None;
        }
        let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
        string(id)
    })
}

fn open_workspace_url(url: &str) -> Result<(), super::OpenSettingsError> {
    // SAFETY: `NSURL`, `NSString`, and `NSWorkspace.sharedWorkspace` are standard Foundation /
    // AppKit classes invoked inside an autorelease pool; every returned pointer is checked for
    // null before messaging.
    autoreleasepool(|| unsafe {
        let ns_url_cls = lookup_class(c"NSURL")
            .ok_or_else(|| super::OpenSettingsError::Failed("NSURL unavailable".into()))?;
        let ns_str = ns(url);
        if ns_str.is_null() {
            return Err(super::OpenSettingsError::Failed(
                "NSString allocation failed".into(),
            ));
        }
        let ns_url: *mut AnyObject = msg_send![ns_url_cls, URLWithString: ns_str];
        if ns_url.is_null() {
            return Err(super::OpenSettingsError::Failed(
                "NSURL.URLWithString: returned nil".into(),
            ));
        }
        let ws_cls = lookup_class(c"NSWorkspace")
            .ok_or_else(|| super::OpenSettingsError::Failed("NSWorkspace unavailable".into()))?;
        let workspace: *mut AnyObject = msg_send![ws_cls, sharedWorkspace];
        if workspace.is_null() {
            return Err(super::OpenSettingsError::Failed("NSWorkspace unavailable".into()));
        }
        let opened: BOOL = msg_send![workspace, openURL: ns_url];
        if from_objc_bool(opened) {
            Ok(())
        } else {
            Err(super::OpenSettingsError::Failed(
                "NSWorkspace could not open notification settings".into(),
            ))
        }
    })
}

pub(super) fn open_settings() -> Result<(), super::OpenSettingsError> {
    let bundle_id = bundle_identifier();
    super::settings::dispatch_macos_open_settings(bundle_id.as_deref(), open_workspace_url)
}

#[cfg(test)]
mod tests;
