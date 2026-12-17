//! Pure duplex voice lifecycle state machine for [`Voice`](super::Voice).
//!
//! Built on [`rune_core::machine`]: one [`Phase`] enum whose variants hold only the data valid in
//! that state, and one pure [`step`] transition function returning [`Effects`]. No I/O, no locks,
//! and no clock reads live here — callers pass `now: Instant` from an injectable monotonic clock.

use super::{VoiceEvent, VoiceState};
use rune_core::machine::{Attempt, Effects, Seq};
use rune_core::time::Instant;
use std::time::Duration;

/// Default settle window after a default-device or route change notification before tearing down
/// and rebuilding the voice-processing audio unit. Collapses bursty OS handoff events into one
/// rebuild.
pub(super) const DEFAULT_SETTLE_DELAY: Duration = Duration::from_millis(200);

/// Why the audio unit is being rebuilt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RebuildReason {
    DeviceChange,
    MediaServerReset,
}

/// Internal lifecycle phase of the duplex voice control thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    /// Opened or cleanly stopped; the audio unit is idle.
    #[default]
    Stopped,
    /// `start()` (or post-interruption resume) requested; device creation/start is executing.
    Starting,
    /// Actively capturing and playing echo-cancelled voice audio.
    Running,
    /// Rebuilding after a device/route change (with optional settle debounce deadline) or media
    /// server reset (immediate rebuild, `settle_due == None`).
    Rebuilding {
        attempt: Attempt,
        settle_due: Option<Instant>,
        reason: RebuildReason,
    },
    /// Paused by a system audio interruption (for example, an incoming call or Siri on iOS).
    Interrupted {
        resume_on_end: bool,
    },
    /// Unrecoverable open/start/rebuild error until an explicit `start()` or `stop()`.
    Failed {
        reason: String,
    },
}

impl Phase {
    /// Projects internal state onto the public [`VoiceState`] enum.
    pub(super) fn public_state(&self) -> VoiceState {
        match self {
            Self::Stopped => VoiceState::Stopped,
            Self::Starting => VoiceState::Starting,
            Self::Running => VoiceState::Running,
            Self::Rebuilding { .. } => VoiceState::Rebuilding,
            Self::Interrupted { .. } => VoiceState::Interrupted,
            Self::Failed { reason } => VoiceState::Failed(reason.clone()),
        }
    }

    /// Pending settle timer `(attempt, due)` when debouncing a device change.
    pub(super) fn settle_deadline(&self) -> Option<(Attempt, Instant)> {
        match *self {
            Self::Rebuilding {
                attempt,
                settle_due: Some(due),
                ..
            } => Some((attempt, due)),
            _ => None,
        }
    }
}

/// Inputs fed into [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Start,
    Stop,
    StartSucceeded,
    StartFailed { reason: String },
    DeviceChanged { now: Instant },
    SettleDue { attempt: Attempt, now: Instant },
    InterruptionBegan,
    InterruptionEnded { should_resume: bool },
    MediaServerReset,
    /// App moved to the background (`UIApplicationDidEnterBackgroundNotification`).
    /// Intentionally keeps an active call running; apps that want to pause call `stop()`.
    EnterBackground,
    /// App returned to the foreground (`UIApplicationWillEnterForegroundNotification`).
    EnterForeground,
    SyncMute,
    SyncEchoCancellation,
    Shutdown,
}

/// Side effects requested by [`step`] for the control worker to execute outside the state lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    StartDevice,
    StopDevice,
    RebuildDevice,
    DisposeDevice,
    ApplyMute,
    ApplyEchoCancellation,
    WaitUntil(Instant),
    Emit(VoiceEvent),
}

/// Advances `phase` on `event` using `seq` for timer fencing and `settle_delay` for device-change
/// debouncing.
pub(super) fn step(
    seq: &mut Seq,
    phase: &mut Phase,
    event: Event,
    settle_delay: Duration,
) -> Effects<Effect> {
    match (&*phase, event) {
        (Phase::Stopped | Phase::Failed { .. } | Phase::Interrupted { .. }, Event::Start) => {
            *phase = Phase::Starting;
            Effects::one(Effect::StartDevice)
        }
        (Phase::Starting | Phase::Running | Phase::Rebuilding { .. }, Event::Start) => {
            Effects::none()
        }

        (Phase::Stopped, Event::Stop) => Effects::none(),
        (
            Phase::Starting | Phase::Running | Phase::Rebuilding { .. } | Phase::Interrupted { .. },
            Event::Stop,
        ) => {
            *phase = Phase::Stopped;
            Effects::two(Effect::StopDevice, Effect::Emit(VoiceEvent::Stopped))
        }
        (Phase::Failed { .. }, Event::Stop) => {
            *phase = Phase::Stopped;
            Effects::one(Effect::Emit(VoiceEvent::Stopped))
        }

        (Phase::Starting, Event::StartSucceeded) => {
            *phase = Phase::Running;
            Effects::one(Effect::Emit(VoiceEvent::Started))
        }
        (
            Phase::Rebuilding {
                settle_due: None,
                reason,
                ..
            },
            Event::StartSucceeded,
        ) => {
            let emitted = match *reason {
                RebuildReason::DeviceChange => VoiceEvent::DeviceChanged,
                RebuildReason::MediaServerReset => VoiceEvent::MediaServerReset,
            };
            *phase = Phase::Running;
            Effects::one(Effect::Emit(emitted))
        }
        (_, Event::StartSucceeded) => Effects::none(),

        (Phase::Starting | Phase::Rebuilding { .. }, Event::StartFailed { reason }) => {
            *phase = Phase::Failed {
                reason: reason.clone(),
            };
            Effects::one(Effect::Emit(VoiceEvent::Failed(reason)))
        }
        (_, Event::StartFailed { .. }) => Effects::none(),

        (Phase::Running | Phase::Starting, Event::DeviceChanged { now }) => {
            let attempt = seq.next();
            let due = now + settle_delay;
            *phase = Phase::Rebuilding {
                attempt,
                settle_due: Some(due),
                reason: RebuildReason::DeviceChange,
            };
            Effects::one(Effect::WaitUntil(due))
        }
        (Phase::Rebuilding { reason, .. }, Event::DeviceChanged { now }) => {
            let reason = *reason;
            let attempt = seq.next();
            let due = now + settle_delay;
            *phase = Phase::Rebuilding {
                attempt,
                settle_due: Some(due),
                reason,
            };
            Effects::one(Effect::WaitUntil(due))
        }
        (Phase::Stopped | Phase::Interrupted { .. } | Phase::Failed { .. }, Event::DeviceChanged { .. }) => {
            Effects::none()
        }

        (
            Phase::Rebuilding {
                attempt,
                settle_due: Some(due),
                reason,
            },
            Event::SettleDue { attempt: fired, now },
        ) if *attempt == fired && now >= *due => {
            let (attempt, reason) = (*attempt, *reason);
            *phase = Phase::Rebuilding {
                attempt,
                settle_due: None,
                reason,
            };
            Effects::one(Effect::RebuildDevice)
        }
        (_, Event::SettleDue { .. }) => Effects::none(),

        (Phase::Starting | Phase::Running | Phase::Rebuilding { .. }, Event::InterruptionBegan) => {
            *phase = Phase::Interrupted {
                resume_on_end: true,
            };
            Effects::two(Effect::StopDevice, Effect::Emit(VoiceEvent::Interrupted))
        }
        (Phase::Stopped | Phase::Interrupted { .. } | Phase::Failed { .. }, Event::InterruptionBegan) => {
            Effects::none()
        }

        (
            Phase::Interrupted {
                resume_on_end: true,
            },
            Event::InterruptionEnded {
                should_resume: true,
            },
        ) => {
            *phase = Phase::Starting;
            Effects::two(
                Effect::Emit(VoiceEvent::InterruptionEnded { resumed: true }),
                Effect::StartDevice,
            )
        }
        (Phase::Interrupted { .. }, Event::InterruptionEnded { .. }) => {
            *phase = Phase::Stopped;
            Effects::one(Effect::Emit(VoiceEvent::InterruptionEnded {
                resumed: false,
            }))
        }
        (_, Event::InterruptionEnded { .. }) => Effects::none(),

        (Phase::Starting | Phase::Running | Phase::Rebuilding { .. }, Event::MediaServerReset) => {
            let attempt = seq.next();
            *phase = Phase::Rebuilding {
                attempt,
                settle_due: None,
                reason: RebuildReason::MediaServerReset,
            };
            Effects::one(Effect::RebuildDevice)
        }
        (Phase::Interrupted { .. }, Event::MediaServerReset) => {
            *phase = Phase::Stopped;
            Effects::two(Effect::DisposeDevice, Effect::Emit(VoiceEvent::MediaServerReset))
        }
        (Phase::Stopped | Phase::Failed { .. }, Event::MediaServerReset) => {
            Effects::one(Effect::DisposeDevice)
        }

        // Background and foreground intentionally keep an active call running. Apps that do not
        // want background audio call `stop()` from their lifecycle hook; apps without iOS
        // `UIBackgroundModes: audio` are suspended by the OS and resume via interruption events.
        (_, Event::EnterBackground | Event::EnterForeground) => Effects::none(),

        (Phase::Running | Phase::Starting, Event::SyncMute) => Effects::one(Effect::ApplyMute),
        (_, Event::SyncMute) => Effects::none(),

        (Phase::Running | Phase::Starting, Event::SyncEchoCancellation) => {
            Effects::one(Effect::ApplyEchoCancellation)
        }
        (_, Event::SyncEchoCancellation) => Effects::none(),

        (_, Event::Shutdown) => {
            *phase = Phase::Stopped;
            Effects::one(Effect::DisposeDevice)
        }
    }
}
