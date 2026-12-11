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

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_foundation::NSString;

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

pub(super) fn system_idle_time() -> Option<Duration> {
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
pub(super) struct MacPowerWatch {
    workspace_center: Option<Retained<AnyObject>>,
    workspace_tokens: Vec<Retained<AnyObject>>,
    distributed_center: Option<Retained<AnyObject>>,
    distributed_tokens: Vec<Retained<AnyObject>>,
}

impl MacPowerWatch {
    pub(super) fn new(emit: PowerEmit) -> Option<Self> {
        let _mtm = MainThreadMarker::new()?;

        let workspace_center: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSWorkspace").and_then(|cls| {
                // SAFETY: called on the main thread; `NSWorkspace.sharedWorkspace` and its
                // `notificationCenter` are AppKit singletons that live for the process lifetime.
                unsafe {
                    let workspace: *mut AnyObject = msg_send![cls, sharedWorkspace];
                    if workspace.is_null() {
                        return None;
                    }
                    msg_send![workspace, notificationCenter]
                }
            });

        let distributed_center: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSDistributedNotificationCenter").and_then(|cls| {
                // SAFETY: called on the main thread; `defaultCenter` is a Foundation singleton.
                unsafe { msg_send![cls, defaultCenter] }
            });

        Self::from_centers(workspace_center, distributed_center, emit)
    }

    pub(super) fn from_centers(
        workspace_center: Option<Retained<AnyObject>>,
        distributed_center: Option<Retained<AnyObject>>,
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
                if let Some(token) = add_observer(center, name, move || {
                    let event = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        step_mac(&mut guard, signal_fn())
                    };
                    if let Some(event) = event {
                        emit(event);
                    }
                }) {
                    workspace_tokens.push(token);
                }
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
                if let Some(token) = add_observer(center, name, move || {
                    let event = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        step_mac(&mut guard, signal)
                    };
                    if let Some(event) = event {
                        emit(event);
                    }
                }) {
                    distributed_tokens.push(token);
                }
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
    center: &AnyObject,
    name: &str,
    handler: impl Fn() + 'static,
) -> Option<Retained<AnyObject>> {
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
            eprintln!("rune: power notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    // SAFETY: `center` is a live `NSNotificationCenter` or `NSDistributedNotificationCenter`;
    // `addObserverForName:object:queue:usingBlock:` copies `block` and returns a retained opaque
    // observer token removed in `MacPowerWatch::drop`.
    unsafe {
        msg_send![
            center,
            addObserverForName: &*ns_name,
            object: std::ptr::null::<AnyObject>(),
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ]
    }
}

impl Drop for MacPowerWatch {
    fn drop(&mut self) {
        if let Some(center) = &self.workspace_center {
            for token in self.workspace_tokens.drain(..) {
                // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                unsafe {
                    let _: () = msg_send![&**center, removeObserver: &*token];
                }
            }
        }
        if let Some(center) = &self.distributed_center {
            for token in self.distributed_tokens.drain(..) {
                // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                unsafe {
                    let _: () = msg_send![&**center, removeObserver: &*token];
                }
            }
        }
    }
}
