//! Pure cross-platform Picture-in-Picture lifecycle state machine for macOS `AVPlayer`.
//!
//! Separated from Objective-C `AVKit` bindings so state transitions, non-optimistic active
//! tracking, parked-player eviction guards, stall suppression, and `can_enter_picture_in_picture`
//! gating are verified deterministically on every target.

#[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))))]
use crate::video::mac_playback::{PlaybackCheck, classify_playback};
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
use super::playback::{PlaybackCheck, classify_playback};
use crate::lock::lock;
use crate::video::phases::{Event, FrameCursor, Run, Stage, step};
use crate::video::{Control, Kind};
use rune_core::machine::Effects;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
    /// `stopPictureInPicture` has been called (or AVKit started stopping); awaiting `didStop`.
    ///
    /// `acknowledged` turns `true` once AVKit invokes `willStop` or `restoreUserInterface...`.
    /// While `false`, repeated `exit_picture_in_picture()` calls retry `stopPictureInPicture` and
    /// `StopTimedOut` triggers controller recycling if AVKit skipped stopping (e.g. windowless layer).
    Stopping { possible: bool, acknowledged: bool },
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
                | Self::Stopping { possible: true, .. }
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
    /// AVKit called `pictureInPictureControllerWillStopPictureInPicture:`.
    WillStop,
    /// AVKit called `pictureInPictureControllerDidStopPictureInPicture:`.
    DidStop { possible: bool },
    /// AVKit called `pictureInPictureController:failedToStartPictureInPictureWithError:`.
    FailedToStart { possible: bool },
    /// AVKit called `pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:`.
    RestoreUi,
    /// Fallback timer elapsed after `stopPictureInPicture` without AVKit acknowledging the stop.
    StopTimedOut,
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
    /// Tear down and re-attach only `PipController` (keeping `AVPlayer` alive) after AVKit
    /// ignored `stopPictureInPicture`.
    RecycleController,
    /// Reconcile an external pause/play performed inside the floating PiP window with `Control`
    /// and `Player::desired_rate` synchronously before lifting stall recovery.
    SyncPlayback,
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
            PipPhase::Active { possible: p } | PipPhase::Stopping { possible: p, .. } => {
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
            PipPhase::Detached
            | PipPhase::Ready
            | PipPhase::Stopping { acknowledged: true, .. } => {}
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
                *phase = PipPhase::Stopping { possible: *possible, acknowledged: false };
                effects.push(PipEffect::StopController);
            }
            PipPhase::Stopping { acknowledged: false, .. } => {
                effects.push(PipEffect::StopController);
            }
        },
        PipEvent::DidStart => match *phase {
            PipPhase::Active { .. } | PipPhase::Stopping { .. } => {}
            PipPhase::Starting { cancel: true } => {
                *phase = PipPhase::Stopping { possible: true, acknowledged: false };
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
        PipEvent::WillStop => match phase {
            PipPhase::Active { possible } => {
                *phase = PipPhase::Stopping { possible: *possible, acknowledged: true };
            }
            PipPhase::Stopping { acknowledged, .. } => {
                *acknowledged = true;
            }
            PipPhase::Detached
            | PipPhase::Preparing { .. }
            | PipPhase::Ready
            | PipPhase::Starting { .. } => {}
        },
        PipEvent::DidStop { possible } => {
            let prev = *phase;
            if prev == PipPhase::Detached {
                return effects;
            }
            *phase = idle_phase(possible);
            if prev.is_active() {
                effects.push(PipEffect::SyncPlayback);
            }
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
            if let PipPhase::Stopping { acknowledged, .. } = phase {
                *acknowledged = true;
            }
            effects.push(PipEffect::WakeViews);
        }
        PipEvent::StopTimedOut => {
            if matches!(*phase, PipPhase::Stopping { acknowledged: false, .. }) {
                effects.push(PipEffect::RecycleController);
            }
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

/// Playback snapshot compared when reconciling `AVPlayer` pause/play actions initiated inside
/// the floating macOS Picture-in-Picture window against Rune's [`Control`] intent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) struct PipPlaybackSnapshot {
    pub(in crate::video) control_playing: bool,
    pub(in crate::video) control_paused: bool,
    pub(in crate::video) has_pending_control: bool,
    pub(in crate::video) applied_rate: Option<f32>,
    pub(in crate::video) desired_rate: f32,
    pub(in crate::video) has_pending_seek: bool,
    pub(in crate::video) av_waiting: bool,
    pub(in crate::video) av_paused: bool,
    pub(in crate::video) av_playing: bool,
    pub(in crate::video) av_rate: f32,
    pub(in crate::video) did_play_to_end: bool,
    pub(in crate::video) current: f64,
    pub(in crate::video) duration: f64,
}

/// How Rune updates [`Control`] and native playback state after an external PiP transport change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) enum PipPlaybackSync {
    /// Already aligned, buffering, seeking, pending handle edit, or stopped at clip end.
    None,
    /// User paused inside PiP; transition Rune to paused so exiting PiP stays paused.
    Pause,
    /// User resumed inside PiP; transition Rune to playing at `rate`.
    Play { rate: f32 },
}

/// Classifies whether a live `AVPlayer` state diverges from a reconciled [`Control`] intent due
/// to a pause or play inside the floating macOS Picture-in-Picture window.
pub(in crate::video) fn classify_pip_playback_sync(s: PipPlaybackSnapshot) -> PipPlaybackSync {
    if s.has_pending_control || s.has_pending_seek || s.av_waiting {
        return PipPlaybackSync::None;
    }
    let Some(applied_rate) = s.applied_rate else {
        return PipPlaybackSync::None;
    };
    if s.control_playing && applied_rate > 0.0 && s.desired_rate > 0.0 {
        return match classify_playback(
            s.av_waiting,
            s.av_paused,
            s.av_rate,
            s.did_play_to_end,
            s.current,
            s.duration,
        ) {
            PlaybackCheck::Resume => PipPlaybackSync::Pause,
            PlaybackCheck::Running | PlaybackCheck::Ended => PipPlaybackSync::None,
        };
    }
    if s.control_paused
        && applied_rate == 0.0
        && s.desired_rate == 0.0
        && s.av_playing
        && s.av_rate.is_finite()
        && s.av_rate > 0.0
    {
        return PipPlaybackSync::Play { rate: s.av_rate };
    }
    PipPlaybackSync::None
}

/// Applies a classified PiP transport change to [`Control`] while preserving `Control::rate`.
/// Returns `true` when state changed and views/wakers should be notified.
pub(in crate::video) fn apply_pip_control_sync(
    c: &mut Control,
    sync: PipPlaybackSync,
    current: f64,
) -> bool {
    match sync {
        PipPlaybackSync::None => false,
        PipPlaybackSync::Pause => {
            if !c.playing() {
                return false;
            }
            if current.is_finite() && current >= 0.0 {
                c.time = c.clamp_time(current);
            }
            let effects = step(c, Event::Pause);
            debug_assert!(effects.is_empty());
            if let Stage::Ready { rate, .. } = &mut c.stage {
                *rate = 0.0;
            }
            c.generation = c.generation.wrapping_add(1);
            true
        }
        PipPlaybackSync::Play { rate: av_rate } => {
            if !matches!(c.run, Run::Paused) {
                return false;
            }
            if current.is_finite() && current >= 0.0 {
                c.time = c.clamp_time(current);
            }
            let effects = step(c, Event::Play);
            debug_assert!(effects.is_empty());
            if let Stage::Ready { rate, cursor, .. } = &mut c.stage {
                *rate = av_rate;
                *cursor = FrameCursor::OffBoundary;
            }
            c.generation = c.generation.wrapping_add(1);
            true
        }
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
    stop_epoch: AtomicU64,
    armed_stop_epoch: AtomicU64,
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

    pub(in crate::video) fn stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::Acquire)
    }

    /// Returns `true` once per `Stopping` cycle so repeated stop retries share the first timer.
    pub(in crate::video) fn try_arm_stop_fallback(&self, epoch: u64) -> bool {
        epoch != 0 && self.armed_stop_epoch.swap(epoch, Ordering::AcqRel) != epoch
    }

    pub(in crate::video) fn step(&self, event: PipEvent) -> Effects<PipEffect> {
        let mut phase = lock(&self.phase);
        let was_stopping = matches!(*phase, PipPhase::Stopping { .. });
        let effects = step_pip(&mut phase, event);
        let is_stopping = matches!(*phase, PipPhase::Stopping { .. });
        if was_stopping != is_stopping {
            self.stop_epoch.fetch_add(1, Ordering::AcqRel);
        }
        effects
    }
}

#[cfg(test)]
#[path = "pip_tests.rs"]
mod tests;