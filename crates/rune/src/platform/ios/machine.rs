//! Pure lifecycle, surface, `CADisplayLink` pacing, inset, dark-mode, and touch state machine
//! for the iOS native host (`RuneView`).
//!
//! Every mode is encoded explicitly in [`State`], [`Surface`], and [`LinkState`]; [`step`]
//! returns declarative [`Effect`]s instead of touching UIKit, QuartzCore, or Metal directly.
//! Compiled on every test target so background Metal safety, zero-CPU idle rest, timed wakes,
//! rotation/resize, safe-area insets, appearance changes, and touch cancellation are verified
//! without a Mac or simulator.

use crate::TouchPhase;
use crate::machine::{Attempt, Effects};

use super::insets;
use super::touch::{self, TouchTracker};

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

/// Complete host lifecycle state for one `RuneView` instance.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct State {
    pub(crate) surface: Surface,
    pub(crate) window_attached: bool,
    pub(crate) foreground: bool,
    pub(crate) link: LinkState,
    pub(crate) pending_wake: bool,
    pub(crate) wake_timer: Option<Attempt>,
    next_attempt: u32,
    pub(crate) dark: bool,
    /// Hardware safe-area insets `[top, right, bottom, left]` in logical points.
    pub(crate) safe_area: [f32; 4],
    /// Software keyboard bottom overlap in logical points, separate from `safe_area`.
    pub(crate) keyboard_inset: f32,
    pub(crate) touches: TouchTracker,
    pub(crate) destroyed: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            surface: Surface::Detached,
            window_attached: false,
            foreground: true,
            link: LinkState::Stopped,
            pending_wake: false,
            wake_timer: None,
            next_attempt: 1,
            dark: true,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            touches: TouchTracker::default(),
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

    fn alloc_attempt(&mut self) -> Attempt {
        let id = self.next_attempt;
        self.next_attempt = self.next_attempt.wrapping_add(1).max(1);
        Attempt(id)
    }
}

/// Input events delivered by `RuneView`, `CADisplayLink`, `NSNotificationCenter`, timers,
/// background wakers, and Swift/ObjC host hooks.
#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// `UIApplicationWillEnterForegroundNotification` or `UIApplicationDidBecomeActiveNotification`
    /// (or explicit host resume).
    Foregrounded,
    /// `UIApplicationDidEnterBackgroundNotification` (or explicit host pause).
    /// Metal forbids acquiring drawables in the background.
    Backgrounded,
    /// `layoutSubviews` reported bounds and scale in points.
    LayoutChanged {
        viewport: (f32, f32),
        scale: f32,
    },
    /// `safeAreaInsetsDidChange` reported insets already mapped to `[top, right, bottom, left]`.
    SafeAreaChanged([f32; 4]),
    /// Host or keyboard observer reported bottom keyboard overlap in points.
    KeyboardInsetChanged(f32),
    /// `traitCollectionDidChange:` reported a resolved light/dark style.
    TraitDarkChanged(bool),
    /// `CADisplayLink` vsync callback fired on the main thread.
    DisplayLinkTick,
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
    /// View is being torn down (`dealloc` or `rune_ios_view_destroy`).
    Destroy,
}

/// Declarative side effects the UIKit host executes in response to [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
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
    SetSafeArea([f32; 4]),
    SetKeyboardInset(f32),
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
    DrawFrame,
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

fn attach_surface(
    state: &mut State,
    viewport: (f32, f32),
    scale: f32,
    effects: &mut Effects<Effect>,
) {
    state.surface = Surface::Attached { viewport, scale };
    effects.push(Effect::AttachSurface { viewport, scale });
    effects.push(Effect::SetDark(state.dark));
    effects.push(Effect::SetSafeArea(state.safe_area));
    effects.push(Effect::SetKeyboardInset(state.keyboard_inset));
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
            state.dark = dark;
            state.safe_area = safe_area.map(insets::sanitize_inset);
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
                        effects.push(Effect::SetDark(state.dark));
                        effects.push(Effect::SetSafeArea(state.safe_area));
                        ensure_link_running(state, &mut effects);
                    }
                }
            } else {
                state.pending_wake = true;
            }
        }
        Event::WindowDetached => {
            state.window_attached = false;
            cancel_active_touches(state, &mut effects);
            if state.link == LinkState::Running || state.wake_timer.is_some() {
                state.pending_wake = true;
            }
            state.wake_timer = None;
            ensure_link_stopped(state, &mut effects);
            if matches!(state.surface, Surface::Attached { .. }) {
                state.surface = Surface::Detached;
                effects.push(Effect::DetachSurface);
            }
        }
        Event::Foregrounded => {
            let was_foreground = state.foreground;
            state.foreground = true;
            if !was_foreground || state.pending_wake {
                ensure_link_running(state, &mut effects);
            }
        }
        Event::Backgrounded => {
            state.foreground = false;
            cancel_active_touches(state, &mut effects);
            if state.link == LinkState::Running || state.wake_timer.is_some() {
                state.pending_wake = true;
            }
            state.wake_timer = None;
            ensure_link_stopped(state, &mut effects);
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
            let next = raw.map(insets::sanitize_inset);
            if next != state.safe_area {
                state.safe_area = next;
                if matches!(state.surface, Surface::Attached { .. }) {
                    effects.push(Effect::SetSafeArea(next));
                    ensure_link_running(state, &mut effects);
                }
            }
        }
        Event::KeyboardInsetChanged(raw) => {
            let next = insets::sanitize_keyboard_inset(raw);
            if next != state.keyboard_inset {
                state.keyboard_inset = next;
                if matches!(state.surface, Surface::Attached { .. }) {
                    effects.push(Effect::SetKeyboardInset(next));
                    ensure_link_running(state, &mut effects);
                }
            }
        }
        Event::TraitDarkChanged(dark) => {
            if dark != state.dark {
                state.dark = dark;
                if matches!(state.surface, Surface::Attached { .. }) {
                    effects.push(Effect::SetDark(dark));
                    ensure_link_running(state, &mut effects);
                }
            }
        }
        Event::DisplayLinkTick => {
            if state.can_draw() {
                effects.push(Effect::DrawFrame);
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
                if secs <= 0.0 {
                    ensure_link_running(state, &mut effects);
                } else {
                    ensure_link_stopped(state, &mut effects);
                    let attempt = state.alloc_attempt();
                    state.wake_timer = Some(attempt);
                    effects.push(Effect::ScheduleWakeAfter { attempt, secs });
                }
            } else {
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
        Event::Destroy => {
            state.destroyed = true;
            state.foreground = false;
            state.window_attached = false;
            state.wake_timer = None;
            cancel_active_touches(state, &mut effects);
            ensure_link_stopped(state, &mut effects);
            if matches!(state.surface, Surface::Attached { .. }) {
                state.surface = Surface::Detached;
                effects.push(Effect::DetachSurface);
            }
            effects.push(Effect::Shutdown);
        }
    }

    effects
}
