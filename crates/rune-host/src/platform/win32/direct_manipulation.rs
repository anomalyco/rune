//! Windows `IDirectManipulation` integration for Precision Touchpad pixel-precise scroll
//! (with native `Began` / `Moved` / `Ended` and OS inertia momentum phases) and native
//! two-finger `PinchGesture` (`El::on_magnify`).
//!
//! The pure-Rust state machine ([`State`], [`Event`], [`Effect`], [`step`]) compiles and is
//! unit-tested on all targets. On Windows, `native` initializes COM STA (`MANUALUPDATE` mode),
//! hooks `DM_POINTERHITTEST` via `RuneWndProc`'s `Win32DirectManipulationHook` (`PT_TOUCHPAD` only—leaving touchscreen
//! `PT_TOUCH`, pen `PT_PEN`, and mouse `PT_MOUSE` untouched), and polls `Update(None)` on frame
//! ticks only while armed, running, or coasting. Any COM/init failure cleans up before balancing
//! `CoUninitialize` and returns `None`, falling back cleanly to legacy `WM_MOUSEWHEEL`.

use crate::GesturePhase;
use crate::machine::Effects;

/// Fallback viewport width/height (physical pixels) when a window has a zero client rect.
#[doc(hidden)] pub const DEFAULT_VIEWPORT_SIZE: i32 = 1000;
/// Win32 `PT_TOUCHPAD` (`POINTER_INPUT_TYPE`) value from `winuser.h`.
#[doc(hidden)] pub const POINTER_TYPE_TOUCHPAD: i32 = 5;
/// `RPC_E_CHANGED_MODE` (`HRESULT` `0x8001_0106`).
#[doc(hidden)] pub const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;
/// Maximum `Update(None)` frame polls kept alive after `DM_POINTERHITTEST` claims a contact
/// before `DIRECTMANIPULATION_INTERACTION_BEGIN` or `Running`/`Inertia` arrives (e.g. palm
/// rejection or cancelled touch).
#[doc(hidden)] pub const CONTACT_ARM_POLLS: u8 = 12;
/// Conservative lost-`INTERACTION_END` failsafe poll ceiling while an active touchpad interaction
/// (`DIRECTMANIPULATION_INTERACTION_BEGIN`) is paused before entering `Running`/`Inertia`
/// (~15 s at 120 Hz, ~7.5 s at 240 Hz, ~30 s at 60 Hz). Normal finger lifts disarm immediately
/// on `DIRECTMANIPULATION_INTERACTION_END`.
#[doc(hidden)] pub const INTERACTION_ARM_FAILSAFE_POLLS: u16 = 1800;

const SCALE_EPSILON: f64 = 1e-5;
const PINCH_SWITCH_EPSILON: f64 = 1e-4;
const DELTA_EPSILON: f64 = 1e-4;

/// Outcome of calling `CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ComInit {
    /// `S_OK` or `S_FALSE`; balance with `CoUninitialize` after releasing all COM pointers.
    NeedsUninit,
    /// `RPC_E_CHANGED_MODE`; thread is already MTA. DirectManipulation needs STA; do not uninit.
    WrongApartment,
    /// Other failure `HRESULT`; do not uninit.
    Failed,
}

/// Classifies a `CoInitializeEx` `HRESULT` according to COM's `CoUninitialize` contract.
#[doc(hidden)] pub const fn classify_com_init_hr(hr: i32) -> ComInit {
    if hr >= 0 { ComInit::NeedsUninit }
    else if hr == RPC_E_CHANGED_MODE_HR { ComInit::WrongApartment }
    else { ComInit::Failed }
}

/// Idempotent balance tracker for one STA `CoInitializeEx` / `CoUninitialize` pair.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ComApartmentState { #[doc(hidden)] pub needs_uninit: bool }

impl ComApartmentState {
    #[doc(hidden)] pub const fn initialized() -> Self { Self { needs_uninit: true } }
    #[doc(hidden)] pub fn take_uninit(&mut self) -> bool { std::mem::take(&mut self.needs_uninit) }
}

/// Runs a COM callback body inside `catch_unwind` so panics never cross the `extern "system"` ABI.
#[doc(hidden)] pub fn run_com_guarded(f: impl FnOnce()) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(_) => { eprintln!("rune: DirectManipulation callback panicked"); false }
    }
}

/// Extracts the 16-bit Win32 pointer identifier (`GET_POINTERID_WPARAM`) from `wparam`.
#[inline]
#[doc(hidden)] pub const fn pointer_id_from_wparam(wparam: usize) -> u32 { (wparam & 0xFFFF) as u32 }

/// Returns `true` only for Precision Touchpad contacts (`PT_TOUCHPAD`).
#[inline]
#[doc(hidden)] pub const fn should_claim_pointer_type(pointer_type: Option<i32>) -> bool {
    matches!(pointer_type, Some(POINTER_TYPE_TOUCHPAD))
}

/// Sanitizes a client viewport size (physical pixels) for `SetViewportRect` / `ZoomToRect`.
#[inline]
#[doc(hidden)] pub const fn sanitize_viewport_size(width: u32, height: u32) -> (i32, i32) {
    const fn dim(v: u32) -> i32 {
        if v == 0 { DEFAULT_VIEWPORT_SIZE }
        else if v > i32::MAX as u32 { i32::MAX }
        else { v as i32 }
    }
    (dim(width), dim(height))
}

/// Portable projection of `DIRECTMANIPULATION_STATUS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ViewportStatus { Building, Enabled, Disabled, Running, Inertia, Ready, Suspended }

impl ViewportStatus {
    /// Converts a raw `DIRECTMANIPULATION_STATUS(i32)`. Unknown values map to `Suspended`.
    #[doc(hidden)] pub const fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::Building,
            1 => Self::Enabled,
            2 => Self::Disabled,
            3 => Self::Running,
            4 => Self::Inertia,
            5 => Self::Ready,
            _ => Self::Suspended,
        }
    }

    /// Whether DirectManipulation is actively producing transforms.
    #[doc(hidden)] pub const fn is_active(self) -> bool { matches!(self, Self::Running | Self::Inertia) }
}

/// Portable projection of `DIRECTMANIPULATION_INTERACTION_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum InteractionType {
    Begin,
    Manipulation,
    GestureTap,
    GestureHold,
    GestureCrossSlide,
    GesturePinchZoom,
    End,
    Unknown,
}

impl InteractionType {
    /// Converts a raw `DIRECTMANIPULATION_INTERACTION_TYPE(i32)`. Unknown values map to `Unknown`.
    #[doc(hidden)] pub const fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::Begin,
            1 => Self::Manipulation,
            2 => Self::GestureTap,
            3 => Self::GestureHold,
            4 => Self::GestureCrossSlide,
            5 => Self::GesturePinchZoom,
            100 => Self::End,
            _ => Self::Unknown,
        }
    }
}

/// Active gesture classification while the viewport is in `DIRECTMANIPULATION_RUNNING`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RunningMode { Pending, Scroll, Pinch }

/// Pending re-contact observed while coasting in `Inertia` or `Draining` before `Ready`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PendingContact {
    #[default]
    None,
    /// `DM_POINTERHITTEST` claimed a new contact; fall back to `Armed` if `Ready` arrives first.
    Claimed,
    /// `DIRECTMANIPULATION_INTERACTION_BEGIN` arrived; fall back to `Interacting` if `Ready` arrives first.
    Interacting,
}

/// Explicit state machine for one window's Precision Touchpad DirectManipulation stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    /// `DM_POINTERHITTEST` claimed a `PT_TOUCHPAD` contact; waiting up to `remaining` frame polls
    /// for `DIRECTMANIPULATION_INTERACTION_BEGIN` or `Running`/`Inertia`.
    Armed { remaining: u8 },
    /// `DIRECTMANIPULATION_INTERACTION_BEGIN` confirmed fingers are resting on the touchpad;
    /// stay armed across stationary pauses until `Running`, `INTERACTION_END`, `Cancel`, or
    /// the conservative `remaining` lost-end failsafe expires.
    Interacting { remaining: u16 },
    /// Fingers are actively manipulating the viewport (`DIRECTMANIPULATION_RUNNING`).
    Running { mode: RunningMode, prev_x: f64, prev_y: f64, prev_scale: f64 },
    /// Fingers lifted and DirectManipulation is driving OS scroll inertia (`INERTIA`).
    Inertia { started: bool, prev_x: f64, prev_y: f64, pending: PendingContact },
    /// Pinch ended before viewport inertia finished; keep polling silently until `READY` resets
    /// the viewport, and keep the cumulative baseline if `RUNNING` re-enters before `READY`.
    Draining { prev_x: f64, prev_y: f64, prev_scale: f64, pending: PendingContact },
}

impl State {
    /// Whether the host should keep scheduling frame-paced `Update(None)` polls.
    #[inline]
    #[doc(hidden)] pub const fn should_poll(self) -> bool { !matches!(self, Self::Idle) }
}

/// Inputs advancing [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    ContactClaimed,
    PollTick,
    Interaction(InteractionType),
    StatusChanged { current: ViewportStatus, previous: ViewportStatus },
    /// 3×2 row-major content matrix `[m11, m12, m21, m22, tx, ty]` in physical pixels.
    ContentTransform([f32; 6]),
    Cancel,
}

/// Host-visible gesture steps dispatched into Rune's input pipeline.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum GestureStep {
    /// Pixel-precise phased touchpad scroll delta in physical pixels (`+x` right, `+y` down).
    Wheel { dx_px: f64, dy_px: f64, phase: GesturePhase, momentum: bool, cancelled: bool },
    /// Incremental pinch magnification delta (`scale / prev_scale - 1.0`).
    Pinch { delta: f64, phase: GesturePhase, cancelled: bool },
}

/// Side effects returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    Emit(GestureStep),
    ResetViewportTransform,
}

#[inline]
#[doc(hidden)] pub const fn wheel(dx_px: f64, dy_px: f64, phase: GesturePhase, momentum: bool, cancelled: bool) -> Effect {
    Effect::Emit(GestureStep::Wheel { dx_px, dy_px, phase, momentum, cancelled })
}

#[inline]
#[doc(hidden)] pub const fn pinch(delta: f64, phase: GesturePhase, cancelled: bool) -> Effect {
    Effect::Emit(GestureStep::Pinch { delta, phase, cancelled })
}

#[inline]
fn clean_zero(v: f64) -> f64 { if v == 0.0 { 0.0 } else { v } }

/// Parses a 3×2 row-major content matrix into `(scale, tx, ty)`, rejecting non-finite components
/// or non-positive scales.
#[doc(hidden)] pub fn parse_transform(matrix: [f32; 6]) -> Option<(f64, f64, f64)> {
    let (sx, sy, tx, ty) = (f64::from(matrix[0]), f64::from(matrix[3]), f64::from(matrix[4]), f64::from(matrix[5]));
    if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 || !tx.is_finite() || !ty.is_finite() {
        return None;
    }
    let scale = if (sx - sy).abs() <= 1e-6 { sx } else { (sx * sy).sqrt() };
    (scale.is_finite() && scale > 0.0).then_some((scale, clean_zero(tx), clean_zero(ty)))
}

/// Computes `scale / prev_scale - 1.0`, guarding against zero/negative/non-finite inputs.
#[doc(hidden)] pub fn compute_scale_delta(prev_scale: f64, scale: f64) -> Option<f64> {
    if !prev_scale.is_finite() || prev_scale <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let delta = scale / prev_scale - 1.0;
    delta.is_finite().then_some(clean_zero(delta))
}

#[inline]
fn compute_translation_delta(prev: f64, cur: f64) -> Option<f64> {
    if !prev.is_finite() || !cur.is_finite() { return None; }
    let d = cur - prev;
    d.is_finite().then_some(clean_zero(d))
}

fn push_end_if_active(effects: &mut Effects<Effect>, prior: State, cancelled: bool) {
    match prior {
        State::Running { mode: RunningMode::Scroll, .. } => {
            effects.push(wheel(0.0, 0.0, GesturePhase::Ended, false, cancelled));
        }
        State::Running { mode: RunningMode::Pinch, .. } => {
            effects.push(pinch(0.0, GesturePhase::Ended, cancelled));
        }
        State::Inertia { started: true, .. } => {
            effects.push(wheel(0.0, 0.0, GesturePhase::Ended, true, cancelled));
        }
        State::Idle
        | State::Armed { .. }
        | State::Interacting { .. }
        | State::Running { mode: RunningMode::Pending, .. }
        | State::Inertia { started: false, .. }
        | State::Draining { .. } => {}
    }
}

fn step_interaction(state: &mut State, interaction: InteractionType) {
    match interaction {
        InteractionType::Begin => match state {
            State::Idle | State::Armed { .. } | State::Interacting { .. } => {
                *state = State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS };
            }
            State::Inertia { pending, .. } | State::Draining { pending, .. } => {
                *pending = PendingContact::Interacting;
            }
            State::Running { .. } => {}
        },
        InteractionType::Manipulation
        | InteractionType::GestureHold
        | InteractionType::GestureCrossSlide
        | InteractionType::GesturePinchZoom => {
            if matches!(*state, State::Armed { .. } | State::Interacting { .. }) {
                *state = State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS };
            }
        }
        InteractionType::End => match state {
            State::Armed { .. } | State::Interacting { .. } => *state = State::Idle,
            State::Inertia { pending, .. } | State::Draining { pending, .. } => {
                *pending = PendingContact::None;
            }
            // Do not abort `Running`: `INTERACTION_END` fires when fingers lift right before
            // `Running -> Inertia` (momentum) or `Running -> Ready` (viewport transform reset).
            State::Idle | State::Running { .. } => {}
        },
        InteractionType::GestureTap | InteractionType::Unknown => {}
    }
}

fn step_status(state: &mut State, current: ViewportStatus, previous: ViewportStatus, effects: &mut Effects<Effect>) {
    if current == previous { return; }
    match current {
        ViewportStatus::Running => match *state {
            State::Idle | State::Armed { .. } | State::Interacting { .. } => {
                *state = State::Running { mode: RunningMode::Pending, prev_x: 0.0, prev_y: 0.0, prev_scale: 1.0 };
            }
            // Finger caught coasting momentum without passing through `READY`: `ZoomToRect` did
            // not run, so keep `(prev_x, prev_y)` to avoid a cumulative jump.
            State::Inertia { started, prev_x, prev_y, .. } => {
                if started {
                    effects.push(wheel(0.0, 0.0, GesturePhase::Ended, true, false));
                }
                *state = State::Running { mode: RunningMode::Pending, prev_x, prev_y, prev_scale: 1.0 };
            }
            // Fingers re-entered `RUNNING` while draining post-pinch inertia without passing
            // through `READY`: preserve `(prev_x, prev_y, prev_scale)` to avoid a phantom jump.
            State::Draining { prev_x, prev_y, prev_scale, .. } => {
                *state = State::Running { mode: RunningMode::Pending, prev_x, prev_y, prev_scale };
            }
            State::Running { .. } => {}
        },
        ViewportStatus::Inertia => match *state {
            State::Running { mode: RunningMode::Scroll, prev_x, prev_y, .. } => {
                effects.push(wheel(0.0, 0.0, GesturePhase::Ended, false, false));
                effects.push(wheel(0.0, 0.0, GesturePhase::Began, true, false));
                *state = State::Inertia { started: true, prev_x, prev_y, pending: PendingContact::None };
            }
            State::Running { mode: RunningMode::Pinch, prev_x, prev_y, prev_scale } => {
                effects.push(pinch(0.0, GesturePhase::Ended, false));
                *state = State::Draining { prev_x, prev_y, prev_scale, pending: PendingContact::None };
            }
            State::Running { mode: RunningMode::Pending, prev_x, prev_y, .. } => {
                *state = State::Inertia { started: false, prev_x, prev_y, pending: PendingContact::None };
            }
            State::Idle | State::Armed { .. } | State::Interacting { .. } => {
                *state = State::Inertia { started: false, prev_x: 0.0, prev_y: 0.0, pending: PendingContact::None };
            }
            State::Inertia { .. } | State::Draining { .. } => {}
        },
        ViewportStatus::Ready => {
            if matches!(
                *state,
                State::Running { .. } | State::Inertia { .. } | State::Draining { .. }
            ) {
                let rearm = match *state {
                    State::Inertia { pending, .. } | State::Draining { pending, .. } => pending,
                    State::Idle
                    | State::Armed { .. }
                    | State::Interacting { .. }
                    | State::Running { .. } => PendingContact::None,
                };
                let prior = std::mem::take(state);
                push_end_if_active(effects, prior, false);
                effects.push(Effect::ResetViewportTransform);
                match rearm {
                    PendingContact::None => {}
                    PendingContact::Claimed => {
                        *state = State::Armed { remaining: CONTACT_ARM_POLLS };
                    }
                    PendingContact::Interacting => {
                        *state = State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS };
                    }
                }
            } else if previous.is_active() {
                // Preserve `State::Armed` / `State::Interacting` so a stale `Inertia -> Ready`
                // does not cancel polling for a newly claimed touchpad contact.
                effects.push(Effect::ResetViewportTransform);
            }
        }
        ViewportStatus::Disabled | ViewportStatus::Suspended => {
            let prior = std::mem::take(state);
            push_end_if_active(effects, prior, true);
        }
        ViewportStatus::Building | ViewportStatus::Enabled => {
            if matches!(
                *state,
                State::Running { .. } | State::Inertia { .. } | State::Draining { .. }
            ) {
                let prior = std::mem::take(state);
                push_end_if_active(effects, prior, true);
            }
        }
    }
}

fn step_transform(state: &mut State, matrix: [f32; 6], effects: &mut Effects<Effect>) {
    let Some((scale, tx, ty)) = parse_transform(matrix) else { return };
    match state {
        // Ignore transforms while idle, armed, or pausing before `RUNNING` (absorbs synthetic
        // identity fired by `ZoomToRect`).
        State::Idle | State::Armed { .. } | State::Interacting { .. } => {}
        // Silently absorb post-pinch inertia tail while keeping the baseline current if
        // `RUNNING` re-enters before `READY` resets the viewport transform.
        State::Draining { prev_x, prev_y, prev_scale, .. } => {
            *prev_x = tx;
            *prev_y = ty;
            *prev_scale = scale;
        }
        State::Running { mode, prev_x, prev_y, prev_scale } => {
            let (Some(dx), Some(dy), Some(sdelta)) = (
                compute_translation_delta(*prev_x, tx),
                compute_translation_delta(*prev_y, ty),
                compute_scale_delta(*prev_scale, scale),
            ) else { return };
            match *mode {
                RunningMode::Pending if sdelta.abs() > SCALE_EPSILON => {
                    *mode = RunningMode::Pinch;
                    *prev_scale = scale;
                    *prev_x = tx;
                    *prev_y = ty;
                    effects.push(pinch(0.0, GesturePhase::Began, false));
                    effects.push(pinch(sdelta, GesturePhase::Moved, false));
                }
                RunningMode::Pending if dx.abs() > DELTA_EPSILON || dy.abs() > DELTA_EPSILON => {
                    *mode = RunningMode::Scroll;
                    *prev_x = tx;
                    *prev_y = ty;
                    effects.push(wheel(0.0, 0.0, GesturePhase::Began, false, false));
                    effects.push(wheel(dx, dy, GesturePhase::Moved, false, false));
                }
                RunningMode::Pending => {}
                RunningMode::Scroll if sdelta.abs() > PINCH_SWITCH_EPSILON => {
                    effects.push(wheel(0.0, 0.0, GesturePhase::Ended, false, true));
                    *mode = RunningMode::Pinch;
                    *prev_scale = scale;
                    *prev_x = tx;
                    *prev_y = ty;
                    effects.push(pinch(0.0, GesturePhase::Began, false));
                    effects.push(pinch(sdelta, GesturePhase::Moved, false));
                }
                RunningMode::Scroll if dx.abs() > DELTA_EPSILON || dy.abs() > DELTA_EPSILON => {
                    *prev_x = tx;
                    *prev_y = ty;
                    effects.push(wheel(dx, dy, GesturePhase::Moved, false, false));
                }
                RunningMode::Scroll => {}
                RunningMode::Pinch => {
                    // Advance translation baseline so pivot-centered scaling never leaks as scroll.
                    *prev_x = tx;
                    *prev_y = ty;
                    if sdelta.abs() > SCALE_EPSILON {
                        *prev_scale = scale;
                        effects.push(pinch(sdelta, GesturePhase::Moved, false));
                    }
                }
            }
        }
        State::Inertia { started, prev_x, prev_y, .. } => {
            let (Some(dx), Some(dy)) = (
                compute_translation_delta(*prev_x, tx),
                compute_translation_delta(*prev_y, ty),
            ) else { return };
            if dx.abs() > DELTA_EPSILON || dy.abs() > DELTA_EPSILON {
                *prev_x = tx;
                *prev_y = ty;
                if !*started {
                    *started = true;
                    effects.push(wheel(0.0, 0.0, GesturePhase::Began, true, false));
                }
                effects.push(wheel(dx, dy, GesturePhase::Moved, true, false));
            }
        }
    }
}

/// Advances `state` for one DirectManipulation lifecycle, transform, or cancellation event.
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    match event {
        Event::ContactClaimed => match state {
            State::Idle | State::Armed { .. } => {
                *state = State::Armed { remaining: CONTACT_ARM_POLLS };
            }
            // Never downgrade an active `INTERACTION_BEGIN` hold back to the short pre-begin timer.
            State::Interacting { remaining } => *remaining = INTERACTION_ARM_FAILSAFE_POLLS,
            State::Inertia { pending, .. } | State::Draining { pending, .. } => {
                if *pending == PendingContact::None {
                    *pending = PendingContact::Claimed;
                }
            }
            State::Running { .. } => {}
        },
        Event::PollTick => match state {
            State::Armed { remaining } => {
                if *remaining <= 1 { *state = State::Idle; } else { *remaining -= 1; }
            }
            State::Interacting { remaining } => {
                if *remaining <= 1 { *state = State::Idle; } else { *remaining -= 1; }
            }
            State::Idle | State::Running { .. } | State::Inertia { .. } | State::Draining { .. } => {}
        },
        Event::Interaction(interaction) => step_interaction(state, interaction),
        Event::StatusChanged { current, previous } => step_status(state, current, previous, &mut effects),
        Event::ContentTransform(matrix) => step_transform(state, matrix, &mut effects),
        Event::Cancel => {
            let prior = std::mem::take(state);
            push_end_if_active(&mut effects, prior, true);
        }
    }
    effects
}

#[cfg(target_os = "windows")]
mod native;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use native::DirectManipulation;

/// Installs a Windows `IDirectManipulation` Precision Touchpad controller on `window`, or returns
/// `None` so legacy `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` fallback stays active.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn install(window: &winit::window::Window) -> Option<DirectManipulation> {
    DirectManipulation::install(window)
}
