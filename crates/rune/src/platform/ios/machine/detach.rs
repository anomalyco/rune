//! Link, touch, key, and surface teardown helpers for the iOS host state machine.
use crate::machine::Effects;
use crate::{KeyModifierState, Mods, TouchPhase};

use super::super::keys::{self, RepeatEvent};
use super::super::pacing::DEFAULT_REFRESH_PERIOD_SECS;
use super::{Effect, LinkState, State, Surface};

pub(super) fn ensure_link_running(state: &mut State, effects: &mut Effects<Effect>) {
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

pub(super) fn ensure_link_stopped(state: &mut State, effects: &mut Effects<Effect>) {
    if state.link == LinkState::Running {
        state.link = LinkState::Stopped;
        effects.push(Effect::StopDisplayLink);
    }
}

pub(super) fn sync_background_task(state: &mut State, effects: &mut Effects<Effect>, want: bool) {
    if state.background_task_active != want {
        state.background_task_active = want;
        effects.push(Effect::SetBackgroundTask(want));
    }
}

fn cancel_active_touches(state: &mut State, effects: &mut Effects<Effect>) {
    for (id, kind) in state.touches.cancel_all_with_kind() {
        let telemetry = crate::el::PointerTelemetry { kind, id, metrics: None };
        effects.push(Effect::Touch { id, phase: TouchPhase::Cancelled, x: 0.0, y: 0.0, time_secs: 0.0, telemetry });
    }
}

fn clear_hover(state: &mut State, effects: &mut Effects<Effect>) {
    if state.hovering {
        state.hovering = false;
        effects.push(Effect::PointerLeave);
    }
}

fn cancel_trackpad_gestures(state: &mut State, effects: &mut Effects<Effect>) {
    for output in state.trackpad.cancel_all() {
        effects.push(Effect::Trackpad(output));
    }
}

fn cancel_hardware_keys(state: &mut State, effects: &mut Effects<Effect>) {
    let _ = keys::step_repeat(&mut state.repeat_seq, &mut state.key_repeat, RepeatEvent::Cancel);
    let had_keys = state.held_keys.clear_any();
    let had_mods = state.last_mods != Mods::default() || !state.last_mod_state.is_empty();
    state.last_mods = Mods::default();
    state.last_mod_state = KeyModifierState::default();
    state.last_modifier_flags = 0;
    if had_keys || had_mods {
        effects.push(Effect::KeysLost);
    }
}

/// Why a view is being torn down, selecting the extra effects [`detach_everything`] emits.
#[derive(Clone, Copy)]
pub(super) enum Detach {
    /// It left its window.
    Window,
    /// The app went to the background.
    Background { was_active: bool, was_foreground: bool },
    /// The embedding host paused this view while the app remained in the foreground.
    HostPause { was_active: bool },
    /// It is being destroyed.
    Destroy,
}

/// Tears down what a view holds on screen: in-flight touches and keys, the display link's parked
/// wake, its visibility, and its surface. Callers set their own lifecycle flags first.
pub(super) fn detach_everything(state: &mut State, effects: &mut Effects<Effect>, why: Detach) {
    state.refresh_period_secs = DEFAULT_REFRESH_PERIOD_SECS;
    cancel_active_touches(state, effects);
    clear_hover(state, effects);
    cancel_trackpad_gestures(state, effects);
    cancel_hardware_keys(state, effects);
    state.option_as_alt = crate::OptionAsAlt::None;
    if !matches!(why, Detach::Destroy) && (state.link == LinkState::Running || state.wake_timer.is_some()) {
        state.pending_wake = true;
    }
    if matches!(why, Detach::Destroy) && state.wake_timer.take().is_some() {
        effects.push(Effect::CancelWakeTimer);
    } else {
        state.wake_timer = None;
    }
    ensure_link_stopped(state, effects);
    let attached = matches!(state.surface, Surface::Attached { .. });
    match why {
        // Leaving the window hides the view whenever it was shown and drops its surface.
        Detach::Window => {
            sync_background_task(state, effects, false);
            if state.visible {
                state.visible = false;
                effects.push(Effect::SetVisible(false));
            }
        }
        // Backgrounding keeps the surface (foregrounding reuses it), trims caches, and runs one
        // non-drawing poll tick to schedule any pending background wakes while CADisplayLink stays stopped.
        Detach::Background { was_active, was_foreground } => {
            if !attached {
                sync_background_task(state, effects, false);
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
            if state.background_poll && !state.terminated {
                effects.push(Effect::BackgroundTick);
            }
            return;
        }
        // Host pause keeps the surface without trimming caches or starting a background poll tick.
        Detach::HostPause { was_active } => {
            if attached {
                if was_active {
                    effects.push(Effect::SetActive(false));
                }
                if state.visible {
                    state.visible = false;
                    effects.push(Effect::SetVisible(false));
                }
            }
            return;
        }
        // Destruction hides without notifying the host, releases any background task, and drops its surface.
        Detach::Destroy => {
            sync_background_task(state, effects, false);
            state.visible = false;
        }
    }
    if attached {
        state.surface = Surface::Detached;
        state.keyboard_inset_animating = false;
        effects.push(Effect::DetachSurface);
    }
}

pub(super) fn attach_surface(
    state: &mut State,
    viewport: (f32, f32),
    scale: f32,
    effects: &mut Effects<Effect>,
) {
    state.surface = Surface::Attached { viewport, scale };
    state.keyboard_inset_animating = false;
    effects.push(Effect::AttachSurface { viewport, scale });
    state.prefs.push_env(effects);
    if !state.display_features.is_empty() { effects.push(Effect::SetDisplayFeatures(state.display_features.clone())); }
    if let Some(status) = state.network_status { effects.push(Effect::SetNetworkStatus(status)); }
    if state.foreground && !state.host_paused {
        state.visible = true;
        effects.push(Effect::SetVisible(true));
        effects.push(Effect::SetActive(state.active));
    } else {
        state.visible = false;
        state.active = false;
    }
    ensure_link_running(state, effects);
}
