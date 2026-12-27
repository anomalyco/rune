//! Relaunching behind the app in front. Activation at launch can pull focus from the frontmost
//! app, and a window manager that follows focus switches to the app's workspace. When the app is
//! launched with `MAC_APP_QUIET` set, `launch` keeps the app from activating while it starts.

#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "macos")]
const VAR: &str = "MAC_APP_QUIET";

#[cfg(target_os = "macos")]
static LAUNCHED: AtomicBool = AtomicBool::new(false);

/// Claims the process-wide quiet-launch slot once, only when `MAC_APP_QUIET` is set and the
/// caller is on the main thread. Does not mutate the process environment.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn claim_launch(
    guard: &AtomicBool,
    has_quiet_env: bool,
    is_main_thread: impl FnOnce() -> bool,
) -> bool {
    if !has_quiet_env || guard.load(Ordering::Acquire) || !is_main_thread() {
        return false;
    }
    guard
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Call first thing in `main`, before the event loop.
///
/// Safe to call at any time (never mutates process environment variables); runs at most once per
/// process and is a no-op off macOS or off the main thread. Because `MAC_APP_QUIET` is left in
/// the process environment, child processes inherit it unless stripped on the spawned `Command`
/// (for example via `Command::env_remove("MAC_APP_QUIET")`).
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub fn launch() {
    #[cfg(target_os = "macos")]
    {
        if !claim_launch(&LAUNCHED, std::env::var_os(VAR).is_some(), crate::is_main_thread) {
            return;
        }
        // SAFETY: `claim_launch` verified `crate::is_main_thread()` above; `sharedApplication`
        // and `setActivationPolicy:` are standard AppKit selectors, and `app` is checked non-null.
        unsafe {
            use rune_objc::{AnyObject, BOOL, class, msg_send};
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if app.is_null() {
                return;
            }
            // NSApplicationActivationPolicyProhibited: activation at launch does nothing.
            let _: BOOL = msg_send![app, setActivationPolicy: 2isize];
            after(0);
        }
    }
}

/// Launched that way, macOS hides the app within a few hundred milliseconds. Once it has (or
/// after 5 s), the app turns regular again and shows its window without activating, so it lands
/// behind whatever is in front.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
extern "C" fn check(tries: *mut std::ffi::c_void) {
    // SAFETY: dispatched onto the main queue by `after`, so AppKit main-thread calls are valid;
    // `tries` is an integer count round-tripped through the context pointer, never dereferenced.
    unsafe {
        use rune_objc::{AnyObject, BOOL, class, from_objc_bool, msg_send};
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let hidden: BOOL = msg_send![app, isHidden];
        let tries = tries.addr();
        if !from_objc_bool(hidden) && tries < 20 {
            return after(tries + 1);
        }
        let _: BOOL = msg_send![app, setActivationPolicy: 0isize];
        let _: () = msg_send![app, unhideWithoutActivation];
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn after(tries: usize) {
    // SAFETY: `_dispatch_main_q` is libdispatch's static main queue; `check` matches the
    // `dispatch_function_t` ABI and treats `tries` purely as an integer count.
    unsafe {
        dispatch_after_f(
            dispatch_time(0, 250_000_000),
            &raw const _dispatch_main_q,
            std::ptr::without_provenance_mut(tries),
            check,
        );
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}
