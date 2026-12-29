//! Why the operating system started this process, captured before the first window opens.
//!
//! On macOS, AppKit delivers the initial `kCoreEventClass`/`kAEOpenApplication` (`'aevt'`/`'oapp'`)
//! Apple Event while calling `applicationDidFinishLaunching:`. Rune reads
//! `NSAppleEventManager.sharedAppleEventManager.currentAppleEvent` synchronously there—before
//! building the first window or running `App::on_ready`—and latches the result for the rest of the
//! process lifetime using only public Foundation and `AE` (`AERegistry.h` / `AppleEvents.h`) APIs.
//!
//! Other platforms currently report [`LaunchReason::Unknown`]. On Windows and Linux, apps can pass
//! a custom flag via `LoginItemOptions::arg` and inspect `std::env::args_os()`.

use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(test)]
mod tests;

/// Why the operating system started this process.
///
/// Captured once on macOS inside `applicationDidFinishLaunching:` before the first window is
/// created. Other platforms (and calls made before `applicationDidFinishLaunching:` runs) return
/// [`LaunchReason::Unknown`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[repr(u8)]
pub enum LaunchReason {
    /// No specific launch reason was reported by the OS, or launch has not finished yet.
    #[default]
    Unknown = 0,
    /// Opened directly (on macOS, a `kAEOpenApplication` event with no `keyAEPropData`).
    User = 1,
    /// Started automatically as a login item (on macOS, `keyAEPropData` equals
    /// `keyAELaunchedAsLogInItem`, `'lgit'`, including `SMAppService.mainAppService`).
    LoginItem = 2,
    /// Started automatically as a service item (on macOS, `keyAEPropData` equals
    /// `keyAELaunchedAsServiceItem`, `'svit'`).
    ServiceItem = 3,
}

impl LaunchReason {
    /// Whether the OS started this process as a login item.
    #[inline]
    pub const fn is_login_item(self) -> bool {
        matches!(self, Self::LoginItem)
    }

    /// Whether the OS started this process as a login item or a service item.
    #[inline]
    pub const fn is_background_item(self) -> bool {
        matches!(self, Self::LoginItem | Self::ServiceItem)
    }

    #[inline]
    const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::User,
            2 => Self::LoginItem,
            3 => Self::ServiceItem,
            _ => Self::Unknown,
        }
    }
}

static LAUNCH_REASON: AtomicU8 = AtomicU8::new(LaunchReason::Unknown as u8);

/// Returns why the operating system started this process.
///
/// On macOS, this is populated during `applicationDidFinishLaunching:` before the first window is
/// created, so it is valid inside [`App::windowless_if`](super::App::windowless_if),
/// [`App::on_ready`](super::App::on_ready), and for the remainder of the process. Calling it before
/// `App::run` reaches `applicationDidFinishLaunching:` returns [`LaunchReason::Unknown`].
///
/// On Windows, Linux, web, iOS, and Android, this currently returns [`LaunchReason::Unknown`].
/// Non-blocking and safe to call from any thread.
#[inline]
pub fn launch_reason() -> LaunchReason {
    LaunchReason::from_raw(LAUNCH_REASON.load(Ordering::Acquire))
}

/// Returns `true` when the operating system started this process as a login item.
///
/// Equivalent to `launch_reason().is_login_item()`. On macOS, this becomes valid during
/// `applicationDidFinishLaunching:` (including for apps registered with
/// `SMAppService.mainAppService` via `login_item::enable`). To skip opening the first window on a
/// login launch, use [`App::windowless_at_login`](super::App::windowless_at_login) or
/// [`App::windowless_if`](super::App::windowless_if).
///
/// On Windows, Linux, web, iOS, and Android, this currently returns `false`. Non-blocking and safe
/// to call from any thread.
#[inline]
pub fn launched_at_login() -> bool {
    launch_reason().is_login_item()
}

/// Latches the first non-[`LaunchReason::Unknown`] reason into `slot`.
///
/// Leaving `Unknown` unlatched lets an early probe (for example during
/// `applicationWillFinishLaunching:`, before AppKit dispatches `kAEOpenApplication`) stay open for
/// the real capture inside `applicationDidFinishLaunching:`.
#[cfg(any(target_os = "macos", test))]
fn record_into(slot: &AtomicU8, reason: LaunchReason) {
    if reason == LaunchReason::Unknown {
        return;
    }
    slot.compare_exchange(
        LaunchReason::Unknown as u8,
        reason as u8,
        Ordering::AcqRel,
        Ordering::Acquire,
    )
    .ok();
}

/// Public macOS Apple Event four-character codes (`CoreServices/AE/AppleEvents.h` and
/// `AERegistry.h`).
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)]
pub mod mac_ae {
    use super::LaunchReason;

    /// `'aevt'` (`kCoreEventClass`).
    #[doc(hidden)]
    pub const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
    /// `'oapp'` (`kAEOpenApplication`).
    #[doc(hidden)]
    pub const OPEN_APPLICATION: u32 = u32::from_be_bytes(*b"oapp");
    /// `'prdt'` (`keyAEPropData`).
    #[doc(hidden)]
    pub const PROP_DATA_KEYWORD: u32 = u32::from_be_bytes(*b"prdt");
    /// `'lgit'` (`keyAELaunchedAsLogInItem`).
    #[doc(hidden)]
    pub const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");
    /// `'svit'` (`keyAELaunchedAsServiceItem`).
    #[doc(hidden)]
    pub const LAUNCHED_AS_SERVICE_ITEM: u32 = u32::from_be_bytes(*b"svit");

    /// Classifies an optional `keyAEPropData` (`'prdt'`) four-character code from a
    /// `kCoreEventClass`/`kAEOpenApplication` Apple Event.
    #[doc(hidden)]
    pub const fn classify_open_application_prop(prop_code: Option<u32>) -> LaunchReason {
        match prop_code {
            None => LaunchReason::User,
            Some(LAUNCHED_AS_LOGIN_ITEM) => LaunchReason::LoginItem,
            Some(LAUNCHED_AS_SERVICE_ITEM) => LaunchReason::ServiceItem,
            Some(_) => LaunchReason::Unknown,
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use rune_objc::foundation::NSThread;
    use rune_objc::{AnyObject, autoreleasepool, class, msg_send};

    use super::{LAUNCH_REASON, LaunchReason, launch_reason, mac_ae, record_into};

    /// Classifies an `NSAppleEventDescriptor` representing the current launch Apple Event (or
    /// `None` when no Apple Event is currently being dispatched).
    pub(super) fn classify_apple_event(event: Option<&AnyObject>) -> LaunchReason {
        let Some(event) = event else {
            return LaunchReason::Unknown;
        };
        // SAFETY: `event` is an `NSAppleEventDescriptor`; every selector below is a public
        // Foundation method returning an `OSType` (`u32`) or an autoreleased descriptor / nil.
        autoreleasepool(|| unsafe {
            let class_code: u32 = msg_send![event, eventClass];
            let id_code: u32 = msg_send![event, eventID];
            if class_code != mac_ae::CORE_EVENT_CLASS || id_code != mac_ae::OPEN_APPLICATION {
                return LaunchReason::Unknown;
            }
            let mut desc: *mut AnyObject =
                msg_send![event, paramDescriptorForKeyword: mac_ae::PROP_DATA_KEYWORD];
            if desc.is_null() {
                desc = msg_send![event, attributeDescriptorForKeyword: mac_ae::PROP_DATA_KEYWORD];
            }
            let Some(desc) = desc.as_ref() else {
                return mac_ae::classify_open_application_prop(None);
            };
            let mut code: u32 = msg_send![desc, enumCodeValue];
            if code == 0 {
                code = msg_send![desc, typeCodeValue];
            }
            mac_ae::classify_open_application_prop(Some(code))
        })
    }

    /// Captures the launch reason synchronously from
    /// `NSAppleEventManager.sharedAppleEventManager.currentAppleEvent` on the main thread.
    ///
    /// Idempotent once a concrete (non-[`LaunchReason::Unknown`]) reason has been recorded.
    pub(crate) fn capture_current_apple_event() {
        if launch_reason() != LaunchReason::Unknown || !NSThread::is_main_thread() {
            return;
        }
        // SAFETY: verified main thread above; `sharedAppleEventManager` and `currentAppleEvent`
        // are public Foundation selectors returning autoreleased objects or nil.
        let reason = autoreleasepool(|| unsafe {
            let manager: *mut AnyObject =
                msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
            let Some(manager) = manager.as_ref() else {
                return LaunchReason::Unknown;
            };
            let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
            classify_apple_event(event.as_ref())
        });
        record_into(&LAUNCH_REASON, reason);
    }

    /// Clears the `applicationDidFinishLaunching:` hook when the event loop exits.
    pub(crate) struct MacosLaunchReasonGuard;

    impl Drop for MacosLaunchReasonGuard {
        fn drop(&mut self) {
            winit::platform::macos::set_did_finish_launching_handler(None);
        }
    }

    /// Installs [`capture_current_apple_event`] on `RuneApplicationDelegate`'s
    /// `applicationDidFinishLaunching:` callback so the launch event is recorded before initial
    /// events run (and even when `with_init_before_finish_launching(true)` dispatched them earlier).
    pub(crate) fn install_macos_guard() -> MacosLaunchReasonGuard {
        winit::platform::macos::set_did_finish_launching_handler(Some(capture_current_apple_event));
        MacosLaunchReasonGuard
    }
}

#[cfg(target_os = "macos")]
pub(crate) use mac::{capture_current_apple_event, install_macos_guard};
