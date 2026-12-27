//! Small macOS helpers for Rune apps. Pair them with Rune's `scripts/mac-app`, which relaunches a
//! rebuilt app without its window blinking or taking focus.
//!
//! Off macOS every helper is a no-op: `remember_frame` returns true (so a `poll` that waits on it
//! stops), `saved_size` returns `None`, `is_full_screen` returns false, and `toggle_full_screen`,
//! `launch` and `busy` do nothing. `notify` is `rune-notify`, which also posts on Windows.

mod quiet;

pub use quiet::launch;
pub use rune_notify as notify;

/// Returns `true` if the calling thread is the AppKit/Foundation main thread.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn is_main_thread() -> bool {
    use rune_objc::{BOOL, class, from_objc_bool, msg_send};
    // SAFETY: `+[NSThread isMainThread]` is a thread-safe Foundation class method.
    let ok: BOOL = unsafe { msg_send![class!(NSThread), isMainThread] };
    from_objc_bool(ok)
}

/// Has AppKit save the app's window frame under `name` and put the next launch's window in the
/// same place, so a rebuild's new window lands exactly over the old one. Call it every frame
/// (from `poll`) until it returns true: the window doesn't exist during `setup`.
///
/// On macOS, returns `false` without touching AppKit if called off the main thread.
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub fn remember_frame(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        if !is_main_thread() {
            return false;
        }
        rune_objc::autoreleasepool(|| {
            // SAFETY: `is_main_thread()` confirmed main-thread execution; every nullable AppKit
            // / Foundation pointer (`app`, `windows`, `ns_name`, `w`) is checked non-null before
            // messaging, `name` is NUL-terminated UTF-8, and every `objectAtIndex:` index is
            // `< count`.
            unsafe {
                use rune_objc::{AnyObject, BOOL, class, msg_send};
                let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                if app.is_null() {
                    return false;
                }
                let windows: *mut AnyObject = msg_send![app, windows];
                if windows.is_null() {
                    return false;
                }
                let n: usize = msg_send![windows, count];
                if n == 0 {
                    return false;
                }
                let name = std::ffi::CString::new(name).unwrap_or_default();
                let ns_name: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
                if ns_name.is_null() {
                    return false;
                }
                let mut applied = false;
                for i in 0..n {
                    let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                    if !w.is_null() {
                        let _: BOOL = msg_send![w, setFrameAutosaveName: ns_name];
                        applied = true;
                    }
                }
                applied
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        true
    }
}

/// The key window, else the main window; null with neither.
///
/// # Safety
///
/// Must be called on the AppKit main thread.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
unsafe fn key_window() -> *mut rune_objc::AnyObject {
    use rune_objc::{AnyObject, class, msg_send};
    // SAFETY: caller confirmed main-thread execution; `sharedApplication`, `keyWindow`, and
    // `mainWindow` are standard AppKit selectors returning an `NSWindow *` or null.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return std::ptr::null_mut();
        }
        let w: *mut AnyObject = msg_send![app, keyWindow];
        if w.is_null() { msg_send![app, mainWindow] } else { w }
    }
}

/// Takes the app's key window into macOS full screen, or back out (the green button's
/// ⌃⌘F). Headless, with no window, or off the main thread, it does nothing.
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub fn toggle_full_screen() {
    #[cfg(target_os = "macos")]
    {
        if !is_main_thread() {
            return;
        }
        // SAFETY: `is_main_thread()` confirmed main-thread execution; `toggleFullScreen:` is only
        // sent to a non-null `NSWindow *` from `key_window()`, with a null sender.
        unsafe {
            use rune_objc::{AnyObject, msg_send};
            let w = key_window();
            if !w.is_null() {
                let _: () = msg_send![w, toggleFullScreen: std::ptr::null::<AnyObject>()];
            }
        }
    }
}

/// Whether the app's key window is in macOS full screen. Returns `false` off the main thread.
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub fn is_full_screen() -> bool {
    #[cfg(target_os = "macos")]
    {
        if !is_main_thread() {
            return false;
        }
        // SAFETY: `is_main_thread()` confirmed main-thread execution; `styleMask` is only sent to a
        // non-null `NSWindow *` from `key_window()`.
        unsafe {
            use rune_objc::msg_send;
            let w = key_window();
            if !w.is_null() {
                let mask: usize = msg_send![w, styleMask];
                // NSWindowStyleMaskFullScreen
                return mask & (1 << 14) != 0;
            }
        }
    }
    false
}

/// The size `remember_frame(name)` saved, in points, to open the window at. Applying the saved
/// frame after the first layout resizes it, and the layout animates to the new size at launch.
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub fn saved_size(name: &str) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    {
        rune_objc::autoreleasepool(|| {
            // SAFETY: `key` is NUL-terminated UTF-8; `NSUserDefaults` is thread-safe; `key`,
            // `defaults`, and `value` are checked non-null before messaging; `parse_utf8_size`
            // checks `utf8` for null; and the surrounding autorelease pool keeps `value` and its
            // `UTF8String` buffer alive across `parse_utf8_size`.
            unsafe {
                use rune_objc::{AnyObject, class, msg_send};
                let key = std::ffi::CString::new(format!("NSWindow Frame {name}")).ok()?;
                let key: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: key.as_ptr()];
                if key.is_null() {
                    return None;
                }
                let defaults: *mut AnyObject =
                    msg_send![class!(NSUserDefaults), standardUserDefaults];
                if defaults.is_null() {
                    return None;
                }
                let value: *mut AnyObject = msg_send![defaults, stringForKey: key];
                if value.is_null() {
                    return None;
                }
                let utf8: *const std::ffi::c_char = msg_send![value, UTF8String];
                parse_utf8_size(utf8)
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        None
    }
}

/// Parses a nullable, NUL-terminated UTF-8 C string returned by `-[NSString UTF8String]`.
///
/// # Safety
///
/// If `utf8` is non-null, it must point to a valid NUL-terminated C string that remains alive for
/// the duration of this call.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[allow(unsafe_code)]
unsafe fn parse_utf8_size(utf8: *const std::ffi::c_char) -> Option<(f32, f32)> {
    if utf8.is_null() {
        return None;
    }
    // SAFETY: `utf8` is checked non-null and the caller guarantees it points to a live
    // NUL-terminated C string.
    let s = unsafe { std::ffi::CStr::from_ptr(utf8) }.to_str().ok()?;
    parse_size(s)
}

/// AppKit's frame string, "x y width height" then the screen's: the width and height.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_size(frame: &str) -> Option<(f32, f32)> {
    let mut n = frame.split_whitespace().skip(2).map(str::parse::<f32>);
    let (w, h) = (n.next()?.ok()?, n.next()?.ok()?);
    (w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0).then_some((w, h))
}

#[cfg(test)]
mod tests;

/// Holds `scripts/mac-app`'s relaunch while `on`, for work a relaunch would lose (a recording in
/// progress, say). The marker is this process's pid in `~/Library/Caches/mac-app/busy/`, so only
/// this process holds the swap and a crash can't hold it forever.
pub fn busy(on: bool) {
    #[cfg(not(target_os = "macos"))]
    let _ = on;
    #[cfg(target_os = "macos")]
    {
        let Some(home) = std::env::var_os("HOME") else { return };
        let dir = std::path::PathBuf::from(home).join("Library/Caches/mac-app/busy");
        let path = dir.join(std::process::id().to_string());
        if on {
            std::fs::create_dir_all(&dir).ok();
            std::fs::write(path, "").ok();
        } else {
            std::fs::remove_file(path).ok();
        }
    }
}
