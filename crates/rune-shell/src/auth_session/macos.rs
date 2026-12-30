//! Native macOS in-app authentication session (`ASWebAuthenticationSession`).
//!
//! `AuthenticationServices.framework` is loaded lazily via `dlopen` on first use so apps that
//! never call `Tx::open_auth` pay zero framework-load cost at launch and need no extra linker
//! flags. Only public `AuthenticationServices` APIs (macOS 10.15+) are used.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_objc::app_kit::NSWindow;
use rune_objc::foundation::{NSError, NSThread, NSURL};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Class, Imp, NO, NSString, RcBlock, Retained, Sel, YES, autoreleasepool, class,
    from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, register_once, sel,
};

use super::{AuthResult, AuthSessions, Reply, Shown, map_apple_auth_outcome};

const AUTH_SERVICES_PATH: &CStr =
    c"/System/Library/Frameworks/AuthenticationServices.framework/AuthenticationServices";
const ANCHOR_IVAR: &CStr = c"_anchor";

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

fn load_session_class() -> Option<&'static Class> {
    static SESSION_CLS: OnceLock<Option<&'static Class>> = OnceLock::new();
    *SESSION_CLS.get_or_init(|| {
        if let Some(cls) = lookup_class(c"ASWebAuthenticationSession") {
            return Some(cls);
        }
        // SAFETY: Loads Apple's public system `AuthenticationServices.framework` once for the
        // process. The handle is intentionally never `dlclose`d because Objective-C classes stay
        // registered for the process lifetime.
        let handle =
            unsafe { libc::dlopen(AUTH_SERVICES_PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        lookup_class(c"ASWebAuthenticationSession")
    })
}

unsafe extern "C-unwind" fn presentation_anchor(
    this: *mut AnyObject,
    _cmd: Sel,
    _session: *mut AnyObject,
) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneMacAuthPresentationContext` whose `_anchor` ivar holds a
    // `Box<Retained<NSWindow>>` until `provider_dealloc`.
    unsafe {
        let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, ANCHOR_IVAR) else {
            return ptr::null_mut();
        };
        let raw = ptr::read(slot);
        let Some(window) = raw.cast::<Retained<NSWindow>>().as_ref() else {
            return ptr::null_mut();
        };
        window.as_ptr().cast::<AnyObject>()
    }
}

unsafe extern "C-unwind" fn provider_dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is being deallocated; clear `_anchor` before dropping the boxed window
    // reference and forwarding to `-[NSObject dealloc]`.
    unsafe {
        if let Some(slot) = ivar_ptr_mut::<*mut c_void>(this, ANCHOR_IVAR) {
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<Retained<NSWindow>>()));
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
        c"RuneMacAuthPresentationContext",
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

fn new_provider(window: Retained<NSWindow>) -> Option<Retained<AnyObject>> {
    let cls = provider_class();
    // SAFETY: `RuneMacAuthPresentationContext` subclasses `NSObject`; `alloc`/`init` returns `+1`.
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
#[doc(hidden)]
pub fn forget(sessions: &AuthSessions) {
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

/// Presents `shown` anchored to `window` once the current winit handler returns.
#[doc(hidden)]
pub fn show(shown: Shown, window: &winit::window::Window) {
    let Shown { options, reply, .. } = shown;
    let view = if NSThread::is_main_thread() {
        crate::platform::macos::content_view(window)
    } else {
        None
    };
    let Some(view) = view else {
        reply.send(AuthResult::Failed(
            "the window has no view to present an authentication session".into(),
        ));
        return;
    };
    crate::platform::macos::run_later("auth session", move || {
        let Some(host) = view.window().filter(|w| w.is_visible()) else {
            reply.send(AuthResult::Cancelled);
            return;
        };
        let Some(session_cls) = load_session_class() else {
            reply.send(AuthResult::Failed(
                "AuthenticationServices.framework is unavailable".into(),
            ));
            return;
        };
        autoreleasepool(|| {
            let Some(ns_url) = crate::open_url::build_macos_url(&options.url) else {
                reply.send(AuthResult::Failed("not a valid authentication URL".into()));
                return;
            };
            let is_http = ns_url.scheme().is_some_and(|s| {
                let s = s.to_string_utf8();
                s.eq_ignore_ascii_case("https") || s.eq_ignore_ascii_case("http")
            });
            if !is_http {
                reply.send(AuthResult::Failed(
                    "authentication URL must use http or https".into(),
                ));
                return;
            }
            let Some(provider) = new_provider(host) else {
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
                        // SAFETY: `callback_url` and `error` are null or valid Objective-C objects
                        // for the duration of this completion callback.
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
                    crate::platform::main_queue::on_main(move || remove_session(token));
                }));
                if caught.is_err() {
                    eprintln!("rune: auth session completion handler panicked");
                }
            });
            let ns_scheme = NSString::from_str(&options.callback_scheme);
            // SAFETY: Main-thread call on public `ASWebAuthenticationSession` (macOS 10.15+).
            // `session` and `provider` stay retained in `SHOWING` until completion or `forget`.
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
    });
}
