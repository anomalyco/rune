//! Pause-rewind, default-device rebind, heard-frame advancement, and exact frame/duration math
//! for [`super::Phase`].

use super::{AudioEvent, Effect, PendingDevice, Phase};
use rune_core::machine::Effects;
use rune_core::time::Instant;
use std::time::Duration;

#[allow(clippy::too_many_arguments)]
pub(super) fn advance_heard(
    heard: &mut u64,
    written: u64,
    segment_base: u64,
    latency: u64,
    cur_latency: &mut u64,
    anchor_at: &mut Instant,
    anchor_heard: &mut u64,
    now: Instant,
) -> u64 {
    let total = segment_base.saturating_add(written);
    let estimated = total.saturating_sub(latency);
    *heard = (*heard).max(estimated).min(total);
    *cur_latency = latency;
    *anchor_at = now;
    *anchor_heard = *heard;
    total
}

fn pause_pending(
    existing: Option<PendingDevice>,
    segment_base: u64,
    written: u64,
    snapped_heard: u64,
) -> Option<PendingDevice> {
    if written > 0 {
        Some(PendingDevice::PauseRewind {
            total_written: segment_base.saturating_add(written),
            heard_floor: snapped_heard,
        })
    } else {
        existing
    }
}

/// Parks `phase` in [`Phase::Paused`] at `now`, arming the device rewind the pause needs; a phase
/// that was draining (`resume_draining`) drains on again when played. Shared by `Playing` and
/// `Draining` so both pause paths settle heard frames and the rewind the same way.
pub(super) fn pause_to(
    phase: &mut Phase,
    now: Instant,
    sample_rate: u32,
    resume_draining: bool,
) -> Effects<Effect> {
    let snapped = phase.heard_at(now, sample_rate);
    let pending = match *phase {
        Phase::Playing {
            written,
            segment_base,
            pending,
            ..
        }
        | Phase::Draining {
            written,
            segment_base,
            pending,
            ..
        } => pause_pending(pending, segment_base, written, snapped),
        Phase::Paused { .. } | Phase::Ended { .. } | Phase::DeviceLost { .. } => {
            return Effects::none();
        }
    };
    *phase = Phase::Paused {
        heard: snapped,
        resume_draining,
        pending,
    };
    if pending.is_some() {
        Effects::one(Effect::WakeWorker)
    } else {
        Effects::none()
    }
}

/// Settles a pause's rewind once the device answered with `latency` buffered frames: heard frames
/// become `total_written - latency` (never below what was already reported heard), and the
/// unheard tail goes back ahead of the unread ring. A phase that left `Paused` before the answer
/// arrived keeps its segment anchored at the new heard count.
pub(super) fn finish_pause_rewind(phase: &mut Phase, latency: u64) -> Effects<Effect> {
    let (heard, pending, active) = match phase {
        Phase::Paused { heard, pending, .. } => (heard, pending, None),
        Phase::Playing {
            heard,
            segment_base,
            anchor_heard,
            pending,
            ..
        }
        | Phase::Draining {
            heard,
            segment_base,
            anchor_heard,
            pending,
            ..
        } => (heard, pending, Some((segment_base, anchor_heard))),
        Phase::Ended { .. } | Phase::DeviceLost { .. } => return Effects::none(),
    };
    let Some(PendingDevice::PauseRewind {
        total_written,
        heard_floor,
    }) = *pending
    else {
        return Effects::none();
    };
    let final_heard = total_written
        .saturating_sub(latency)
        .max(heard_floor)
        .max(*heard)
        .min(total_written);
    *heard = final_heard;
    if let Some((segment_base, anchor_heard)) = active {
        *segment_base = final_heard;
        *anchor_heard = final_heard;
    }
    *pending = None;
    rewind_unheard(total_written, final_heard)
}

fn rebind_effects(format_changed: bool, unheard: u64, event: Effect) -> Effects<Effect> {
    if format_changed {
        Effects::two(Effect::ClearBuffer, event)
    } else if unheard > 0 {
        Effects::two(Effect::RewindTail(unheard), event)
    } else {
        Effects::one(event)
    }
}

pub(super) fn rebind_phase(
    phase: &mut Phase,
    now: Instant,
    old_rate: u32,
    new_rate: u32,
    channels: u16,
    format_changed: bool,
) -> Effects<Effect> {
    let event = Effect::Emit(AudioEvent::DeviceChanged {
        sample_rate: new_rate,
        channels,
    });
    let unheard = match *phase {
        Phase::Paused {
            heard,
            resume_draining,
            pending,
        } => {
            let unheard = match pending {
                Some(PendingDevice::PauseRewind {
                    total_written,
                    heard_floor,
                }) => total_written.saturating_sub(heard_floor.max(heard)),
                _ => 0,
            };
            *phase = Phase::Paused {
                heard,
                resume_draining,
                pending: None,
            };
            unheard
        }
        Phase::Playing {
            written,
            segment_base,
            pending,
            ..
        }
        | Phase::Draining {
            written,
            segment_base,
            pending,
            ..
        } => {
            let draining = matches!(*phase, Phase::Draining { .. });
            let snapped = phase.heard_at(now, old_rate);
            let total = match pending {
                Some(PendingDevice::PauseRewind { total_written, .. }) => total_written,
                _ => segment_base.saturating_add(written),
            };
            *phase = if draining {
                Phase::Draining {
                    heard: snapped,
                    written: 0,
                    segment_base: snapped,
                    latency: 0,
                    anchor_at: now,
                    anchor_heard: snapped,
                    drain_progress: None,
                    pending: None,
                }
            } else {
                Phase::Playing {
                    heard: snapped,
                    written: 0,
                    segment_base: snapped,
                    latency: 0,
                    anchor_at: now,
                    anchor_heard: snapped,
                    // The newly bound device has zero frames written yet; suppress spurious
                    // `Underrun` on an empty or format-cleared ring until the first write lands.
                    started: false,
                    underrun: false,
                    pending: None,
                }
            };
            total.saturating_sub(snapped)
        }
        Phase::Ended { .. } | Phase::DeviceLost { .. } => return Effects::none(),
    };
    rebind_effects(format_changed, unheard, event)
}

/// The tail the device never played goes back ahead of the unread ring.
fn rewind_unheard(total_written: u64, final_heard: u64) -> Effects<Effect> {
    let unheard = total_written.saturating_sub(final_heard);
    if unheard > 0 {
        Effects::one(Effect::RewindTail(unheard))
    } else {
        Effects::none()
    }
}

/// Converts a frame count at `sample_rate` Hz into an exact `Duration` using integer math.
pub(crate) fn frames_to_duration(frames: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 || frames == 0 {
        return Duration::ZERO;
    }
    let rate = u128::from(sample_rate);
    let f = u128::from(frames);
    let secs = f / rate;
    let rem = f % rate;
    let nanos = (rem * 1_000_000_000) / rate;
    Duration::new(secs.min(u128::from(u64::MAX)) as u64, nanos as u32)
}

/// Converts a `Duration` into whole frames at `sample_rate` Hz using integer math.
pub(crate) fn duration_to_frames(duration: Duration, sample_rate: u32) -> u64 {
    if sample_rate == 0 || duration.is_zero() {
        return 0;
    }
    let rate = u128::from(sample_rate);
    let whole = u128::from(duration.as_secs()).saturating_mul(rate);
    let sub = (u128::from(duration.subsec_nanos()).saturating_mul(rate)) / 1_000_000_000;
    whole.saturating_add(sub).min(u128::from(u64::MAX)) as u64
}
