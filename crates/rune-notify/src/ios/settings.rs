//! Opens the app's iOS notification settings page in the Settings app via UIKit.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use rune_objc::{
    AnyObject, BOOL, Block, autoreleasepool, class, from_objc_bool, lookup_class, msg_send,
};

use crate::OpenSettingsError;
use crate::settings::select_ios_settings_url;

use super::badge::dispatch_to_main;
use super::{ns, string};

const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Reads an exported UIKit `NSString * const` symbol by name via `dlsym`.
unsafe fn uikit_string_constant(symbol: &CStr) -> Option<String> {
    // SAFETY: `RTLD_DEFAULT` searches already-linked frameworks (including `UIKit`), and
    // `symbol` is a valid NUL-terminated C string.
    let sym = unsafe { dlsym(RTLD_DEFAULT, symbol.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: UIKit exports `UIApplicationOpenNotificationSettingsURLString` and
    // `UIApplicationOpenSettingsURLString` as `NSString * const` globals; dereferencing `sym`
    // reads the `NSString*` pointer, and `string` checks for null before messaging.
    let ns_str = unsafe { *sym.cast::<*mut AnyObject>() };
    // SAFETY: caller holds an autorelease pool; `ns_str` is either null or a live `NSString`.
    unsafe { string(ns_str) }
}

fn resolve_settings_url() -> Option<String> {
    // SAFETY: `uikit_string_constant` reads immutable UIKit `NSString * const` globals inside an
    // autorelease pool.
    autoreleasepool(|| unsafe {
        let notif = uikit_string_constant(c"UIApplicationOpenNotificationSettingsURLString");
        let app = uikit_string_constant(c"UIApplicationOpenSettingsURLString");
        select_ios_settings_url(notif.as_deref(), app.as_deref()).map(str::to_owned)
    })
}

unsafe fn open_url_on_main(url: &str) -> Result<(), OpenSettingsError> {
    // SAFETY: caller guarantees execution on UIKit's main thread; wrapped in an autorelease pool
    // and every ObjC pointer is checked for null before messaging.
    autoreleasepool(|| unsafe {
        let ns_url_cls = lookup_class(c"NSURL")
            .ok_or_else(|| OpenSettingsError::Failed("NSURL unavailable".into()))?;
        let ns_str = ns(url);
        if ns_str.is_null() {
            return Err(OpenSettingsError::Failed("NSString allocation failed".into()));
        }
        let ns_url: *mut AnyObject = msg_send![ns_url_cls, URLWithString: ns_str];
        if ns_url.is_null() {
            return Err(OpenSettingsError::Failed(
                "NSURL.URLWithString: returned nil".into(),
            ));
        }
        let app_cls = lookup_class(c"UIApplication")
            .ok_or_else(|| OpenSettingsError::Failed("UIApplication unavailable".into()))?;
        let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
        if app.is_null() {
            return Err(OpenSettingsError::Failed(
                "UIApplication.sharedApplication returned nil".into(),
            ));
        }
        let options: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
        let _: () = msg_send![
            app,
            openURL: ns_url,
            options: options,
            completionHandler: ptr::null::<Block<dyn Fn(BOOL)>>()
        ];
        Ok(())
    })
}

extern "C" fn open_url_main_callback(ctx: *mut c_void) {
    crate::caught("an iOS open_settings callback", (), || {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` was produced by `Box::into_raw(Box::new(url))` in `open_settings`, and
        // libdispatch runs this callback on UIKit's main thread.
        let url = unsafe { *Box::from_raw(ctx.cast::<String>()) };
        // SAFETY: executing on UIKit's main queue.
        if let Err(err) = unsafe { open_url_on_main(&url) } {
            eprintln!("rune-notify: {err}");
        }
    });
}

pub(crate) fn open_settings() -> Result<(), OpenSettingsError> {
    let url = resolve_settings_url().ok_or_else(|| {
        OpenSettingsError::Unsupported(
            "UIKit notification settings URL is unavailable on this iOS runtime".into(),
        )
    })?;
    // SAFETY: `NSThread.isMainThread` is a thread-safe Foundation class getter.
    let is_main: BOOL = unsafe { msg_send![class!(NSThread), isMainThread] };
    if from_objc_bool(is_main) {
        // SAFETY: verified `NSThread.isMainThread == true`.
        unsafe { open_url_on_main(&url) }
    } else {
        let ctx = Box::into_raw(Box::new(url)).cast::<c_void>();
        // SAFETY: `ctx` is a heap-allocated `String` reclaimed once by `open_url_main_callback`
        // on libdispatch's main queue.
        unsafe { dispatch_to_main(ctx, open_url_main_callback) };
        Ok(())
    }
}
