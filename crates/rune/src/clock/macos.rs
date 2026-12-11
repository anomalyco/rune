//! macOS wall-clock, time-zone, and sleep-wake observer via
//! `NSNotificationCenter.defaultCenter` (`NSSystemTimeZoneDidChangeNotification`,
//! `NSSystemClockDidChangeNotification`) and `NSWorkspace.sharedWorkspace.notificationCenter`
//! (`NSWorkspaceDidWakeNotification`). Cleanly unregistered on `Drop`.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_foundation::NSString;

use super::{
    APPLE_SYSTEM_CLOCK_DID_CHANGE, APPLE_TIME_ZONE_DID_CHANGE, ClockChangeKind, ClockEmit,
    MAC_WORKSPACE_DID_WAKE, map_apple_clock_notification,
};

/// Active macOS notification observers for time-zone, system clock, and wake transitions.
/// Every observer token is removed from its center in `Drop`.
pub(super) struct MacClockWatch {
    default_center: Option<Retained<AnyObject>>,
    default_tokens: Vec<Retained<AnyObject>>,
    workspace_center: Option<Retained<AnyObject>>,
    workspace_tokens: Vec<Retained<AnyObject>>,
}

impl MacClockWatch {
    pub(super) fn new(emit: ClockEmit) -> Option<Self> {
        let _mtm = MainThreadMarker::new()?;

        let default_center: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSNotificationCenter").and_then(|cls| {
                // SAFETY: called on the main thread; `defaultCenter` is a Foundation singleton.
                unsafe { msg_send![cls, defaultCenter] }
            });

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

        Self::from_centers(default_center, workspace_center, emit)
    }

    pub(super) fn from_centers(
        default_center: Option<Retained<AnyObject>>,
        workspace_center: Option<Retained<AnyObject>>,
        emit: ClockEmit,
    ) -> Option<Self> {
        let mut default_tokens = Vec::new();
        if let Some(center) = &default_center {
            for name in [APPLE_TIME_ZONE_DID_CHANGE, APPLE_SYSTEM_CLOCK_DID_CHANGE] {
                if let Some(kind) = map_apple_clock_notification(name)
                    && let Some(token) = add_observer(center, name, emit.clone(), kind)
                {
                    default_tokens.push(token);
                }
            }
        }

        let mut workspace_tokens = Vec::new();
        if let Some(center) = &workspace_center
            && let Some(kind) = map_apple_clock_notification(MAC_WORKSPACE_DID_WAKE)
            && let Some(token) = add_observer(center, MAC_WORKSPACE_DID_WAKE, emit, kind)
        {
            workspace_tokens.push(token);
        }

        if default_tokens.is_empty() && workspace_tokens.is_empty() {
            return None;
        }
        Some(Self {
            default_center,
            default_tokens,
            workspace_center,
            workspace_tokens,
        })
    }
}

fn add_observer(
    center: &AnyObject,
    name: &str,
    emit: ClockEmit,
    kind: ClockChangeKind,
) -> Option<Retained<AnyObject>> {
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(kind))).is_err() {
            eprintln!("rune: clock notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    // SAFETY: `center` is a live `NSNotificationCenter`; `addObserverForName:object:queue:usingBlock:`
    // copies `block` and returns a retained opaque observer token removed in `MacClockWatch::drop`.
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

impl Drop for MacClockWatch {
    fn drop(&mut self) {
        if let Some(center) = &self.default_center {
            for token in self.default_tokens.drain(..) {
                // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                unsafe {
                    let () = msg_send![&**center, removeObserver: &*token];
                }
            }
        }
        if let Some(center) = &self.workspace_center {
            for token in self.workspace_tokens.drain(..) {
                // SAFETY: `token` was returned by `center`'s `addObserverForName:object:queue:usingBlock:`.
                unsafe {
                    let () = msg_send![&**center, removeObserver: &*token];
                }
            }
        }
    }
}