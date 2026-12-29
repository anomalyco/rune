//! UIKit `NSNotificationCenter` observers and system preference readers for `RuneView`:
//! foreground/background/active transitions, memory warnings, termination, Reduce Motion,
//! and Dynamic Type (`UIContentSizeCategory`).

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;

use rune_objc::foundation::{
    NSCurrentLocaleDidChangeNotification, NSNotification, NSNotificationCenter, NSString,
    NSSystemClockDidChangeNotification, NSThread,
};
use rune_objc::{AnyObject, RcBlock, Retained, msg_send};

use crate::platform::ios::host::objc::read_nsstring_if_kind;
use crate::platform::main_queue;

use super::super::display_link::WakeSlot;
use super::super::lifecycle::{self, LifecycleNotification, OBSERVED_NOTIFICATIONS};
use super::super::machine::Event;
use super::large_content;
use super::step_view_retained;
use super::tint::read_view_accent;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    // SAFETY: immutable, non-null `NSNotificationName` (`NSString * const`) constants exported by
    // UIKit since iOS 8.0 (Rune targets iOS 15.0+).
    static UIAccessibilityDarkerSystemColorsStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityReduceTransparencyStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityBoldTextStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityButtonShapesEnabledStatusDidChangeNotification: *const AnyObject;
    static UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification: *const AnyObject;
    static UIAccessibilityInvertColorsStatusDidChangeNotification: *const AnyObject;
    static UILargeContentViewerInteractionEnabledStatusDidChangeNotification: *const AnyObject;
    static UIApplicationUserDidTakeScreenshotNotification: *const AnyObject;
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

/// Reads the live iOS Bold Text setting (`UIAccessibilityIsBoldTextEnabled`).
pub(super) fn read_bold_text() -> bool {
    crate::platform::preferences::bold_text()
}

/// Reads the live iOS Button Shapes setting (`UIAccessibilityButtonShapesEnabled`).
pub(super) fn read_button_shapes() -> bool {
    crate::platform::preferences::button_shapes()
}

/// Reads the live iOS Differentiate Without Color setting (`UIAccessibilityShouldDifferentiateWithoutColor`).
pub(super) fn read_differentiate_without_color() -> bool {
    crate::platform::preferences::differentiate_without_color()
}

/// Reads the live iOS Invert Colors / Smart Invert setting (`UIAccessibilityIsInvertColorsEnabled`).
pub(super) fn read_invert_colors() -> bool {
    crate::platform::preferences::invert_colors()
}

/// Reads the live iOS 12/24-hour preference (`NSDateFormatter.dateFormatFromTemplate("j", ...)`).
pub(super) fn read_hour_cycle() -> crate::HourCycle {
    crate::platform::hour_cycle::current()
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
            if let Some(name) = category.as_ref().and_then(|o| read_nsstring_if_kind(o)) {
                if let Some(scale) = lifecycle::content_size_category_to_text_scale(&name) {
                    return scale;
                }
            }
        }
    }
    lifecycle::sanitize_text_scale(crate::platform::text_scale::current())
}

/// Re-samples Reduce Motion, Increase Contrast, Reduce Transparency, Bold Text, Button Shapes,
/// Differentiate Without Color, Invert Colors, Dynamic Type, and tint color for a strongly
/// retained live `RuneView` (called on attach, foreground, and become-active).
pub(super) unsafe fn sync_system_preferences(view: &Retained<AnyObject>) {
    // SAFETY: caller holds a strongly retained live `RuneView` on UIKit's main thread.
    unsafe {
        let reduced = read_reduce_motion();
        let increased_contrast = read_increased_contrast();
        let reduced_transparency = read_reduced_transparency();
        let bold_text = read_bold_text();
        let button_shapes = read_button_shapes();
        let differentiate_without_color = read_differentiate_without_color();
        let invert_colors = read_invert_colors();
        let text_scale = read_view_text_scale(&**view);
        let hour_cycle = read_hour_cycle();
        let large_content_enabled = large_content::read_large_content_viewer_enabled();
        let accent = read_view_accent(&**view);
        step_view_retained(view, Event::ReduceMotionChanged(reduced));
        step_view_retained(view, Event::IncreasedContrastChanged(increased_contrast));
        step_view_retained(view, Event::ReducedTransparencyChanged(reduced_transparency));
        step_view_retained(view, Event::BoldTextChanged(bold_text));
        step_view_retained(view, Event::ButtonShapesChanged(button_shapes));
        step_view_retained(
            view,
            Event::DifferentiateWithoutColorChanged(differentiate_without_color),
        );
        step_view_retained(view, Event::InvertColorsChanged(invert_colors));
        step_view_retained(view, Event::TextScaleChanged(text_scale));
        step_view_retained(view, Event::HourCycleChanged(hour_cycle));
        step_view_retained(
            view,
            Event::LargeContentViewerEnabledChanged(large_content_enabled),
        );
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
                super::dispatch_memory_warning_once(&**view);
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
            LifecycleNotification::BoldTextChanged => {
                step_view_retained(view, Event::BoldTextChanged(read_bold_text()));
            }
            LifecycleNotification::ButtonShapesChanged => {
                step_view_retained(view, Event::ButtonShapesChanged(read_button_shapes()));
            }
            LifecycleNotification::DifferentiateWithoutColorChanged => {
                step_view_retained(
                    view,
                    Event::DifferentiateWithoutColorChanged(read_differentiate_without_color()),
                );
            }
            LifecycleNotification::InvertColorsChanged => {
                step_view_retained(view, Event::InvertColorsChanged(read_invert_colors()));
            }
            LifecycleNotification::ContentSizeCategoryChanged => {
                let scale = read_view_text_scale(&**view);
                step_view_retained(view, Event::TextScaleChanged(scale));
                step_view_retained(
                    view,
                    Event::LargeContentViewerEnabledChanged(
                        large_content::read_large_content_viewer_enabled(),
                    ),
                );
            }
            LifecycleNotification::LargeContentViewerEnabledChanged => {
                step_view_retained(
                    view,
                    Event::LargeContentViewerEnabledChanged(
                        large_content::read_large_content_viewer_enabled(),
                    ),
                );
            }
            LifecycleNotification::TimeZoneChanged => {
                step_view_retained(view, Event::ClockChanged(crate::ClockChangeKind::TimeZoneChanged));
            }
            LifecycleNotification::LocaleChanged => {
                step_view_retained(view, Event::HourCycleChanged(read_hour_cycle()));
            }
            LifecycleNotification::SystemClockChanged => {
                step_view_retained(view, Event::ClockChanged(crate::ClockChangeKind::SystemClockAdjusted));
                step_view_retained(view, Event::HourCycleChanged(read_hour_cycle()));
            }
            LifecycleNotification::SignificantTimeChange => {
                step_view_retained(view, Event::ClockChanged(crate::ClockChangeKind::SignificantTimeChange));
            }
        }
    }
}

/// Registers UIKit lifecycle, memory-warning, Reduce Motion, and Dynamic Type observers on
/// `NSNotificationCenter.defaultCenter` forwarding into `RuneView`.
pub(super) unsafe fn register_observers(slot: Arc<WakeSlot>) -> Vec<Retained<AnyObject>> {
    let center = NSNotificationCenter::default_center();
    let mut tokens = Vec::with_capacity(OBSERVED_NOTIFICATIONS.len());
    for &(name, kind) in OBSERVED_NOTIFICATIONS {
        let slot_cb = Arc::clone(&slot);
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            match lifecycle::classify_observer_dispatch(
                NSThread::is_main_thread(),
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
        // SAFETY: immutable UIKit/Foundation `NSNotificationName` globals (`NSString * const`).
        let global_name: Option<*const AnyObject> = unsafe {
            match kind {
                LifecycleNotification::IncreasedContrastChanged => {
                    Some(UIAccessibilityDarkerSystemColorsStatusDidChangeNotification)
                }
                LifecycleNotification::ReducedTransparencyChanged => {
                    Some(UIAccessibilityReduceTransparencyStatusDidChangeNotification)
                }
                LifecycleNotification::BoldTextChanged => {
                    Some(UIAccessibilityBoldTextStatusDidChangeNotification)
                }
                LifecycleNotification::ButtonShapesChanged => {
                    Some(UIAccessibilityButtonShapesEnabledStatusDidChangeNotification)
                }
                LifecycleNotification::DifferentiateWithoutColorChanged => {
                    Some(UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification)
                }
                LifecycleNotification::InvertColorsChanged => {
                    Some(UIAccessibilityInvertColorsStatusDidChangeNotification)
                }
                LifecycleNotification::LocaleChanged => Some(NSCurrentLocaleDidChangeNotification),
                LifecycleNotification::SystemClockChanged => {
                    Some(NSSystemClockDidChangeNotification)
                }
                LifecycleNotification::LargeContentViewerEnabledChanged => {
                    Some(UILargeContentViewerInteractionEnabledStatusDidChangeNotification)
                }
                _ => None,
            }
        };
        let Some(ns_name) = (match global_name {
            // SAFETY: `raw` is null or an immutable UIKit/Foundation `NSString *` global.
            Some(raw) => unsafe { NSString::retain_ptr(raw) },
            None => Some(NSString::from_str(name)),
        }) else {
            continue;
        };
        // SAFETY: `block` captures only `Send + Sync` state (`Arc<WakeSlot>` and `Copy` enum) and
        // hops to the main queue when fired off-main; nil object/queue delivers synchronously and
        // the returned token is removed on teardown.
        tokens.push(unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) });
    }
    tokens
}

/// Registers or removes the opt-in `UIApplicationUserDidTakeScreenshotNotification` observer so
/// apps without `App::on_screenshot` (or views that are hidden/paused) hold no observer.
///
/// # Safety
/// Must be called on UIKit's main thread.
pub(super) unsafe fn sync_screenshot_observer(
    token: &mut Option<Retained<AnyObject>>,
    slot: &Arc<WakeSlot>,
    active: bool,
) {
    if !active {
        // SAFETY: caller guarantees UIKit's main thread.
        unsafe { remove_screenshot_observer(token) };
        return;
    }
    if token.is_some() {
        return;
    }
    // SAFETY: immutable UIKit `NSNotificationName` (`NSString * const`) exported since iOS 7.0.
    let Some(ns_name) = (unsafe { NSString::retain_ptr(UIApplicationUserDidTakeScreenshotNotification) }) else {
        return;
    };
    let slot_cb = Arc::clone(slot);
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        match lifecycle::classify_observer_dispatch(
            NSThread::is_main_thread(),
            slot_cb.is_alive(),
        ) {
            lifecycle::ObserverDispatch::DeliverImmediate => {
                if let Some(view) = slot_cb.upgrade() {
                    // SAFETY: main-thread notification delivery with a strongly retained live `RuneView`.
                    unsafe { step_view_retained(&view, Event::Screenshot) };
                }
            }
            lifecycle::ObserverDispatch::HopToMainQueue => {
                let slot_main = Arc::clone(&slot_cb);
                main_queue::on_main(move || {
                    if let Some(view) = slot_main.upgrade() {
                        // SAFETY: main-queue dispatch with a strongly retained live `RuneView`.
                        unsafe { step_view_retained(&view, Event::Screenshot) };
                    }
                });
            }
            lifecycle::ObserverDispatch::DropDead => {}
        }
    });
    let center = NSNotificationCenter::default_center();
    // SAFETY: `block` captures only `Arc<WakeSlot>` (`Send + Sync`) and hops to the main queue when
    // posted off-main; the returned token is removed on hide and teardown.
    *token = Some(unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) });
}

/// Removes a screenshot observer token previously installed by [`sync_screenshot_observer`].
///
/// # Safety
/// Must be called on UIKit's main thread.
pub(super) unsafe fn remove_screenshot_observer(token: &mut Option<Retained<AnyObject>>) {
    if let Some(tok) = token.take() {
        NSNotificationCenter::default_center().remove_observer(&tok);
    }
}

/// Removes all notification tokens previously returned by [`register_observers`].
pub(super) unsafe fn remove_observers(observers: &mut Vec<Retained<AnyObject>>) {
    if observers.is_empty() {
        return;
    }
    let center = NSNotificationCenter::default_center();
    for token in observers.drain(..) {
        center.remove_observer(&token);
    }
}