//! UIKit `UIBackgroundModes` (`audio`) detection and `UIBackgroundTaskIdentifier` assertion holder
//! for iOS background `AppSpec::poll` turns.

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::{NSArray, NSBundle, NSString};
use rune_objc::{AnyObject, RcBlock, autoreleasepool, class, lookup_class, msg_send};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::{downcast_ref, read_nsstring_if_kind};
use crate::platform::ios::machine::Event;
use crate::platform::main_queue;

use super::step::step_view_retained;

/// UIKit's `UIBackgroundTaskInvalid` sentinel (`NSUInteger(0)`).
const UI_BACKGROUND_TASK_INVALID: usize = 0;
/// Internal sentinel written by the expiration handler so `begin` never leaks a task if the
/// handler fires before the returned identifier is stored, and `end` never double-ends it.
const TASK_EXPIRED_SENTINEL: usize = usize::MAX;

/// Returns whether the main bundle's `Info.plist` declares `"audio"` in `UIBackgroundModes`.
///
/// Cached for the lifetime of the process (`Info.plist` is immutable at runtime).
pub(super) fn has_audio_background_mode() -> bool {
    static AUDIO_MODE: OnceLock<bool> = OnceLock::new();
    *AUDIO_MODE.get_or_init(|| {
        autoreleasepool(|| {
            let key = NSString::from_str("UIBackgroundModes");
            let Some(val) = NSBundle::main_bundle().object_for_info_dictionary_key(&key) else {
                return false;
            };
            // SAFETY: `val` is a live Foundation object from `Info.plist`.
            let Some(arr) = (unsafe { downcast_ref::<NSArray>(&val, class!(NSArray)) }) else {
                return false;
            };
            for idx in 0..arr.count() {
                // SAFETY: `item` is a live retained element of `UIBackgroundModes`.
                if let Some(item) = arr.object_at_index(idx)
                    && unsafe { read_nsstring_if_kind(&item) }.as_deref() == Some("audio")
                {
                    return true;
                }
            }
            false
        })
    })
}

/// # Safety
/// `id` must be a live `UIBackgroundTaskIdentifier` returned by
/// `beginBackgroundTaskWithName:expirationHandler:` that has not already been ended.
unsafe fn end_raw_background_task(id: usize) {
    autoreleasepool(|| {
        let Some(app_cls) = lookup_class(c"UIApplication") else {
            return;
        };
        // SAFETY: `UIApplication.sharedApplication` is a process-lifetime singleton and
        // `endBackgroundTask:` is documented thread-safe by UIKit.
        unsafe {
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, endBackgroundTask: id];
            }
        }
    });
}

/// Owns at most one active UIKit `UIBackgroundTaskIdentifier` assertion and ends it cleanly on
/// expiration, deactivation, or `Drop`.
#[derive(Default)]
pub(super) struct BackgroundTaskHolder {
    active: Option<Arc<AtomicUsize>>,
}

impl BackgroundTaskHolder {
    /// Synchronizes the UIKit background task assertion with `want`.
    pub(super) fn sync(&mut self, want: bool, slot: &Arc<WakeSlot>) {
        if want {
            if let Some(ref cur) = self.active {
                let id = cur.load(Ordering::Acquire);
                if id != UI_BACKGROUND_TASK_INVALID && id != TASK_EXPIRED_SENTINEL {
                    return;
                }
            }
            self.begin(slot);
        } else {
            self.end();
        }
    }

    /// Ends any active UIKit background task assertion. Safe to call repeatedly.
    pub(super) fn end(&mut self) {
        if let Some(slot_id) = self.active.take() {
            let prev = slot_id.swap(UI_BACKGROUND_TASK_INVALID, Ordering::AcqRel);
            if prev != UI_BACKGROUND_TASK_INVALID && prev != TASK_EXPIRED_SENTINEL {
                // SAFETY: `prev` is a live `UIBackgroundTaskIdentifier` owned by `self` and
                // atomically claimed by this swap so it is ended at most once.
                unsafe { end_raw_background_task(prev) };
            }
        }
    }

    fn begin(&mut self, slot: &Arc<WakeSlot>) {
        self.end();
        if !slot.is_alive() {
            return;
        }
        autoreleasepool(|| {
            let Some(app_cls) = lookup_class(c"UIApplication") else {
                return;
            };
            // SAFETY: `UIApplication.sharedApplication` is a process-lifetime singleton.
            let app: *mut AnyObject = unsafe { msg_send![app_cls, sharedApplication] };
            if app.is_null() {
                return;
            }
            let task_id = Arc::new(AtomicUsize::new(UI_BACKGROUND_TASK_INVALID));
            let expired_id = Arc::clone(&task_id);
            let expired_slot = Arc::clone(slot);
            let handler = RcBlock::new(move || {
                let _ok = catch_unwind(AssertUnwindSafe(|| {
                    let prev = expired_id.swap(TASK_EXPIRED_SENTINEL, Ordering::AcqRel);
                    if prev != UI_BACKGROUND_TASK_INVALID && prev != TASK_EXPIRED_SENTINEL {
                        // SAFETY: synchronously end the expiring task before returning so UIKit
                        // never terminates the process with `0x8badf00d`.
                        unsafe { end_raw_background_task(prev) };
                    }
                    if expired_slot.is_alive() {
                        let notify_slot = Arc::clone(&expired_slot);
                        main_queue::on_main(move || {
                            if let Some(view) = notify_slot.upgrade() {
                                // SAFETY: running on main queue with a strongly retained `RuneView`.
                                unsafe { step_view_retained(&view, Event::BackgroundTaskExpired) };
                            }
                        });
                    }
                }))
                .is_ok();
            });
            let name = NSString::from_str("rune.background-poll");
            // SAFETY: `app` is the live `UIApplication` singleton; UIKit copies `handler` and
            // invokes it if background execution time expires.
            let id: usize = unsafe {
                msg_send![
                    app,
                    beginBackgroundTaskWithName: name.as_objc_ptr(),
                    expirationHandler: handler.as_ptr()
                ]
            };
            if id == UI_BACKGROUND_TASK_INVALID || id == TASK_EXPIRED_SENTINEL {
                return;
            }
            if task_id
                .compare_exchange(
                    UI_BACKGROUND_TASK_INVALID,
                    id,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                // SAFETY: expiration handler ran before `id` was stored; end immediately.
                unsafe { end_raw_background_task(id) };
                return;
            }
            self.active = Some(task_id);
        });
    }
}

impl Drop for BackgroundTaskHolder {
    fn drop(&mut self) {
        self.end();
    }
}
