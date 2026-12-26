//! Scoped macOS KVO observer for `NSWindow.effectiveAppearance`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::OnceLock;

use rune_objc::foundation::{NSDictionary, NSKeyValueObservingOptions, NSThread};
use rune_objc::{AnyObject, Class, NSString, Retained, Sel, Weak, class, msg_send, register_once, sel};

use super::objc::{ENC_VOID_4_KVO, add_m};
use super::window::RuneWindow;
use super::window_delegate::RuneWindowDelegate;

/// Scoped KVO observer for `NSWindow.effectiveAppearance`.
///
/// Registering a dedicated `NSObject` observer with a weak back-reference to [`RuneWindowDelegate`]
/// keeps `RuneWindowDelegate::imp_dealloc` free of `!Sync` ivar mutations and off-main-thread
/// AppKit KVO calls: if the last delegate reference drops off-thread, `drop_ivars_on_main`
/// dispatches `DelegateState` (and this guard) to the main queue so `removeObserver:forKeyPath:context:`
/// runs strictly on the main thread while both the observer and target `RuneWindow` are still live.
pub(crate) struct AppearanceObserver {
    window: Retained<RuneWindow>,
    key_path: NSString,
    observer: Retained<AnyObject>,
    context: *mut Weak<RuneWindowDelegate>,
}

impl fmt::Debug for AppearanceObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppearanceObserver")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

unsafe extern "C-unwind" fn imp_appearance_kvo(
    _this: *mut AnyObject,
    _cmd: Sel,
    key_path: *const AnyObject,
    _object: *const AnyObject,
    change: *const NSDictionary,
    context: *mut c_void,
) {
    if key_path.is_null() || change.is_null() || context.is_null() || !NSThread::is_main_thread() {
        return;
    }
    drop(catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `key_path` is a non-null `NSString *` supplied by Foundation KVO.
        let path = unsafe { NSString::read_ptr(key_path) };
        if path != "effectiveAppearance" {
            return;
        }
        // End the borrow of `context` before invoking `on_appearance_change` so a synchronous
        // window close inside the event handler can unregister KVO and free `context` cleanly.
        let delegate = {
            // SAFETY: `context` was boxed by `AppearanceObserver::attach` and stays valid until
            // `AppearanceObserver::drop` removes this exact KVO registration on the main thread.
            let weak = unsafe { &*context.cast::<Weak<RuneWindowDelegate>>() };
            weak.load()
        };
        let Some(delegate) = delegate else {
            return;
        };
        // SAFETY: `change` is a non-null live `NSDictionary` supplied by KVO on the main thread.
        let change = unsafe { &*change };
        delegate.on_appearance_change(change);
    })));
}

fn appearance_kvo_observer() -> Option<Retained<AnyObject>> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let cls = register_once(&CLASS, class!(NSObject), c"RuneAppearanceKvoObserver", |b| {
        // SAFETY: `imp_appearance_kvo` matches `observeValueForKeyPath:ofObject:change:context:`.
        unsafe {
            add_m!(
                b,
                sel!(observeValueForKeyPath:ofObject:change:context:),
                imp_appearance_kvo,
                unsafe extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *const AnyObject,
                    *const AnyObject,
                    *const NSDictionary,
                    *mut c_void,
                ),
                ENC_VOID_4_KVO
            );
        }
    });
    // SAFETY: `+[NSObject new]` returns a `+1` retained instance of `RuneAppearanceKvoObserver`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `raw` is `+1` retained per the `new` method family.
    unsafe { Retained::from_retained(raw) }
}

impl AppearanceObserver {
    pub(crate) fn attach(window: &RuneWindow, delegate: &RuneWindowDelegate) -> Option<Self> {
        debug_assert!(
            NSThread::is_main_thread(),
            "AppearanceObserver::attach must run on the main thread"
        );
        let observer = appearance_kvo_observer()?;
        let key_path = NSString::from_str("effectiveAppearance");
        let context = Box::into_raw(Box::new(Weak::new(delegate)));
        // SAFETY: Main thread; `observer` implements `observeValueForKeyPath:ofObject:change:context:`,
        // and `Drop` removes this exact `(observer, key_path, context)` registration on the main
        // thread before freeing `context`.
        unsafe {
            window.add_observer_for_key_path(
                &observer,
                &key_path,
                NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Old,
                context.cast::<c_void>(),
            );
        }
        Some(Self { window: window.retain(), key_path, observer, context })
    }

    pub(crate) fn deliver_change(&self, change: &NSDictionary) {
        // SAFETY: Invokes `RuneAppearanceKvoObserver`'s KVO callback on the main thread with its
        // exact registered key path and `context`.
        unsafe {
            let (): () = msg_send![
                self.observer.as_ptr(),
                observeValueForKeyPath: self.key_path.as_objc_ptr(),
                ofObject: self.window.as_objc_ptr(),
                change: ptr::from_ref(change),
                context: self.context.cast::<c_void>()
            ];
        }
    }
}

impl Drop for AppearanceObserver {
    fn drop(&mut self) {
        debug_assert!(
            NSThread::is_main_thread(),
            "AppearanceObserver must be dropped on the main thread"
        );
        // SAFETY: Matches the exact registration in `AppearanceObserver::attach` while both
        // `self.window` and `self.observer` are still retained on the main thread.
        unsafe {
            self.window.remove_observer_for_key_path_context(
                &self.observer,
                &self.key_path,
                self.context.cast::<c_void>(),
            );
            drop(Box::from_raw(self.context));
        }
    }
}
