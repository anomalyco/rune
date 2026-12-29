//! Input events and declarative effects of the iOS host state machine.
use crate::machine::Attempt;
use crate::{KeyModifierState, Mods, SystemAccent, TouchPhase};

use super::super::hover;
use super::super::keys::{MappedKey, RawUiKey};
use super::super::touch;
use super::super::trackpad::{RawTrackpadEvent, TrackpadOutput};

/// Input events delivered by `RuneView`, `CADisplayLink`, `NSNotificationCenter`, timers,
/// background wakers, and Swift/ObjC host hooks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    /// `didMoveToWindow` saw a non-nil `UIWindow`.
    WindowAttached {
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        safe_area: [f32; 4],
    },
    /// `didMoveToWindow` saw `nil` (view left its window hierarchy).
    WindowDetached,
    /// `UIApplicationWillResignActiveNotification`.
    ResignActive,
    /// `UIApplicationDidBecomeActiveNotification`.
    BecomeActive,
    /// `UIApplicationWillEnterForegroundNotification`.
    Foregrounded,
    /// `UIApplicationDidEnterBackgroundNotification`.
    /// Metal forbids acquiring drawables in the background.
    Backgrounded,
    /// Explicit host pause (`rune_ios_view_pause` / `RuneViewHandle.pause()`), such as an
    /// off-screen `RuneViewController` or backgrounded SwiftUI scene. Preserves app foreground state.
    HostPaused,
    /// Explicit host resume (`rune_ios_view_resume` / `RuneViewHandle.resume()`).
    HostResumed,
    /// `UIApplicationDidReceiveMemoryWarningNotification` (or `didReceiveMemoryWarning`).
    MemoryWarning,
    /// `NSSystemTimeZoneDidChangeNotification`, `NSSystemClockDidChangeNotification`, or
    /// `UIApplicationSignificantTimeChangeNotification`.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    ClockChanged(crate::ClockChangeKind),
    /// `UIApplicationWillTerminateNotification`.
    WillTerminate,
    /// `layoutSubviews` reported bounds and scale in points.
    LayoutChanged {
        viewport: (f32, f32),
        scale: f32,
    },
    /// `safeAreaInsetsDidChange` reported insets already mapped to `[top, right, bottom, left]`.
    SafeAreaChanged([f32; 4]),
    /// Host FFI reported an immediate bottom keyboard overlap in points.
    KeyboardInsetChanged(f32),
    /// UIKit keyboard notification reported an animated frame/show/hide transition.
    KeyboardInsetAnimated {
        begin: f32,
        end: f32,
        duration_secs: f32,
        curve: crate::KeyboardCurve,
    },
    DisplayFeaturesChanged(Vec<crate::DisplayFeature>),
    /// `Network.framework` `nw_path_monitor` reported a path reachability transition.
    NetworkStatusChanged(crate::NetworkStatus),
    /// `Network.framework` reported a path change with the same canonical `NetworkStatus`.
    NetworkPathChanged,
    /// `traitCollectionDidChange:` reported a resolved light/dark style.
    TraitDarkChanged(bool),
    /// `tintColorDidChange` or `traitCollectionDidChange:` resolved light/dark UIKit tint color.
    TintChanged(SystemAccent),
    /// `UIAccessibilityReduceMotionStatusDidChangeNotification` (or launch/foreground sync).
    ReduceMotionChanged(bool),
    /// `UIAccessibilityDarkerSystemColorsStatusDidChangeNotification` (or launch/foreground sync).
    IncreasedContrastChanged(bool),
    /// `UIAccessibilityReduceTransparencyStatusDidChangeNotification` (or launch/foreground sync).
    ReducedTransparencyChanged(bool),
    /// `UIAccessibilityBoldTextStatusDidChangeNotification` (or `traitCollectionDidChange:` / sync).
    BoldTextChanged(bool),
    /// `UIAccessibilityButtonShapesEnabledStatusDidChangeNotification` (or launch/foreground sync).
    ButtonShapesChanged(bool),
    /// `UIAccessibilityShouldDifferentiateWithoutColorDidChangeNotification` (or launch/foreground sync).
    DifferentiateWithoutColorChanged(bool),
    /// `UIAccessibilityInvertColorsStatusDidChangeNotification` (or launch/foreground sync).
    InvertColorsChanged(bool),
    /// `UIContentSizeCategoryDidChangeNotification` or `traitCollectionDidChange:` Dynamic Type.
    TextScaleChanged(f32),
    /// `NSCurrentLocaleDidChangeNotification`, `NSSystemClockDidChangeNotification`, or foreground sync.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    HourCycleChanged(crate::HourCycle),
    /// `UILargeContentViewerInteractionEnabledStatusDidChangeNotification` (or sync).
    LargeContentViewerEnabledChanged(bool),
    /// User tapped the iOS status bar (`scrollViewShouldScrollToTop:`).
    ScrollToTop,
    /// `UIApplicationUserDidTakeScreenshotNotification` fired while subscribed.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    Screenshot,
    /// `CADisplayLink` vsync callback (or fallback timer tick when `None`) fired on the main thread.
    DisplayLinkTick {
        target_timestamp: Option<f64>,
        refresh_period_secs: Option<f64>,
    },
    /// Outcome of [`Effect::DrawFrame`].
    FrameDone {
        animating: bool,
        wake_after_secs: Option<f64>,
        wake_from_clock_secs: Option<f64>,
    },
    /// Outcome of [`Effect::BackgroundTick`] (non-drawing background `poll` turn).
    BackgroundTickDone {
        dirty: bool,
        wake_after_secs: Option<f64>,
    },
    /// UIKit's background-task expiration handler fired before returning to foreground or idling.
    BackgroundTaskExpired,
    /// Background thread or `AppHandle` woke the runtime.
    Wake,
    /// One-shot delayed timer scheduled by [`Effect::ScheduleWakeAfter`] fired.
    WakeTimer(Attempt),
    /// One `UITouch` event in view points.
    Touch {
        id: u64,
        raw_phase: isize,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: touch::RawUiTouchTelemetry,
    },
    /// One `UIHoverGestureRecognizer` event in view points (iPadOS trackpad, mouse, or Pencil).
    Hover {
        raw_state: isize,
        x: f32,
        y: f32,
        telemetry: hover::RawUiHoverTelemetry,
    },
    /// `UIHoverGestureRecognizer` ended or was cancelled (hovering pointer left the view).
    HoverLeave,
    /// Indirect trackpad scroll, pinch, or rotation event (iPhone Mirroring or iPadOS trackpad).
    Trackpad(RawTrackpadEvent),
    /// Hardware keyboard press began (`pressesBegan:withEvent:`).
    KeyDown(RawUiKey),
    /// Hardware keyboard press changed (`pressesChanged:withEvent:`).
    KeyChanged(RawUiKey),
    /// Hardware keyboard press ended or cancelled (`pressesEnded/Cancelled:withEvent:`).
    KeyUp(RawUiKey),
    /// One-shot hardware key-repeat timer scheduled by [`Effect::ScheduleKeyRepeat`] fired.
    KeyRepeatTimer(Attempt),
    /// View is being torn down (`dealloc` or `rune_ios_view_destroy`).
    Destroy,
}

#[cfg(test)]
impl Event {
    pub(crate) const fn display_link_tick(target_timestamp: Option<f64>) -> Self {
        Self::DisplayLinkTick {
            target_timestamp,
            refresh_period_secs: None,
        }
    }

    pub(crate) const fn frame_done(animating: bool, wake_after_secs: Option<f64>) -> Self {
        Self::FrameDone {
            animating,
            wake_after_secs,
            wake_from_clock_secs: wake_after_secs,
        }
    }
}

/// Declarative side effects the UIKit host executes in response to [`step`](super::step).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Effect {
    AttachSurface {
        viewport: (f32, f32),
        scale: f32,
    },
    ResizeSurface {
        viewport: (f32, f32),
        scale: f32,
    },
    DetachSurface,
    SetDark(bool),
    SetAccent(SystemAccent),
    SetReduceMotion(bool),
    SetIncreasedContrast(bool),
    SetReducedTransparency(bool),
    SetBoldText(bool),
    SetButtonShapes(bool),
    SetDifferentiateWithoutColor(bool),
    SetInvertColors(bool),
    SetTextScale(f32),
    SetHourCycle(crate::HourCycle),
    SetLargeContentViewerEnabled(bool),
    SetSafeArea([f32; 4]),
    SetKeyboardInset(f32),
    AnimateKeyboardInset {
        target: f32,
        duration_secs: f32,
        curve: crate::KeyboardCurve,
    },
    SetDisplayFeatures(Vec<crate::DisplayFeature>),
    SetNetworkStatus(crate::NetworkStatus),
    NetworkPathChanged,
    SetVisible(bool),
    SetActive(bool),
    TrimMemory {
        all: bool,
        memory_warning: bool,
    },
    ScrollToTop,
    Screenshot,
    WillTerminate,
    Touch {
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: crate::el::PointerTelemetry,
    },
    PointerHover {
        x: f32,
        y: f32,
        telemetry: crate::el::PointerTelemetry,
    },
    PointerLeave,
    Trackpad(TrackpadOutput),
    StartDisplayLink,
    StopDisplayLink,
    ScheduleWakeAfter {
        attempt: Attempt,
        secs: f64,
    },
    CancelWakeTimer,
    Key {
        key: MappedKey,
        pressed: bool,
        repeat: bool,
    },
    ModifiersChanged {
        mods: Mods,
        modifier_state: KeyModifierState,
    },
    ScheduleKeyRepeat {
        attempt: Attempt,
        secs: f64,
    },
    KeysLost,
    ClockChanged(crate::ClockChangeKind),
    DrawFrame { target_timestamp: Option<f64> },
    BackgroundTick,
    SetBackgroundTask(bool),
    Shutdown,
}
