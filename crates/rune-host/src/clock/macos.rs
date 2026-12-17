//! macOS wall-clock, time-zone, and sleep-wake observer via
//! `NSNotificationCenter.defaultCenter` (`NSSystemTimeZoneDidChangeNotification`,
//! `NSSystemClockDidChangeNotification`) and `NSWorkspace.sharedWorkspace.notificationCenter`
//! (`NSWorkspaceDidWakeNotification`). Cleanly unregistered on `Drop`.

#![allow(unsafe_code)]

use std::ptr::NonNull;

use rune_objc::app_kit::NSWorkspace;
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class};

use super::{
    APPLE_SYSTEM_CLOCK_DID_CHANGE, APPLE_TIME_ZONE_DID_CHANGE, ClockChangeKind, ClockEmit,
    MAC_WORKSPACE_DID_WAKE, map_apple_clock_notification,
};

/// Active macOS notification observers for time-zone, system clock, and wake transitions.
/// Every observer token is removed from its center in `Drop`.
#[doc(hidden)] pub struct MacClockWatch {
    default_center: Option<Retained<NSNotificationCenter>>,
    default_tokens: Vec<Retained<AnyObject>>,
    workspace_center: Option<Retained<NSNotificationCenter>>,
    workspace_tokens: Vec<Retained<AnyObject>>,
}

impl MacClockWatch {
    #[doc(hidden)] pub fn new(emit: ClockEmit) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }

        autoreleasepool(|| {
            let default_center = lookup_class(c"NSNotificationCenter")
                .map(|_| NSNotificationCenter::default_center());
            let workspace_center = lookup_class(c"NSWorkspace")
                .map(|_| NSWorkspace::shared_workspace().notification_center());
            Self::from_centers(default_center, workspace_center, emit)
        })
    }

    #[doc(hidden)] pub fn from_centers(
        default_center: Option<Retained<NSNotificationCenter>>,
        workspace_center: Option<Retained<NSNotificationCenter>>,
        emit: ClockEmit,
    ) -> Option<Self> {
        let mut default_tokens = Vec::new();
        if let Some(center) = &default_center {
            for name in [APPLE_TIME_ZONE_DID_CHANGE, APPLE_SYSTEM_CLOCK_DID_CHANGE] {
                if let Some(kind) = map_apple_clock_notification(name) {
                    default_tokens.push(add_observer(center, name, emit.clone(), kind));
                }
            }
        }

        let mut workspace_tokens = Vec::new();
        if let Some(center) = &workspace_center
            && let Some(kind) = map_apple_clock_notification(MAC_WORKSPACE_DID_WAKE)
        {
            workspace_tokens.push(add_observer(center, MAC_WORKSPACE_DID_WAKE, emit, kind));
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
    center: &NSNotificationCenter,
    name: &str,
    emit: ClockEmit,
    kind: ClockChangeKind,
) -> Retained<AnyObject> {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| emit(kind))).is_err() {
            eprintln!("rune: clock notification callback panicked");
        }
    });
    let ns_name = NSString::from_str(name);
    autoreleasepool(|| {
        // SAFETY: `center` is a live `NSNotificationCenter`; `block` captures only
        // `'static + Send + Sync` state (`ClockEmit` and `ClockChangeKind`) and catches panics
        // before unwinding across the Objective-C ABI boundary. `add_observer_for_name` copies
        // `block` and retains the returned `+0` opaque observer token before the pool drains, and
        // `MacClockWatch::drop` removes it via `remove_observer`.
        unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
    })
}

impl Drop for MacClockWatch {
    fn drop(&mut self) {
        if let Some(center) = &self.default_center {
            for token in self.default_tokens.drain(..) {
                center.remove_observer(&token);
            }
        }
        if let Some(center) = &self.workspace_center {
            for token in self.workspace_tokens.drain(..) {
                center.remove_observer(&token);
            }
        }
    }
}
