//! Device control, drain/dry polling, interruption handling, and transparent default-device
//! rebinding for [`super::driver::DriverState`].

use super::super::buffer::{PcmBuffer, bounded_capacity_frames};
use super::super::machine::{Event, PendingDevice, Phase};
use super::super::render::resolve_quantum_frames;
use super::super::{DRAIN_POLL_INTERVAL, SinkDevice, SinkError};
use super::driver::{DriverState, Work};
use super::{Inner, Shared, StepOutcome, apply_event, negotiate_format};
use rune_core::time::Instant;
use std::sync::atomic::Ordering;

impl DriverState {
    pub(super) fn rebind_device(&mut self, shared: &Shared, reason: String) -> Work {
        // Release the invalidated device before opening the new default endpoint.
        self.device = None;
        if self.reopen_spec.device_id.is_some() {
            return record_lost(shared, reason);
        }
        let Some(opener) = self.reopen.as_ref() else {
            return record_lost(shared, reason);
        };
        let mut opened = match opener(&self.reopen_spec) {
            Ok(o) => o,
            Err(err) => return record_lost(shared, format!("{reason}; rebind failed: {err}")),
        };
        opened.device.set_waker(self.sink_waker.clone());
        let old_rate = shared.sample_rate();
        let old_channels = shared.channels();
        let (new_rate, new_channels) = negotiate_format(
            shared.negotiate_format,
            opened.sample_rate,
            opened.channels,
            old_rate,
            old_channels,
        );
        let format_changed = new_rate != old_rate || new_channels != old_channels;
        let pull_mode = shared.is_pull_mode();
        let new_frame_bytes = shared.format.bytes_per_sample() * usize::from(new_channels);
        let new_q_frames = resolve_quantum_frames(new_rate, pull_mode, shared.target_latency);
        if format_changed {
            self.buffers
                .resize(new_q_frames, new_frame_bytes, new_channels, pull_mode);
            shared.sample_rate.store(new_rate, Ordering::Release);
            shared.channels.store(new_channels, Ordering::Release);
            shared.frame_bytes.store(new_frame_bytes, Ordering::Release);
            shared.quantum_frames.store(new_q_frames, Ordering::Release);
        }
        self.device = Some(opened.device);

        let now = (shared.clock)();
        finish_step(shared, |g| {
            let prev_drain_end = if pull_mode { g.render.drain_end() } else { None };
            let outcome = apply_event(
                g,
                old_rate,
                Event::DeviceRebound {
                    now,
                    sample_rate: new_rate,
                    channels: new_channels,
                    format_changed,
                    pull_mode,
                },
            );
            if format_changed && !pull_mode {
                let new_cap =
                    bounded_capacity_frames(new_rate, new_frame_bytes, shared.buffer_duration);
                g.buffer = PcmBuffer::new(shared.format, new_rate, new_channels, new_cap);
                shared.capacity_frames.store(new_cap, Ordering::Release);
            }
            if pull_mode {
                g.render.rollback_to(g.phase.heard_floor());
                if let Some(end) = prev_drain_end {
                    g.render.set_drain_end(end);
                }
            }
            outcome
        })
    }

    pub(super) fn poll_empty(&mut self, shared: &Shared, draining: bool) -> Work {
        if self.handles_closed(shared) {
            return Work::Exit;
        }
        if self.device.as_deref().is_some_and(SinkDevice::is_interrupted) {
            return self.record_interrupted(shared);
        }
        let flush_seq_before = {
            let g = shared.lock_inner();
            #[cfg(not(target_arch = "wasm32"))]
            if g.stop {
                return Work::Exit;
            }
            if g.phase.is_lost() {
                return Work::Exit;
            }
            if g.phase.pending_device().is_some() || g.phase.is_interrupted() {
                return Work::Again;
            }
            if matches!(g.phase, Phase::Paused { .. } | Phase::Ended { .. }) {
                return Work::Park;
            }
            g.flush_seq
        };
        let Some(flush_res) = self.device.as_deref_mut().map(SinkDevice::flush_pending) else {
            return Work::Exit;
        };
        if let Err(SinkError::Rebind(reason)) = flush_res {
            return self.rebind_device(shared, reason);
        }
        if flush_res.is_ok() {
            if self.device.as_deref().is_some_and(SinkDevice::is_interrupted) {
                return self.record_interrupted(shared);
            }
            // Recheck after the unlocked `flush_pending()` call so a concurrent pause, flush, or
            // handle drop immediately discards newly submitted audio without polling latency.
            let post_abort = if self.handles_closed(shared) {
                Some((Work::Exit, None))
            } else {
                let g = shared.lock_inner();
                #[cfg(not(target_arch = "wasm32"))]
                let stopped = g.stop;
                #[cfg(target_arch = "wasm32")]
                let stopped = false;
                if stopped || g.phase.is_lost() {
                    Some((Work::Exit, None))
                } else if let Some(pending) = g.phase.pending_device() {
                    Some((Work::Again, Some(pending)))
                } else if g.flush_seq != flush_seq_before {
                    Some((Work::Again, None))
                } else if matches!(g.phase, Phase::Paused { .. } | Phase::Ended { .. }) {
                    Some((Work::Park, None))
                } else {
                    None
                }
            };
            if let Some((action, pending)) = post_abort {
                if let Some(pending) = pending {
                    return self.handle_pending_device(shared, pending);
                }
                let Some(discard_res) = self.device.as_deref_mut().map(SinkDevice::flush) else {
                    return Work::Exit;
                };
                return match discard_res {
                    Err(SinkError::Rebind(reason)) if !matches!(action, Work::Exit) => {
                        self.rebind_device(shared, reason)
                    }
                    Err(SinkError::Lost(reason)) if !matches!(action, Work::Exit) => {
                        record_lost(shared, reason)
                    }
                    _ => action,
                };
            }
        }
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        let lat_res = flush_res.and_then(|()| dev.latency_frames());
        if let Err(SinkError::Rebind(reason)) = lat_res {
            return self.rebind_device(shared, reason);
        }
        if dev.is_interrupted() {
            return self.record_interrupted(shared);
        }
        let now = (shared.clock)();
        let sample_rate = shared.sample_rate();
        let pull_mode = shared.is_pull_mode();
        let (tell_waker, next_action) = {
            let mut g = shared.lock_inner();
            let outcome = match lat_res {
                Ok(latency) if draining => {
                    apply_event(&mut g, sample_rate, Event::DrainPoll { latency, now })
                }
                Ok(latency) => apply_event(&mut g, sample_rate, Event::DryPoll { latency, now }),
                Err(err) => apply_sink_error(&mut g, sample_rate, pull_mode, now, err),
            };
            let action = match g.phase {
                Phase::DeviceLost { .. } => Work::Exit,
                Phase::Paused { .. } | Phase::Ended { .. } => Work::Park,
                Phase::Interrupted { .. } => Work::Again,
                Phase::Playing { underrun: true, .. } if !pull_mode => Work::Park,
                _ => Work::wait(DRAIN_POLL_INTERVAL),
            };
            (outcome.tell_waker, action)
        };
        shared.tell_if(tell_waker);
        next_action
    }

    pub(super) fn handle_resume(&mut self, shared: &Shared) -> Work {
        match self.device.as_deref_mut().map(SinkDevice::resume) {
            None => Work::Exit,
            Some(Ok(()) | Err(SinkError::Underrun)) => Work::Again,
            Some(Err(SinkError::Rebind(reason))) => self.rebind_device(shared, reason),
            Some(Err(SinkError::Lost(reason))) => record_lost(shared, reason),
        }
    }

    pub(super) fn record_interrupted(&mut self, shared: &Shared) -> Work {
        let now = (shared.clock)();
        let sample_rate = shared.sample_rate();
        let (tell_waker, is_interrupted) = {
            let mut g = shared.lock_inner();
            let outcome = apply_event(&mut g, sample_rate, Event::Interrupted { now });
            (outcome.tell_waker, g.phase.is_interrupted())
        };
        shared.tell_if(tell_waker);
        if is_interrupted {
            self.handle_interrupted(shared)
        } else {
            Work::Again
        }
    }

    pub(super) fn handle_interrupted(&mut self, shared: &Shared) -> Work {
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        match dev.poll_interrupted() {
            Ok(true) => Work::Park,
            Ok(false) => {
                let latency = match dev.latency_frames() {
                    Ok(lat) => lat,
                    Err(SinkError::Rebind(reason)) => return self.rebind_device(shared, reason),
                    Err(SinkError::Lost(reason)) => return record_lost(shared, reason),
                    Err(SinkError::Underrun) => 0,
                };
                let now = (shared.clock)();
                let sample_rate = shared.sample_rate();
                finish_step(shared, |g| {
                    apply_event(g, sample_rate, Event::Resumed { latency, now })
                })
            }
            Err(SinkError::Rebind(reason)) => self.rebind_device(shared, reason),
            Err(SinkError::Lost(reason)) => record_lost(shared, reason),
            Err(SinkError::Underrun) => Work::Again,
        }
    }

    pub(super) fn handle_pending_device(&mut self, shared: &Shared, pending: PendingDevice) -> Work {
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        let (sample_rate, pull_mode) = (shared.sample_rate(), shared.is_pull_mode());
        match pending {
            PendingDevice::FlushOnly => match dev.flush() {
                Err(SinkError::Rebind(reason)) => self.rebind_device(shared, reason),
                Err(SinkError::Lost(reason)) => record_lost(shared, reason),
                Ok(()) | Err(SinkError::Underrun) => {
                    finish_step(shared, |g| apply_event(g, sample_rate, Event::DeviceFlushed))
                }
            },
            PendingDevice::PauseRewind { .. } => {
                let lat_res = dev.latency_frames();
                let flush_res = match &lat_res {
                    Err(SinkError::Lost(_) | SinkError::Rebind(_)) => Ok(()),
                    _ => dev.flush(),
                };
                let latency = match (lat_res, flush_res) {
                    (Err(SinkError::Rebind(r)), _) | (_, Err(SinkError::Rebind(r))) => {
                        return self.rebind_device(shared, r);
                    }
                    (Err(SinkError::Lost(r)), _) | (_, Err(SinkError::Lost(r))) => {
                        return record_lost(shared, r);
                    }
                    (Ok(latency), _) => latency,
                    (Err(SinkError::Underrun), _) => 0,
                };
                finish_step(shared, |g| {
                    let had_pause_rewind =
                        matches!(g.phase.pending_device(), Some(PendingDevice::PauseRewind { .. }));
                    let outcome = apply_event(g, sample_rate, Event::PauseFlushed { latency });
                    if pull_mode && had_pause_rewind {
                        g.render.rollback_to(g.phase.heard_floor());
                    }
                    outcome
                })
            }
        }
    }
}

fn finish_step(shared: &Shared, f: impl FnOnce(&mut Inner) -> StepOutcome) -> Work {
    let (tell_waker, lost) = {
        let mut g = shared.lock_inner();
        let outcome = f(&mut g);
        (outcome.tell_waker, g.phase.is_lost())
    };
    shared.tell_if(tell_waker);
    if lost { Work::Exit } else { Work::Again }
}

pub(super) fn apply_sink_error(
    g: &mut Inner,
    sample_rate: u32,
    pull_mode: bool,
    now: Instant,
    err: SinkError,
) -> StepOutcome {
    match err {
        SinkError::Underrun => {
            if pull_mode {
                g.render.mark_underrun();
            }
            apply_event(g, sample_rate, Event::DeviceUnderrun { now })
        }
        SinkError::Lost(reason) => apply_event(g, sample_rate, Event::DeviceLost { reason, now }),
        SinkError::Rebind(_) => StepOutcome::default(),
    }
}

/// Records `accepted` frames right before a `Rebind` error on `latency_frames()` without claiming
/// those freshly accepted frames were already heard (so rewind/rollback covers them cleanly).
pub(super) fn record_accepted_before_rebind(
    g: &mut Inner,
    sample_rate: u32,
    accepted: usize,
    now: Instant,
    pull_mode: bool,
) {
    let frames = accepted as u64;
    let _ = apply_event(&mut *g, sample_rate, Event::WroteWhilePaused { frames });
    let latency = g.phase.latency_at(now, sample_rate).saturating_add(frames);
    let _ = apply_event(&mut *g, sample_rate, Event::Wrote { frames, latency, now });
    if pull_mode {
        g.render.commit(accepted);
    }
}

pub(super) fn record_underrun(shared: &Shared, flush_seq: u64, pull_mode: bool) -> Work {
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let tell_waker = {
        let mut g = shared.lock_inner();
        if g.flush_seq == flush_seq {
            if pull_mode {
                g.render.mark_underrun();
            }
            apply_event(&mut g, sample_rate, Event::DeviceUnderrun { now }).tell_waker
        } else {
            None
        }
    };
    shared.tell_if(tell_waker);
    Work::Again
}

pub(super) fn record_lost(shared: &Shared, reason: String) -> Work {
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let tell_waker = {
        let mut g = shared.lock_inner();
        apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now }).tell_waker
    };
    shared.tell_if(tell_waker);
    Work::Exit
}
