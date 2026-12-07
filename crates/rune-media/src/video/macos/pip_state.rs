//! Pure cross-platform Picture-in-Picture lifecycle state machine for macOS `AVPlayer`.
//!
//! Separated from Objective-C `AVKit` bindings so state transitions, non-optimistic active
//! tracking, parked-player eviction guards, stall suppression, and `can_enter_picture_in_picture`
//! gating are verified deterministically on every target.

use crate::lock::lock;
use crate::video::Kind;
use rune_core::machine::Effects;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Fallback `AVPlayerLayer` size (in points) before a clip's natural video dimensions are known.
const DEFAULT_LAYER_SIZE: (f64, f64) = (320.0, 180.0);

/// Explicit Picture-in-Picture lifecycle phase for a macOS video player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) enum PipPhase {
    /// No `AVPictureInPictureController` is currently attached.
    #[default]
    Detached,
    /// Controller is attached and waiting for `isPictureInPicturePossible` to turn `true`.
    Preparing { start_when_possible: bool },
    /// Controller is attached and `isPictureInPicturePossible` is `true`, currently inline.
    Ready,
    /// `startPictureInPicture` has been called; awaiting AVKit's `didStart` or `failedToStart`.
    /// When `cancel` is `true`, `exit_picture_in_picture` arrived before `didStart` fired.
    Starting { cancel: bool },
    /// AVKit reported `pictureInPictureControllerDidStartPictureInPicture:`.
    Active { possible: bool },
    /// `stopPictureInPicture` has been called while active; awaiting AVKit's `didStop`.
    Stopping { possible: bool },
}

impl PipPhase {
    /// Whether AVKit currently considers this clip to be in Picture-in-Picture (never optimistic).
    pub(in crate::video) const fn is_active(self) -> bool {
        matches!(self, Self::Active { .. } | Self::Stopping { .. })
    }

    /// Whether the attached controller currently reports Picture-in-Picture as possible.
    ///
    /// Stays `true` while starting or active with `possible == true` so UI toggle buttons gated
    /// on `can_enter_picture_in_picture()` remain visible during PiP (matching web semantics and
    /// `AVPictureInPictureController.isPictureInPicturePossible`).
    pub(in crate::video) const fn can_enter(self) -> bool {
        matches!(
            self,
            Self::Ready
                | Self::Starting { .. }
                | Self::Active { possible: true }
                | Self::Stopping { possible: true }
        )
    }

    /// Whether the `AVPlayer` must stay pinned against parked-player eviction so an in-flight or
    /// active floating Picture-in-Picture window is never torn down off-screen.
    pub(in crate::video) const fn pins_player(self) -> bool {
        matches!(
            self,
            Self::Preparing { start_when_possible: true }
                | Self::Starting { .. }
                | Self::Active { .. }
                | Self::Stopping { .. }
        )
    }

    /// Whether local-video stall recovery (`StallTracker` nudge/recreate and unexpected-pause
    /// auto-resume) must stay suspended because AVKit owns presentation or playback controls.
    pub(in crate::video) const fn suppresses_stall_recovery(self) -> bool {
        matches!(self, Self::Starting { .. } | Self::Active { .. } | Self::Stopping { .. })
    }
}

/// Inputs driving [`step_pip`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum PipEvent {
    /// An `AVPictureInPictureController` was attached with initial `isPictureInPicturePossible`.
    Attached { possible: bool },
    /// KVO or a direct query observed `isPictureInPicturePossible` change.
    PossibleChanged(bool),
    /// The app called `Player::request_picture_in_picture`.
    RequestStart,
    /// The app called `Player::exit_picture_in_picture`.
    RequestStop,
    /// AVKit called `pictureInPictureControllerDidStartPictureInPicture:`.
    DidStart,
    /// AVKit called `pictureInPictureControllerDidStopPictureInPicture:`.
    DidStop { possible: bool },
    /// AVKit called `pictureInPictureController:failedToStartPictureInPictureWithError:`.
    FailedToStart { possible: bool },
    /// AVKit called `pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:`.
    RestoreUi,
    /// The `AVPlayer` / `AVPictureInPictureController` was released.
    Detached,
}

/// Imperative side effects returned by [`step_pip`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum PipEffect {
    /// Invoke `[controller startPictureInPicture]` on the main thread outside clip locks.
    StartController,
    /// Invoke `[controller stopPictureInPicture]` on the main thread outside clip locks.
    StopController,
    /// Remove the clip from the parked paused-player pool.
    Unpark,
    /// Re-evaluate parking once PiP finishes or a pending request is cancelled.
    MaybePark,
    /// Clear the local-video stall stretch so long PiP runs never trigger a spurious recreate.
    ResetStall,
    /// Bump `Control::generation` and wake the app waker and attached windows.
    WakeViews,
}

/// Advances `phase` on `event` and returns the effects to carry out outside clip locks.
pub(in crate::video) fn step_pip(phase: &mut PipPhase, event: PipEvent) -> Effects<PipEffect> {
    let mut effects = Effects::none();
    match event {
        PipEvent::Detached => {
            let prev = *phase;
            *phase = PipPhase::Detached;
            if prev.is_active() || prev.can_enter() {
                effects.push(PipEffect::WakeViews);
            }
        }
        PipEvent::Attached { possible } => match *phase {
            PipPhase::Detached => {
                *phase = idle_phase(possible);
                if possible {
                    effects.push(PipEffect::WakeViews);
                }
            }
            _ => return step_pip(phase, PipEvent::PossibleChanged(possible)),
        },
        PipEvent::PossibleChanged(possible) => match phase {
            PipPhase::Detached | PipPhase::Starting { .. } => {}
            PipPhase::Preparing { start_when_possible } if possible => {
                if *start_when_possible {
                    *phase = PipPhase::Starting { cancel: false };
                    effects.push(PipEffect::ResetStall);
                    effects.push(PipEffect::StartController);
                } else {
                    *phase = PipPhase::Ready;
                }
                effects.push(PipEffect::WakeViews);
            }
            PipPhase::Preparing { .. } => {}
            PipPhase::Ready if !possible => {
                *phase = PipPhase::Preparing { start_when_possible: false };
                effects.push(PipEffect::WakeViews);
            }
            PipPhase::Ready => {}
            PipPhase::Active { possible: p } | PipPhase::Stopping { possible: p } => {
                if *p != possible {
                    *p = possible;
                    effects.push(PipEffect::WakeViews);
                }
            }
        },
        PipEvent::RequestStart => match phase {
            PipPhase::Detached | PipPhase::Active { .. } | PipPhase::Stopping { .. } => {}
            PipPhase::Preparing { start_when_possible } => {
                if !*start_when_possible {
                    *start_when_possible = true;
                    effects.push(PipEffect::Unpark);
                }
            }
            PipPhase::Ready => {
                *phase = PipPhase::Starting { cancel: false };
                effects.push(PipEffect::Unpark);
                effects.push(PipEffect::ResetStall);
                effects.push(PipEffect::StartController);
            }
            PipPhase::Starting { cancel } => {
                *cancel = false;
            }
        },
        PipEvent::RequestStop => match phase {
            PipPhase::Detached | PipPhase::Ready | PipPhase::Stopping { .. } => {}
            PipPhase::Preparing { start_when_possible } => {
                if *start_when_possible {
                    *start_when_possible = false;
                    effects.push(PipEffect::MaybePark);
                }
            }
            PipPhase::Starting { cancel } => {
                *cancel = true;
            }
            PipPhase::Active { possible } => {
                *phase = PipPhase::Stopping { possible: *possible };
                effects.push(PipEffect::StopController);
            }
        },
        PipEvent::DidStart => match *phase {
            PipPhase::Active { .. } | PipPhase::Stopping { .. } => {}
            PipPhase::Starting { cancel: true } => {
                *phase = PipPhase::Stopping { possible: true };
                effects.push(PipEffect::Unpark);
                effects.push(PipEffect::ResetStall);
                effects.push(PipEffect::StopController);
                effects.push(PipEffect::WakeViews);
            }
            PipPhase::Detached
            | PipPhase::Preparing { .. }
            | PipPhase::Ready
            | PipPhase::Starting { cancel: false } => {
                *phase = PipPhase::Active { possible: true };
                effects.push(PipEffect::Unpark);
                effects.push(PipEffect::ResetStall);
                effects.push(PipEffect::WakeViews);
            }
        },
        PipEvent::DidStop { possible } => {
            let prev = *phase;
            if prev == PipPhase::Detached {
                return effects;
            }
            *phase = idle_phase(possible);
            effects.push(PipEffect::ResetStall);
            effects.push(PipEffect::MaybePark);
            if prev.is_active() || prev.can_enter() != phase.can_enter() {
                effects.push(PipEffect::WakeViews);
            }
        }
        PipEvent::FailedToStart { possible } => {
            let prev = *phase;
            if prev == PipPhase::Detached {
                return effects;
            }
            *phase = idle_phase(possible);
            effects.push(PipEffect::MaybePark);
            if prev.is_active() || prev.can_enter() != phase.can_enter() {
                effects.push(PipEffect::WakeViews);
            }
        }
        PipEvent::RestoreUi => {
            effects.push(PipEffect::WakeViews);
        }
    }
    effects
}

const fn idle_phase(possible: bool) -> PipPhase {
    if possible {
        PipPhase::Ready
    } else {
        PipPhase::Preparing { start_when_possible: false }
    }
}

/// Pure gate backing `Player::can_enter_picture_in_picture` on macOS.
pub(in crate::video) const fn can_enter_pip_gate(
    kind: Kind,
    playback_enabled: bool,
    failed: bool,
    supported: bool,
    phase: PipPhase,
) -> bool {
    matches!(kind, Kind::Video) && playback_enabled && !failed && supported && phase.can_enter()
}

/// Pure eviction guard ensuring parked-player eviction skips any player pinned by PiP.
pub(in crate::video) const fn evictable_guard(base_evictable: bool, phase: PipPhase) -> bool {
    base_evictable && !phase.pins_player()
}

/// Non-zero `AVPlayerLayer` bounds matching `size` when valid, or [`DEFAULT_LAYER_SIZE`].
pub(in crate::video) fn layer_bounds(size: Option<(u32, u32)>) -> (f64, f64) {
    match size {
        Some((w, h)) if w >= 1 && h >= 1 => (f64::from(w), f64::from(h)),
        _ => DEFAULT_LAYER_SIZE,
    }
}

/// Thread-safe leaf state shared between `Native` and the Objective-C delegate.
///
/// Lock order: `PipSlot::phase` is strictly a leaf mutex (no other mutex or Objective-C call runs
/// while it is held), preventing deadlocks when AVKit fires delegate callbacks synchronously.
#[derive(Default)]
pub(in crate::video) struct PipSlot {
    phase: Mutex<PipPhase>,
    interested: AtomicBool,
}

impl PipSlot {
    pub(in crate::video) fn phase(&self) -> PipPhase {
        *lock(&self.phase)
    }

    pub(in crate::video) fn is_active(&self) -> bool {
        self.phase().is_active()
    }

    pub(in crate::video) fn pins_player(&self) -> bool {
        self.phase().pins_player()
    }

    pub(in crate::video) fn suppresses_stall_recovery(&self) -> bool {
        self.phase().suppresses_stall_recovery()
    }

    pub(in crate::video) fn mark_interested(&self) {
        self.interested.store(true, Ordering::Release);
    }

    pub(in crate::video) fn is_interested(&self) -> bool {
        self.interested.load(Ordering::Acquire)
    }

    pub(in crate::video) fn step(&self, event: PipEvent) -> Effects<PipEffect> {
        step_pip(&mut lock(&self.phase), event)
    }
}

#[cfg(test)]
#[path = "pip_tests.rs"]
mod tests;