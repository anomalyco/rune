//! iOS UIKit haptic feedback dispatch (`UIImpactFeedbackGenerator`,
//! `UISelectionFeedbackGenerator`, and `UINotificationFeedbackGenerator`).
//!
//! Pure semantic-to-UIKit mapping and flush helpers compile on every target so host unit tests
//! verify every [`Haptic`] variant, raw UIKit enum constant, generator slot, and drain-once
//! visibility gating without an iOS device or simulator.

#![cfg_attr(target_os = "ios", allow(unsafe_code))]

use crate::{Haptic, HapticOutcome, ImpactStrength};

/// `UIImpactFeedbackStyleLight` (`0`).
pub(crate) const UI_IMPACT_LIGHT: isize = 0;
/// `UIImpactFeedbackStyleMedium` (`1`).
pub(crate) const UI_IMPACT_MEDIUM: isize = 1;
/// `UIImpactFeedbackStyleHeavy` (`2`).
pub(crate) const UI_IMPACT_HEAVY: isize = 2;
/// `UIImpactFeedbackStyleSoft` (`3`, iOS 13+).
pub(crate) const UI_IMPACT_SOFT: isize = 3;
/// `UIImpactFeedbackStyleRigid` (`4`, iOS 13+).
pub(crate) const UI_IMPACT_RIGID: isize = 4;

/// `UINotificationFeedbackTypeSuccess` (`0`).
pub(crate) const UI_NOTIFICATION_SUCCESS: isize = 0;
/// `UINotificationFeedbackTypeWarning` (`1`).
pub(crate) const UI_NOTIFICATION_WARNING: isize = 1;
/// `UINotificationFeedbackTypeError` (`2`).
pub(crate) const UI_NOTIFICATION_ERROR: isize = 2;

/// Number of `UIImpactFeedbackStyle` variants cached by `HapticEngine`.
pub(crate) const IMPACT_STYLE_COUNT: usize = 5;

/// Pure UIKit feedback target mapped from a semantic Rune [`Haptic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum IosHapticKind {
    /// `UISelectionFeedbackGenerator.selectionChanged()`.
    Selection,
    /// `UIImpactFeedbackGenerator(style:).impactOccurred()` with raw `UIImpactFeedbackStyle`.
    Impact(isize),
    /// `UINotificationFeedbackGenerator.notificationOccurred(_:)` with raw
    /// `UINotificationFeedbackType`.
    Notification(isize),
}

/// Maps a semantic Rune [`Haptic`] to its UIKit feedback generator family and raw `NSInteger`
/// enum value, matching the platform table in [`crate::haptics`].
#[inline]
pub(crate) const fn map_haptic(haptic: Haptic) -> IosHapticKind {
    match haptic {
        Haptic::Selection => IosHapticKind::Selection,
        Haptic::Impact(ImpactStrength::Light) => IosHapticKind::Impact(UI_IMPACT_LIGHT),
        Haptic::Impact(ImpactStrength::Medium) => IosHapticKind::Impact(UI_IMPACT_MEDIUM),
        Haptic::Impact(ImpactStrength::Heavy) => IosHapticKind::Impact(UI_IMPACT_HEAVY),
        Haptic::Impact(ImpactStrength::Soft) => IosHapticKind::Impact(UI_IMPACT_SOFT),
        Haptic::Impact(ImpactStrength::Rigid) => IosHapticKind::Impact(UI_IMPACT_RIGID),
        Haptic::Notify(HapticOutcome::Success) => {
            IosHapticKind::Notification(UI_NOTIFICATION_SUCCESS)
        }
        Haptic::Notify(HapticOutcome::Warning) => {
            IosHapticKind::Notification(UI_NOTIFICATION_WARNING)
        }
        Haptic::Notify(HapticOutcome::Error) => IosHapticKind::Notification(UI_NOTIFICATION_ERROR),
    }
}

/// Maps a raw `UIImpactFeedbackStyle` value to its cache slot in `0..IMPACT_STYLE_COUNT`.
#[inline]
pub(crate) const fn impact_slot(style: isize) -> Option<usize> {
    match style {
        UI_IMPACT_LIGHT => Some(0),
        UI_IMPACT_MEDIUM => Some(1),
        UI_IMPACT_HEAVY => Some(2),
        UI_IMPACT_SOFT => Some(3),
        UI_IMPACT_RIGID => Some(4),
        _ => None,
    }
}

/// Dispatches drained haptics for an iOS frame.
///
/// When `play` is true (a live, visible frame presented on screen), maps each queued [`Haptic`]
/// via [`map_haptic`] and passes the [`IosHapticKind`] to `perform` in FIFO order. When `play`
/// is false (missed drawable, suspended, or detached), consumes and discards all haptics without
/// invoking `perform`.
pub(crate) fn flush_with(
    haptics: impl IntoIterator<Item = Haptic>,
    play: bool,
    mut perform: impl FnMut(IosHapticKind),
) {
    if !play {
        return;
    }
    for haptic in haptics {
        perform(map_haptic(haptic));
    }
}

#[cfg(target_os = "ios")]
mod uikit {
    use std::ptr;

    use rune_objc::{AnyObject, BOOL, Class, Retained, from_objc_bool, lookup_class, msg_send, sel};

    use super::{IMPACT_STYLE_COUNT, IosHapticKind, flush_with, impact_slot};
    use crate::Haptic;

    #[link(name = "UIKit", kind = "framework")]
    unsafe extern "C" {}

    /// Lazily instantiated per-view UIKit feedback generators (`UIImpactFeedbackGenerator`,
    /// `UISelectionFeedbackGenerator`, `UINotificationFeedbackGenerator`).
    ///
    /// Prefers iOS 17.5+ view-bound factory constructors (`feedbackGeneratorForView:` /
    /// `feedbackGeneratorWithStyle:forView:`) and falls back to `new` / `initWithStyle:` on
    /// iOS 15.0–17.4. All methods run on UIKit's main thread.
    #[derive(Default)]
    pub(crate) struct HapticEngine {
        selection: Option<Retained<AnyObject>>,
        notification: Option<Retained<AnyObject>>,
        impact: [Option<Retained<AnyObject>>; IMPACT_STYLE_COUNT],
    }

    impl HapticEngine {
        /// Releases all cached UIKit generators (called on `RuneView` teardown so no view-bound
        /// generator outlives the view).
        pub(crate) fn clear(&mut self) {
            self.selection = None;
            self.notification = None;
            for slot in &mut self.impact {
                *slot = None;
            }
        }

        /// Flushes drained haptics for one frame on `view`. When `play` is `false`, discards the
        /// haptics silently without touching UIKit.
        ///
        /// # Safety
        /// `view` must be a live `UIView` on UIKit's main thread.
        pub(crate) unsafe fn flush(
            &mut self,
            view: &AnyObject,
            haptics: impl IntoIterator<Item = Haptic>,
            play: bool,
        ) {
            flush_with(haptics, play, |kind| {
                // SAFETY: caller guarantees `view` is a live `UIView` on the main thread.
                unsafe { self.perform(view, kind) };
            });
        }

        unsafe fn perform(&mut self, view: &AnyObject, kind: IosHapticKind) {
            match kind {
                IosHapticKind::Selection => {
                    let Some(generator) = (unsafe { self.selection_generator(view) }) else {
                        return;
                    };
                    // SAFETY: `UISelectionFeedbackGenerator` implements `prepare` and
                    // `selectionChanged` on the main thread.
                    unsafe {
                        let _: () = msg_send![generator, prepare];
                        let _: () = msg_send![generator, selectionChanged];
                    }
                }
                IosHapticKind::Impact(style) => {
                    let Some(generator) = (unsafe { self.impact_generator(view, style) }) else {
                        return;
                    };
                    // SAFETY: `UIImpactFeedbackGenerator` implements `prepare` and
                    // `impactOccurred` on the main thread.
                    unsafe {
                        let _: () = msg_send![generator, prepare];
                        let _: () = msg_send![generator, impactOccurred];
                    }
                }
                IosHapticKind::Notification(ty) => {
                    let Some(generator) = (unsafe { self.notification_generator(view) }) else {
                        return;
                    };
                    // SAFETY: `UINotificationFeedbackGenerator` implements `prepare` and
                    // `notificationOccurred:` on the main thread.
                    unsafe {
                        let _: () = msg_send![generator, prepare];
                        let _: () = msg_send![generator, notificationOccurred: ty];
                    }
                }
            }
        }

        unsafe fn selection_generator(&mut self, view: &AnyObject) -> Option<&AnyObject> {
            if self.selection.is_none() {
                let cls = lookup_class(c"UISelectionFeedbackGenerator")?;
                // SAFETY: main-thread UIKit class instantiation.
                self.selection = unsafe { make_view_bound_or_new(cls, view) };
            }
            self.selection.as_deref()
        }

        unsafe fn notification_generator(&mut self, view: &AnyObject) -> Option<&AnyObject> {
            if self.notification.is_none() {
                let cls = lookup_class(c"UINotificationFeedbackGenerator")?;
                // SAFETY: main-thread UIKit class instantiation.
                self.notification = unsafe { make_view_bound_or_new(cls, view) };
            }
            self.notification.as_deref()
        }

        unsafe fn impact_generator(
            &mut self,
            view: &AnyObject,
            style: isize,
        ) -> Option<&AnyObject> {
            let idx = impact_slot(style)?;
            if self.impact[idx].is_none() {
                let cls = lookup_class(c"UIImpactFeedbackGenerator")?;
                // SAFETY: selector presence is checked before invoking the iOS 17.5+ factory.
                let created: Option<Retained<AnyObject>> = unsafe {
                    let has_for_view: BOOL = msg_send![
                        cls,
                        respondsToSelector: sel!(feedbackGeneratorWithStyle:forView:)
                    ];
                    if from_objc_bool(has_for_view) {
                        let raw: *mut AnyObject = msg_send![
                            cls,
                            feedbackGeneratorWithStyle: style,
                            forView: ptr::from_ref(view)
                        ];
                        Retained::retain_raw(raw)
                    } else {
                        let allocated: *mut AnyObject = msg_send![cls, alloc];
                        let raw: *mut AnyObject = msg_send![allocated, initWithStyle: style];
                        Retained::from_retained(raw)
                    }
                };
                self.impact[idx] = created;
            }
            self.impact[idx].as_deref()
        }
    }

    unsafe fn make_view_bound_or_new(
        cls: &Class,
        view: &AnyObject,
    ) -> Option<Retained<AnyObject>> {
        // SAFETY: selector presence is checked before invoking iOS 17.5+ `feedbackGeneratorForView:`.
        unsafe {
            let has_for_view: BOOL =
                msg_send![cls, respondsToSelector: sel!(feedbackGeneratorForView:)];
            if from_objc_bool(has_for_view) {
                let raw: *mut AnyObject =
                    msg_send![cls, feedbackGeneratorForView: ptr::from_ref(view)];
                Retained::retain_raw(raw)
            } else {
                let raw: *mut AnyObject = msg_send![cls, new];
                Retained::from_retained(raw)
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::HapticEngine;