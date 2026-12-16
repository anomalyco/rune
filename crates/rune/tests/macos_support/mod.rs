#![allow(dead_code)]
#![allow(unsafe_code)]

use std::process::Command;
use std::time::Duration;
use rune_objc::foundation::NSArray;
use rune_objc::{AnyObject, BOOL, NSPoint, NSString, Retained, class, from_objc_bool, msg_send};
use rune::AppHandle;

pub const CUA_DRIVER: &str = "/Applications/CuaDriver.app/Contents/MacOS/cua-driver";

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWarpMouseCursorPosition(point: NSPoint) -> i32;
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> NSPoint;
    fn CGEventCreateMouseEvent(
        source: *const std::ffi::c_void,
        kind: u32,
        at: NSPoint,
        button: u32,
    ) -> *mut std::ffi::c_void;
    fn CGEventPost(tap: u32, event: *mut std::ffi::c_void);
    fn CGPreflightPostEventAccess() -> bool;
    fn CFRelease(object: *const std::ffi::c_void);
}

pub fn on_main<S: 'static, T: Send + 'static>(handle: &AppHandle<S>, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    handle.update(move |_, _| {
        tx.send(f()).ok();
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("event thread stalled")
}

pub fn wait(what: &str, f: impl Fn() -> bool) {
    let start = rune::time::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn warp((x, y): (f64, f64)) {
    // SAFETY: `CGWarpMouseCursorPosition` takes a plain `NSPoint` by value.
    unsafe {
        CGWarpMouseCursorPosition(NSPoint::new(x, y));
    }
}

pub fn can_post_events() -> bool {
    // SAFETY: `CGPreflightPostEventAccess` takes no arguments and has no preconditions.
    unsafe { CGPreflightPostEventAccess() }
}

/// AppKit tracks a running session from the window server, which never saw the posted press; a
/// real left-button release where the pointer is ends it.
pub fn release_real_button() {
    // SAFETY: creates temporary CoreGraphics events with null source, reads/posts them, and releases each once.
    unsafe {
        let here = CGEventCreate(std::ptr::null());
        let at = CGEventGetLocation(here);
        CFRelease(here.cast_const());
        let up = CGEventCreateMouseEvent(std::ptr::null(), 2, at, 0);
        CGEventPost(0, up);
        CFRelease(up.cast_const());
    }
}

/// The drag pasteboard's first item: its file URL, and the path list Finder also reads.
pub fn drag_pasteboard() -> (Option<String>, Option<String>) {
    // SAFETY: invoked on the AppKit main thread (`on_main`); reads standard drag pasteboard types.
    unsafe {
        let name = NSString::from_str("Apple CFPasteboard drag");
        let board: *mut AnyObject = msg_send![class!(NSPasteboard), pasteboardWithName: name.as_objc_ptr()];
        let url_raw: *const AnyObject = msg_send![board, stringForType: NSString::from_str("public.file-url").as_objc_ptr()];
        let url = NSString::retain_ptr(url_raw).map(|u| u.to_string());
        let names_raw: *mut NSArray =
            msg_send![board, propertyListForType: NSString::from_str("NSFilenamesPboardType").as_objc_ptr()];
        let names = Retained::retain_raw(names_raw)
            .and_then(|n| n.object_at_index(0).map(|s| NSString::read_ptr(s.as_ptr())));
        (url, names)
    }
}

pub fn app_active() -> bool {
    // SAFETY: invoked on the AppKit main thread (`on_main`); queries `NSApplication.isActive`.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let active: BOOL = msg_send![app, isActive];
        from_objc_bool(active)
    }
}

pub fn frontmost_pid() -> i32 {
    // SAFETY: invoked on the AppKit main thread (`on_main`); `app` is checked non-null before querying `processIdentifier`.
    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        let app: *mut AnyObject = msg_send![workspace, frontmostApplication];
        if app.is_null() {
            return 0;
        }
        msg_send![app, processIdentifier]
    }
}

/// Hands the focus to the helper. macOS only lets the active app pass activation on, so when
/// nobody yields this falls back to CuaDriver's `bring_to_front`.
pub fn activate_helper(handle: &AppHandle<()>, pid: i32) {
    wait("the helper to launch", || {
        on_main(handle, move || {
            // SAFETY: invoked on the AppKit main thread (`on_main`); `app` is checked non-null before querying `isFinishedLaunching`.
            unsafe {
                let app: *mut AnyObject = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
                !app.is_null() && {
                    let done: BOOL = msg_send![app, isFinishedLaunching];
                    from_objc_bool(done)
                }
            }
        })
    });
    on_main(handle, move || {
        // SAFETY: invoked on the AppKit main thread (`on_main`); ObjC safely ignores messaging nil if the helper already exited.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
            // NSApplicationActivateIgnoringOtherApps
            let _: BOOL = msg_send![app, activateWithOptions: 1usize << 1];
        }
    });
    let helper_front = || on_main(handle, move || frontmost_pid() == pid);
    let start = rune::time::now();
    while !helper_front() && start.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !helper_front() {
        let status = Command::new(CUA_DRIVER)
            .arg("bring_to_front")
            .arg(format!(r#"{{"pid":{pid}}}"#))
            .stdout(std::process::Stdio::null())
            .status();
        assert!(status.is_ok_and(|s| s.success()), "couldn't hand the focus to the helper (needs {CUA_DRIVER})");
    }
    wait("the helper to be frontmost", helper_front);
}
