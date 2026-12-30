//! Native iOS in-app browser sheets:
//! - `ASWebAuthenticationSession` (`AuthenticationServices.framework`) for [`Tx::open_auth`].
//! - `SFSafariViewController` (`SafariServices.framework`) for [`Tx::open_in_app_browser`].
//!
//! Uses only public Apple APIs available on iOS 15+.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::hint::black_box;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_objc::foundation::{
    NSArray, NSError, NSSet, NSString, NSThread, NSURL, NSURLComponents,
};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, RcBlock, Retained, Sel, YES, autoreleasepool, class,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, register_once, sel,
};

use crate::auth_session::{AuthResult, AuthSessions, Reply, Shown, map_apple_auth_outcome};
use crate::open_url::{self, OpenUrlError};
use crate::platform::main_queue;

#[link(name = "AuthenticationServices", kind = "framework")]
unsafe extern "C" {
    // Anchors a direct symbol reference so Apple's linker preserves `AuthenticationServices`.
    #[link_name = "OBJC_CLASS_$_ASWebAuthenticationSession"]
    static AS_WEB_AUTH_SESSION_CLASS: Class;
}

#[link(name = "SafariServices", kind = "framework")]
unsafe extern "C" {
    // Anchors a direct symbol reference so Apple's linker preserves `SafariServices`.
    #[link_name = "OBJC_CLASS_$_SFSafariViewController"]
    static SF_SAFARI_VIEW_CONTROLLER_CLASS: Class;
}

const ANCHOR_IVAR: &CStr = c"_anchor";
/// `UISceneActivationStateForegroundActive`.
const SCENE_FOREGROUND_ACTIVE: isize = 0;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

struct ActiveSession {
    token: u64,
    session: Retained<AnyObject>,
    _provider: Retained<AnyObject>,
    reply: Reply,
}

thread_local! {
    static SHOWING: RefCell<Vec<ActiveSession>> = const { RefCell::new(Vec::new()) };
}

fn build_http_nsurl(url: &str) -> Result<Retained<NSURL>, OpenUrlError> {
    let checked = open_url::check_http_url(url)?;
    let encoded = open_url::encode_outside_host(&checked);
    let ns = NSString::from_str(&encoded);
    let ns_url = NSURL::with_string(&ns)
        .or_else(|| NSURLComponents::with_string(&ns).and_then(|c| c.url()))
        .ok_or(OpenUrlError::Invalid)?;
    let is_http = ns_url.scheme().is_some_and(|s| {
        let s = s.to_string_utf8();
        s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http")
    });
    if !is_http {
        return Err(OpenUrlError::Invalid);
    }
    Ok(ns_url)
}

unsafe extern "C-unwind" fn presentation_anchor(
    this: *mut AnyObject,
    _cmd: Sel,
    _session: *mut AnyObject,
) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneIosAuthPresentationContext` whose `_anchor` ivar holds a
    // `Box<Retained<AnyObject>>` (`UIWindow`) until `provider_dealloc`.
    unsafe {
        let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, ANCHOR_IVAR) else {
            return ptr::null_mut();
        };
        let raw = ptr::read(slot);
        let Some(window) = raw.cast::<Retained<AnyObject>>().as_ref() else {
            return ptr::null_mut();
        };
        window.as_ptr()
    }
}

unsafe extern "C-unwind" fn provider_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is being deallocated; clear `_anchor` before dropping the boxed `UIWindow`
    // reference and forwarding to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, ANCHOR_IVAR) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<Retained<AnyObject>>()));
            }
        }
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn provider_class() -> &'static Class {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    register_once(
        &CLS,
        class!(NSObject),
        c"RuneIosAuthPresentationContext",
        |builder| {
            // SAFETY: `^v` matches the opaque `*mut c_void` pointer stored in `_anchor`.
            let _ = unsafe { builder.add_ivar::<*mut c_void>(ANCHOR_IVAR, c"^v") };
            // SAFETY: `presentation_anchor` matches `id (*)(id, SEL, id)`.
            let anchor_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
                    Imp,
                >(presentation_anchor)
            };
            // SAFETY: `provider_dealloc` matches `void (*)(id, SEL)`.
            let dealloc_imp = unsafe {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                    provider_dealloc,
                )
            };
            // SAFETY: Selector encodings match the registered function pointers.
            unsafe {
                let _ = builder.add_method(
                    sel!(presentationAnchorForWebAuthenticationSession:),
                    anchor_imp,
                    c"@@:@",
                );
                let _ = builder.add_method(sel!(dealloc), dealloc_imp, c"v@:");
            }
            // SAFETY: `objc_getProtocol` accepts a NUL-terminated ASCII protocol name.
            let proto = unsafe {
                objc_getProtocol(c"ASWebAuthenticationPresentationContextProviding".as_ptr())
            };
            // SAFETY: Non-null protocol pointer is a process-global descriptor.
            if let Some(proto) = unsafe { proto.as_ref() } {
                let _ = builder.add_protocol(proto);
            }
        },
    )
}

fn new_provider(window: Retained<AnyObject>) -> Option<Retained<AnyObject>> {
    let cls = provider_class();
    // SAFETY: `RuneIosAuthPresentationContext` subclasses `NSObject`; `alloc`/`init` returns `+1`.
    let obj = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, init];
        Retained::from_retained(raw)
    }?;
    // SAFETY: `_anchor` is zero-initialized on `alloc` and released in `provider_dealloc`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), ANCHOR_IVAR) }?;
    let boxed = Box::into_raw(Box::new(window)).cast::<c_void>();
    // SAFETY: `slot` is valid and uniquely owned inside `obj`.
    unsafe { ptr::write(slot, boxed) };
    Some(obj)
}

fn remove_session(token: u64) {
    SHOWING.with(|showing| {
        showing.borrow_mut().retain(|s| s.token != token);
    });
}

/// Cancels and releases any active `ASWebAuthenticationSession` belonging to `sessions`.
pub(super) fn forget_auth_sessions(sessions: &AuthSessions) {
    if !NSThread::is_main_thread() {
        return;
    }
    let gone: Vec<ActiveSession> = SHOWING.with(|showing| {
        let mut showing = showing.borrow_mut();
        let (gone, kept) = mem::take(&mut *showing)
            .into_iter()
            .partition(|s| s.reply.ptr_eq(sessions));
        *showing = kept;
        gone
    });
    for active in gone {
        // SAFETY: `active.session` is a live `ASWebAuthenticationSession` on the main thread.
        unsafe {
            let (): () = msg_send![active.session.as_ptr(), cancel];
        }
    }
}

/// Presents an `ASWebAuthenticationSession` anchored to `view`'s `UIWindow`.
///
/// # Safety
/// Must be called on the UIKit main thread with a live `RuneView` (`UIView`) and without holding
/// `RuneView`'s `RefCell` borrow.
pub(super) unsafe fn present_auth_session(view: &AnyObject, shown: Shown) {
    let Shown { options, reply, .. } = shown;
    if !NSThread::is_main_thread() {
        reply.send(AuthResult::Failed(
            "ASWebAuthenticationSession must be started on the main thread".into(),
        ));
        return;
    }
    let _ = black_box(&raw const AS_WEB_AUTH_SESSION_CLASS);
    autoreleasepool(|| {
        // SAFETY: `view` is a live `UIView` on the UIKit main thread.
        let window = unsafe {
            let raw: *mut AnyObject = msg_send![view, window];
            Retained::retain_raw(raw)
        };
        let Some(window) = window else {
            reply.send(AuthResult::Failed(
                "the view is not attached to a window".into(),
            ));
            return;
        };
        let Some(session_cls) = lookup_class(c"ASWebAuthenticationSession") else {
            reply.send(AuthResult::Failed(
                "ASWebAuthenticationSession is unavailable".into(),
            ));
            return;
        };
        let ns_url = match build_http_nsurl(&options.url) {
            Ok(u) => u,
            Err(err) => {
                reply.send(AuthResult::Failed(err.to_string()));
                return;
            }
        };
        let Some(provider) = new_provider(window) else {
            reply.send(AuthResult::Failed(
                "failed to create authentication presentation context".into(),
            ));
            return;
        };
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let expected_scheme = options.callback_scheme.clone();
        let cb_reply = reply.clone();
        let completion = RcBlock::new(move |callback_url: *mut NSURL, error: *mut NSError| {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                let outcome = autoreleasepool(|| {
                    // SAFETY: `callback_url` is null or a valid `NSURL *` for this callback.
                    let cb = unsafe { callback_url.as_ref() }
                        .and_then(NSURL::absolute_string)
                        .map(|s| s.to_string_utf8());
                    // SAFETY: `error` is null or a valid `NSError *` for this callback.
                    let (domain, code, desc) = match unsafe { error.as_ref() } {
                        Some(err) => (
                            Some(err.domain().to_string_utf8()),
                            err.code(),
                            Some(err.localized_description().to_string_utf8()),
                        ),
                        None => (None, 0, None),
                    };
                    map_apple_auth_outcome(
                        cb.as_deref(),
                        domain.as_deref(),
                        code,
                        desc.as_deref(),
                        &expected_scheme,
                    )
                });
                cb_reply.send(outcome);
                main_queue::on_main(move || remove_session(token));
            }));
            if caught.is_err() {
                rune_core::eprintln_lossy!("rune: iOS auth session completion handler panicked");
            }
        });
        let ns_scheme = NSString::from_str(&options.callback_scheme);
        // SAFETY: Main-thread call on public `ASWebAuthenticationSession` (iOS 13+).
        // `session` and `provider` stay retained in `SHOWING` until completion or teardown.
        let session = unsafe {
            let alloc: *mut AnyObject = msg_send![session_cls, alloc];
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithURL: ns_url.as_ptr(),
                callbackURLScheme: ns_scheme.as_objc_ptr(),
                completionHandler: completion.as_ptr()
            ];
            Retained::from_retained(raw)
        };
        let Some(session) = session else {
            reply.send(AuthResult::Failed(
                "ASWebAuthenticationSession could not be initialized".into(),
            ));
            return;
        };
        let ephemeral: BOOL = if options.ephemeral { YES } else { NO };
        // SAFETY: `session` and `provider` are live main-thread Objective-C objects.
        unsafe {
            let (): () = msg_send![
                session.as_ptr(),
                setPresentationContextProvider: provider.as_ptr()
            ];
            let (): () = msg_send![
                session.as_ptr(),
                setPrefersEphemeralWebBrowserSession: ephemeral
            ];
        }
        let session_ptr = session.as_ptr();
        SHOWING.with(|showing| {
            showing.borrow_mut().push(ActiveSession {
                token,
                session,
                _provider: provider,
                reply: reply.clone(),
            });
        });
        // SAFETY: `session_ptr` is retained in `SHOWING` for the duration of `start`.
        let started: BOOL = unsafe { msg_send![session_ptr, start] };
        if !from_objc_bool(started) {
            remove_session(token);
            reply.send(AuthResult::Failed(
                "ASWebAuthenticationSession failed to start".into(),
            ));
        }
    });
}

/// Finds the topmost presenting `UIViewController` across connected `UIWindowScene`s on the main
/// thread, preferring a foreground-active scene's key window.
unsafe fn active_presenting_view_controller() -> Option<*mut AnyObject> {
    let app_cls = lookup_class(c"UIApplication")?;
    let scene_cls = lookup_class(c"UIWindowScene")?;
    // SAFETY: Caller guarantees the UIKit main thread inside an autorelease pool.
    unsafe {
        let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
        if app.is_null() {
            return None;
        }
        let scenes_raw: *mut NSSet = msg_send![app, connectedScenes];
        let scenes = Retained::retain_raw(scenes_raw)?;
        let all_scenes = scenes.all_objects();
        let mut best_window: Option<Retained<AnyObject>> = None;
        let mut best_rank: u8 = 0;
        for i in 0..all_scenes.count() {
            let Some(scene) = all_scenes.object_at_index(i) else {
                continue;
            };
            let is_ws: BOOL = msg_send![scene.as_ptr(), isKindOfClass: ptr::from_ref(scene_cls)];
            if !from_objc_bool(is_ws) {
                continue;
            }
            let state: isize = msg_send![scene.as_ptr(), activationState];
            let active = state == SCENE_FOREGROUND_ACTIVE;
            let windows_raw: *mut NSArray = msg_send![scene.as_ptr(), windows];
            let Some(windows) = Retained::retain_raw(windows_raw) else {
                continue;
            };
            for j in 0..windows.count() {
                let Some(win) = windows.object_at_index(j) else {
                    continue;
                };
                let hidden: BOOL = msg_send![win.as_ptr(), isHidden];
                if from_objc_bool(hidden) {
                    continue;
                }
                let root: *mut AnyObject = msg_send![win.as_ptr(), rootViewController];
                if root.is_null() {
                    continue;
                }
                let is_key: BOOL = msg_send![win.as_ptr(), isKeyWindow];
                let rank = match (active, from_objc_bool(is_key)) {
                    (true, true) => 4,
                    (true, false) => 3,
                    (false, true) => 2,
                    (false, false) => 1,
                };
                if rank > best_rank {
                    best_rank = rank;
                    best_window = Some(win);
                }
            }
        }
        let best_window = best_window?;
        let mut candidate: *mut AnyObject = msg_send![best_window.as_ptr(), rootViewController];
        if candidate.is_null() {
            return None;
        }
        loop {
            let presented: *mut AnyObject = msg_send![candidate, presentedViewController];
            if presented.is_null() {
                break;
            }
            let dismissing: BOOL = msg_send![presented, isBeingDismissed];
            if from_objc_bool(dismissing) {
                break;
            }
            candidate = presented;
        }
        Some(candidate)
    }
}

/// Opens a validated `http://` or `https://` URL in `SFSafariViewController`.
pub(crate) fn open_in_app_browser(url: &str) -> Result<(), OpenUrlError> {
    if !NSThread::is_main_thread() {
        return Err(OpenUrlError::Failed(
            "SFSafariViewController must be presented on the main thread".into(),
        ));
    }
    let _ = black_box(&raw const SF_SAFARI_VIEW_CONTROLLER_CLASS);
    autoreleasepool(|| {
        let ns_url = build_http_nsurl(url)?;
        let Some(safari_cls) = lookup_class(c"SFSafariViewController") else {
            return Err(OpenUrlError::Failed(
                "SFSafariViewController unavailable".into(),
            ));
        };
        // SAFETY: Verified UIKit main thread inside an autorelease pool; `ns_url` is strictly
        // verified to have an `http` or `https` scheme as required by `SFSafariViewController`.
        unsafe {
            let Some(presenter) = active_presenting_view_controller() else {
                return Err(OpenUrlError::Failed(
                    "no iOS view controller available to present in-app browser".into(),
                ));
            };
            let alloc: *mut AnyObject = msg_send![safari_cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithURL: ns_url.as_ptr()];
            let Some(controller) = Retained::from_retained(raw) else {
                return Err(OpenUrlError::Failed(
                    "SFSafariViewController could not be initialized".into(),
                ));
            };
            let (): () = msg_send![
                presenter,
                presentViewController: controller.as_ptr(),
                animated: YES,
                completion: ptr::null::<AnyObject>()
            ];
            Ok(())
        }
    })
}
