//! Explicit `rune::machine` state machine shared identically by [`crate::present::InlinePresenter`]
//! and native `ThreadedPresenter`.
//!
//! No mode is encoded in combinations of booleans, `Option`s, or timestamps: every variant of
//! [`PresentState`] carries only the data valid in that phase, timers are fenced by [`Attempt`],
//! and [`step_present`] returns pure [`Effects`] for the executor to run.

use crate::machine::{Attempt, Effects, Seq};

use super::patch::{PatchApplyError, SnapshotReason};
use super::types::{DeviceGeneration, FrameId, SceneGeneration, SurfaceGeneration};

/// Lifecycle and pacing phase of an independent presenter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PresentState {
    /// Awaiting the initial authoritative [`crate::present::SceneSnapshot`].
    #[default]
    Uninitialized,
    /// Scene committed and completely settled. Zero display wakeups are scheduled.
    Idle {
        scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        expected_seq: u64,
        last_frame: Option<FrameId>,
    },
    /// At least one retained layer has active spring motion or unclamped scroll momentum.
    Animating {
        scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        expected_seq: u64,
        wake_attempt: Attempt,
        next_tick_s: f64,
        last_frame: Option<FrameId>,
    },
    /// Incremental patch stream invalidated; awaiting a full authoritative snapshot.
    NeedsSnapshot {
        reason: SnapshotReason,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        expected_seq: u64,
    },
    /// Terminal state entered on teardown; all resources released and zero wakeups scheduled.
    Stopped,
}

impl PresentState {
    /// Returns the fenced next wake `(attempt, timestamp_s)` only when [`Self::Animating`].
    #[inline]
    pub const fn next_wake(&self) -> Option<(Attempt, f64)> {
        match *self {
            Self::Animating {
                wake_attempt,
                next_tick_s,
                ..
            } => Some((wake_attempt, next_tick_s)),
            Self::Uninitialized
            | Self::Idle { .. }
            | Self::NeedsSnapshot { .. }
            | Self::Stopped => None,
        }
    }

    #[inline]
    pub const fn is_idle(&self) -> bool {
        matches!(*self, Self::Idle { .. })
    }

    #[inline]
    pub const fn is_animating(&self) -> bool {
        matches!(*self, Self::Animating { .. })
    }

    #[inline]
    pub const fn needs_snapshot(&self) -> bool {
        matches!(*self, Self::NeedsSnapshot { .. })
    }

    #[inline]
    pub const fn is_stopped(&self) -> bool {
        matches!(*self, Self::Stopped)
    }

    /// Checks whether `state` accepts an authoritative snapshot without mutating scene data.
    pub(crate) fn accepts_snapshot(
        &self,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
    ) -> bool {
        match *self {
            Self::Stopped => false,
            Self::Uninitialized => true,
            Self::Idle { .. } | Self::Animating { .. } | Self::NeedsSnapshot { .. } => {
                let (cur_sg, cur_dg, _) = self.generations();
                surface_gen >= cur_sg && device_gen >= cur_dg
            }
        }
    }

    /// Checks whether `state` accepts an incremental patch without mutating scene data.
    pub(crate) fn check_patch(
        &self,
        seq_start: u64,
        seq_end: u64,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
    ) -> Result<(), PatchApplyError> {
        match *self {
            Self::Stopped => Err(PatchApplyError::Stopped),
            Self::Uninitialized => Err(PatchApplyError::NeedsSnapshot(
                SnapshotReason::Uninitialized,
            )),
            Self::NeedsSnapshot { reason, .. } => Err(PatchApplyError::NeedsSnapshot(reason)),
            Self::Idle {
                surface_gen: sg,
                device_gen: dg,
                expected_seq,
                ..
            }
            | Self::Animating {
                surface_gen: sg,
                device_gen: dg,
                expected_seq,
                ..
            } => {
                if device_gen != dg {
                    return Err(PatchApplyError::StaleDevice {
                        expected: dg,
                        got: device_gen,
                    });
                }
                if surface_gen != sg {
                    return Err(PatchApplyError::StaleSurface {
                        expected: sg,
                        got: surface_gen,
                    });
                }
                if seq_end < seq_start || seq_start != expected_seq {
                    return Err(PatchApplyError::NeedsSnapshot(
                        SnapshotReason::SequenceGap {
                            expected: expected_seq,
                            got: seq_start,
                        },
                    ));
                }
                Ok(())
            }
        }
    }

    /// Records the [`FrameId`] produced for an [`PresentEffect::EmitFrame`] effect without
    /// altering the active state variant.
    pub(crate) fn record_emitted_frame(&mut self, frame_id: FrameId) {
        match self {
            Self::Idle { last_frame, .. } | Self::Animating { last_frame, .. } => {
                *last_frame = Some(frame_id);
            }
            Self::Uninitialized | Self::NeedsSnapshot { .. } | Self::Stopped => {}
        }
    }

    #[inline]
    fn generations(&self) -> (SurfaceGeneration, DeviceGeneration, u64) {
        match *self {
            Self::Uninitialized | Self::Stopped => (SurfaceGeneration(0), DeviceGeneration(0), 0),
            Self::Idle {
                surface_gen,
                device_gen,
                expected_seq,
                ..
            }
            | Self::Animating {
                surface_gen,
                device_gen,
                expected_seq,
                ..
            }
            | Self::NeedsSnapshot {
                surface_gen,
                device_gen,
                expected_seq,
                ..
            } => (surface_gen, device_gen, expected_seq),
        }
    }
}

/// Pure input events driving [`step_present`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PresentEvent {
    ApplySnapshot {
        snapshot_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        next_seq: u64,
        has_motion: bool,
        now_s: f64,
        interval_s: f64,
    },
    ApplyPatch {
        seq_start: u64,
        seq_end: u64,
        next_scene_gen: SceneGeneration,
        surface_gen: SurfaceGeneration,
        device_gen: DeviceGeneration,
        has_motion: bool,
        now_s: f64,
        interval_s: f64,
    },
    ChannelOverflow,
    SurfaceChanged {
        surface_gen: SurfaceGeneration,
    },
    DeviceLost {
        device_gen: DeviceGeneration,
    },
    RequestExplicitSnapshot,
    Tick {
        attempt: Attempt,
        now_s: f64,
        frame_id: FrameId,
        still_moving: bool,
        interval_s: f64,
    },
    PresentConfirmed {
        frame_id: FrameId,
        actual_present_s: f64,
    },
    PresentDiscarded {
        frame_id: FrameId,
    },
    Shutdown,
}

/// Side effects requested by [`step_present`] for the owning executor to carry out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PresentEffect {
    CommitSnapshot,
    EmitFrame {
        now_s: f64,
    },
    ScheduleTick {
        attempt: Attempt,
        at_s: f64,
    },
    CancelTick,
    RequestSnapshot {
        reason: SnapshotReason,
    },
    NotifySettled {
        frame_id: FrameId,
        at_s: f64,
    },
    RecordConfirmed {
        frame_id: FrameId,
        actual_present_s: f64,
    },
    RecordDiscarded {
        frame_id: FrameId,
    },
    InvalidateSurface {
        surface_gen: SurfaceGeneration,
    },
    InvalidateDevice {
        device_gen: DeviceGeneration,
    },
    ReleaseAllResources,
}

#[inline]
fn safe_interval(interval_s: f64) -> f64 {
    if interval_s.is_finite() && interval_s > 0.0 {
        interval_s.clamp(1.0 / 1000.0, 1.0)
    } else {
        1.0 / 120.0
    }
}

/// Pure deterministic transition function for independent presentation.
///
/// Both [`crate::present::InlinePresenter`] and native `ThreadedPresenter` execute every state
/// transition through this function.
pub fn step_present(
    seq: &mut Seq,
    state: &mut PresentState,
    event: PresentEvent,
) -> Effects<PresentEffect> {
    let mut effects = Effects::none();
    let was_animating = state.is_animating();

    if matches!(event, PresentEvent::Shutdown) {
        if !state.is_stopped() {
            if was_animating {
                effects.push(PresentEffect::CancelTick);
            }
            effects.push(PresentEffect::ReleaseAllResources);
            *state = PresentState::Stopped;
        }
        return effects;
    }

    if state.is_stopped() {
        return effects;
    }

    match event {
        PresentEvent::Shutdown => unreachable!(),
        PresentEvent::PresentConfirmed {
            frame_id,
            actual_present_s,
        } => {
            effects.push(PresentEffect::RecordConfirmed {
                frame_id,
                actual_present_s,
            });
        }
        PresentEvent::PresentDiscarded { frame_id } => {
            effects.push(PresentEffect::RecordDiscarded { frame_id });
        }
        PresentEvent::DeviceLost { device_gen } => {
            let (sg, cur_dg, expected_seq) = state.generations();
            if matches!(*state, PresentState::Uninitialized) || device_gen > cur_dg {
                let reason = SnapshotReason::DeviceLost { device_gen };
                if was_animating {
                    effects.push(PresentEffect::CancelTick);
                }
                effects.push(PresentEffect::InvalidateDevice { device_gen });
                effects.push(PresentEffect::RequestSnapshot { reason });
                *state = PresentState::NeedsSnapshot {
                    reason,
                    surface_gen: sg,
                    device_gen,
                    expected_seq,
                };
            }
        }
        PresentEvent::SurfaceChanged { surface_gen } => {
            let (cur_sg, dg, expected_seq) = state.generations();
            if matches!(*state, PresentState::Uninitialized) || surface_gen > cur_sg {
                let reason = SnapshotReason::SurfaceChanged { surface_gen };
                if was_animating {
                    effects.push(PresentEffect::CancelTick);
                }
                effects.push(PresentEffect::InvalidateSurface { surface_gen });
                effects.push(PresentEffect::RequestSnapshot { reason });
                *state = PresentState::NeedsSnapshot {
                    reason,
                    surface_gen,
                    device_gen: dg,
                    expected_seq,
                };
            }
        }
        PresentEvent::ChannelOverflow => match *state {
            PresentState::Idle {
                surface_gen,
                device_gen,
                expected_seq,
                ..
            }
            | PresentState::Animating {
                surface_gen,
                device_gen,
                expected_seq,
                ..
            } => {
                let reason = SnapshotReason::ChannelOverflow { expected_seq };
                if was_animating {
                    effects.push(PresentEffect::CancelTick);
                }
                effects.push(PresentEffect::RequestSnapshot { reason });
                *state = PresentState::NeedsSnapshot {
                    reason,
                    surface_gen,
                    device_gen,
                    expected_seq,
                };
            }
            PresentState::Uninitialized
            | PresentState::NeedsSnapshot { .. }
            | PresentState::Stopped => {}
        },
        PresentEvent::RequestExplicitSnapshot => {
            let (surface_gen, device_gen, expected_seq) = state.generations();
            let reason = SnapshotReason::Explicit;
            if was_animating {
                effects.push(PresentEffect::CancelTick);
            }
            effects.push(PresentEffect::RequestSnapshot { reason });
            *state = PresentState::NeedsSnapshot {
                reason,
                surface_gen,
                device_gen,
                expected_seq,
            };
        }
        PresentEvent::ApplySnapshot {
            snapshot_gen,
            surface_gen,
            device_gen,
            next_seq,
            has_motion,
            now_s,
            interval_s,
        } => {
            if !matches!(*state, PresentState::Uninitialized) {
                let (cur_sg, cur_dg, _) = state.generations();
                if surface_gen < cur_sg || device_gen < cur_dg {
                    return effects;
                }
            }
            let t = if now_s.is_finite() { now_s } else { 0.0 };
            if has_motion {
                let attempt = seq.next();
                let next_tick_s = t + safe_interval(interval_s);
                *state = PresentState::Animating {
                    scene_gen: snapshot_gen,
                    surface_gen,
                    device_gen,
                    expected_seq: next_seq,
                    wake_attempt: attempt,
                    next_tick_s,
                    last_frame: None,
                };
                effects.push(PresentEffect::CommitSnapshot);
                effects.push(PresentEffect::EmitFrame { now_s: t });
                effects.push(PresentEffect::ScheduleTick {
                    attempt,
                    at_s: next_tick_s,
                });
            } else {
                if was_animating {
                    effects.push(PresentEffect::CancelTick);
                }
                *state = PresentState::Idle {
                    scene_gen: snapshot_gen,
                    surface_gen,
                    device_gen,
                    expected_seq: next_seq,
                    last_frame: None,
                };
                effects.push(PresentEffect::CommitSnapshot);
                effects.push(PresentEffect::EmitFrame { now_s: t });
            }
        }
        PresentEvent::ApplyPatch {
            seq_start,
            seq_end,
            next_scene_gen,
            surface_gen,
            device_gen,
            has_motion,
            now_s,
            interval_s,
        } => match *state {
            PresentState::Uninitialized => {
                let reason = SnapshotReason::Uninitialized;
                *state = PresentState::NeedsSnapshot {
                    reason,
                    surface_gen,
                    device_gen,
                    expected_seq: seq_start,
                };
                effects.push(PresentEffect::RequestSnapshot { reason });
            }
            PresentState::NeedsSnapshot { .. } | PresentState::Stopped => {}
            PresentState::Idle {
                surface_gen: cur_sg,
                device_gen: cur_dg,
                expected_seq,
                last_frame,
                ..
            }
            | PresentState::Animating {
                surface_gen: cur_sg,
                device_gen: cur_dg,
                expected_seq,
                last_frame,
                ..
            } => {
                if device_gen != cur_dg || surface_gen != cur_sg {
                    return effects;
                }
                if seq_end < seq_start || seq_start != expected_seq {
                    let reason = SnapshotReason::SequenceGap {
                        expected: expected_seq,
                        got: seq_start,
                    };
                    if was_animating {
                        effects.push(PresentEffect::CancelTick);
                    }
                    effects.push(PresentEffect::RequestSnapshot { reason });
                    *state = PresentState::NeedsSnapshot {
                        reason,
                        surface_gen: cur_sg,
                        device_gen: cur_dg,
                        expected_seq,
                    };
                    return effects;
                }
                let next_expected = seq_end.wrapping_add(1);
                let t = if now_s.is_finite() { now_s } else { 0.0 };
                if has_motion {
                    let attempt = seq.next();
                    let next_tick_s = t + safe_interval(interval_s);
                    *state = PresentState::Animating {
                        scene_gen: next_scene_gen,
                        surface_gen: cur_sg,
                        device_gen: cur_dg,
                        expected_seq: next_expected,
                        wake_attempt: attempt,
                        next_tick_s,
                        last_frame,
                    };
                    effects.push(PresentEffect::EmitFrame { now_s: t });
                    effects.push(PresentEffect::ScheduleTick {
                        attempt,
                        at_s: next_tick_s,
                    });
                } else {
                    if was_animating {
                        effects.push(PresentEffect::CancelTick);
                    }
                    *state = PresentState::Idle {
                        scene_gen: next_scene_gen,
                        surface_gen: cur_sg,
                        device_gen: cur_dg,
                        expected_seq: next_expected,
                        last_frame,
                    };
                    effects.push(PresentEffect::EmitFrame { now_s: t });
                }
            }
        },
        PresentEvent::Tick {
            attempt,
            now_s,
            frame_id,
            still_moving,
            interval_s,
        } => {
            let PresentState::Animating {
                scene_gen,
                surface_gen,
                device_gen,
                expected_seq,
                wake_attempt,
                ..
            } = *state
            else {
                return effects;
            };
            if attempt != wake_attempt {
                return effects;
            }
            let t = if now_s.is_finite() { now_s } else { 0.0 };
            if still_moving {
                let next_attempt = seq.next();
                let next_tick_s = t + safe_interval(interval_s);
                *state = PresentState::Animating {
                    scene_gen,
                    surface_gen,
                    device_gen,
                    expected_seq,
                    wake_attempt: next_attempt,
                    next_tick_s,
                    last_frame: Some(frame_id),
                };
                effects.push(PresentEffect::ScheduleTick {
                    attempt: next_attempt,
                    at_s: next_tick_s,
                });
            } else {
                *state = PresentState::Idle {
                    scene_gen,
                    surface_gen,
                    device_gen,
                    expected_seq,
                    last_frame: Some(frame_id),
                };
                effects.push(PresentEffect::CancelTick);
                effects.push(PresentEffect::NotifySettled { frame_id, at_s: t });
            }
        }
    }

    effects
}
