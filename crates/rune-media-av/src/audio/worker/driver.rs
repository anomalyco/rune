//! Device stepping loop, push/pull quantum submission, and background worker thread parking
//! driven by [`super::Shared`].

use super::super::machine::{Event, PendingDevice, Phase};
use super::super::render::{encode_rendered_f32, pull_idle_pace};
use super::super::{ReopenFn, ReopenSpec, SinkDevice, SinkError, SinkWaker};
#[cfg(not(target_arch = "wasm32"))]
use super::Inner;
use super::device::{
    apply_sink_error, record_accepted_before_rebind, record_lost, record_underrun,
};
use super::{Shared, StepOutcome, apply_event};
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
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

    pub(super) fn resize(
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

/// Worker-owned device handle, reopener metadata, wake handle, and scratch buffers (held on the
/// worker stack on native targets and inside `Shared::inline` on `wasm32`).
pub(super) struct DriverState {
    pub(super) device: Option<Box<dyn SinkDevice>>,
    pub(super) reopen: Option<ReopenFn>,
    pub(super) reopen_spec: ReopenSpec,
    pub(super) buffers: WorkerBuffers,
    pub(super) sink_waker: SinkWaker,
    #[cfg(not(target_arch = "wasm32"))]
    shared_weak: Option<std::sync::Weak<Shared>>,
}

pub(super) enum Work {
    Device(PendingDevice),
    Resume,
    Interrupted,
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
    pub(super) fn wait(delay: Duration) -> Self {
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
        mut device: Box<dyn SinkDevice>,
        reopen: Option<ReopenFn>,
        reopen_spec: ReopenSpec,
        buffers: WorkerBuffers,
        sink_waker: SinkWaker,
    ) -> Self {
        device.set_waker(sink_waker.clone());
        Self {
            device: Some(device),
            reopen,
            reopen_spec,
            buffers,
            sink_waker,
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
        let sink_waker = SinkWaker::new(
            Arc::new(AtomicBool::new(false)),
            Arc::downgrade(&shared.inner),
            Arc::downgrade(&shared.condvar),
        );
        Self::new(device, reopen, reopen_spec, buffers, sink_waker)
    }

    pub(super) fn handles_closed(&self, shared: &Shared) -> bool {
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
        if self.device.is_none() || self.handles_closed(shared) {
            return Work::Exit;
        }
        if self.sink_waker.take_pending()
            && let Some(work) = self.check_woken_status(shared)
        {
            return work;
        }
        match self.next_work(shared) {
            Work::Device(pending) => self.handle_pending_device(shared, pending),
            Work::Resume => self.handle_resume(shared),
            Work::Interrupted => self.handle_interrupted(shared),
            Work::Write { frames, flush_seq } => self.write_quantum(shared, frames, flush_seq),
            Work::Pull { flush_seq } => self.pull_quantum(shared, flush_seq),
            Work::Poll { draining } => self.poll_empty(shared, draining),
            work => work,
        }
    }

    fn check_woken_status(&mut self, shared: &Shared) -> Option<Work> {
        let dev = self.device.as_deref_mut()?;
        if dev.is_interrupted() {
            return None;
        }
        match dev.poll_status() {
            Ok(()) | Err(SinkError::Underrun) => None,
            Err(SinkError::Rebind(reason)) => {
                if self.reopen_spec.device_id.is_none()
                    && matches!(shared.lock_inner().phase, Phase::Ended { .. })
                {
                    return None;
                }
                Some(self.rebind_device(shared, reason))
            }
            Err(SinkError::Lost(reason)) => Some(record_lost(shared, reason)),
        }
    }

    fn next_work(&mut self, shared: &Shared) -> Work {
        let interrupted = self.device.as_deref().is_some_and(SinkDevice::is_interrupted);
        let interrupted_now = interrupted.then(|| (shared.clock)());
        let q_frames = shared.quantum_frames();
        let pull_mode = shared.is_pull_mode();
        let sample_rate = shared.sample_rate();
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
            if matches!(
                g.phase,
                Phase::Playing { .. } | Phase::Draining { .. } | Phase::Interrupted { .. }
            ) {
                return Work::Resume;
            }
        }
        if let Some(now) = interrupted_now
            && matches!(g.phase, Phase::Playing { .. } | Phase::Draining { .. })
        {
            let outcome = apply_event(&mut g, sample_rate, Event::Interrupted { now });
            drop(g);
            shared.tell_if(outcome.tell_waker);
            return Work::Interrupted;
        }
        let (draining, idle_park) = match g.phase {
            Phase::Paused { .. } | Phase::Ended { .. } => return Work::Park,
            Phase::Interrupted { .. } => return Work::Interrupted,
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
            Ok(Some(0)) => {
                if dev.is_interrupted() {
                    return self.record_interrupted(shared);
                }
                return Work::wait(dev.pace().max(Duration::from_millis(1)));
            }
            Ok(Some(avail)) => avail.min(q_frames),
            Ok(None) => q_frames,
            Err(SinkError::Underrun) => return record_underrun(shared, flush_seq, true),
            Err(SinkError::Rebind(reason)) => return self.rebind_device(shared, reason),
            Err(SinkError::Lost(reason)) => return record_lost(shared, reason),
        };

        let output_timing = dev.next_presentation_timing();
        let sample_rate = shared.sample_rate();
        let channels = shared.channels();
        let frame_bytes = shared.frame_bytes();
        let (info, volume, muted, started, drain_remaining) = {
            let now = (shared.clock)();
            let mut g = shared.lock_inner();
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
            let drain_remaining = g.render.remaining_before_drain();
            if drain_remaining == Some(0) {
                let outcome = apply_event(&mut g, sample_rate, Event::Finish { now, has_buffered: false });
                drop(g);
                shared.tell_if(outcome.tell_waker);
                return Work::Again;
            }
            let latency = g.phase.latency_at(now, sample_rate);
            (
                g.render.info(sample_rate, channels, latency).with_timing(output_timing),
                g.volume,
                g.muted,
                started,
                drain_remaining,
            )
        };

        let ch = usize::from(channels);
        let max_frames = match drain_remaining {
            Some(rem) => max_frames.min(rem.min(usize::MAX as u64) as usize),
            None => max_frames,
        };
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
                if matches!(g.phase, Phase::Interrupted { .. }) {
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
            if self.device.as_deref().is_some_and(SinkDevice::is_interrupted) {
                return self.record_interrupted(shared);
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
    /// interruptions, underruns, and device loss uniformly for both push and pull modes.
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
        let interrupted = dev.is_interrupted();
        let latency_res = if write_res.is_ok() && !(interrupted && matches!(write_res, Ok(0))) {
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
                let (tell_waker, has_pending, lost, is_interrupted) = {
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
                    let tell_waker = if interrupted
                        && matches!(g.phase, Phase::Playing { .. } | Phase::Draining { .. })
                    {
                        apply_event(&mut g, sample_rate, Event::Interrupted { now })
                            .tell_waker
                            .or(outcome.tell_waker)
                    } else {
                        outcome.tell_waker
                    };
                    (
                        tell_waker,
                        g.phase.pending_device().is_some(),
                        g.phase.is_lost(),
                        g.phase.is_interrupted(),
                    )
                };
                shared.tell_if(tell_waker);
                if lost {
                    Work::Exit
                } else if has_pending {
                    Work::Again
                } else if is_interrupted {
                    self.handle_interrupted(shared)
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
            Work::Again
            | Work::Device(_)
            | Work::Resume
            | Work::Interrupted
            | Work::Write { .. }
            | Work::Pull { .. }
            | Work::Poll { .. } => continue,
        };
        let g = crate::lock::lock(&inner);
        if g.stop || g.phase.is_lost() {
            return;
        }
        if g.phase.pending_device().is_some()
            || g.resume_requested
            || driver.sink_waker.is_pending()
        {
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
            Phase::Paused { .. } | Phase::Ended { .. } | Phase::Interrupted { .. } => true,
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
