//! UIKit `NSNotificationCenter` observers for iOS accessibility status and display preferences.

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;

use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSString, NSThread};
use rune_objc::{AnyObject, RcBlock, Retained};

use crate::platform::main_queue;

use super::super::display_link::WakeSlot;
use super::super::lifecycle::{ObserverDispatch, classify_observer_dispatch};
use super::{dispatch_a11y_settings_changed, dispatch_a11y_status_changed};

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    static UIAccessibilityDarkerSystemColorsStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityReduceTransparencyStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityBoldTextStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityButtonShapesEnabledStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification: *const AnyObject;
    static UIAccessibilityInvertColorsStatusDidChangeNotification: *const AnyObject;
}

unsafe fn add_a11y_observer(
    center: &NSNotificationCenter,
    ns_name: &NSString,
    slot: Arc<WakeSlot>,
    deliver: unsafe fn(&Retained<AnyObject>),
) -> Retained<AnyObject> {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        match classify_observer_dispatch(NSThread::is_main_thread(), slot.is_alive()) {
            ObserverDispatch::DeliverImmediate => {
                if let Some(view) = slot.upgrade() {
                    // SAFETY: verified main-thread notification delivery with a live `RuneView`.
                    unsafe { deliver(&view) };
                }
            }
            ObserverDispatch::HopToMainQueue => {
                let slot_main = Arc::clone(&slot);
                main_queue::on_main(move || {
                    if let Some(view) = slot_main.upgrade() {
                        // SAFETY: main-queue dispatch with a strongly retained live `RuneView`.
                        unsafe { deliver(&view) };
                    }
                });
            }
            ObserverDispatch::DropDead => {}
        }
    });
    // SAFETY: `block` captures only `Send + Sync` state (`Arc<WakeSlot>` and fn pointer) and hops
    // to the main queue when fired off-main; nil object/queue delivers synchronously and the
    // returned token is removed on `RuneView` teardown.
    unsafe { center.add_observer_for_name(Some(ns_name), None, None, &block) }
}

/// Registers UIKit accessibility status and display-preference observers on `NSNotificationCenter`.
pub(in crate::platform::ios) unsafe fn register_a11y_observers(
    slot: Arc<WakeSlot>,
) -> Vec<Retained<AnyObject>> {
    let center = NSNotificationCenter::default_center();

    let status_names = [
        "UIAccessibilityVoiceOverStatusDidChangeNotification",
        "UIAccessibilitySwitchControlStatusDidChangeNotification",
    ];
    // SAFETY: immutable UIKit `NSNotificationName` globals (iOS 4..14; Rune targets 15+).
    let setting_names: [*const AnyObject; 6] = unsafe {
        [
            UIAccessibilityDarkerSystemColorsStatusDidChangeNotification,
            UIAccessibilityReduceTransparencyStatusDidChangeNotification,
            UIAccessibilityBoldTextStatusDidChangeNotification,
            UIAccessibilityButtonShapesEnabledStatusDidChangeNotification,
            UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification,
            UIAccessibilityInvertColorsStatusDidChangeNotification,
        ]
    };

    let mut tokens = Vec::with_capacity(status_names.len() + setting_names.len());
    for name in status_names {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a valid `NSNotificationCenter` and `slot` outlives observer block.
        tokens.push(unsafe {
            add_a11y_observer(
                &center,
                &ns_name,
                Arc::clone(&slot),
                dispatch_a11y_status_changed,
            )
        });
    }
    for raw_name in setting_names {
        // SAFETY: `raw_name` is null or a live immutable UIKit `NSNotificationName` (`NSString *`).
        if let Some(ns_name) = unsafe { NSString::retain_ptr(raw_name) } {
            // SAFETY: `center` is a valid `NSNotificationCenter` and `slot` outlives observer block.
            tokens.push(unsafe {
                add_a11y_observer(
                    &center,
                    &ns_name,
                    Arc::clone(&slot),
                    dispatch_a11y_settings_changed,
                )
            });
        }
    }
    tokens
}
