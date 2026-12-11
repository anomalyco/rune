//! Host-testable lifetime gate, reentrant event pump, UIKit lifecycle notification names,
//! and Dynamic Type `UIContentSizeCategory` mapping for `RuneView`.
//!
//! Compiled on iOS and on every host test target so cross-thread wake liveness, monotonic
//! teardown phases (`Live -> Destroying -> Deallocating`), FIFO reentrant event deferral
//! (for `rune_ios_view_destroy` or `didMoveToWindow` firing inside an active frame or focus
//! callback), Dynamic Type scaling across every `UIContentSizeCategory` size, and lifecycle
//! notification decoding are verified off-device.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;

use crate::platform::text_scale;

use super::machine::Event;

const PHASE_LIVE: u8 = 0;
const PHASE_DESTROYING: u8 = 1;
const PHASE_DEALLOCATING: u8 = 2;

/// Default iOS Dynamic Type scale factor (`UIContentSizeCategoryLarge`, 17 pt body).
pub(crate) const DEFAULT_TEXT_SCALE: f32 = text_scale::DEFAULT;

/// `UIApplicationWillResignActiveNotification`.
pub(crate) const UI_APP_WILL_RESIGN_ACTIVE: &str = "UIApplicationWillResignActiveNotification";
/// `UIApplicationDidBecomeActiveNotification`.
pub(crate) const UI_APP_DID_BECOME_ACTIVE: &str = "UIApplicationDidBecomeActiveNotification";
/// `UIApplicationDidEnterBackgroundNotification`.
pub(crate) const UI_APP_DID_ENTER_BACKGROUND: &str = "UIApplicationDidEnterBackgroundNotification";
/// `UIApplicationWillEnterForegroundNotification`.
pub(crate) const UI_APP_WILL_ENTER_FOREGROUND: &str =
    "UIApplicationWillEnterForegroundNotification";
/// `UIApplicationWillTerminateNotification`.
pub(crate) const UI_APP_WILL_TERMINATE: &str = "UIApplicationWillTerminateNotification";
/// `UIApplicationDidReceiveMemoryWarningNotification`.
pub(crate) const UI_APP_DID_RECEIVE_MEMORY_WARNING: &str =
    "UIApplicationDidReceiveMemoryWarningNotification";
/// `UIAccessibilityReduceMotionStatusDidChangeNotification`.
pub(crate) const UI_A11Y_REDUCE_MOTION_CHANGED: &str =
    "UIAccessibilityReduceMotionStatusDidChangeNotification";
/// `UIAccessibilityDarkerSystemColorsStatusDidChangeNotification`.
pub(crate) const UI_A11Y_DARKER_SYSTEM_COLORS_CHANGED: &str =
    "UIAccessibilityDarkerSystemColorsStatusDidChangeNotification";
/// `UIAccessibilityReduceTransparencyStatusDidChangeNotification`.
pub(crate) const UI_A11Y_REDUCE_TRANSPARENCY_CHANGED: &str =
    "UIAccessibilityReduceTransparencyStatusDidChangeNotification";
/// `UIAccessibilityBoldTextStatusDidChangeNotification`.
pub(crate) const UI_A11Y_BOLD_TEXT_CHANGED: &str =
    "UIAccessibilityBoldTextStatusDidChangeNotification";
/// `UIAccessibilityButtonShapesEnabledStatusDidChangeNotification`.
pub(crate) const UI_A11Y_BUTTON_SHAPES_CHANGED: &str =
    "UIAccessibilityButtonShapesEnabledStatusDidChangeNotification";
/// `UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification`.
pub(crate) const UI_A11Y_DIFFERENTIATE_WITHOUT_COLOR_CHANGED: &str =
    "UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification";
/// `UIAccessibilityInvertColorsStatusDidChangeNotification`.
pub(crate) const UI_A11Y_INVERT_COLORS_CHANGED: &str =
    "UIAccessibilityInvertColorsStatusDidChangeNotification";
/// `UIContentSizeCategoryDidChangeNotification`.
pub(crate) const UI_CONTENT_SIZE_CATEGORY_CHANGED: &str =
    "UIContentSizeCategoryDidChangeNotification";
/// `NSSystemTimeZoneDidChangeNotification`.
pub(crate) const NS_SYSTEM_TIME_ZONE_DID_CHANGE: &str =
    crate::clock::APPLE_TIME_ZONE_DID_CHANGE;
/// `NSCurrentLocaleDidChangeNotification`.
pub(crate) const NS_CURRENT_LOCALE_DID_CHANGE: &str =
    "NSCurrentLocaleDidChangeNotification";
/// `NSSystemClockDidChangeNotification`.
pub(crate) const NS_SYSTEM_CLOCK_DID_CHANGE: &str =
    crate::clock::APPLE_SYSTEM_CLOCK_DID_CHANGE;
/// `UIApplicationSignificantTimeChangeNotification`.
pub(crate) const UI_APP_SIGNIFICANT_TIME_CHANGE: &str =
    crate::clock::IOS_SIGNIFICANT_TIME_CHANGE;
/// `UILargeContentViewerInteractionEnabledStatusDidChangeNotification`.
pub(crate) const UI_LARGE_CONTENT_VIEWER_ENABLED_STATUS_CHANGED: &str =
    "UILargeContentViewerInteractionEnabledStatusDidChangeNotification";

/// Semantic UIKit/Foundation system notification recognized by `RuneView`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleNotification {
    WillResignActive,
    DidBecomeActive,
    DidEnterBackground,
    WillEnterForeground,
    WillTerminate,
    DidReceiveMemoryWarning,
    ReduceMotionChanged,
    IncreasedContrastChanged,
    ReducedTransparencyChanged,
    BoldTextChanged,
    ButtonShapesChanged,
    DifferentiateWithoutColorChanged,
    InvertColorsChanged,
    ContentSizeCategoryChanged,
    TimeZoneChanged,
    LocaleChanged,
    SystemClockChanged,
    SignificantTimeChange,
    LargeContentViewerEnabledChanged,
}

/// All UIKit/Foundation notification names observed by a live `RuneView`, paired with their decoded action.
pub(crate) const OBSERVED_NOTIFICATIONS: &[(&str, LifecycleNotification)] = &[
    (UI_APP_WILL_RESIGN_ACTIVE, LifecycleNotification::WillResignActive),
    (UI_APP_DID_BECOME_ACTIVE, LifecycleNotification::DidBecomeActive),
    (UI_APP_DID_ENTER_BACKGROUND, LifecycleNotification::DidEnterBackground),
    (UI_APP_WILL_ENTER_FOREGROUND, LifecycleNotification::WillEnterForeground),
    (UI_APP_WILL_TERMINATE, LifecycleNotification::WillTerminate),
    (UI_APP_DID_RECEIVE_MEMORY_WARNING, LifecycleNotification::DidReceiveMemoryWarning),
    (UI_A11Y_REDUCE_MOTION_CHANGED, LifecycleNotification::ReduceMotionChanged),
    (UI_A11Y_DARKER_SYSTEM_COLORS_CHANGED, LifecycleNotification::IncreasedContrastChanged),
    (UI_A11Y_REDUCE_TRANSPARENCY_CHANGED, LifecycleNotification::ReducedTransparencyChanged),
    (UI_A11Y_BOLD_TEXT_CHANGED, LifecycleNotification::BoldTextChanged),
    (UI_A11Y_BUTTON_SHAPES_CHANGED, LifecycleNotification::ButtonShapesChanged),
    (UI_A11Y_DIFFERENTIATE_WITHOUT_COLOR_CHANGED, LifecycleNotification::DifferentiateWithoutColorChanged),
    (UI_A11Y_INVERT_COLORS_CHANGED, LifecycleNotification::InvertColorsChanged),
    (UI_CONTENT_SIZE_CATEGORY_CHANGED, LifecycleNotification::ContentSizeCategoryChanged),
    (NS_SYSTEM_TIME_ZONE_DID_CHANGE, LifecycleNotification::TimeZoneChanged),
    (NS_CURRENT_LOCALE_DID_CHANGE, LifecycleNotification::LocaleChanged),
    (NS_SYSTEM_CLOCK_DID_CHANGE, LifecycleNotification::SystemClockChanged),
    (UI_APP_SIGNIFICANT_TIME_CHANGE, LifecycleNotification::SignificantTimeChange),
    (
        UI_LARGE_CONTENT_VIEWER_ENABLED_STATUS_CHANGED,
        LifecycleNotification::LargeContentViewerEnabledChanged,
    ),
];

/// Decodes a UIKit `NSNotificationName` string into a [`LifecycleNotification`].
#[cfg(test)]
pub(crate) fn notification_from_name(name: &str) -> Option<LifecycleNotification> {
    OBSERVED_NOTIFICATIONS
        .iter()
        .find_map(|&(observed, kind)| (observed == name).then_some(kind))
}

/// Maps an iOS `UIContentSizeCategory` string (both raw `UICTContentSizeCategory*` runtime
/// values and symbolic `UIContentSizeCategory*` names) to a sanitized Dynamic Type text scale
/// relative to Apple's default 17 pt `Large` body size (`1.0`).
///
/// Returns `None` for `UIContentSizeCategoryUnspecified` / `UICTContentSizeCategoryUnspecified`
/// and unrecognized strings so callers can fall back to `UIFont` body size or keep the current
/// scale.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn content_size_category_to_text_scale(category: &str) -> Option<f32> {
    text_scale::from_ios_category(category)
}

/// Sanitizes an iOS Dynamic Type text scale factor, clamping positive finite values into
/// `text_scale::MIN..=text_scale::MAX` and falling back to `1.0` for invalid values.
#[inline]
pub(crate) fn sanitize_text_scale(scale: f32) -> f32 {
    text_scale::sanitize(scale).unwrap_or(DEFAULT_TEXT_SCALE)
}

/// Monotonic atomic lifecycle gate shared across threads for one `RuneView`.
///
/// Transitions only advance forward:
/// - `Live` (`0`): normal operation; queued wakes and strong retains are both allowed.
/// - `Destroying` (`1`): `Event::Destroy` has been accepted or deferred; async wakes, timers,
///   display-link ticks, and notification observers are blocked immediately so teardown cannot
///   re-enter, while UIKit overrides may still safely retain the `UIView` until `dealloc`.
/// - `Deallocating` (`2`): Objective-C `dealloc` has begun; neither wakes nor `objc_retain`
///   are allowed, preventing resurrection of a deallocating object.
pub(crate) struct ViewGate {
    phase: AtomicU8,
}

impl Default for ViewGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewGate {
    pub(crate) const fn new() -> Self {
        Self {
            phase: AtomicU8::new(PHASE_LIVE),
        }
    }

    /// Returns `true` while the view has not entered teardown (`Destroy` or `dealloc`).
    #[inline]
    pub(crate) fn is_wake_alive(&self) -> bool {
        self.phase.load(Ordering::Acquire) == PHASE_LIVE
    }

    /// Returns `true` while it is safe to call `objc_retain` on the view (before `dealloc`).
    #[inline]
    pub(crate) fn can_retain(&self) -> bool {
        self.phase.load(Ordering::Acquire) < PHASE_DEALLOCATING
    }

    /// Marks teardown started (`Destroy` accepted or deferred). Never downgrades `Deallocating`.
    #[inline]
    pub(crate) fn mark_destroying(&self) {
        self.phase.fetch_max(PHASE_DESTROYING, Ordering::AcqRel);
    }

    /// Marks Objective-C `dealloc` started, blocking both wakes and any further `objc_retain`.
    #[inline]
    pub(crate) fn mark_deallocating(&self) {
        self.phase.fetch_max(PHASE_DEALLOCATING, Ordering::AcqRel);
    }
}

/// How a UIKit `NSNotificationCenter` observer block (`queue: nil`, delivered synchronously on the
/// posting thread) routes a notification into a `RuneView`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) enum ObserverDispatch {
    /// Posted on the UIKit main thread: upgrade `WakeSlot` and deliver synchronously.
    DeliverImmediate,
    /// Posted off the main thread while the view is still live: hop to `main_queue::on_main`
    /// before touching `!Sync` `RefCell` ivars.
    HopToMainQueue,
    /// Posted off the main thread after teardown started: drop without queuing main-thread work.
    DropDead,
}

/// Classifies whether an `NSNotificationCenter` callback should deliver immediately on the main
/// thread, hop to `main_queue::on_main`, or drop because teardown has begun.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) const fn classify_observer_dispatch(
    on_main_thread: bool,
    is_wake_alive: bool,
) -> ObserverDispatch {
    if on_main_thread {
        ObserverDispatch::DeliverImmediate
    } else if is_wake_alive {
        ObserverDispatch::HopToMainQueue
    } else {
        ObserverDispatch::DropDead
    }
}

/// Returns `true` when `rune_ios_view_destroy` may touch `RuneView`'s main-thread-only ivars.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) const fn can_destroy_view_on_current_thread(
    is_non_null: bool,
    on_main_thread: bool,
) -> bool {
    is_non_null && on_main_thread
}

/// Single-threaded reentrant event queue for `RuneView`.
///
/// When an app callback (`on_ready`, focus loss, touch handler, or a synchronous UIKit hook)
/// re-enters `step_view` while an outer event holds a mutable borrow of `ViewInner`, the nested
/// event is queued in FIFO order and drained by the active outer call once the current event
/// finishes, instead of panicking on a `RefCell` double-borrow or silently dropping teardown or
/// detach events.
#[derive(Default)]
pub(crate) struct EventPump {
    active: Cell<bool>,
    destroyed: Cell<bool>,
    destroy_queued: Cell<bool>,
    deferred: RefCell<VecDeque<Event>>,
}

struct ActiveGuard<'a> {
    active: &'a Cell<bool>,
    destroy_queued: &'a Cell<bool>,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        // Release the active reentrancy gate without discarding queued lifecycle events (such as
        // a deferred `Event::Destroy`), so the next dispatch or `dealloc` still drains them.
        self.active.set(false);
        self.destroy_queued.set(false);
    }
}

struct ReadGuard<'a, F: FnMut(Event)> {
    pump: &'a EventPump,
    drain: F,
}

impl<F: FnMut(Event)> Drop for ReadGuard<'_, F> {
    fn drop(&mut self) {
        self.pump.active.set(false);
        self.pump.destroy_queued.set(false);
        let mut pending = std::mem::take(&mut *self.pump.deferred.borrow_mut());
        let mut first_panic: Option<Box<dyn Any + Send>> = None;
        loop {
            let next = pending
                .pop_front()
                .or_else(|| self.pump.deferred.borrow_mut().pop_front());
            let Some(ev) = next else {
                break;
            };
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| (self.drain)(ev)))
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        if let Some(payload) = first_panic
            && !thread::panicking()
        {
            resume_unwind(payload);
        }
    }
}

impl EventPump {
    pub(crate) const fn new() -> Self {
        Self {
            active: Cell::new(false),
            destroyed: Cell::new(false),
            destroy_queued: Cell::new(false),
            deferred: RefCell::new(VecDeque::new()),
        }
    }

    /// Dispatches `event` immediately if idle, or defers it to the active outer dispatch if
    /// called reentrantly. Events arriving after `Event::Destroy` has been accepted are dropped.
    #[cfg(test)]
    pub(crate) fn dispatch(&self, event: Event, mut handle: impl FnMut(Event)) {
        self.dispatch_handled(event, |ev| {
            handle(ev);
            true
        });
    }

    /// Dispatches `event` immediately if idle, or defers it to the active outer dispatch if
    /// called reentrantly. `handle` returns `true` once it processed the event; returning `false`
    /// for `Event::Destroy` (e.g. when `ViewInner` was borrowed) leaves `destroyed` unset so a
    /// subsequent teardown still runs `Effect::Shutdown`.
    pub(crate) fn dispatch_handled(&self, event: Event, mut handle: impl FnMut(Event) -> bool) {
        if self.destroyed.get() || self.destroy_queued.get() {
            return;
        }
        if self.active.get() {
            if matches!(event, Event::Destroy) {
                self.destroy_queued.set(true);
            }
            self.deferred.borrow_mut().push_back(event);
            return;
        }

        self.active.set(true);
        let _guard = ActiveGuard {
            active: &self.active,
            destroy_queued: &self.destroy_queued,
        };

        let mut run = |ev: Event| {
            if self.destroyed.get() {
                return;
            }
            let is_destroy = matches!(ev, Event::Destroy);
            if is_destroy {
                self.destroyed.set(true);
                self.destroy_queued.set(false);
            }
            if !handle(ev) && is_destroy {
                self.destroyed.set(false);
            }
        };

        let has_deferred = !self.deferred.borrow().is_empty();
        if has_deferred {
            let mut deferred = self.deferred.borrow_mut();
            if matches!(event, Event::Destroy)
                || deferred.iter().any(|ev| matches!(ev, Event::Destroy))
            {
                self.destroy_queued.set(true);
            }
            deferred.push_back(event);
        } else {
            run(event);
        }
        loop {
            let next = self.deferred.borrow_mut().pop_front();
            let Some(next) = next else {
                break;
            };
            run(next);
        }
    }

    /// Marks the pump active across a read-only `ViewInner` borrow that may invoke app callbacks
    /// (such as a custom `pointer_map`), deferring any reentrant events—including `Event::Destroy`
    /// —until the borrow drops so `Effect::Shutdown` is never skipped.
    ///
    /// Returns `None` when the pump is already active or tearing down. Otherwise invokes `read`
    /// and drains every deferred event through `drain` once the read borrow ends—even if `read`
    /// unwinds—before returning `Some(result)` on normal completion.
    pub(crate) fn guard_read<R>(
        &self,
        read: impl FnOnce() -> R,
        drain: impl FnMut(Event),
    ) -> Option<R> {
        if self.active.get() || self.destroyed.get() || self.destroy_queued.get() {
            return None;
        }
        self.active.set(true);
        let _guard = ReadGuard { pump: self, drain };
        let destroy_pending = self
            .deferred
            .borrow()
            .iter()
            .any(|ev| matches!(ev, Event::Destroy));
        if destroy_pending {
            return None;
        }
        Some(read())
    }
}