//! UIKit `NSNotificationCenter` observers and system preference readers for `RuneView`:
//! foreground/background/active transitions, memory warnings, termination, Reduce Motion,
//! and Dynamic Type (`UIContentSizeCategory`).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char};
use std::ptr;
use std::sync::Arc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_foundation::NSString;

use crate::platform::main_queue;

use super::super::display_link::WakeSlot;
use super::super::lifecycle::{self, LifecycleNotification, OBSERVED_NOTIFICATIONS};
use super::super::machine::Event;
use super::step_view_retained;
use super::tint::read_view_accent;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null `NSNotificationName` (`NSString * const`) constants exported by
    // UIKit since iOS 8.0 (Rune targets iOS 15.0+).
    static UIAccessibilityDarkerSystemColorsStatusDidChangeNotification: &'static NSString;
    static UIAccessibilityReduceTransparencyStatusDidChangeNotification: &'static NSString;
}

/// Reads the live iOS Reduce Motion setting (`UIAccessibilityIsReduceMotionEnabled`).
pub(super) fn read_reduce_motion() -> bool {
    crate::platform::preferences::reduced_motion()
}

/// Reads the live iOS Increase Contrast setting (`UIAccessibilityDarkerSystemColorsEnabled`).
pub(super) fn read_increased_contrast() -> bool {
    crate::platform::preferences::increased_contrast_with(false)
}

/// Reads the live iOS Reduce Transparency setting (`UIAccessibilityIsReduceTransparencyEnabled`).
pub(super) fn read_reduced_transparency() -> bool {
    crate::platform::preferences::reduced_transparency()
}

/// Reads the effective Dynamic Type text scale for `view`, checking the view's own
/// `traitCollection.preferredContentSizeCategory` first (so SwiftUI `.dynamicTypeSize(...)`
/// overrides apply) and falling back to the app-wide Dynamic Type body size.
pub(super) unsafe fn read_view_text_scale(view: &AnyObject) -> f32 {
    // SAFETY: `traitCollection` and `preferredContentSizeCategory` are standard main-thread
    // `UIView` / `UITraitCollection` properties on iOS 10+.
    unsafe {
        let traits: *mut AnyObject = msg_send![view, traitCollection];
        if !traits.is_null() {
            let category: *mut AnyObject = msg_send![traits, preferredContentSizeCategory];
            if !category.is_null() {
                let utf8: *const c_char = msg_send![category, UTF8String];
                if !utf8.is_null()
                    && let Ok(name) = CStr::from_ptr(utf8).to_str()
                    && let Some(scale) = lifecycle::content_size_category_to_text_scale(name)
                {
                    return scale;
                }
            }
        }
    }
    lifecycle::sanitize_text_scale(crate::platform::text_scale::current())
}

/// Re-samples Reduce Motion, Increase Contrast, Reduce Transparency, Dynamic Type, and tint
/// color for a strongly retained live `RuneView` (called on attach, foreground, and become-active).
pub(super) unsafe fn sync_system_preferences(view: &Retained<AnyObject>) {
    // SAFETY: caller holds a strongly retained live `RuneView` on UIKit's main thread.
    unsafe {
        let reduced = read_reduce_motion();
        let increased_contrast = read_increased_contrast();
        let reduced_transparency = read_reduced_transparency();
        let text_scale = read_view_text_scale(&**view);
        let accent = read_view_accent(&**view);
        step_view_retained(view, Event::ReduceMotionChanged(reduced));
        step_view_retained(view, Event::IncreasedContrastChanged(increased_contrast));
        step_view_retained(view, Event::ReducedTransparencyChanged(reduced_transparency));
        step_view_retained(view, Event::TextScaleChanged(text_scale));
        step_view_retained(view, Event::TintChanged(accent));
    }
}

unsafe fn deliver_notification(view: &Retained<AnyObject>, kind: LifecycleNotification) {
    // SAFETY: caller holds a strongly retained live `RuneView` on UIKit's main thread.
    unsafe {
        match kind {
            LifecycleNotification::WillResignActive => {
                step_view_retained(view, Event::ResignActive);
            }
            LifecycleNotification::DidBecomeActive => {
                sync_system_preferences(view);
                step_view_retained(view, Event::BecomeActive);
            }
            LifecycleNotification::DidEnterBackground => {
                step_view_retained(view, Event::Backgrounded);
            }
            LifecycleNotification::WillEnterForeground => {
                sync_system_preferences(view);
                step_view_retained(view, Event::Foregrounded);
            }
            LifecycleNotification::WillTerminate => {
                step_view_retained(view, Event::WillTerminate);
            }
            LifecycleNotification::DidReceiveMemoryWarning => {
                step_view_retained(view, Event::MemoryWarning);
            }
            LifecycleNotification::ReduceMotionChanged => {
                step_view_retained(view, Event::ReduceMotionChanged(read_reduce_motion()));
            }
            LifecycleNotification::IncreasedContrastChanged => {
                step_view_retained(view, Event::IncreasedContrastChanged(read_increased_contrast()));
            }
            LifecycleNotification::ReducedTransparencyChanged => {
                step_view_retained(
                    view,
                    Event::ReducedTransparencyChanged(read_reduced_transparency()),
                );
            }
            LifecycleNotification::ContentSizeCategoryChanged => {
                let scale = read_view_text_scale(&**view);
                step_view_retained(view, Event::TextScaleChanged(scale));
            }
        }
    }
}

/// Registers UIKit lifecycle, memory-warning, Reduce Motion, and Dynamic Type observers on
/// `NSNotificationCenter.defaultCenter` forwarding into `RuneView`.
pub(super) unsafe fn register_observers(slot: Arc<WakeSlot>) -> Vec<Retained<AnyObject>> {
    let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else {
        return Vec::new();
    };
    // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };
    let mut tokens = Vec::with_capacity(OBSERVED_NOTIFICATIONS.len());
    for &(name, kind) in OBSERVED_NOTIFICATIONS {
        let slot_cb = Arc::clone(&slot);
        let block = RcBlock::new(move |_: *mut AnyObject| {
            match lifecycle::classify_observer_dispatch(
                MainThreadMarker::new().is_some(),
                slot_cb.is_alive(),
            ) {
                lifecycle::ObserverDispatch::DeliverImmediate => {
                    if let Some(view) = slot_cb.upgrade() {
                        // SAFETY: main-thread notification delivery with a strongly retained live `RuneView`.
                        unsafe { deliver_notification(&view, kind) };
                    }
                }
                lifecycle::ObserverDispatch::HopToMainQueue => {
                    let slot_main = Arc::clone(&slot_cb);
                    main_queue::on_main(move || {
                        if let Some(view) = slot_main.upgrade() {
                            // SAFETY: main-queue dispatch with a strongly retained live `RuneView`.
                            unsafe { deliver_notification(&view, kind) };
                        }
                    });
                }
                lifecycle::ObserverDispatch::DropDead => {}
            }
        });
        let ns_name_owned;
        let ns_name: &NSString = match kind {
            // SAFETY: immutable UIKit `NSNotificationName` global (iOS 8.0+).
            LifecycleNotification::IncreasedContrastChanged => unsafe {
                UIAccessibilityDarkerSystemColorsStatusDidChangeNotification
            },
            // SAFETY: immutable UIKit `NSNotificationName` global (iOS 8.0+).
            LifecycleNotification::ReducedTransparencyChanged => unsafe {
                UIAccessibilityReduceTransparencyStatusDidChangeNotification
            },
            _ => {
                ns_name_owned = NSString::from_str(name);
                &ns_name_owned
            }
        };
        // SAFETY: `addObserverForName:object:queue:usingBlock:` returns a retained token removed on teardown.
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: ns_name,
                object: ptr::null::<AnyObject>(),
                queue: ptr::null::<AnyObject>(),
                usingBlock: &*block
            ]
        };
        if let Some(token) = token {
            tokens.push(token);
        }
    }
    tokens
}

/// Removes all notification tokens previously returned by [`register_observers`].
pub(super) unsafe fn remove_observers(observers: &mut Vec<Retained<AnyObject>>) {
    if observers.is_empty() {
        return;
    }
    if let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") {
        // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
        let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };
        for token in observers.drain(..) {
            // SAFETY: each `token` was returned by `addObserverForName:object:queue:usingBlock:`.
            unsafe {
                let _: () = msg_send![&*center, removeObserver: &*token];
            }
        }
    } else {
        observers.clear();
    }
}