//! Pure lifecycle, surface, inset, dark-mode, back-navigation, and Choreographer frame-scheduling
//! state machine for the Android native host (`dev.rune.RuneView`).
//!
//! Every mode is encoded explicitly in [`State`] and [`Surface`]; [`step`] returns declarative
//! [`Effect`]s instead of performing JNI or GPU work directly.

use std::sync::atomic::{AtomicU64, Ordering};

use super::editor::EditorConfig;
use super::memory::classify_trim_memory;
use super::touch;
use crate::machine::Effects;

/// Minimum delay between background `poll` ticks (10 Hz clamp) so a 60/120 Hz `Tx::wake_at`
/// cadence cannot spin the CPU while paused or when the screen is locked.
pub(crate) const MIN_BACKGROUND_WAKE_SECS: f64 = 0.1;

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
        presented: bool,
        first_frame_misses: u8,
    },
}

/// Complete host lifecycle state for one `RuneView` instance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) surface: Surface,
    pub(crate) started: bool,
    pub(crate) resumed: bool,
    pub(crate) pending_wake: bool,
    pub(crate) wake_timer_armed: bool,
    pub(crate) dark: bool,
    /// Hardware system bars and display cutout insets `[top, right, bottom, left]` in logical dp.
    /// Never includes transient software keyboard height.
    pub(crate) safe_area: [f32; 4],
    /// Software keyboard bottom overlap in logical dp, kept separate from `safe_area`.
    pub(crate) keyboard_inset: f32,
    /// In-flight Android API 30+ `WindowInsetsAnimation` tracking for smooth IME transitions.
    pub(crate) ime_inset_anim: insets::ImeInsetAnimation,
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
    /// System reduced-motion preference (`ANIMATOR_DURATION_SCALE == 0` or API 33+ `!areAnimatorsEnabled`).
    pub(crate) reduced_motion: bool,
    /// System increased-contrast preference (`high_text_contrast_enabled` or API 34+ `UiModeManager.getContrast() >= 0.5`).
    pub(crate) increased_contrast: bool,
    /// System screen-reader state (`AccessibilityManager.isTouchExplorationEnabled`, gated by `accessibility` / `RUNE_NO_A11Y`).
    pub(crate) screen_reader: bool,
    /// System font scale factor from `Configuration.fontScale` (default `1.0`).
    pub(crate) text_scale: f32,
    /// Ordered BCP 47 language tags from Android `Configuration.locales` (`None` until synced).
    pub(crate) languages: Option<Vec<String>>,
    /// Last network reachability snapshot pushed by `RuneView` (`ConnectivityManager`).
    pub(crate) network_status: Option<crate::NetworkStatus>,
    /// System 12/24-hour preference from `DateFormat.is24HourFormat(context)` (`None` until synced).
    pub(crate) hour_cycle: Option<crate::HourCycle>,
    /// Currently active `EditorInfo` configuration advertised by `RuneView` (`None` when disabled).
    pub(crate) ime_editor: Option<EditorConfig>,
    /// Temporarily detached while Android recreates the hosting `Activity` for a configuration
    /// change. The Rust runtime and GPU device stay parked until `ReattachActivity` or `Destroy`.
    pub(crate) detached: bool,
    /// Non-zero token identifying a parked host awaiting `ReattachActivity` or `DestroyParked`.
    pub(crate) retain_token: u64,
    /// Bitmask of currently pressed Android mouse buttons (`MotionEvent.BUTTON_*`).
    pub(crate) mouse_buttons: i32,
    /// Whether an Android 14+ predictive back gesture is currently in flight.
    pub(crate) back_gesture_active: bool,
    pub(crate) destroyed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            surface: Surface::Detached,
            started: false,
            resumed: false,
            pending_wake: false,
            wake_timer_armed: false,
            dark: true,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            ime_inset_anim: insets::ImeInsetAnimation::default(),
            display_features: Vec::new(),
            touch_controls: true,
            long_press_secs: None,
            accent: None,
            reduced_transparency: false,
            reduced_motion: false,
            increased_contrast: false,
            screen_reader: false,
            text_scale: DEFAULT_TEXT_SCALE,
            languages: None,
            network_status: None,
            hour_cycle: None,
            ime_editor: None,
            detached: false,
            retain_token: 0,
            mouse_buttons: 0,
            back_gesture_active: false,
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

    /// Whether the currently attached surface still owes its first presented frame.
    #[inline]
    pub(crate) fn needs_first_frame(&self) -> bool {
        matches!(self.surface, Surface::Attached { presented: false, .. })
    }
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

mod back_gesture;
mod event;
mod first_paint;
pub(crate) use back_gesture::{RawBackGesture, dispatch_back_escape_core, dispatch_back_gesture_core};
#[cfg(test)]
pub(crate) use back_gesture::dispatch_back_escape;
pub(crate) use event::{Effect, Event};
mod insets;
pub(crate) use insets::ImeAnimationEvent;
#[cfg(any(target_os = "android", test))]
mod display_features;
#[cfg(target_os = "android")]
pub(crate) use display_features::DISPLAY_FEATURE_STRIDE;
#[cfg(any(target_os = "android", test))]
pub(crate) use display_features::decode_display_features;
#[cfg(test)]
pub(crate) use display_features::{
    ANDROID_FOLD_STATE_FLAT, ANDROID_FOLD_STATE_HALF_OPENED, ANDROID_FOLD_TYPE_FOLD,
    ANDROID_FOLD_TYPE_HINGE,
};

/// Schedules a Choreographer frame when drawing is possible and no frame is already scheduled;
/// otherwise remembers `pending_wake` so drawing starts once resumed with a live surface.
fn request_frame(state: &mut State, effects: &mut Effects<Effect>) {
    if state.can_draw() {
        if let Surface::Attached { frame_scheduled, .. } = &mut state.surface
            && !*frame_scheduled
        {
            *frame_scheduled = true;
            state.pending_wake = false;
            state.wake_timer_armed = false;
            effects.push(Effect::ScheduleFrame);
        }
    } else if !state.destroyed {
        state.pending_wake = true;
    }
}

fn cancel_wake_timer(state: &mut State, effects: &mut Effects<Effect>) {
    if std::mem::take(&mut state.wake_timer_armed) {
        effects.push(Effect::CancelWakeTimer);
    }
}

fn clear_mouse_buttons(state: &mut State, effects: &mut Effects<Effect>) {
    if std::mem::take(&mut state.mouse_buttons) != 0 { effects.push(Effect::PointerCancel); }
}

fn detach_surface(state: &mut State, effects: &mut Effects<Effect>) {
    if let Surface::Attached { frame_scheduled, .. } = state.surface {
        if frame_scheduled {
            effects.push(Effect::CancelFrame);
        }
        state.surface = Surface::Detached;
        effects.push(Effect::DetachSurface);
    }
}

/// Clears the resumed/focused state, cancelling any scheduled frame, finishing open IME
/// composition, and emitting `Effect::SetActive(false)` only on a real `true -> false` transition.
fn pause_activity(state: &mut State, effects: &mut Effects<Effect>) {
    let was_resumed = state.resumed;
    state.resumed = false;
    clear_mouse_buttons(state, effects);
    back_gesture::cancel_active_back_gesture(&mut state.back_gesture_active, effects);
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
    state.back_gesture_active = false;
    state.wake_timer_armed = false;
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
            Event::BackgroundTickDone { dirty, .. } => {
                state.pending_wake |= dirty;
                state.wake_timer_armed = false;
            }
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
                presented: false,
                first_frame_misses: 0,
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
            if state.reduced_motion { effects.push(Effect::SetReducedMotion(true)); }
            if state.increased_contrast { effects.push(Effect::SetIncreasedContrast(true)); }
            if state.screen_reader { effects.push(Effect::SetScreenReader(true)); }
            if state.text_scale.to_bits() != DEFAULT_TEXT_SCALE.to_bits() { effects.push(Effect::SetTextScale(state.text_scale)); }
            if let Some(langs) = &state.languages { effects.push(Effect::SetLanguages(langs.clone())); }
            if let Some(status) = state.network_status { effects.push(Effect::SetNetworkStatus(status)); }
            if let Some(cycle) = state.hour_cycle { effects.push(Effect::SetHourCycle(cycle)); }
            request_frame(state, &mut effects);
        }
        Event::SurfaceChanged { width_px, height_px, scale } => {
            let next_scale = sanitize_scale(scale);
            let mut zero_size = false;
            let mut resized = None;
            if let Surface::Attached { width_px: w, height_px: h, scale: s, frame_scheduled, presented, first_frame_misses } = &mut state.surface {
                let changed = *w != width_px || *h != height_px || s.to_bits() != next_scale.to_bits();
                (*w, *h, *s) = (width_px, height_px, next_scale);
                *first_frame_misses = 0;
                if width_px == 0 || height_px == 0 {
                    if *frame_scheduled {
                        *frame_scheduled = false;
                        effects.push(Effect::CancelFrame);
                    }
                    *presented = false;
                    zero_size = true;
                } else {
                    if changed { *presented = false; }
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
            detach_surface(state, &mut effects);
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
            if let Surface::Attached { first_frame_misses, .. } = &mut state.surface {
                *first_frame_misses = 0;
            }
            if !was_started {
                effects.push(Effect::SetVisible(true));
            }
            if !was_resumed {
                effects.push(Effect::SetActive(true));
            }
            if !was_resumed || state.pending_wake || state.needs_first_frame() {
                request_frame(state, &mut effects);
            }
            if !was_resumed && !state.can_draw() {
                cancel_wake_timer(state, &mut effects);
            }
        }
        Event::Paused => {
            let was_resumed = state.resumed;
            pause_activity(state, &mut effects);
            if was_resumed {
                effects.push(Effect::BackgroundTick);
            }
        }
        Event::Stopped => {
            let was_resumed = state.resumed;
            let was_started = state.started;
            pause_activity(state, &mut effects);
            if state.started {
                state.started = false;
                effects.push(Effect::SetVisible(false));
            }
            if was_resumed || was_started {
                effects.push(Effect::BackgroundTick);
            }
        }
        Event::Frame => {
            let can_draw = state.can_draw();
            if let Surface::Attached { frame_scheduled, .. } = &mut state.surface {
                *frame_scheduled = false;
            }
            if can_draw {
                effects.push(Effect::DrawFrame);
            } else if state.needs_first_frame() {
                state.pending_wake = true;
            }
        }
        Event::FrameDone { drew, animating, wake_after_secs, editor, ime_restart, field_tap } => {
            if drew && let Surface::Attached { presented, first_frame_misses, .. } = &mut state.surface {
                *presented = true;
                *first_frame_misses = 0;
            }
            if !state.can_draw() {
                if animating || (!drew && state.needs_first_frame()) { state.pending_wake = true; }
                return effects;
            }
            match (state.ime_editor, editor) {
                (prev, Some(next)) if prev != Some(next) || ime_restart => {
                    state.ime_editor = Some(next);
                    effects.push(Effect::SetIme { editor: Some(next), restart: true });
                }
                (Some(_), Some(next)) if field_tap => {
                    effects.push(Effect::SetIme { editor: Some(next), restart: false });
                }
                (Some(_), None) => {
                    state.ime_editor = None;
                    effects.push(Effect::SetIme { editor: None, restart: true });
                }
                _ => {}
            }
            if !drew && let Surface::Attached { presented: false, first_frame_misses, .. } = &mut state.surface {
                state.pending_wake = false;
                if let Some(secs) = first_paint::next_first_frame_retry(first_frame_misses) {
                    state.wake_timer_armed = true;
                    effects.push(Effect::ScheduleWakeAfter(secs));
                }
            } else if animating || state.pending_wake {
                request_frame(state, &mut effects);
            } else if let Some(secs) = wake_after_secs
                && secs.is_finite()
            {
                if secs <= 0.0 {
                    request_frame(state, &mut effects);
                } else {
                    state.wake_timer_armed = true;
                    effects.push(Effect::ScheduleWakeAfter(secs));
                }
            }
        }
        Event::BackgroundTickDone { dirty, wake_after_secs } => {
            state.pending_wake |= dirty;
            let finite_wake = wake_after_secs.filter(|secs| secs.is_finite());
            if !state.resumed {
                if let Some(secs) = finite_wake {
                    state.wake_timer_armed = true;
                    effects.push(Effect::ScheduleWakeAfter(secs.max(MIN_BACKGROUND_WAKE_SECS)));
                } else {
                    cancel_wake_timer(state, &mut effects);
                }
            } else {
                cancel_wake_timer(state, &mut effects);
            }
        }
        Event::Wake => {
            if state.can_draw() {
                request_frame(state, &mut effects);
            } else if !state.resumed {
                effects.push(Effect::BackgroundTick);
            } else {
                state.pending_wake = true;
            }
        }
        Event::InsetsChanged { safe_area_px, keyboard_px, scale } => {
            if insets::apply_window_insets(state, safe_area_px, keyboard_px, scale, &mut effects) {
                request_frame(state, &mut effects);
            }
        }
        Event::ImeInsetAnimation(anim) => {
            if insets::step_ime_animation(state, anim, &mut effects) {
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
        Event::ReducedMotionChanged(reduced) => if state.reduced_motion != reduced {
            state.reduced_motion = reduced;
            effects.push(Effect::SetReducedMotion(reduced));
            request_frame(state, &mut effects);
        },
        Event::IncreasedContrastChanged(increased) => if state.increased_contrast != increased {
            state.increased_contrast = increased;
            effects.push(Effect::SetIncreasedContrast(increased));
            request_frame(state, &mut effects);
        },
        Event::ScreenReaderChanged(active) => if state.screen_reader != active {
            state.screen_reader = active;
            effects.push(Effect::SetScreenReader(active));
            request_frame(state, &mut effects);
        },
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
        Event::NetworkStatusChanged(raw) => {
            let clean = raw.sanitized();
            if state.network_status != Some(clean) {
                state.network_status = Some(clean);
                effects.push(Effect::SetNetworkStatus(clean));
                request_frame(state, &mut effects);
            }
        }
        Event::HourCycleChanged(cycle) => {
            if state.hour_cycle != Some(cycle) {
                state.hour_cycle = Some(cycle);
                effects.push(Effect::SetHourCycle(cycle));
                request_frame(state, &mut effects);
            }
        }
        Event::BackPressed => {
            effects.push(Effect::DispatchBack);
        }
        Event::BackGesture(raw) => {
            let scale = match state.surface {
                Surface::Attached { scale, .. } => scale,
                Surface::Detached => 1.0,
            };
            back_gesture::step_back_gesture(&mut state.back_gesture_active, scale, raw, &mut effects);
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
        Event::Touch(raw) => {
            let Surface::Attached { scale, .. } = state.surface else { return effects };
            if touch::step_touch(&mut state.mouse_buttons, scale, raw, &mut effects) {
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
        Event::PointerMotion { dx_px, dy_px } => {
            let Surface::Attached { scale, .. } = state.surface else { return effects };
            if let Some((dx, dy)) = touch::decode_android_pointer_motion(dx_px, dy_px, scale) {
                effects.push(Effect::PointerMotion { dx, dy });
                request_frame(state, &mut effects);
            }
        }
        Event::PointerCaptureChanged(captured) => {
            effects.push(Effect::PointerCaptureChanged(captured));
            request_frame(state, &mut effects);
        }
        Event::DetachForConfigChange => {
            state.ime_inset_anim.reset();
            pause_activity(state, &mut effects);
            if state.started {
                state.started = false;
                effects.push(Effect::SetVisible(false));
            }
            cancel_wake_timer(state, &mut effects);
            detach_surface(state, &mut effects);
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
        Event::NetworkPathChanged => {
            effects.push(Effect::NetworkPathChanged);
            request_frame(state, &mut effects);
        }
        Event::ClockChanged(kind) => {
            effects.push(Effect::ClockChanged(kind));
        }
        Event::Shake => {
            if state.resumed && !state.detached && !state.destroyed {
                effects.push(Effect::Shake);
            }
        }
        Event::Screenshot => {
            if state.started && !state.detached && !state.destroyed {
                effects.push(Effect::Screenshot);
            }
        }
        Event::Destroy => {
            state.ime_inset_anim.reset();
            clear_mouse_buttons(state, &mut effects);
            back_gesture::cancel_active_back_gesture(&mut state.back_gesture_active, &mut effects);
            cancel_wake_timer(state, &mut effects);
            (state.destroyed, state.detached, state.retain_token, state.started, state.resumed) = (true, false, 0, false, false);
            if state.ime_editor.take().is_some() {
                effects.push(Effect::SetIme { editor: None, restart: false });
            }
            detach_surface(state, &mut effects);
            effects.push(Effect::Shutdown);
        }
    }

    effects
}

#[cfg(test)]
#[path = "config_change_tests.rs"]
mod config_change_tests;

#[cfg(test)]
#[path = "text_scale_tests.rs"]
mod text_scale_tests;

#[cfg(test)]
mod first_paint_tests;

#[cfg(test)]
mod insets_tests;
