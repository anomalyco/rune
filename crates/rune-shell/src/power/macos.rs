//! macOS power, screen-lock, and user-session observer via
//! `NSWorkspace.sharedWorkspace.notificationCenter` (`NSWorkspaceWillSleepNotification`,
//! `NSWorkspaceDidWakeNotification`, `NSWorkspaceScreensDidWakeNotification`,
//! `NSWorkspaceSessionDidBecomeActiveNotification`,
//! `NSWorkspaceSessionDidResignActiveNotification`) and
//! `NSDistributedNotificationCenter.defaultCenter` (`com.apple.screenIsLocked`,
//! `com.apple.screenIsUnlocked`).

#![allow(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::ptr::NonNull;

use rune_objc::app_kit::NSWorkspace;
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class, msg_send};

use super::{MacSignal, MacWakeState, PowerEmit, mac_idle_from_secs, step_mac};

/// `kCGEventSourceStateCombinedSessionState`.
const CG_EVENT_SOURCE_STATE_COMBINED_SESSION: i32 = 0;
/// `kCGAnyInputEventType` (`~0u32`).
const CG_ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsAsleep(display: u32) -> u32;
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
}

fn main_display_asleep() -> bool {
    // SAFETY: `CGMainDisplayID` and `CGDisplayIsAsleep` are pure CoreGraphics display queries.
    unsafe { CGDisplayIsAsleep(CGMainDisplayID()) != 0 }
}

#[doc(hidden)] pub fn system_idle_time() -> Option<Duration> {
    // SAFETY: `CGEventSourceSecondsSinceLastEventType` is a pure, thread-safe CoreGraphics
    // query returning a `CFTimeInterval` (`f64`) with no retained resources.
    let secs = unsafe {
        CGEventSourceSecondsSinceLastEventType(
            CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
            CG_ANY_INPUT_EVENT_TYPE,
        )
    };
    mac_idle_from_secs(secs)
}

/// Active macOS workspace and distributed notification observers for system sleep, wake,
/// screen lock, and user-session transitions. Removed cleanly on `Drop`.
#[doc(hidden)] pub struct MacPowerWatch {
    workspace_center: Option<Retained<NSNotificationCenter>>,
    workspace_tokens: Vec<Retained<AnyObject>>,
    distributed_center: Option<Retained<NSNotificationCenter>>,
    distributed_tokens: Vec<Retained<AnyObject>>,
}

impl MacPowerWatch {
    #[doc(hidden)] pub fn new(emit: PowerEmit) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }

        autoreleasepool(|| {
            let workspace_center = lookup_class(c"NSWorkspace")
                .map(|_| NSWorkspace::shared_workspace().notification_center());
            let distributed_center =
                lookup_class(c"NSDistributedNotificationCenter").and_then(|cls| {
                    // SAFETY: `NSDistributedNotificationCenter` is a subclass of
                    // `NSNotificationCenter`; `defaultCenter` returns a process singleton.
                    unsafe {
                        let raw: *mut NSNotificationCenter = msg_send![cls, defaultCenter];
                        Retained::retain_raw(raw)
                    }
                });
            Self::from_centers(workspace_center, distributed_center, emit)
        })
    }

    #[doc(hidden)] pub fn from_centers(
        workspace_center: Option<Retained<NSNotificationCenter>>,
        distributed_center: Option<Retained<NSNotificationCenter>>,
        emit: PowerEmit,
    ) -> Option<Self> {
        let state = Arc::new(Mutex::new(MacWakeState::default()));

        let mut workspace_tokens = Vec::new();
        if let Some(center) = &workspace_center {
            for (name, signal_fn) in [
                (
                    "NSWorkspaceWillSleepNotification",
                    (|| MacSignal::WillSleep) as fn() -> MacSignal,
                ),
                (
                    "NSWorkspaceDidWakeNotification",
                    (|| MacSignal::DidWake { display_asleep: main_display_asleep() })
                        as fn() -> MacSignal,
                ),
                (
                    "NSWorkspaceScreensDidWakeNotification",
                    (|| MacSignal::ScreensDidWake) as fn() -> MacSignal,
                ),
                (
                    "NSWorkspaceSessionDidBecomeActiveNotification",
                    (|| MacSignal::SessionActive) as fn() -> MacSignal,
                ),
                (
                    "NSWorkspaceSessionDidResignActiveNotification",
                    (|| MacSignal::SessionInactive) as fn() -> MacSignal,
                ),
            ] {
                let state = state.clone();
                let emit = emit.clone();
                workspace_tokens.push(add_observer(center, name, move || {
                    let event = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        step_mac(&mut guard, signal_fn())
                    };
                    if let Some(event) = event {
                        emit(event);
                    }
                }));
            }
        }

        let mut distributed_tokens = Vec::new();
        if let Some(center) = &distributed_center {
            for (name, signal) in [
                ("com.apple.screenIsLocked", MacSignal::ScreenLocked),
                ("com.apple.screenIsUnlocked", MacSignal::ScreenUnlocked),
            ] {
                let state = state.clone();
                let emit = emit.clone();
                distributed_tokens.push(add_observer(center, name, move || {
                    let event = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        step_mac(&mut guard, signal)
                    };
                    if let Some(event) = event {
                        emit(event);
                    }
                }));
            }
        }

        if workspace_tokens.is_empty() && distributed_tokens.is_empty() {
            return None;
        }
        Some(Self {
            workspace_center,
            workspace_tokens,
            distributed_center,
            distributed_tokens,
        })
    }
}

fn add_observer(
    center: &NSNotificationCenter,
    name: &str,
    handler: impl Fn() + 'static,
) -> Retained<AnyObject> {
    // Box the generic callback so `RcBlock::new`'s capture always satisfies Apple's 16-byte alignment.
    let handler: Box<dyn Fn() + 'static> = Box::new(handler);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&*handler)).is_err() {
            eprintln!("rune: power notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    autoreleasepool(|| {
        // SAFETY: `center` is a live `NSNotificationCenter` or `NSDistributedNotificationCenter`;
        // `block` catches panics before unwinding across Objective-C and its callback only accesses
        // `Arc<Mutex<MacWakeState>>` and `PowerEmit` (`Send + Sync`). `add_observer_for_name`
        // copies `block` and retains the returned `+0` observer token before the pool drains.
        unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
    })
}

impl Drop for MacPowerWatch {
    fn drop(&mut self) {
        if let Some(center) = &self.workspace_center {
            for token in self.workspace_tokens.drain(..) {
                center.remove_observer(&token);
            }
        }
        if let Some(center) = &self.distributed_center {
            for token in self.distributed_tokens.drain(..) {
                center.remove_observer(&token);
            }
        }
    }
}
