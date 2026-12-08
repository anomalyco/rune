//! Pure lifecycle, surface, `CADisplayLink` pacing, inset, appearance, accessibility, tint,
//! memory-warning, scroll-to-top, and touch state machine for the iOS native host (`RuneView`).
//!
//! Every mode is encoded explicitly in [`State`], [`Surface`], and [`LinkState`]; [`step`]
//! returns declarative [`Effect`]s instead of touching UIKit, QuartzCore, or Metal directly.
//! Compiled on every test target so background Metal safety, zero-CPU idle rest, timed wakes,
//! rotation/resize, safe-area insets, appearance/tint/accessibility changes, memory warnings,
//! status-bar scroll-to-top, and touch cancellation are verified without a Mac or simulator.

use crate::machine::{Attempt, Effects, Seq};
use crate::{KeyModifierState, Mods, SystemAccent, TouchPhase};

use super::insets;
use super::keys::{self, HeldKeys, MappedKey, RawUiKey, RepeatEffect, RepeatEvent, RepeatState};
use super::lifecycle;
use super::touch::{self, TouchTracker};

/// Maximum `wake_after_secs` delay for which [`Event::FrameDone`] keeps `CADisplayLink` running
/// instead of pausing it behind [`Effect::ScheduleWakeAfter`].
///
/// Two 60 Hz refreshes (~33.3 ms): restarting a paused `CADisplayLink` delivers its first tick a
/// refresh or two late, so stopping it for imminent wakes causes `poll`-driven motion (`Tx::wake_at`
/// one frame ahead) to draw at most every other refresh.
pub(crate) const KEEP_LINK_WAKE_THRESHOLD_SECS: f64 = 2.0 / 60.0;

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
    pub(crate) text_scale: f32,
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
            text_scale: lifecycle::DEFAULT_TEXT_SCALE,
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
        out.push(Effect::SetTextScale(self.text_scale));
        out.push(Effect::SetSafeArea(self.safe_area));
        out.push(Effect::SetKeyboardInset(self.keyboard_inset));
    }
}

/// Complete host lifecycle state for one `RuneView` instance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) surface: Surface,
    pub(crate) window_attached: bool,
    pub(crate) foreground: bool,
    pub(crate) active: bool,
    pub(crate) visible: bool,
    pub(crate) link: LinkState,
    pub(crate) pending_wake: bool,
    pub(crate) wake_timer: Option<Attempt>,
    wake_seq: Seq,
    pub(crate) prefs: SystemPrefs,
    pub(crate) display_features: Vec<crate::DisplayFeature>,
    pub(crate) touches: TouchTracker,
    pub(crate) key_repeat: RepeatState,
    repeat_seq: Seq,
    pub(crate) held_keys: HeldKeys,
    pub(crate) last_mods: Mods,
    pub(crate) last_mod_state: KeyModifierState,
    pub(crate) terminated: bool,
    pub(crate) destroyed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            surface: Surface::Detached,
            window_attached: false,
            foreground: true,
            active: true,
            visible: false,
            link: LinkState::Stopped,
            pending_wake: false,
            wake_timer: None,
            wake_seq: Seq::default(),
            prefs: SystemPrefs::default(),
            display_features: Vec::new(),
            touches: TouchTracker::default(),
            key_repeat: RepeatState::default(),
            repeat_seq: Seq::default(),
            held_keys: HeldKeys::default(),
            last_mods: Mods::default(),
            last_mod_state: KeyModifierState::default(),
            terminated: false,
            destroyed: false,
        }
    }
}

impl State {
    #[inline]
    pub(crate) fn can_draw(&self) -> bool {
        !self.destroyed
            && self.foreground
            && self.window_attached
            && matches!(self.surface, Surface::Attached { .. })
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
    /// `UIApplicationWillEnterForegroundNotification` (or explicit host resume).
    Foregrounded,
    /// `UIApplicationDidEnterBackgroundNotification` (or explicit host pause).
    /// Metal forbids acquiring drawables in the background.
    Backgrounded,
    /// `UIApplicationDidReceiveMemoryWarningNotification` (or `didReceiveMemoryWarning`).
    MemoryWarning,
    /// `UIApplicationWillTerminateNotification`.
    WillTerminate,
    /// `layoutSubviews` reported bounds and scale in points.
    LayoutChanged {
        viewport: (f32, f32),
        scale: f32,
    },
    /// `safeAreaInsetsDidChange` reported insets already mapped to `[top, right, bottom, left]`.
    SafeAreaChanged([f32; 4]),
    /// Host or keyboard observer reported bottom keyboard overlap in points.
    KeyboardInsetChanged(f32),
    DisplayFeaturesChanged(Vec<crate::DisplayFeature>),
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
    /// `UIContentSizeCategoryDidChangeNotification` or `traitCollectionDidChange:` Dynamic Type.
    TextScaleChanged(f32),
    /// User tapped the iOS status bar (`scrollViewShouldScrollToTop:`).
    ScrollToTop,
    /// `CADisplayLink` vsync callback (or fallback timer tick when `None`) fired on the main thread.
    DisplayLinkTick { target_timestamp: Option<f64> },
    /// Outcome of [`Effect::DrawFrame`].
    FrameDone {
        animating: bool,
        wake_after_secs: Option<f64>,
    },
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
    },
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

/// Declarative side effects the UIKit host executes in response to [`step`].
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
    SetTextScale(f32),
    SetSafeArea([f32; 4]),
    SetKeyboardInset(f32),
    SetDisplayFeatures(Vec<crate::DisplayFeature>),
    SetVisible(bool),
    SetActive(bool),
    TrimMemory {
        all: bool,
        memory_warning: bool,
    },
    ScrollToTop,
    WillTerminate,
    Touch {
        id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_secs: f64,
    },
    StartDisplayLink,
    StopDisplayLink,
    ScheduleWakeAfter {
        attempt: Attempt,
        secs: f64,
    },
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
    DrawFrame { target_timestamp: Option<f64> },
    Shutdown,
}

fn ensure_link_running(state: &mut State, effects: &mut Effects<Effect>) {
    if state.can_draw() {
        state.wake_timer = None;
        state.pending_wake = false;
        if state.link == LinkState::Stopped {
            state.link = LinkState::Running;
            effects.push(Effect::StartDisplayLink);
        }
    } else if !state.destroyed {
        state.pending_wake = true;
    }
}

fn ensure_link_stopped(state: &mut State, effects: &mut Effects<Effect>) {
    if state.link == LinkState::Running {
        state.link = LinkState::Stopped;
        effects.push(Effect::StopDisplayLink);
    }
}

fn cancel_active_touches(state: &mut State, effects: &mut Effects<Effect>) {
    for id in state.touches.cancel_all() {
        effects.push(Effect::Touch {
            id,
            phase: TouchPhase::Cancelled,
            x: 0.0,
            y: 0.0,
            time_secs: 0.0,
        });
    }
}

fn cancel_hardware_keys(state: &mut State, effects: &mut Effects<Effect>) {
    let _ = keys::step_repeat(&mut state.repeat_seq, &mut state.key_repeat, RepeatEvent::Cancel);
    let had_keys = state.held_keys.clear_any();
    let had_mods = state.last_mods != Mods::default() || !state.last_mod_state.is_empty();
    state.last_mods = Mods::default();
    state.last_mod_state = KeyModifierState::default();
    if had_keys || had_mods {
        effects.push(Effect::KeysLost);
    }
}

/// Why a view is being torn down, selecting the extra effects [`detach_everything`] emits.
#[derive(Clone, Copy)]
enum Detach {
    /// It left its window.
    Window,
    /// The app went to the background.
    Background { was_active: bool, was_foreground: bool },
    /// It is being destroyed.
    Destroy,
}

/// Tears down what a view holds on screen: in-flight touches and keys, the display link's parked
/// wake, its visibility, and its surface. Callers set their own lifecycle flags first.
fn detach_everything(state: &mut State, effects: &mut Effects<Effect>, why: Detach) {
    cancel_active_touches(state, effects);
    cancel_hardware_keys(state, effects);
    if !matches!(why, Detach::Destroy) && (state.link == LinkState::Running || state.wake_timer.is_some()) {
        state.pending_wake = true;
    }
    state.wake_timer = None;
    ensure_link_stopped(state, effects);
    let attached = matches!(state.surface, Surface::Attached { .. });
    match why {
        // Leaving the window hides the view whenever it was shown and drops its surface.
        Detach::Window => {
            if state.visible {
                state.visible = false;
                effects.push(Effect::SetVisible(false));
            }
        }
        // Backgrounding keeps the surface (foregrounding reuses it) and trims caches.
        Detach::Background { was_active, was_foreground } => {
            if !attached {
                return;
            }
            if was_active {
                effects.push(Effect::SetActive(false));
            }
            if state.visible {
                state.visible = false;
                effects.push(Effect::SetVisible(false));
            }
            if was_foreground {
                effects.push(Effect::TrimMemory { all: true, memory_warning: false });
            }
            return;
        }
        // Destruction hides without notifying the host, then drops the surface.
        Detach::Destroy => state.visible = false,
    }
    if attached {
        state.surface = Surface::Detached;
        effects.push(Effect::DetachSurface);
    }
}

fn attach_surface(
    state: &mut State,
    viewport: (f32, f32),
    scale: f32,
    effects: &mut Effects<Effect>,
) {
    state.surface = Surface::Attached { viewport, scale };
    effects.push(Effect::AttachSurface { viewport, scale });
    state.prefs.push_env(effects);
    if !state.display_features.is_empty() { effects.push(Effect::SetDisplayFeatures(state.display_features.clone())); }
    if state.foreground {
        state.visible = true;
        effects.push(Effect::SetVisible(true));
        effects.push(Effect::SetActive(state.active));
    }
    ensure_link_running(state, effects);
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
                        state.prefs.push_env(&mut effects);
                        if state.foreground && !state.visible {
                            state.visible = true;
                            effects.push(Effect::SetVisible(true));
                        }
                        ensure_link_running(state, &mut effects);
                    }
                }
            } else {
                state.pending_wake = true;
            }
        }
        Event::WindowDetached => {
            state.window_attached = false;
            detach_everything(state, &mut effects, Detach::Window);
        }
        Event::ResignActive => {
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
            state.active = false;
            detach_everything(state, &mut effects, Detach::Background { was_active, was_foreground });
        }
        Event::MemoryWarning => {
            effects.push(Effect::TrimMemory {
                all: true,
                memory_warning: true,
            });
        }
        Event::WillTerminate => {
            if !state.terminated {
                state.terminated = true;
                effects.push(Effect::WillTerminate);
            }
        }
        Event::LayoutChanged { viewport, scale } => {
            let scale = insets::sanitize_scale(scale);
            let Some(vp) = insets::sanitize_viewport(viewport.0, viewport.1) else {
                if state.link == LinkState::Running {
                    state.pending_wake = true;
                }
                ensure_link_stopped(state, &mut effects);
                return effects;
            };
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
            if replace_ne(&mut state.prefs.keyboard_inset, v) { state.emit_pref(&mut effects, Effect::SetKeyboardInset(v)); }
        }
        Event::DisplayFeaturesChanged(raw) => {
            let clean: Vec<_> = raw.into_iter().map(crate::DisplayFeature::sanitized).collect();
            if clean != state.display_features {
                state.display_features = clean.clone();
                effects.push(Effect::SetDisplayFeatures(clean));
                if matches!(state.surface, Surface::Attached { .. }) { ensure_link_running(state, &mut effects); }
            }
        }
        Event::TraitDarkChanged(v) => if replace_ne(&mut state.prefs.dark, v) { state.emit_pref(&mut effects, Effect::SetDark(v)); }
        Event::TintChanged(v) => if replace_ne(&mut state.prefs.accent, v) { state.emit_pref(&mut effects, Effect::SetAccent(v)); }
        Event::ReduceMotionChanged(v) => if replace_ne(&mut state.prefs.reduced_motion, v) { state.emit_pref(&mut effects, Effect::SetReduceMotion(v)); }
        Event::IncreasedContrastChanged(v) => if replace_ne(&mut state.prefs.increased_contrast, v) { state.emit_pref(&mut effects, Effect::SetIncreasedContrast(v)); }
        Event::ReducedTransparencyChanged(v) => if replace_ne(&mut state.prefs.reduced_transparency, v) { state.emit_pref(&mut effects, Effect::SetReducedTransparency(v)); }
        Event::TextScaleChanged(raw) => {
            let v = lifecycle::sanitize_text_scale(raw);
            if std::mem::replace(&mut state.prefs.text_scale, v).to_bits() != v.to_bits() {
                state.emit_pref(&mut effects, Effect::SetTextScale(v));
            }
        }
        Event::ScrollToTop => {
            if state.can_draw() {
                effects.push(Effect::ScrollToTop);
            }
        }
        Event::DisplayLinkTick { target_timestamp } => {
            if state.can_draw() {
                effects.push(Effect::DrawFrame { target_timestamp });
            } else {
                ensure_link_stopped(state, &mut effects);
            }
        }
        Event::FrameDone {
            animating,
            wake_after_secs,
        } => {
            if !state.can_draw() {
                ensure_link_stopped(state, &mut effects);
                return effects;
            }
            if animating || state.pending_wake {
                ensure_link_running(state, &mut effects);
            } else if let Some(secs) = wake_after_secs
                && secs.is_finite()
            {
                if secs <= KEEP_LINK_WAKE_THRESHOLD_SECS {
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
        Event::Wake => {
            ensure_link_running(state, &mut effects);
        }
        Event::WakeTimer(attempt) => {
            if state.wake_timer == Some(attempt) {
                state.wake_timer = None;
                ensure_link_running(state, &mut effects);
            }
        }
        Event::Touch {
            id,
            raw_phase,
            x,
            y,
            time_secs,
        } => {
            if !matches!(state.surface, Surface::Attached { .. }) {
                return effects;
            }
            let Some(phase) = touch::phase_from_raw(raw_phase) else {
                return effects;
            };
            let Some((x, y)) = touch::sanitize_point(x, y) else {
                return effects;
            };
            if !state.touches.record(id, phase) {
                return effects;
            }
            effects.push(Effect::Touch {
                id,
                phase,
                x,
                y,
                time_secs: touch::sanitize_timestamp(time_secs),
            });
            ensure_link_running(state, &mut effects);
        }
        Event::KeyDown(raw) => {
            if !state.can_draw() {
                return effects;
            }
            let Some(mapped) = keys::map_ui_key(&raw, true) else {
                return effects;
            };
            state.held_keys.press(raw.hid_usage, mapped.mods);
            state.last_mods = mapped.mods;
            state.last_mod_state = mapped.modifier_state;
            let repeat_fx = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Press(mapped.clone()),
            );
            effects.push(Effect::Key {
                key: mapped,
                pressed: true,
                repeat: false,
            });
            for rfx in repeat_fx {
                if let RepeatEffect::Schedule { attempt, secs } = rfx {
                    effects.push(Effect::ScheduleKeyRepeat { attempt, secs });
                }
            }
            ensure_link_running(state, &mut effects);
        }
        Event::KeyChanged(raw) => {
            if !state.can_draw() {
                return effects;
            }
            let mods = keys::map_mods(raw.modifier_flags);
            let modifier_state = keys::map_key_modifier_state(raw.modifier_flags);
            if mods != state.last_mods || modifier_state != state.last_mod_state {
                state.last_mods = mods;
                state.last_mod_state = modifier_state;
                state.held_keys.note_mods(mods);
                let _ = keys::step_repeat(
                    &mut state.repeat_seq,
                    &mut state.key_repeat,
                    RepeatEvent::ModifiersChanged(mods),
                );
                effects.push(Effect::ModifiersChanged {
                    mods,
                    modifier_state,
                });
                ensure_link_running(state, &mut effects);
            }
        }
        Event::KeyUp(raw) => {
            let Some(mapped) = keys::map_ui_key(&raw, false) else {
                return effects;
            };
            state.held_keys.release(raw.hid_usage, mapped.mods);
            state.last_mods = mapped.mods;
            state.last_mod_state = mapped.modifier_state;
            let _ = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Release(mapped.clone()),
            );
            if matches!(state.surface, Surface::Attached { .. }) {
                effects.push(Effect::Key {
                    key: mapped,
                    pressed: false,
                    repeat: false,
                });
                ensure_link_running(state, &mut effects);
            }
        }
        Event::KeyRepeatTimer(attempt) => {
            if !state.can_draw() {
                let _ = keys::step_repeat(
                    &mut state.repeat_seq,
                    &mut state.key_repeat,
                    RepeatEvent::Cancel,
                );
                return effects;
            }
            let repeat_fx = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Timer(attempt),
            );
            let mut emitted = false;
            for rfx in repeat_fx {
                match rfx {
                    RepeatEffect::EmitRepeat(key) => {
                        effects.push(Effect::Key {
                            key,
                            pressed: true,
                            repeat: true,
                        });
                        emitted = true;
                    }
                    RepeatEffect::Schedule { attempt, secs } => {
                        effects.push(Effect::ScheduleKeyRepeat { attempt, secs });
                    }
                }
            }
            if emitted {
                ensure_link_running(state, &mut effects);
            }
        }
        Event::Destroy => {
            if !state.terminated {
                state.terminated = true;
                effects.push(Effect::WillTerminate);
            }
            state.destroyed = true;
            state.foreground = false;
            state.active = false;
            state.window_attached = false;
            detach_everything(state, &mut effects, Detach::Destroy);
            effects.push(Effect::Shutdown);
        }
    }

    effects
}