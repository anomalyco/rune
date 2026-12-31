//! Input [`Event`]s and declarative [`Effect`]s for the Android host lifecycle state machine.

use super::super::editor::EditorConfig;
use super::super::memory::TrimMemoryAction;
use super::super::touch;
use super::{ImeAnimationEvent, RawBackGesture};

/// Input events delivered by `dev.rune.RuneView`, `dev.rune.RuneActivity`, Choreographer, and
/// background wake handles.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    Started,
    Resumed,
    Paused,
    Stopped,
    SurfaceCreated {
        width_px: u32,
        height_px: u32,
        scale: f32,
        dark: bool,
    },
    SurfaceChanged {
        width_px: u32,
        height_px: u32,
        scale: f32,
    },
    SurfaceDestroyed,
    /// Choreographer vsync callback fired.
    Frame,
    /// Outcome of [`Effect::DrawFrame`], including whether a frame was actually presented and
    /// post-frame editor configuration / re-tap state.
    FrameDone {
        drew: bool,
        animating: bool,
        wake_after_secs: Option<f64>,
        editor: Option<EditorConfig>,
        ime_restart: bool,
        field_tap: bool,
    },
    /// Outcome of [`Effect::BackgroundTick`] (non-drawing background `poll` turn).
    BackgroundTickDone {
        dirty: bool,
        wake_after_secs: Option<f64>,
    },
    /// Background thread or timer woke the runtime.
    Wake,
    /// `WindowInsets` changed: system bars + cutout in pixels, and IME bottom overlap in pixels.
    /// Does not resize the layout viewport (`adjustNothing`).
    InsetsChanged {
        safe_area_px: [i32; 4],
        keyboard_px: i32,
        scale: f32,
    },
    /// Android API 30+ `WindowInsetsAnimation.Callback` lifecycle for IME inset transitions.
    ImeInsetAnimation(ImeAnimationEvent),
    /// Foldable display features changed (`WindowLayoutInfo`).
    DisplayFeaturesChanged(Vec<crate::DisplayFeature>),
    DarkModeChanged(bool),
    AccentChanged(crate::SystemAccent),
    ReducedTransparencyChanged(bool),
    ReducedMotionChanged(bool),
    IncreasedContrastChanged(bool),
    ScreenReaderChanged(bool),
    /// System font scale changed (`Configuration.fontScale`).
    TextScaleChanged(f32),
    /// Preferred locales changed (`Configuration.locales`, ordered BCP 47 tags).
    LanguagesChanged(Vec<String>),
    /// Network reachability or path properties changed (`ConnectivityManager`).
    NetworkStatusChanged(crate::NetworkStatus),
    /// Same-kind network path transition reported via `onLinkPropertiesChanged` / `networkHandle`.
    NetworkPathChanged,
    /// System 12/24-hour preference changed (`DateFormat.is24HourFormat(context)`).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    HourCycleChanged(crate::HourCycle),
    /// System Back button or gesture pressed (API < 34).
    BackPressed,
    /// Android 14+ predictive back gesture lifecycle callback (`OnBackAnimationCallback`).
    BackGesture(RawBackGesture),
    /// Outcome of [`Effect::DispatchBack`] / [`Effect::DispatchBackGesture`].
    BackDone {
        consumed: bool,
    },
    /// Whether the device reports primary touch controls (`false` on Android TV / non-touch).
    TouchControlsChanged(bool),
    /// System touch long-press timeout in milliseconds (`ViewConfiguration.getLongPressTimeout`).
    LongPressTimeoutChanged(i32),
    /// One Android `MotionEvent` touch sample (including batched historical samples).
    Touch(touch::RawAndroidTouch),
    /// One Android `MotionEvent.ACTION_SCROLL` sample from `RuneView.onGenericMotionEvent`.
    Scroll(touch::RawAndroidScroll),
    /// One Android `MotionEvent.ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE` mouse button event.
    MouseButton(touch::RawAndroidMouseButton),
    /// Relative pointer delta (in physical pixels/counts) from `RuneView.onCapturedPointerEvent`.
    PointerMotion {
        dx_px: f32,
        dy_px: f32,
    },
    /// Android API 26+ `View.onPointerCaptureChange(hasCapture)` (or immediate refusal / focus loss).
    PointerCaptureChanged(bool),
    /// Activity destroyed for a configuration change (`isChangingConfigurations == true`):
    /// release the old `Activity`/`RuneView` and surface while keeping the Rust runtime parked.
    DetachForConfigChange,
    /// Recreated Activity/RuneView reclaimed the parked runtime after a configuration change.
    ReattachActivity,
    /// Destroy a parked host only if it is still detached with this exact retain token.
    DestroyParked(u64),
    /// Android `ComponentCallbacks2.onTrimMemory(level)` (or `onLowMemory()` mapped to
    /// `TRIM_MEMORY_COMPLETE`).
    TrimMemory(i32),
    /// Android `ACTION_TIMEZONE_CHANGED`, `ACTION_TIME_CHANGED`, or `ACTION_DATE_CHANGED`.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    ClockChanged(crate::ClockChangeKind),
    /// Device shake detected by `RuneDeviceSignals` while `App::on_shake` is subscribed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Shake,
    /// Screenshot detected by `Activity.registerScreenCaptureCallback` (API 34+) while
    /// `App::on_screenshot` is subscribed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Screenshot,
    /// Activity destroyed permanently (`isChangingConfigurations == false`, or parked host abandoned).
    Destroy,
}

/// Side effects the JNI host performs in response to [`step`](super::step).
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
    SetSafeArea([f32; 4]),
    SetKeyboardInset(f32),
    SetDisplayFeatures(Vec<crate::DisplayFeature>),
    SetDark(bool),
    SetAccent(crate::SystemAccent),
    SetReducedTransparency(bool),
    SetReducedMotion(bool),
    SetIncreasedContrast(bool),
    SetScreenReader(bool),
    SetTextScale(f32),
    SetLanguages(Vec<String>),
    SetNetworkStatus(crate::NetworkStatus),
    NetworkPathChanged,
    SetHourCycle(crate::HourCycle),
    /// Synchronize top-page visibility (`App::on_visibility` and live wake latch).
    SetVisible(bool),
    /// Synchronize top-page window focus (`App::on_focus` and `El::on_window_focus`).
    SetActive(bool),
    /// Update `Runtime::set_touch_controls` from the Android device configuration.
    SetTouchControls(bool),
    /// Update `Runtime::set_touch_long_press` (`None` restores Rune's 0.5 s default).
    SetTouchLongPress(Option<f64>),
    /// Deliver one touch sample in logical dp and seconds to `Runtime::touch`.
    Touch(touch::DecodedAndroidTouch),
    /// Deliver a stylus/mouse hover move (`ACTION_HOVER_ENTER` / `ACTION_HOVER_MOVE`) in dp.
    PointerHover {
        x: f32,
        y: f32,
        telemetry: crate::el::PointerTelemetry,
    },
    /// Deliver a stylus/mouse hover exit (`ACTION_HOVER_EXIT`).
    PointerLeave,
    /// Deliver a mouse pointer move (`ACTION_MOVE` with `TOOL_TYPE_MOUSE`) in logical dp.
    PointerMove { x: f32, y: f32, telemetry: crate::el::PointerTelemetry },
    /// Deliver a mouse button press or release (`Primary`, `Secondary`, `Middle`, `Back`, `Forward`).
    PointerButton {
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
        telemetry: crate::el::PointerTelemetry,
    },
    /// Cancel an active mouse pointer capture (`ACTION_CANCEL` or `FLAG_CANCELED`).
    PointerCancel,
    /// Deliver a decoded mouse-wheel or touchpad scroll in logical dp.
    Wheel(touch::AndroidWheel),
    /// Deliver a captured relative pointer delta in logical dp to `RuntimeCore::pointer_motion`.
    PointerMotion { dx: f32, dy: f32 },
    /// Report an Android pointer-capture grant (`true`) or loss/refusal (`false`).
    PointerCaptureChanged(bool),
    /// Queue `Key::Escape`, run one synchronous zero-dt frame to route it, and feed
    /// [`Event::BackDone`] with whether Rune consumed the key (`Runtime::take_key_consumed`).
    DispatchBack,
    /// Deliver a sanitized predictive back gesture phase to the top page and feed
    /// [`Event::BackDone`] with whether Rune consumed it.
    DispatchBackGesture(crate::BackGestureEvent),
    /// Synchronize `RuneView`'s `InputConnection`, `EditorInfo`, and soft keyboard visibility.
    SetIme {
        editor: Option<EditorConfig>,
        restart: bool,
    },
    /// Commit any open composition when pausing while an editor is active.
    FinishComposition,
    ScheduleFrame,
    CancelFrame,
    ScheduleWakeAfter(f64),
    /// Cancel any pending delayed wake timer without dropping cross-thread `postWake` callbacks.
    CancelWakeTimer,
    DrawFrame,
    /// Run a non-drawing background turn (`PageStack::pump` + `poll_hidden`, no surface or layout)
    /// and feed [`Event::BackgroundTickDone`] back into [`step`](super::step).
    BackgroundTick,
    /// Detach and release the old `RuneView` JNI bridge, link target, surface, and pending wakes
    /// while keeping the `PageStack`, `Runtime`s, and GPU device parked for Activity recreation.
    DetachHost,
    /// Release runtime and GPU caches according to `action`, and invoke app `on_rest` /
    /// `on_memory_warning` hooks as appropriate.
    TrimMemory(TrimMemoryAction),
    /// Deliver a wall-clock or time-zone change notification to every initialized page.
    ClockChanged(crate::ClockChangeKind),
    /// Deliver a device shake to the topmost visible page subscribed to `App::on_shake`.
    Shake,
    /// Deliver a screenshot event to the topmost visible page subscribed to `App::on_screenshot`.
    Screenshot,
    Shutdown,
}
