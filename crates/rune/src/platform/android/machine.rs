//! Pure lifecycle, surface, inset, dark-mode, back-navigation, and Choreographer frame-scheduling
//! state machine for the Android native host (`dev.rune.RuneView`).
//!
//! Every mode is encoded explicitly in [`State`] and [`Surface`]; [`step`] returns declarative
//! [`Effect`]s instead of performing JNI or GPU work directly.

use std::sync::atomic::{AtomicU64, Ordering};

use super::editor::EditorConfig;
use super::memory::{TrimMemoryAction, classify_trim_memory};
use super::touch;
use crate::TouchPhase;
use crate::machine::Effects;

static NEXT_RETAIN_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_retain_token() -> u64 {
    loop {
        // Keep tokens strictly positive in signed 64-bit JNI `jlong` (`1..=i64::MAX`).
        let token = NEXT_RETAIN_TOKEN.fetch_add(1, Ordering::Relaxed) & (i64::MAX as u64);
        if token != 0 { return token; }
    }
}

/// Current `ANativeWindow` attachment state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Surface {
    /// No `ANativeWindow` is attached (before `surfaceCreated` or after `surfaceDestroyed`).
    #[default]
    Detached,
    /// An `ANativeWindow` is attached with physical pixel dimensions and display density.
    Attached {
        width_px: u32,
        height_px: u32,
        scale: f32,
        frame_scheduled: bool,
    },
}

/// Complete host lifecycle state for one `RuneView` instance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) surface: Surface,
    pub(crate) started: bool,
    pub(crate) resumed: bool,
    pub(crate) pending_wake: bool,
    pub(crate) dark: bool,
    /// Hardware system bars and display cutout insets `[top, right, bottom, left]` in logical dp.
    /// Never includes transient software keyboard height.
    pub(crate) safe_area: [f32; 4],
    /// Software keyboard bottom overlap in logical dp, kept separate from `safe_area`.
    pub(crate) keyboard_inset: f32,
    /// Foldable display creases/hinges in logical window dp from `androidx.window.extensions`.
    pub(crate) display_features: Vec<crate::DisplayFeature>,
    /// Whether the device exposes a primary touchscreen (`false` on Android TV / non-touch hosts).
    pub(crate) touch_controls: bool,
    /// System long-press delay in seconds from `ViewConfiguration.getLongPressTimeout()`,
    /// when positive (`None` keeps Rune's 0.5 s default).
    pub(crate) long_press_secs: Option<f64>,
    /// System theme accent and text selection highlight colours pushed from `RuneView`.
    pub(crate) accent: Option<crate::SystemAccent>,
    /// System reduced-transparency preference (`!WindowManager.isCrossWindowBlurEnabled`).
    pub(crate) reduced_transparency: bool,
    /// System font scale factor from `Configuration.fontScale` (default `1.0`).
    pub(crate) text_scale: f32,
    /// Ordered BCP 47 language tags from Android `Configuration.locales` (`None` until synced).
    pub(crate) languages: Option<Vec<String>>,
    /// Currently active `EditorInfo` configuration advertised by `RuneView` (`None` when disabled).
    pub(crate) ime_editor: Option<EditorConfig>,
    /// Temporarily detached while Android recreates the hosting `Activity` for a configuration
    /// change. The Rust runtime and GPU device stay parked until `ReattachActivity` or `Destroy`.
    pub(crate) detached: bool,
    /// Non-zero token identifying a parked host awaiting `ReattachActivity` or `DestroyParked`.
    pub(crate) retain_token: u64,
    /// Bitmask of currently pressed Android mouse buttons (`MotionEvent.BUTTON_*`).
    pub(crate) mouse_buttons: i32,
    pub(crate) destroyed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            surface: Surface::Detached,
            started: false,
            resumed: false,
            pending_wake: false,
            dark: true,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            display_features: Vec::new(),
            touch_controls: true,
            long_press_secs: None,
            accent: None,
            reduced_transparency: false,
            text_scale: DEFAULT_TEXT_SCALE,
            languages: None,
            ime_editor: None,
            detached: false,
            retain_token: 0,
            mouse_buttons: 0,
            destroyed: false,
        }
    }
}

impl State {
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        matches!(self.surface, Surface::Attached { .. })
    }

    /// Whether no live `RuneView` is bound (detached for a configuration change or destroyed).
    #[inline]
    pub(crate) fn is_inactive(&self) -> bool {
        self.destroyed || self.detached
    }

    #[inline]
    pub(crate) fn can_draw(&self) -> bool {
        !self.destroyed
            && !self.detached
            && self.resumed
            && matches!(self.surface, Surface::Attached { width_px, height_px, .. } if width_px > 0 && height_px > 0)
    }
}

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
    /// Outcome of [`Effect::DrawFrame`], including post-frame editor configuration and re-tap.
    FrameDone {
        animating: bool,
        wake_after_secs: Option<f64>,
        editor: Option<EditorConfig>,
        ime_restart: bool,
        field_tap: bool,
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
    /// Foldable display features changed (`WindowLayoutInfo`).
    DisplayFeaturesChanged(Vec<crate::DisplayFeature>),
    DarkModeChanged(bool),
    AccentChanged(crate::SystemAccent),
    ReducedTransparencyChanged(bool),
    /// System font scale changed (`Configuration.fontScale`).
    TextScaleChanged(f32),
    /// Preferred locales changed (`Configuration.locales`, ordered BCP 47 tags).
    LanguagesChanged(Vec<String>),
    /// System Back button or gesture pressed.
    BackPressed,
    /// Outcome of [`Effect::DispatchBack`]: whether Rune consumed `Key::Escape`.
    BackDone {
        consumed: bool,
    },
    /// Whether the device reports primary touch controls (`false` on Android TV / non-touch).
    TouchControlsChanged(bool),
    /// System touch long-press timeout in milliseconds (`ViewConfiguration.getLongPressTimeout`).
    LongPressTimeoutChanged(i32),
    /// One Android `MotionEvent` touch sample (including batched historical samples).
    Touch {
        action: i32,
        flags: i32,
        pointer_id: i32,
        x_px: f32,
        y_px: f32,
        time_ms: i64,
        telemetry: touch::RawAndroidTouchTelemetry,
    },
    /// One Android `MotionEvent.ACTION_SCROLL` sample from `RuneView.onGenericMotionEvent`.
    Scroll(touch::RawAndroidScroll),
    /// One Android `MotionEvent.ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE` mouse button event.
    MouseButton(touch::RawAndroidMouseButton),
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
    /// Activity destroyed permanently (`isChangingConfigurations == false`, or parked host abandoned).
    Destroy,
}

/// Side effects the JNI host performs in response to [`step`].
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
    SetTextScale(f32),
    SetLanguages(Vec<String>),
    /// Synchronize top-page visibility (`App::on_visibility` and live wake latch).
    SetVisible(bool),
    /// Synchronize top-page window focus (`App::on_focus` and `El::on_window_focus`).
    SetActive(bool),
    /// Update `Runtime::set_touch_controls` from the Android device configuration.
    SetTouchControls(bool),
    /// Update `Runtime::set_touch_long_press` (`None` restores Rune's 0.5 s default).
    SetTouchLongPress(Option<f64>),
    /// Deliver one touch sample in logical dp and seconds to `Runtime::touch`.
    Touch {
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
        telemetry: crate::el::PointerTelemetry,
    },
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
    /// Queue `Key::Escape`, run one synchronous zero-dt frame to route it, and feed
    /// [`Event::BackDone`] with whether Rune consumed the key (`Runtime::take_key_consumed`).
    DispatchBack,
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
    DrawFrame,
    /// Detach and release the old `RuneView` JNI bridge, link target, surface, and pending wakes
    /// while keeping the `PageStack`, `Runtime`s, and GPU device parked for Activity recreation.
    DetachHost,
    /// Release runtime and GPU caches according to `action`, and invoke app `on_rest` /
    /// `on_memory_warning` hooks as appropriate.
    TrimMemory(TrimMemoryAction),
    Shutdown,
}

/// Default Android system text-size scale (`Configuration.fontScale == 1.0`).
pub(crate) const DEFAULT_TEXT_SCALE: f32 = crate::platform::text_scale::DEFAULT;

/// Sanitizes an Android `Configuration.fontScale` factor into Rune's safe finite bounds
/// (`text_scale::MIN..=text_scale::MAX`, honoring `200%` / `2.0` scaling cleanly), falling back
/// to `1.0` for non-finite, zero, or negative inputs.
#[inline]
pub(crate) fn sanitize_text_scale(scale: f32) -> f32 {
    crate::platform::text_scale::sanitize(scale).unwrap_or(DEFAULT_TEXT_SCALE)
}

#[inline]
fn sanitize_scale(scale: f32) -> f32 { if scale.is_finite() && scale > 0.0 { scale } else { 1.0 } }
#[inline]
fn px_to_viewport(w: u32, h: u32, scale: f32) -> (f32, f32) { (w as f32 / scale, h as f32 / scale) }
#[inline]
fn px_to_dp(px: i32, scale: f32) -> f32 { (px.max(0) as f32) / scale }

#[cfg(any(target_os = "android", test))]
/// Stride (number of `i32` slots) per feature in `RuneView.nativeDisplayFeatures`:
/// `[left, top, right, bottom, type, state]`.
pub(crate) const DISPLAY_FEATURE_STRIDE: usize = 6;

#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_FOLD_TYPE_FOLD: i32 = 1;
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_FOLD_TYPE_HINGE: i32 = 2;
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_FOLD_STATE_FLAT: i32 = 1;
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_FOLD_STATE_HALF_OPENED: i32 = 2;

/// Decodes packed physical-pixel `FoldingFeature` tuples (`[left, top, right, bottom, type, state]`)
/// into logical-dp [`DisplayFeature`]s. Unknown types/states, inverted rects, and degenerate
/// zero-area point rects (`width == 0 && height == 0`) are skipped; zero-width vertical folds and
/// zero-height horizontal folds are preserved.
#[cfg(any(target_os = "android", test))]
pub(crate) fn decode_display_features(packed: &[i32], scale: f32) -> Vec<crate::DisplayFeature> {
    let scale = sanitize_scale(scale);
    let mut out = Vec::with_capacity(packed.len() / DISPLAY_FEATURE_STRIDE);
    for chunk in packed.chunks_exact(DISPLAY_FEATURE_STRIDE) {
        let kind = match chunk[4] {
            ANDROID_FOLD_TYPE_FOLD => crate::DisplayFeatureKind::Fold,
            ANDROID_FOLD_TYPE_HINGE => crate::DisplayFeatureKind::Hinge,
            _ => continue,
        };
        let state = match chunk[5] {
            ANDROID_FOLD_STATE_FLAT => crate::DisplayFeatureState::Flat,
            ANDROID_FOLD_STATE_HALF_OPENED => crate::DisplayFeatureState::HalfOpened,
            _ => continue,
        };
        let (left, top, right, bottom) = (chunk[0], chunk[1], chunk[2], chunk[3]);
        if right < left || bottom < top {
            continue;
        }
        let l = px_to_dp(left, scale);
        let t = px_to_dp(top, scale);
        let r = px_to_dp(right, scale);
        let b = px_to_dp(bottom, scale);
        if r <= l && b <= t {
            continue;
        }
        out.push(crate::DisplayFeature::from_edges(l, t, r, b, kind, state));
    }
    out
}

/// Schedules a Choreographer frame when drawing is possible and no frame is already scheduled;
/// otherwise remembers `pending_wake` so drawing starts once resumed with a live surface.
fn request_frame(state: &mut State, effects: &mut Effects<Effect>) {
    if state.can_draw() {
        if let Surface::Attached { frame_scheduled, .. } = &mut state.surface
            && !*frame_scheduled
        {
            *frame_scheduled = true;
            state.pending_wake = false;
            effects.push(Effect::ScheduleFrame);
        }
    } else if !state.destroyed {
        state.pending_wake = true;
    }
}

fn clear_mouse_buttons(state: &mut State, effects: &mut Effects<Effect>) {
    if std::mem::take(&mut state.mouse_buttons) != 0 { effects.push(Effect::PointerCancel); }
}

/// Clears the resumed/focused state, cancelling any scheduled frame, finishing open IME
/// composition, and emitting `Effect::SetActive(false)` only on a real `true -> false` transition.
fn pause_activity(state: &mut State, effects: &mut Effects<Effect>) {
    let was_resumed = state.resumed;
    state.resumed = false;
    clear_mouse_buttons(state, effects);
    if let Surface::Attached { frame_scheduled, .. } = &mut state.surface
        && *frame_scheduled
    {
        *frame_scheduled = false;
        state.pending_wake = true;
        effects.push(Effect::CancelFrame);
    }
    if state.ime_editor.take().is_some() {
        effects.push(Effect::FinishComposition);
        effects.push(Effect::SetIme {
            editor: None,
            restart: true,
        });
    }
    if was_resumed {
        effects.push(Effect::SetActive(false));
    }
}

fn shutdown_parked(state: &mut State, effects: &mut Effects<Effect>) {
    clear_mouse_buttons(state, effects);
    (state.detached, state.retain_token, state.destroyed, state.started, state.resumed) = (false, 0, true, false, false);
    effects.push(Effect::Shutdown);
}

/// Advances the Android host state machine by one [`Event`], returning the ordered [`Effect`]s
/// the native bridge should execute.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    if state.destroyed {
        return effects;
    }
    if state.detached {
        match event {
            Event::ReattachActivity => {
                state.detached = false;
                state.retain_token = 0;
                state.pending_wake = true;
            }
            Event::Wake => state.pending_wake = true,
            Event::Destroy => shutdown_parked(state, &mut effects),
            Event::DestroyParked(token) => {
                if token != 0 && state.retain_token == token {
                    shutdown_parked(state, &mut effects);
                }
            }
            _ => {}
        }
        return effects;
    }

    match event {
        Event::SurfaceCreated {
            width_px,
            height_px,
            scale,
            dark,
        } => {
            if let Surface::Attached { frame_scheduled, .. } = state.surface {
                clear_mouse_buttons(state, &mut effects);
                if frame_scheduled {
                    effects.push(Effect::CancelFrame);
                }
                effects.push(Effect::DetachSurface);
            }
            let scale = sanitize_scale(scale);
            let viewport = px_to_viewport(width_px, height_px, scale);
            state.dark = dark;
            state.surface = Surface::Attached {
                width_px,
                height_px,
                scale,
                frame_scheduled: false,
            };
            effects.push(Effect::AttachSurface { viewport, scale });
            effects.push(Effect::SetDark(state.dark));
            effects.push(Effect::SetSafeArea(state.safe_area));
            effects.push(Effect::SetKeyboardInset(state.keyboard_inset));
            if !state.display_features.is_empty() { effects.push(Effect::SetDisplayFeatures(state.display_features.clone())); }
            if !state.touch_controls { effects.push(Effect::SetTouchControls(false)); }
            if state.long_press_secs.is_some() { effects.push(Effect::SetTouchLongPress(state.long_press_secs)); }
            if let Some(accent) = state.accent { effects.push(Effect::SetAccent(accent)); }
            if state.reduced_transparency { effects.push(Effect::SetReducedTransparency(true)); }
            if state.text_scale.to_bits() != DEFAULT_TEXT_SCALE.to_bits() { effects.push(Effect::SetTextScale(state.text_scale)); }
            if let Some(langs) = &state.languages { effects.push(Effect::SetLanguages(langs.clone())); }
            request_frame(state, &mut effects);
        }
        Event::SurfaceChanged {
            width_px,
            height_px,
            scale,
        } => {
            let next_scale = sanitize_scale(scale);
            let mut zero_size = false;
            let mut resized = None;
            if let Surface::Attached {
                width_px: w,
                height_px: h,
                scale: s,
                frame_scheduled,
            } = &mut state.surface
            {
                if width_px == 0 || height_px == 0 {
                    if *frame_scheduled {
                        *frame_scheduled = false;
                        effects.push(Effect::CancelFrame);
                    }
                    *w = width_px;
                    *h = height_px;
                    *s = next_scale;
                    zero_size = true;
                } else {
                    *w = width_px;
                    *h = height_px;
                    *s = next_scale;
                    resized = Some((px_to_viewport(width_px, height_px, next_scale), next_scale));
                }
            }
            if zero_size {
                state.pending_wake = true;
            } else if let Some((viewport, scale)) = resized {
                effects.push(Effect::ResizeSurface { viewport, scale });
                request_frame(state, &mut effects);
            }
        }
        Event::SurfaceDestroyed => {
            clear_mouse_buttons(state, &mut effects);
            if let Surface::Attached { frame_scheduled, .. } = state.surface {
                if frame_scheduled {
                    effects.push(Effect::CancelFrame);
                }
                state.surface = Surface::Detached;
                effects.push(Effect::DetachSurface);
            }
        }
        Event::Started => {
            if !state.started {
                state.started = true;
                effects.push(Effect::SetVisible(true));
            }
        }
        Event::Resumed => {
            let was_started = state.started;
            let was_resumed = state.resumed;
            state.started = true;
            state.resumed = true;
            if !was_started {
                effects.push(Effect::SetVisible(true));
            }
            if !was_resumed {
                effects.push(Effect::SetActive(true));
            }
            if !was_resumed || state.pending_wake {
                request_frame(state, &mut effects);
            }
        }
        Event::Paused => pause_activity(state, &mut effects),
        Event::Stopped => {
            pause_activity(state, &mut effects);
            if state.started {
                state.started = false;
                effects.push(Effect::SetVisible(false));
            }
        }
        Event::Frame => {
            let can_draw = state.can_draw();
            if let Surface::Attached { frame_scheduled, .. } = &mut state.surface {
                *frame_scheduled = false;
            }
            if can_draw {
                effects.push(Effect::DrawFrame);
            }
        }
        Event::FrameDone {
            animating,
            wake_after_secs,
            editor,
            ime_restart,
            field_tap,
        } => {
            if !state.can_draw() {
                return effects;
            }
            match (state.ime_editor, editor) {
                (None, Some(next)) => {
                    state.ime_editor = Some(next);
                    effects.push(Effect::SetIme {
                        editor: Some(next),
                        restart: true,
                    });
                }
                (Some(prev), Some(next)) if prev != next || ime_restart => {
                    state.ime_editor = Some(next);
                    effects.push(Effect::SetIme {
                        editor: Some(next),
                        restart: true,
                    });
                }
                (Some(_), Some(next)) if field_tap => {
                    effects.push(Effect::SetIme {
                        editor: Some(next),
                        restart: false,
                    });
                }
                (Some(_), None) => {
                    state.ime_editor = None;
                    effects.push(Effect::SetIme {
                        editor: None,
                        restart: true,
                    });
                }
                _ => {}
            }
            if animating || state.pending_wake {
                request_frame(state, &mut effects);
            } else if let Some(secs) = wake_after_secs
                && secs.is_finite()
            {
                if secs <= 0.0 {
                    request_frame(state, &mut effects);
                } else {
                    effects.push(Effect::ScheduleWakeAfter(secs));
                }
            }
        }
        Event::Wake => {
            request_frame(state, &mut effects);
        }
        Event::InsetsChanged {
            safe_area_px,
            keyboard_px,
            scale,
        } => {
            let scale = sanitize_scale(scale);
            let safe = safe_area_px.map(|px| px_to_dp(px, scale));
            let kb = px_to_dp(keyboard_px, scale);
            let mut changed = false;
            if safe != state.safe_area {
                state.safe_area = safe;
                effects.push(Effect::SetSafeArea(safe));
                changed = true;
            }
            if kb != state.keyboard_inset {
                state.keyboard_inset = kb;
                effects.push(Effect::SetKeyboardInset(kb));
                changed = true;
            }
            if changed {
                request_frame(state, &mut effects);
            }
        }
        Event::DisplayFeaturesChanged(mut raw) => {
            for feature in &mut raw {
                *feature = feature.sanitized();
            }
            if raw != state.display_features {
                state.display_features.clone_from(&raw);
                effects.push(Effect::SetDisplayFeatures(raw));
                request_frame(state, &mut effects);
            }
        }
        Event::DarkModeChanged(dark) => {
            if dark != state.dark {
                state.dark = dark;
                effects.push(Effect::SetDark(dark));
                request_frame(state, &mut effects);
            }
        }
        Event::AccentChanged(accent) => {
            if state.accent != Some(accent) {
                state.accent = Some(accent);
                effects.push(Effect::SetAccent(accent));
                request_frame(state, &mut effects);
            }
        }
        Event::ReducedTransparencyChanged(reduced) => {
            if state.reduced_transparency != reduced {
                state.reduced_transparency = reduced;
                effects.push(Effect::SetReducedTransparency(reduced));
                request_frame(state, &mut effects);
            }
        }
        Event::TextScaleChanged(raw) => {
            let scale = sanitize_text_scale(raw);
            if state.text_scale.to_bits() != scale.to_bits() {
                state.text_scale = scale;
                effects.push(Effect::SetTextScale(scale));
                request_frame(state, &mut effects);
            }
        }
        Event::LanguagesChanged(raw) => {
            let langs = crate::platform::languages::normalize(raw);
            if state.languages.as_ref() != Some(&langs) {
                state.languages = Some(langs.clone());
                effects.push(Effect::SetLanguages(langs));
                request_frame(state, &mut effects);
            }
        }
        Event::BackPressed => {
            effects.push(Effect::DispatchBack);
        }
        Event::BackDone { consumed } => {
            if consumed {
                request_frame(state, &mut effects);
            }
        }
        Event::TouchControlsChanged(touch) => {
            if state.touch_controls != touch {
                state.touch_controls = touch;
                effects.push(Effect::SetTouchControls(touch));
                request_frame(state, &mut effects);
            }
        }
        Event::LongPressTimeoutChanged(timeout_ms) => {
            let next = touch::long_press_ms_to_secs(timeout_ms);
            if next != state.long_press_secs {
                state.long_press_secs = next;
                if matches!(state.surface, Surface::Attached { .. }) {
                    effects.push(Effect::SetTouchLongPress(next));
                }
            }
        }
        Event::Touch { action, flags, pointer_id, x_px, y_px, time_ms, telemetry } => {
            let Surface::Attached { scale, .. } = state.surface else { return effects };
            if touch::step_touch(&mut state.mouse_buttons, scale, action, flags, pointer_id, x_px, y_px, time_ms, telemetry, &mut effects) {
                request_frame(state, &mut effects);
            }
        }
        Event::Scroll(raw) => {
            let Surface::Attached { scale, .. } = state.surface else { return effects };
            if touch::step_scroll(scale, raw, &mut effects) {
                request_frame(state, &mut effects);
            }
        }
        Event::MouseButton(raw) => {
            let Surface::Attached { scale, .. } = state.surface else { return effects };
            if touch::step_mouse_button(&mut state.mouse_buttons, scale, raw, &mut effects) {
                request_frame(state, &mut effects);
            }
        }
        Event::DetachForConfigChange => {
            pause_activity(state, &mut effects);
            if state.started {
                state.started = false;
                effects.push(Effect::SetVisible(false));
            }
            if let Surface::Attached { frame_scheduled, .. } = state.surface {
                if frame_scheduled {
                    effects.push(Effect::CancelFrame);
                }
                state.surface = Surface::Detached;
                effects.push(Effect::DetachSurface);
            }
            state.detached = true;
            if state.retain_token == 0 { state.retain_token = next_retain_token(); }
            state.pending_wake = true;
            effects.push(Effect::DetachHost);
        }
        Event::ReattachActivity | Event::DestroyParked(_) => {}
        Event::TrimMemory(level) => {
            if let Some(action) = classify_trim_memory(level) {
                effects.push(Effect::TrimMemory(action));
            }
        }
        Event::Destroy => {
            clear_mouse_buttons(state, &mut effects);
            (state.destroyed, state.detached, state.retain_token, state.started, state.resumed) = (true, false, 0, false, false);
            if state.ime_editor.take().is_some() {
                effects.push(Effect::SetIme {
                    editor: None,
                    restart: false,
                });
            }
            if let Surface::Attached { frame_scheduled, .. } = state.surface {
                if frame_scheduled {
                    effects.push(Effect::CancelFrame);
                }
                state.surface = Surface::Detached;
                effects.push(Effect::DetachSurface);
            }
            effects.push(Effect::Shutdown);
        }
    }

    effects
}

/// Routes an Android Back press through `rt` as `Key::Escape` on a synchronous zero-dt frame and
/// returns whether Rune consumed the key (`RuntimeCore::take_key_consumed`).
///
/// Mirrors the web host's key-consumption contract: active modals, app `on_key` panels, focused
/// text fields (blur or IME composition), and active drags consume Escape so the Activity stays;
/// focused controls that ignore Escape (such as a tapped button or switch) return `false` so
/// Android navigates back.
pub(crate) fn dispatch_back_escape_core(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
) -> bool {
    rt.take_key_consumed();
    rt.key(crate::KeyEvent {
        key: crate::Key::Escape,
        mods: crate::Mods::default(),
    });
    let _ = rt.frame(app, 0.0);
    rt.take_key_consumed()
}

#[cfg(test)]
pub(crate) fn dispatch_back_escape<S: 'static>(rt: &mut crate::Runtime<S>) -> bool {
    let (core, mut app) = rt.split_mut();
    dispatch_back_escape_core(core, &mut app)
}

#[cfg(test)]
#[path = "config_change_tests.rs"]
mod config_change_tests;

#[cfg(test)]
#[path = "text_scale_tests.rs"]
mod text_scale_tests;
