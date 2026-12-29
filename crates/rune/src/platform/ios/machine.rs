//! Pure lifecycle, surface, `CADisplayLink` pacing, inset, appearance, accessibility, tint,
//! memory-warning, scroll-to-top, and touch state machine for the iOS native host (`RuneView`).
//!
//! Every mode is encoded explicitly in [`State`], [`Surface`], and [`LinkState`]; [`step`]
//! returns declarative [`Effect`]s instead of touching UIKit, QuartzCore, or Metal directly.
//! Compiled on every test target so background Metal safety, zero-CPU idle rest, timed wakes,
//! rotation/resize, safe-area insets, appearance/tint/accessibility changes, memory warnings,
//! status-bar scroll-to-top, and touch cancellation are verified without a Mac or simulator.

use crate::machine::{Attempt, Effects, Seq};
use crate::{KeyModifierState, Mods, SystemAccent};

use super::hover;
use super::insets;
use super::keys::{HeldKeys, RepeatState};
use super::lifecycle;
use super::pacing::{DEFAULT_REFRESH_PERIOD_SECS, MIN_REFRESH_PERIOD_SECS};
use super::touch::{self, TouchTracker};
use super::trackpad::TrackpadState;

mod detach;
mod event;
mod key_step;

use detach::{
    Detach, attach_surface, detach_everything, ensure_link_running, ensure_link_stopped,
    sync_background_task,
};
pub(crate) use event::{Effect, Event};

/// Multiplier applied to the display's refresh period to decide whether [`Event::FrameDone`]
/// keeps `CADisplayLink` running instead of pausing it behind [`Effect::ScheduleWakeAfter`].
///
/// At 120 Hz (~10.42 ms) and 60 Hz (~20.83 ms), this absorbs `f32` rounding, 59.94 Hz timing,
/// and quarter-interval slack for single-refresh wakes while staying strictly below two refreshes
/// so 30 Hz and 60 Hz `Tx::wake_at` cadences on 120 Hz ProMotion panels pause `CADisplayLink`.
pub(crate) const KEEP_LINK_WAKE_FACTOR: f64 = 1.25;

#[inline]
fn sanitize_refresh_period(period: f64) -> Option<f64> {
    (period.is_finite() && period > 0.0)
        .then(|| period.clamp(MIN_REFRESH_PERIOD_SECS, DEFAULT_REFRESH_PERIOD_SECS))
}

/// Maximum frame-clock wake span for which [`Event::FrameDone`] keeps `CADisplayLink` running
/// at `refresh_period_secs`.
#[inline]
pub(crate) fn keep_link_wake_threshold_secs(refresh_period_secs: f64) -> f64 {
    sanitize_refresh_period(refresh_period_secs).unwrap_or(DEFAULT_REFRESH_PERIOD_SECS)
        * KEEP_LINK_WAKE_FACTOR
}

/// Minimum delay between background `poll` ticks (10 Hz clamp) so a 60/120 Hz `Tx::wake_at`
/// cadence cannot spin the CPU while backgrounded or when the screen is locked.
pub(crate) const MIN_BACKGROUND_WAKE_SECS: f64 = 0.1;

/// Attachment state of `RuneView`'s `CAMetalLayer` surface.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Surface {
    /// No Metal surface is attached (before `didMoveToWindow` with non-zero bounds, or after
    /// `WindowDetached` / `Destroy`).
    #[default]
    Detached,
    /// A Metal surface is attached with positive logical viewport in points and backing scale.
    Attached {
        viewport: (f32, f32),
        scale: f32,
    },
}

/// Whether the `CADisplayLink` is currently running or paused at rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LinkState {
    /// Display link is paused (0% CPU at rest, or while backgrounded/detached).
    #[default]
    Stopped,
    /// Display link is unpaused and firing on display vsync.
    Running,
}

/// The environment preferences the UIKit host reports into the runtime: appearance, tint,
/// motion, contrast, transparency, Dynamic Type, safe-area insets and the keyboard's overlap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SystemPrefs {
    pub(crate) dark: bool,
    pub(crate) accent: SystemAccent,
    pub(crate) reduced_motion: bool,
    pub(crate) increased_contrast: bool,
    pub(crate) reduced_transparency: bool,
    pub(crate) bold_text: bool,
    pub(crate) button_shapes: bool,
    pub(crate) differentiate_without_color: bool,
    pub(crate) invert_colors: bool,
    pub(crate) text_scale: f32,
    pub(crate) hour_cycle: Option<crate::HourCycle>,
    pub(crate) large_content_viewer_enabled: bool,
    /// Hardware safe-area insets `[top, right, bottom, left]` in logical points.
    pub(crate) safe_area: [f32; 4],
    /// Software keyboard bottom overlap in logical points, separate from `safe_area`.
    pub(crate) keyboard_inset: f32,
}

impl Default for SystemPrefs {
    fn default() -> Self {
        Self {
            dark: true,
            accent: SystemAccent::DEFAULT,
            reduced_motion: false,
            increased_contrast: false,
            reduced_transparency: false,
            bold_text: false,
            button_shapes: false,
            differentiate_without_color: false,
            invert_colors: false,
            text_scale: lifecycle::DEFAULT_TEXT_SCALE,
            hour_cycle: None,
            large_content_viewer_enabled: false,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
        }
    }
}

impl SystemPrefs {
    /// Replays every environment preference as effects, in the order the host applies them.
    /// Both a fresh surface attach and a re-attach to an existing surface do this, so no
    /// preference (the keyboard inset included) is left stale.
    pub(crate) fn push_env(&self, out: &mut Effects<Effect>) {
        out.push(Effect::SetDark(self.dark));
        out.push(Effect::SetAccent(self.accent));
        out.push(Effect::SetReduceMotion(self.reduced_motion));
        out.push(Effect::SetIncreasedContrast(self.increased_contrast));
        out.push(Effect::SetReducedTransparency(self.reduced_transparency));
        out.push(Effect::SetBoldText(self.bold_text));
        out.push(Effect::SetButtonShapes(self.button_shapes));
        out.push(Effect::SetDifferentiateWithoutColor(self.differentiate_without_color));
        out.push(Effect::SetInvertColors(self.invert_colors));
        out.push(Effect::SetTextScale(self.text_scale));
        if let Some(cycle) = self.hour_cycle {
            out.push(Effect::SetHourCycle(cycle));
        }
        out.push(Effect::SetLargeContentViewerEnabled(self.large_content_viewer_enabled));
        out.push(Effect::SetSafeArea(self.safe_area));
        out.push(Effect::SetKeyboardInset(self.keyboard_inset));
    }
}

/// Complete host lifecycle state for one `RuneView` instance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) surface: Surface,
    pub(crate) window_attached: bool,
    pub(crate) zero_bounds: bool,
    pub(crate) foreground: bool,
    pub(crate) app_active: bool,
    pub(crate) host_paused: bool,
    pub(crate) active: bool,
    pub(crate) visible: bool,
    pub(crate) link: LinkState,
    pub(crate) refresh_period_secs: f64,
    pub(crate) pending_wake: bool,
    pub(crate) wake_timer: Option<Attempt>,
    wake_seq: Seq,
    pub(crate) background_poll: bool,
    pub(crate) audio_background_mode: bool,
    pub(crate) background_task_active: bool,
    background_task_expired: bool,
    pub(crate) prefs: SystemPrefs,
    pub(crate) keyboard_inset_animating: bool,
    pub(crate) display_features: Vec<crate::DisplayFeature>,
    pub(crate) network_status: Option<crate::NetworkStatus>,
    pub(crate) touches: TouchTracker,
    pub(crate) hovering: bool,
    pub(crate) trackpad: TrackpadState,
    pub(crate) key_repeat: RepeatState,
    repeat_seq: Seq,
    pub(crate) held_keys: HeldKeys,
    pub(crate) last_mods: Mods,
    pub(crate) last_mod_state: KeyModifierState,
    pub(crate) last_modifier_flags: isize,
    pub(crate) option_as_alt: crate::OptionAsAlt,
    pub(crate) terminated: bool,
    pub(crate) destroyed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            surface: Surface::Detached,
            window_attached: false,
            zero_bounds: false,
            foreground: true,
            app_active: true,
            host_paused: false,
            active: true,
            visible: false,
            link: LinkState::Stopped,
            refresh_period_secs: DEFAULT_REFRESH_PERIOD_SECS,
            pending_wake: false,
            wake_timer: None,
            wake_seq: Seq::default(),
            background_poll: false,
            audio_background_mode: false,
            background_task_active: false,
            background_task_expired: false,
            prefs: SystemPrefs::default(),
            keyboard_inset_animating: false,
            display_features: Vec::new(),
            network_status: None,
            touches: TouchTracker::default(),
            hovering: false,
            trackpad: TrackpadState::default(),
            key_repeat: RepeatState::default(),
            repeat_seq: Seq::default(),
            held_keys: HeldKeys::default(),
            last_mods: Mods::default(),
            last_mod_state: KeyModifierState::default(),
            last_modifier_flags: 0,
            option_as_alt: crate::OptionAsAlt::None,
            terminated: false,
            destroyed: false,
        }
    }
}

impl State {
    /// Initializes lifecycle state for a live UIKit `RuneView`, enabling non-drawing background
    /// `AppSpec::poll` turns and recording whether `Info.plist` declares `UIBackgroundModes = ["audio"]`.
    pub(crate) fn for_ios_view(audio_background_mode: bool) -> Self {
        Self {
            background_poll: true,
            audio_background_mode,
            ..Self::default()
        }
    }

    #[inline]
    pub(crate) fn can_draw(&self) -> bool {
        !self.destroyed
            && self.foreground
            && !self.host_paused
            && self.window_attached
            && !self.zero_bounds
            && matches!(self.surface, Surface::Attached { .. })
    }

    /// Whether the currently held Option key(s) should act as Alt under [`Self::option_as_alt`].
    #[inline]
    pub(crate) const fn is_option_as_alt_held(&self) -> bool {
        super::keys::option_as_alt_applies(
            self.option_as_alt,
            self.last_mods,
            self.last_modifier_flags,
            self.held_keys.held_alt(),
        )
    }

    /// Emits a preference effect and wakes the display link when attached.
    fn emit_pref(&mut self, effects: &mut Effects<Effect>, effect: Effect) {
        if matches!(self.surface, Surface::Attached { .. }) {
            effects.push(effect);
            ensure_link_running(self, effects);
        }
    }
}

#[inline]
fn replace_ne<T: Copy + PartialEq>(slot: &mut T, next: T) -> bool {
    std::mem::replace(slot, next) != next
}

// Host code reads the environment preferences straight off the state (`state.dark`,
// `state.safe_area`, `state.keyboard_inset`), so field access forwards to [`SystemPrefs`].
impl std::ops::Deref for State {
    type Target = SystemPrefs;
    fn deref(&self) -> &SystemPrefs { &self.prefs }
}

/// Advances the iOS host state machine by one [`Event`], returning the ordered [`Effect`]s
/// `RuneView` should execute.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    if state.destroyed {
        return effects;
    }

    match event {
        Event::WindowAttached {
            viewport,
            scale,
            dark,
            safe_area,
        } => {
            state.window_attached = true;
            state.prefs.dark = dark;
            state.prefs.safe_area = safe_area.map(insets::sanitize_inset);
            let scale = insets::sanitize_scale(scale);
            if let Some(vp) = insets::sanitize_viewport(viewport.0, viewport.1) {
                state.zero_bounds = false;
                match state.surface {
                    Surface::Detached => attach_surface(state, vp, scale, &mut effects),
                    Surface::Attached {
                        viewport: cur_vp,
                        scale: cur_scale,
                    } => {
                        if cur_vp != vp || cur_scale != scale {
                            state.surface = Surface::Attached { viewport: vp, scale };
                            effects.push(Effect::ResizeSurface { viewport: vp, scale });
                        }
                        state.keyboard_inset_animating = false;
                        state.prefs.push_env(&mut effects);
                        if let Some(status) = state.network_status {
                            effects.push(Effect::SetNetworkStatus(status));
                        }
                        if state.foreground && !state.host_paused && !state.visible {
                            state.visible = true;
                            effects.push(Effect::SetVisible(true));
                        }
                        ensure_link_running(state, &mut effects);
                    }
                }
            } else {
                state.zero_bounds = true;
                state.wake_timer = None;
                state.pending_wake = true;
                ensure_link_stopped(state, &mut effects);
            }
        }
        Event::WindowDetached => {
            state.window_attached = false;
            state.zero_bounds = false;
            detach_everything(state, &mut effects, Detach::Window);
        }
        Event::ResignActive => {
            state.app_active = false;
            if state.active {
                state.active = false;
                if matches!(state.surface, Surface::Attached { .. }) {
                    effects.push(Effect::SetActive(false));
                }
            }
        }
        Event::BecomeActive => {
            let was_foreground = state.foreground;
            let was_active = state.active;
            state.foreground = true;
            state.app_active = true;
            state.background_task_expired = false;
            sync_background_task(state, &mut effects, false);
            if state.host_paused {
                return effects;
            }
            state.active = true;
            if matches!(state.surface, Surface::Attached { .. }) {
                if !state.visible {
                    state.visible = true;
                    effects.push(Effect::SetVisible(true));
                }
                if !was_active {
                    effects.push(Effect::SetActive(true));
                }
            }
            if !was_foreground || state.pending_wake {
                ensure_link_running(state, &mut effects);
            }
        }
        Event::Foregrounded => {
            let was_foreground = state.foreground;
            state.foreground = true;
            state.background_task_expired = false;
            sync_background_task(state, &mut effects, false);
            if state.host_paused {
                return effects;
            }
            if matches!(state.surface, Surface::Attached { .. }) && !state.visible {
                state.visible = true;
                effects.push(Effect::SetVisible(true));
            }
            if !was_foreground || state.pending_wake {
                ensure_link_running(state, &mut effects);
            }
        }
        Event::Backgrounded => {
            let was_foreground = state.foreground;
            let was_active = state.active;
            state.foreground = false;
            state.app_active = false;
            state.active = false;
            detach_everything(state, &mut effects, Detach::Background { was_active, was_foreground });
        }
        Event::HostPaused => {
            if state.host_paused {
                return effects;
            }
            let was_active = state.active;
            let was_foreground = state.foreground;
            state.host_paused = true;
            state.active = false;
            if was_foreground {
                detach_everything(state, &mut effects, Detach::HostPause { was_active });
            }
        }
        Event::HostResumed => {
            if !state.host_paused {
                return effects;
            }
            state.host_paused = false;
            if state.foreground {
                let was_active = state.active;
                if state.app_active {
                    state.active = true;
                }
                if matches!(state.surface, Surface::Attached { .. }) {
                    if !state.visible {
                        state.visible = true;
                        effects.push(Effect::SetVisible(true));
                    }
                    if state.active && !was_active {
                        effects.push(Effect::SetActive(true));
                    }
                }
                ensure_link_running(state, &mut effects);
            }
        }
        Event::MemoryWarning => {
            effects.push(Effect::TrimMemory {
                all: true,
                memory_warning: true,
            });
        }
        Event::ClockChanged(kind) => {
            effects.push(Effect::ClockChanged(kind));
        }
        Event::WillTerminate => {
            if state.wake_timer.take().is_some() {
                effects.push(Effect::CancelWakeTimer);
            }
            sync_background_task(state, &mut effects, false);
            if !state.terminated {
                state.terminated = true;
                effects.push(Effect::WillTerminate);
            }
        }
        Event::LayoutChanged { viewport, scale } => {
            let scale = insets::sanitize_scale(scale);
            let Some(vp) = insets::sanitize_viewport(viewport.0, viewport.1) else {
                state.zero_bounds = true;
                let had_wake_timer = state.wake_timer.take().is_some();
                if state.link == LinkState::Running || had_wake_timer {
                    state.pending_wake = true;
                }
                ensure_link_stopped(state, &mut effects);
                return effects;
            };
            state.zero_bounds = false;
            match state.surface {
                Surface::Detached => {
                    if state.window_attached {
                        attach_surface(state, vp, scale, &mut effects);
                    } else {
                        state.pending_wake = true;
                    }
                }
                Surface::Attached {
                    viewport: cur_vp,
                    scale: cur_scale,
                } => {
                    if cur_vp != vp || cur_scale != scale {
                        state.surface = Surface::Attached { viewport: vp, scale };
                        effects.push(Effect::ResizeSurface { viewport: vp, scale });
                        ensure_link_running(state, &mut effects);
                    } else if state.pending_wake {
                        ensure_link_running(state, &mut effects);
                    }
                }
            }
        }
        Event::SafeAreaChanged(raw) => {
            let v = raw.map(insets::sanitize_inset);
            if replace_ne(&mut state.prefs.safe_area, v) { state.emit_pref(&mut effects, Effect::SetSafeArea(v)); }
        }
        Event::KeyboardInsetChanged(raw) => {
            let v = insets::sanitize_keyboard_inset(raw);
            let target_changed = replace_ne(&mut state.prefs.keyboard_inset, v);
            let was_animating = std::mem::replace(&mut state.keyboard_inset_animating, false);
            if target_changed || was_animating {
                state.emit_pref(&mut effects, Effect::SetKeyboardInset(v));
            }
        }
        Event::KeyboardInsetAnimated { begin, end, duration_secs, curve } => {
            let begin = insets::sanitize_keyboard_inset(begin);
            let end = insets::sanitize_keyboard_inset(end);
            let duration_secs = super::keyboard::sanitize_animation_duration(f64::from(duration_secs));
            let target_changed = replace_ne(&mut state.prefs.keyboard_inset, end);
            let animate = duration_secs > 0.0 && !state.prefs.reduced_motion;
            let snap_in_flight = !animate && state.keyboard_inset_animating;
            if target_changed || snap_in_flight || (animate && begin != end) {
                let effect = if animate {
                    Effect::AnimateKeyboardInset { target: end, duration_secs, curve }
                } else {
                    Effect::SetKeyboardInset(end)
                };
                state.keyboard_inset_animating = animate && matches!(state.surface, Surface::Attached { .. });
                state.emit_pref(&mut effects, effect);
            }
        }
        Event::DisplayFeaturesChanged(mut raw) => {
            for f in &mut raw {
                *f = f.sanitized();
            }
            if raw != state.display_features {
                state.display_features.clone_from(&raw);
                effects.push(Effect::SetDisplayFeatures(raw));
                if matches!(state.surface, Surface::Attached { .. }) { ensure_link_running(state, &mut effects); }
            }
        }
        Event::NetworkStatusChanged(raw) => {
            let clean = raw.sanitized();
            if state.network_status != Some(clean) {
                state.network_status = Some(clean);
                effects.push(Effect::SetNetworkStatus(clean));
                if matches!(state.surface, Surface::Attached { .. }) { ensure_link_running(state, &mut effects); }
            }
        }
        Event::NetworkPathChanged => {
            effects.push(Effect::NetworkPathChanged);
            if matches!(state.surface, Surface::Attached { .. }) { ensure_link_running(state, &mut effects); }
        }
        Event::TraitDarkChanged(v) => if replace_ne(&mut state.prefs.dark, v) { state.emit_pref(&mut effects, Effect::SetDark(v)); }
        Event::TintChanged(v) => if replace_ne(&mut state.prefs.accent, v) { state.emit_pref(&mut effects, Effect::SetAccent(v)); }
        Event::ReduceMotionChanged(v) => if replace_ne(&mut state.prefs.reduced_motion, v) { state.emit_pref(&mut effects, Effect::SetReduceMotion(v)); }
        Event::IncreasedContrastChanged(v) => if replace_ne(&mut state.prefs.increased_contrast, v) { state.emit_pref(&mut effects, Effect::SetIncreasedContrast(v)); }
        Event::ReducedTransparencyChanged(v) => if replace_ne(&mut state.prefs.reduced_transparency, v) { state.emit_pref(&mut effects, Effect::SetReducedTransparency(v)); }
        Event::BoldTextChanged(v) => if replace_ne(&mut state.prefs.bold_text, v) { state.emit_pref(&mut effects, Effect::SetBoldText(v)); }
        Event::ButtonShapesChanged(v) => if replace_ne(&mut state.prefs.button_shapes, v) { state.emit_pref(&mut effects, Effect::SetButtonShapes(v)); }
        Event::DifferentiateWithoutColorChanged(v) => if replace_ne(&mut state.prefs.differentiate_without_color, v) { state.emit_pref(&mut effects, Effect::SetDifferentiateWithoutColor(v)); }
        Event::InvertColorsChanged(v) => if replace_ne(&mut state.prefs.invert_colors, v) { state.emit_pref(&mut effects, Effect::SetInvertColors(v)); }
        Event::TextScaleChanged(raw) => {
            let v = lifecycle::sanitize_text_scale(raw);
            if std::mem::replace(&mut state.prefs.text_scale, v).to_bits() != v.to_bits() {
                state.emit_pref(&mut effects, Effect::SetTextScale(v));
            }
        }
        Event::HourCycleChanged(v) => {
            if state.prefs.hour_cycle != Some(v) {
                state.prefs.hour_cycle = Some(v);
                state.emit_pref(&mut effects, Effect::SetHourCycle(v));
            }
        }
        Event::LargeContentViewerEnabledChanged(v) => {
            if replace_ne(&mut state.prefs.large_content_viewer_enabled, v) {
                state.emit_pref(&mut effects, Effect::SetLargeContentViewerEnabled(v));
            }
        }
        Event::ScrollToTop => {
            if state.can_draw() {
                effects.push(Effect::ScrollToTop);
            }
        }
        Event::Screenshot => {
            if state.can_draw() {
                effects.push(Effect::Screenshot);
            }
        }
        Event::DisplayLinkTick {
            target_timestamp,
            refresh_period_secs,
        } => {
            if state.can_draw() {
                if target_timestamp.is_none() {
                    state.refresh_period_secs = DEFAULT_REFRESH_PERIOD_SECS;
                } else if let Some(period) = refresh_period_secs.and_then(sanitize_refresh_period) {
                    state.refresh_period_secs = period;
                }
                effects.push(Effect::DrawFrame { target_timestamp });
            } else {
                ensure_link_stopped(state, &mut effects);
            }
        }
        Event::FrameDone {
            animating,
            wake_after_secs,
            wake_from_clock_secs,
        } => {
            if !animating {
                state.keyboard_inset_animating = false;
            }
            if !state.can_draw() {
                ensure_link_stopped(state, &mut effects);
                return effects;
            }
            if animating || state.pending_wake {
                ensure_link_running(state, &mut effects);
            } else if let Some(secs) = wake_after_secs
                && secs.is_finite()
            {
                let span = wake_from_clock_secs.filter(|s| s.is_finite()).unwrap_or(secs);
                if span <= keep_link_wake_threshold_secs(state.refresh_period_secs) {
                    ensure_link_running(state, &mut effects);
                } else {
                    ensure_link_stopped(state, &mut effects);
                    let attempt = state.wake_seq.next();
                    state.wake_timer = Some(attempt);
                    effects.push(Effect::ScheduleWakeAfter { attempt, secs });
                }
            } else {
                state.wake_timer = None;
                ensure_link_stopped(state, &mut effects);
            }
        }
        Event::BackgroundTickDone {
            dirty,
            wake_after_secs,
        } => {
            if state.terminated {
                if state.wake_timer.take().is_some() {
                    effects.push(Effect::CancelWakeTimer);
                }
                sync_background_task(state, &mut effects, false);
                return effects;
            }
            state.pending_wake |= dirty;
            let finite_wake = wake_after_secs.filter(|secs| secs.is_finite());
            if state.background_poll
                && !state.foreground
                && !state.can_draw()
                && matches!(state.surface, Surface::Attached { .. })
            {
                if let Some(secs) = finite_wake {
                    let attempt = state.wake_seq.next();
                    state.wake_timer = Some(attempt);
                    effects.push(Effect::ScheduleWakeAfter {
                        attempt,
                        secs: secs.max(MIN_BACKGROUND_WAKE_SECS),
                    });
                } else {
                    state.wake_timer = None;
                }
                let want_task = state.audio_background_mode
                    && !state.background_task_expired
                    && finite_wake.is_some();
                sync_background_task(state, &mut effects, want_task);
            } else {
                sync_background_task(state, &mut effects, false);
            }
        }
        Event::BackgroundTaskExpired => {
            state.background_task_expired = true;
            sync_background_task(state, &mut effects, false);
        }
        Event::Wake => {
            if state.terminated {
                return effects;
            }
            if state.can_draw() {
                ensure_link_running(state, &mut effects);
            } else if state.background_poll
                && !state.foreground
                && matches!(state.surface, Surface::Attached { .. })
            {
                state.wake_timer = None;
                effects.push(Effect::BackgroundTick);
            } else {
                state.pending_wake = true;
            }
        }
        Event::WakeTimer(attempt) => {
            if state.terminated {
                return effects;
            }
            if state.wake_timer == Some(attempt) {
                state.wake_timer = None;
                if state.can_draw() {
                    state.pending_wake = false;
                    effects.push(Effect::DrawFrame { target_timestamp: None });
                } else if state.background_poll
                    && !state.foreground
                    && matches!(state.surface, Surface::Attached { .. })
                {
                    effects.push(Effect::BackgroundTick);
                } else {
                    state.pending_wake = true;
                }
            }
        }
        Event::Touch { id, raw_phase, x, y, time_secs, telemetry } => {
            if !matches!(state.surface, Surface::Attached { .. }) { return effects; }
            let Some(phase) = touch::phase_from_raw(raw_phase) else { return effects; };
            let Some((x, y)) = touch::sanitize_point(x, y) else { return effects; };
            let telemetry = touch::raw_telemetry_to_pointer(id, telemetry);
            if !state.touches.record_with_kind(id, telemetry.kind, phase) { return effects; }
            effects.push(Effect::Touch { id, phase, x, y, time_secs: touch::sanitize_timestamp(time_secs), telemetry });
            ensure_link_running(state, &mut effects);
        }
        Event::Hover { raw_state, x, y, telemetry } => {
            if !matches!(state.surface, Surface::Attached { .. }) { return effects; }
            match hover::gesture_action_from_raw(raw_state) {
                Some(hover::HoverGestureAction::Move) => {
                    if !state.foreground || state.host_paused { return effects; }
                    let Some((x, y)) = touch::sanitize_point(x, y) else { return effects; };
                    state.hovering = true;
                    effects.push(Effect::PointerHover {
                        x,
                        y,
                        telemetry: hover::raw_hover_to_pointer(telemetry),
                    });
                }
                Some(hover::HoverGestureAction::Leave) => {
                    if state.hovering {
                        state.hovering = false;
                        effects.push(Effect::PointerLeave);
                    }
                }
                None => {}
            }
        }
        Event::HoverLeave => {
            if matches!(state.surface, Surface::Attached { .. }) && state.hovering {
                state.hovering = false;
                effects.push(Effect::PointerLeave);
            }
        }
        Event::Trackpad(raw) => {
            if !matches!(state.surface, Surface::Attached { .. })
                || !state.foreground
                || state.host_paused
            {
                return effects;
            }
            let mut emitted = false;
            for output in state.trackpad.step(raw) {
                effects.push(Effect::Trackpad(output));
                emitted = true;
            }
            if emitted {
                ensure_link_running(state, &mut effects);
            }
        }
        event @ (Event::KeyDown(_) | Event::KeyChanged(_) | Event::KeyUp(_) | Event::KeyRepeatTimer(_)) => {
            key_step::step_key(state, event, &mut effects);
        }
        Event::Destroy => {
            if !state.terminated {
                state.terminated = true;
                effects.push(Effect::WillTerminate);
            }
            state.destroyed = true;
            state.foreground = false;
            state.app_active = false;
            state.active = false;
            state.window_attached = false;
            detach_everything(state, &mut effects, Detach::Destroy);
            effects.push(Effect::Shutdown);
        }
    }

    effects
}