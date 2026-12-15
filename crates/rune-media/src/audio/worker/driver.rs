//! Device stepping loop, push/pull quantum submission, drain/dry polling, and transparent
//! default-device rebinding driven by [`super::Shared`].

use super::super::buffer::{PcmBuffer, bounded_capacity_frames};
use super::super::machine::{Event, PendingDevice, Phase};
use super::super::render::{encode_rendered_f32, pull_idle_pace, resolve_quantum_frames};
use super::super::{DRAIN_POLL_INTERVAL, ReopenFn, ReopenSpec, SinkDevice, SinkError};
use super::{Inner, Shared, StepOutcome, apply_event, negotiate_format};
use rune_core::time::Instant;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Pre-allocated worker scratch storage (zero steady-state heap allocations; resized only when a
/// default-device handoff changes the negotiated stream format).
pub(super) struct WorkerBuffers {
    scratch: Box<[u8]>,
    render: Box<[f32]>,
}

impl WorkerBuffers {
    pub(super) fn new(
        quantum_frames: usize,
        frame_bytes: usize,
        channels: u16,
        pull_mode: bool,
    ) -> Self {
        let scratch = vec![0u8; quantum_frames.saturating_mul(frame_bytes)].into_boxed_slice();
        let render = if pull_mode {
            vec![0.0f32; quantum_frames.saturating_mul(usize::from(channels))].into_boxed_slice()
        } else {
            Box::new([])
        };
        Self { scratch, render }
    }

    fn resize(
        &mut self,
        quantum_frames: usize,
        frame_bytes: usize,
        channels: u16,
        pull_mode: bool,
    ) {
        let need_scratch = quantum_frames.saturating_mul(frame_bytes);
        if self.scratch.len() != need_scratch {
            self.scratch = vec![0u8; need_scratch].into_boxed_slice();
        }
        if pull_mode {
            let need_render = quantum_frames.saturating_mul(usize::from(channels));
            if self.render.len() != need_render {
                self.render = vec![0.0f32; need_render].into_boxed_slice();
            }
        }
    }
}

/// Worker-owned device handle, reopener metadata, and scratch buffers (held on the worker stack on
/// native targets and inside `Shared::inline` on `wasm32`).
pub(super) struct DriverState {
    device: Option<Box<dyn SinkDevice>>,
    reopen: Option<ReopenFn>,
    reopen_spec: ReopenSpec,
    buffers: WorkerBuffers,
    #[cfg(not(target_arch = "wasm32"))]
    shared_weak: Option<std::sync::Weak<Shared>>,
}

pub(super) enum Work {
    Device(PendingDevice),
    Resume,
    Write {
        frames: usize,
        flush_seq: u64,
    },
    Pull {
        flush_seq: u64,
    },
    Poll {
        draining: bool,
    },
    Again,
    #[cfg(not(target_arch = "wasm32"))]
    Wait(Duration),
    #[cfg(target_arch = "wasm32")]
    Wait,
    Park,
    Exit,
}

impl Work {
    fn wait(delay: Duration) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::Wait(delay)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = delay;
            Self::Wait
        }
    }
}

impl DriverState {
    pub(super) fn new(
        device: Box<dyn SinkDevice>,
        reopen: Option<ReopenFn>,
        reopen_spec: ReopenSpec,
        buffers: WorkerBuffers,
    ) -> Self {
        Self {
            device: Some(device),
            reopen,
            reopen_spec,
            buffers,
            #[cfg(not(target_arch = "wasm32"))]
            shared_weak: None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn from_shared(
        shared: &Shared,
        device: Box<dyn SinkDevice>,
        reopen: Option<ReopenFn>,
        reopen_spec: ReopenSpec,
    ) -> Self {
        let buffers = WorkerBuffers::new(
            shared.quantum_frames(),
            shared.frame_bytes(),
            shared.channels(),
            shared.is_pull_mode(),
        );
        Self::new(device, reopen, reopen_spec, buffers)
    }

    fn handles_closed(&self, shared: &Shared) -> bool {
        if shared.is_stopped() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self
            .shared_weak
            .as_ref()
            .is_some_and(|w| w.strong_count() <= 1)
        {
            return true;
        }
        false
    }

    pub(super) fn step_once(&mut self, shared: &Shared) -> Work {
        if self.device.is_none() {
            return Work::Exit;
        }
        match self.next_work(shared) {
            Work::Device(pending) => self.handle_pending_device(shared, pending),
            Work::Resume => self.handle_resume(shared),
            Work::Write { frames, flush_seq } => self.write_quantum(shared, frames, flush_seq),
            Work::Pull { flush_seq } => self.pull_quantum(shared, flush_seq),
            Work::Poll { draining } => self.poll_empty(shared, draining),
            work => work,
        }
    }

    fn next_work(&mut self, shared: &Shared) -> Work {
        let q_frames = shared.quantum_frames();
        let pull_mode = shared.is_pull_mode();
        let mut g = shared.lock_inner();
        #[cfg(not(target_arch = "wasm32"))]
        if g.stop {
            return Work::Exit;
        }
        if g.phase.is_lost() {
            return Work::Exit;
        }
        if let Some(pending) = g.phase.pending_device() {
            return Work::Device(pending);
        }
        if g.resume_requested {
            g.resume_requested = false;
            if matches!(g.phase, Phase::Playing { .. } | Phase::Draining { .. }) {
                return Work::Resume;
            }
        }
        let (draining, idle_park) = match g.phase {
            Phase::Paused { .. } | Phase::Ended { .. } => return Work::Park,
            Phase::DeviceLost { .. } => return Work::Exit,
            Phase::Playing {
                started, underrun, ..
            } => {
                if pull_mode {
                    return Work::Pull {
                        flush_seq: g.flush_seq,
                    };
                }
                (false, !started || underrun)
            }
            Phase::Draining { .. } => {
                if pull_mode {
                    return Work::Poll { draining: true };
                }
                (true, false)
            }
        };
        let frames = g
            .buffer
            .peek_scaled(q_frames, g.volume, g.muted, &mut self.buffers.scratch);
        if frames > 0 {
            Work::Write {
                frames,
                flush_seq: g.flush_seq,
            }
        } else if idle_park {
            Work::Park
        } else {
            Work::Poll { draining }
        }
    }

    fn pull_quantum(&mut self, shared: &Shared, flush_seq: u64) -> Work {
        let Some(cb) = shared.render_callback.as_ref() else {
            return Work::Park;
        };
        if shared.is_stopped() {
            return Work::Exit;
        }
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        let q_frames = shared.quantum_frames();
        let max_frames = match dev.available_frames() {
            Ok(Some(0)) => return Work::wait(dev.pace().max(Duration::from_millis(1))),
            Ok(Some(avail)) => avail.min(q_frames),
            Ok(None) => q_frames,
            Err(SinkError::Underrun) => return record_underrun(shared, flush_seq, true),
            Err(SinkError::Rebind(reason)) => return self.rebind_device(shared, reason),
            Err(SinkError::Lost(reason)) => return record_lost(shared, reason),
        };

        let sample_rate = shared.sample_rate();
        let channels = shared.channels();
        let frame_bytes = shared.frame_bytes();
        let (info, volume, muted, started) = {
            let now = (shared.clock)();
            let g = shared.lock_inner();
            #[cfg(not(target_arch = "wasm32"))]
            if g.stop {
                return Work::Exit;
            }
            if g.phase.is_lost() {
                return Work::Exit;
            }
            let Phase::Playing {
                started,
                pending: None,
                ..
            } = g.phase
            else {
                return Work::Again;
            };
            if g.flush_seq != flush_seq {
                return Work::Again;
            }
            let latency = g.phase.latency_at(now, sample_rate);
            (
                g.render.info(sample_rate, channels, latency),
                g.volume,
                g.muted,
                started,
            )
        };

        let ch = usize::from(channels);
        let sample_count = max_frames.saturating_mul(ch).min(self.buffers.render.len());
        let capped_frames = sample_count / ch.max(1);
        if capped_frames == 0 {
            return Work::wait(Duration::from_millis(1));
        }
        let out_slice = &mut self.buffers.render[..capped_frames * ch];
        out_slice.fill(0.0);
        let rendered = catch_unwind(AssertUnwindSafe(|| cb(out_slice, info)))
            .unwrap_or(0)
            .min(capped_frames);

        if shared.is_stopped() {
            return Work::Exit;
        }

        if rendered == 0 {
            if self.handles_closed(shared) {
                return Work::Exit;
            }
            let (is_draining, should_poll) = {
                let mut g = shared.lock_inner();
                #[cfg(not(target_arch = "wasm32"))]
                if g.stop {
                    return Work::Exit;
                }
                if g.phase.is_lost() {
                    return Work::Exit;
                }
                if g.flush_seq != flush_seq || g.phase.pending_device().is_some() {
                    return Work::Again;
                }
                if matches!(g.phase, Phase::Paused { .. } | Phase::Ended { .. }) {
                    return Work::Park;
                }
                g.render.commit(0);
                let is_draining = matches!(g.phase, Phase::Draining { .. });
                (is_draining, started || is_draining)
            };
            if should_poll {
                let poll = self.poll_empty(shared, is_draining);
                if matches!(poll, Work::Exit | Work::Again | Work::Park) {
                    return poll;
                }
            }
            return Work::wait(pull_idle_pace(sample_rate, q_frames));
        }

        let rendered_samples = rendered * ch;
        let rendered_bytes = rendered * frame_bytes;
        encode_rendered_f32(
            shared.format,
            &self.buffers.render[..rendered_samples],
            volume,
            muted,
            &mut self.buffers.scratch[..rendered_bytes],
        );
        self.submit_scratch_write(shared, rendered, rendered_bytes, flush_seq)
    }

    fn write_quantum(&mut self, shared: &Shared, frames: usize, flush_seq: u64) -> Work {
        let bytes = frames * shared.frame_bytes();
        self.submit_scratch_write(shared, frames, bytes, flush_seq)
    }

    /// Writes `bytes` (`frames` interleaved PCM frames) from `self.buffers.scratch` to the active
    /// device, queries latency, commits push-ring or pull-cursor acceptance, and handles rebinds,
    /// underruns, and device loss uniformly for both push and pull modes.
    fn submit_scratch_write(
        &mut self,
        shared: &Shared,
        frames: usize,
        bytes: usize,
        flush_seq: u64,
    ) -> Work {
        let pull_mode = shared.is_pull_mode();
        let sample_rate = shared.sample_rate();
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        let write_res = dev.write(&self.buffers.scratch[..bytes]);
        let latency_res = if write_res.is_ok() {
            Some(dev.latency_frames())
        } else {
            None
        };
        let pace = dev.pace();
        let now = (shared.clock)();

        match write_res {
            Ok(accepted) => {
                let accepted = accepted.min(frames);
                if let Some(Err(SinkError::Rebind(reason))) = latency_res {
                    let mut g = shared.lock_inner();
                    if g.flush_seq == flush_seq && accepted > 0 {
                        if !pull_mode {
                            g.buffer.commit_read(accepted);
                        }
                        record_accepted_before_rebind(
                            &mut g,
                            sample_rate,
                            accepted,
                            now,
                            pull_mode,
                        );
                    }
                    drop(g);
                    return self.rebind_device(shared, reason);
                }
                let (outcome, has_pending, lost) = {
                    let mut g = shared.lock_inner();
                    let outcome = if g.flush_seq == flush_seq {
                        if accepted > 0 {
                            if !pull_mode {
                                g.buffer.commit_read(accepted);
                            }
                            let _ = apply_event(
                                &mut g,
                                sample_rate,
                                Event::WroteWhilePaused {
                                    frames: accepted as u64,
                                },
                            );
                        }
                        if pull_mode
                            && g.phase.pending_device().is_none()
                            && matches!(g.phase, Phase::Playing { .. })
                        {
                            g.render.commit(accepted);
                        }
                        match latency_res {
                            Some(Ok(latency)) => apply_event(
                                &mut g,
                                sample_rate,
                                Event::Wrote {
                                    frames: accepted as u64,
                                    latency,
                                    now,
                                },
                            ),
                            Some(Err(err)) => {
                                apply_sink_error(&mut g, sample_rate, pull_mode, now, err)
                            }
                            None => StepOutcome::default(),
                        }
                    } else {
                        StepOutcome::default()
                    };
                    (
                        outcome,
                        g.phase.pending_device().is_some(),
                        g.phase.is_lost(),
                    )
                };
                shared.tell_if(outcome.tell_waker);
                if lost {
                    Work::Exit
                } else if has_pending {
                    Work::Again
                } else if accepted == 0 {
                    Work::wait(pace.max(Duration::from_millis(1)))
                } else if !pace.is_zero() {
                    Work::wait(pace)
                } else {
                    Work::Again
                }
            }
            Err(SinkError::Underrun) => record_underrun(shared, flush_seq, pull_mode),
            Err(SinkError::Rebind(reason)) => self.rebind_device(shared, reason),
            Err(SinkError::Lost(reason)) => record_lost(shared, reason),
        }
    }

    fn rebind_device(&mut self, shared: &Shared, reason: String) -> Work {
        // Release the invalidated device before opening the new default endpoint.
        self.device = None;
        let Some(opener) = self.reopen.as_ref() else {
            return record_lost(shared, reason);
        };
        let opened = match opener(&self.reopen_spec) {
            Ok(o) => o,
            Err(err) => {
                return record_lost(shared, format!("{reason}; rebind failed: {err}"));
            }
        };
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
            let outcome = apply_event(
                g,
                old_rate,
                Event::DeviceRebound {
                    now,
                    sample_rate: new_rate,
                    channels: new_channels,
                    format_changed,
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
            }
            outcome
        })
    }

    fn poll_empty(&mut self, shared: &Shared, draining: bool) -> Work {
        if self.handles_closed(shared) {
            return Work::Exit;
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
            if g.phase.pending_device().is_some() {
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
                Phase::Playing { underrun: true, .. } if !pull_mode => Work::Park,
                _ => Work::wait(DRAIN_POLL_INTERVAL),
            };
            (outcome.tell_waker, action)
        };
        shared.tell_if(tell_waker);
        next_action
    }

    fn handle_resume(&mut self, shared: &Shared) -> Work {
        match self.device.as_deref_mut().map(SinkDevice::resume) {
            None => Work::Exit,
            Some(Ok(()) | Err(SinkError::Underrun)) => Work::Again,
            Some(Err(SinkError::Rebind(reason))) => self.rebind_device(shared, reason),
            Some(Err(SinkError::Lost(reason))) => record_lost(shared, reason),
        }
    }

    fn handle_pending_device(&mut self, shared: &Shared, pending: PendingDevice) -> Work {
        let Some(dev) = self.device.as_deref_mut() else {
            return Work::Exit;
        };
        let sample_rate = shared.sample_rate();
        let pull_mode = shared.is_pull_mode();
        match pending {
            PendingDevice::FlushOnly => match dev.flush() {
                Err(SinkError::Rebind(reason)) => self.rebind_device(shared, reason),
                Err(SinkError::Lost(reason)) => record_lost(shared, reason),
                Ok(()) | Err(SinkError::Underrun) => finish_step(shared, |g| {
                    apply_event(g, sample_rate, Event::DeviceFlushed)
                }),
            },
            PendingDevice::PauseRewind { .. } => {
                let lat_res = dev.latency_frames();
                let flush_res = match &lat_res {
                    Err(SinkError::Lost(_) | SinkError::Rebind(_)) => Ok(()),
                    _ => dev.flush(),
                };
                let latency = match (lat_res, flush_res) {
                    (Err(SinkError::Rebind(reason)), _) | (_, Err(SinkError::Rebind(reason))) => {
                        return self.rebind_device(shared, reason);
                    }
                    (Err(SinkError::Lost(reason)), _) | (_, Err(SinkError::Lost(reason))) => {
                        return record_lost(shared, reason);
                    }
                    (Ok(latency), _) => latency,
                    (Err(SinkError::Underrun), _) => 0,
                };
                finish_step(shared, |g| {
                    let outcome = apply_event(g, sample_rate, Event::PauseFlushed { latency });
                    if pull_mode {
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

fn apply_sink_error(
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
fn record_accepted_before_rebind(
    g: &mut Inner,
    sample_rate: u32,
    accepted: usize,
    now: Instant,
    pull_mode: bool,
) {
    let _ = apply_event(
        &mut *g,
        sample_rate,
        Event::WroteWhilePaused {
            frames: accepted as u64,
        },
    );
    let prev_latency = g.phase.latency_at(now, sample_rate);
    let _ = apply_event(
        &mut *g,
        sample_rate,
        Event::Wrote {
            frames: accepted as u64,
            latency: prev_latency.saturating_add(accepted as u64),
            now,
        },
    );
    if pull_mode {
        g.render.commit(accepted);
    }
}

fn record_underrun(shared: &Shared, flush_seq: u64, pull_mode: bool) -> Work {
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

fn record_lost(shared: &Shared, reason: String) -> Work {
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let tell_waker = {
        let mut g = shared.lock_inner();
        apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now }).tell_waker
    };
    shared.tell_if(tell_waker);
    Work::Exit
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_worker(
    weak: std::sync::Weak<Shared>,
    inner: Arc<Mutex<Inner>>,
    condvar: Arc<Condvar>,
    mut driver: DriverState,
    pull_mode: bool,
) {
    driver.shared_weak = Some(weak.clone());
    loop {
        let action = {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            driver.step_once(&shared)
        };
        let wait_delay = match action {
            Work::Wait(delay) => Some(delay),
            Work::Park => None,
            Work::Exit => return,
            Work::Again | Work::Device(_) | Work::Resume
            | Work::Write { .. } | Work::Pull { .. } | Work::Poll { .. } => continue,
        };
        let g = crate::lock::lock(&inner);
        if g.stop || g.phase.is_lost() {
            return;
        }
        if g.phase.pending_device().is_some() || g.resume_requested {
            continue;
        }
        if let Some(delay) = wait_delay {
            drop(
                condvar
                    .wait_timeout(g, delay)
                    .unwrap_or_else(PoisonError::into_inner),
            );
            continue;
        }
        let still_idle = match g.phase {
            Phase::Paused { .. } | Phase::Ended { .. } => true,
            Phase::Playing {
                started, underrun, ..
            } => !pull_mode && g.buffer.is_empty() && (!started || underrun),
            Phase::Draining { .. } => false,
            Phase::DeviceLost { .. } => return,
        };
        if still_idle {
            drop(condvar.wait(g).unwrap_or_else(PoisonError::into_inner));
        }
    }
}
