//! Captures panics at Rune's macOS `ApplicationHandler` boundary so an AppKit delegate or view
//! callback (`extern "C"` in winit) exits the event loop instead of aborting in
//! `panic_cannot_unwind`, and re-raises the original panic once `event_loop.run_app` returns.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type PanicPayload = Box<dyn Any + Send + 'static>;

/// Holds the first panic caught at an event-loop callback boundary until `run_app` returns.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Default)]
#[doc(hidden)] pub struct PanicTrap {
    #[doc(hidden)] pub payload: Option<PanicPayload>,
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
impl PanicTrap {
    /// Whether a panic has already been captured; later callbacks and `exiting` skip work.
    #[inline]
    #[doc(hidden)] pub fn is_panicking(&self) -> bool {
        self.payload.is_some()
    }

    /// Stores the first panic payload and returns true; later panics are ignored so the first
    /// root cause is preserved.
    #[doc(hidden)] pub fn record(&mut self, payload: PanicPayload) -> bool {
        if self.payload.is_some() {
            return false;
        }
        self.payload = Some(payload);
        true
    }

    /// Runs `f` unless a panic was already captured. If `f` panics, stores the first payload
    /// and invokes `on_panic` (typically `event_loop.exit()`).
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn guard(&mut self, on_panic: impl FnOnce(), f: impl FnOnce()) {
        if self.payload.is_some() {
            return;
        }
        if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) && self.record(payload) {
            on_panic();
        }
    }

    /// Takes the captured panic payload, if any, to re-raise after `run_app` returns.
    #[doc(hidden)] pub fn take(&mut self) -> Option<PanicPayload> {
        self.payload.take()
    }
}

/// Returns whether `mode` is a nested run-loop mode (such as `NSEventTrackingRunLoopMode` or
/// `NSModalPanelRunLoopMode`) where `event_loop.exit()` cannot return from `[NSApp run]` on its
/// own without waiting for the tracking or modal loop to finish. `None` (during launch before the
/// run loop starts) and `kCFRunLoopDefaultMode` can exit normally.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn is_nested_run_loop_mode(mode: Option<&str>) -> bool {
    matches!(mode, Some(mode) if mode != "kCFRunLoopDefaultMode")
}

/// On macOS, returns the main `CFRunLoop`'s current mode if it is a nested tracking or modal mode
/// where `event_loop.exit()` cannot return from `run_app` without hanging. Called only after a
/// panic is caught, never on the non-panicking path.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn nested_run_loop_mode() -> Option<String> {
    use rune_objc::cf::{CFRunLoopGetMain, CFRunLoopRef, CFStringRef};
    use rune_objc::{CFString, CfRef};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRunLoopCopyCurrentMode(rl: CFRunLoopRef) -> CFStringRef;
    }

    // SAFETY: called on the AppKit main thread inside a caught panic; `CFRunLoopCopyCurrentMode`
    // follows the CoreFoundation Copy Rule, returning null or a `+1` retained `CFStringRef`.
    let mode = unsafe {
        let raw = CFRunLoopCopyCurrentMode(CFRunLoopGetMain());
        CfRef::<CFString>::from_create_rule(raw)?.to_string_utf8()
    };
    is_nested_run_loop_mode(Some(&mode)).then_some(mode)
}
