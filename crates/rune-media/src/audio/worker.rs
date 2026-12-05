//! Background device driver (native detached worker thread on `Condvar`, inline clock-driven step
//! on `wasm32`) bridging [`AudioOutput`](super::AudioOutput), [`PcmBuffer`](super::buffer::PcmBuffer),
//! [`RenderState`](super::render::RenderState), [`machine::step`](super::machine::step), and
//! [`SinkDevice`](super::SinkDevice).
//!
//! `Drop` is strictly non-blocking: it marks shutdown, wakes the worker `Condvar`, and returns
//! without joining so the UI thread never stalls on OS audio driver teardown.

use super::buffer::{PcmBuffer, bounded_capacity_frames};
use super::machine::{Effect, Event, PendingDevice, Phase, step};
use super::render::{RenderState, encode_rendered_f32, pull_idle_pace, resolve_quantum_frames};
use super::{
    AudioBackend, AudioEvent, AudioOutputError, AudioPushError, AudioRenderCallback, ClockFn,
    DRAIN_POLL_INTERVAL, MAX_CHANNELS, MAX_EVENTS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE,
    ReopenFn, ReopenSpec, SampleFormat, SinkDevice, SinkError, ValidatedSpec,
};
use crate::video::WakerSlot;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;

/// Maximum time [`AudioOutput::open`](super::AudioOutput::open) waits for the worker thread to
/// open the native OS audio backend and report its negotiated format.
#[cfg(not(target_arch = "wasm32"))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Inner {
    pub(super) phase: Phase,
    pub(super) buffer: PcmBuffer,
    pub(super) render: RenderState,
    pub(super) volume: f32,
    pub(super) muted: bool,
    /// Monotonic counter incremented on every `flush()` so an in-flight `device.write` started
    /// before the flush does not commit stale samples into the cleared buffer or render cursor.
    pub(super) flush_seq: u64,
    pub(super) events: VecDeque<AudioEvent>,
    pub(super) event_generation: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) stop: bool,
}

impl Inner {
    pub(super) fn push_event(&mut self, event: AudioEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
        self.event_generation = self.event_generation.wrapping_add(1).max(1);
    }
}

/// Pre-allocated worker scratch storage (zero steady-state heap allocations; resized only when a
/// default-device handoff changes the negotiated stream format).
struct WorkerBuffers {
    scratch: Box<[u8]>,
    render: Box<[f32]>,
}

impl WorkerBuffers {
    fn new(quantum_frames: usize, frame_bytes: usize, channels: u16, pull_mode: bool) -> Self {
        let scratch = vec![0u8; quantum_frames.saturating_mul(frame_bytes)].into_boxed_slice();
        let render = if pull_mode {
            vec![0.0f32; quantum_frames.saturating_mul(usize::from(channels))].into_boxed_slice()
        } else {
            Box::new([])
        };
        Self { scratch, render }
    }

    fn resize(&mut self, quantum_frames: usize, frame_bytes: usize, channels: u16, pull_mode: bool) {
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

#[cfg(target_arch = "wasm32")]
struct InlineDriver {
    device: Option<Box<dyn SinkDevice>>,
    reopen: Option<ReopenFn>,
    reopen_spec: ReopenSpec,
    buffers: WorkerBuffers,
}

pub(super) struct Shared {
    pub(super) format: SampleFormat,
    pub(super) backend: AudioBackend,
    buffer_duration: Duration,
    target_latency: Option<Duration>,
    negotiate_format: bool,
    sample_rate: AtomicU32,
    channels: AtomicU16,
    frame_bytes: AtomicUsize,
    capacity_frames: AtomicUsize,
    quantum_frames: AtomicUsize,
    render_callback: Option<AudioRenderCallback>,
    pub(super) clock: ClockFn,
    pub(super) inner: Arc<Mutex<Inner>>,
    pub(super) waker: WakerSlot,
    stopped: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    condvar: Arc<Condvar>,
    #[cfg(target_arch = "wasm32")]
    inline: Mutex<InlineDriver>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Shared {
    fn drop(&mut self) {
        // Non-blocking teardown: signal stop and wake the worker thread without calling `join()`.
        // The worker drops its `SinkDevice` cleanly off the caller / UI thread.
        self.stopped.store(true, Ordering::Release);
        {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            g.stop = true;
        }
        self.condvar.notify_all();
    }
}

pub(super) struct StepOutcome {
    pub(super) wake_worker: bool,
    pub(super) tell_waker: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
type WorkerInit = (std::sync::Weak<Shared>, Arc<Mutex<Inner>>, Arc<Condvar>);

impl Shared {
    pub(super) fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Acquire)
    }

    pub(super) fn channels(&self) -> u16 {
        self.channels.load(Ordering::Acquire)
    }

    pub(super) fn frame_bytes(&self) -> usize {
        self.frame_bytes.load(Ordering::Acquire)
    }

    pub(super) fn capacity_frames(&self) -> usize {
        self.capacity_frames.load(Ordering::Acquire)
    }

    pub(super) fn quantum_frames(&self) -> usize {
        self.quantum_frames.load(Ordering::Acquire)
    }

    pub(super) fn is_pull_mode(&self) -> bool {
        self.render_callback.is_some()
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn build_inner(
        spec: &ValidatedSpec,
        sample_rate: u32,
        channels: u16,
    ) -> (Inner, usize, usize, usize) {
        let pull_mode = spec.render.is_some();
        let frame_bytes = spec.format.bytes_per_sample() * usize::from(channels);
        let capacity_frames = if pull_mode {
            0
        } else {
            bounded_capacity_frames(sample_rate, frame_bytes, spec.buffer_duration)
        };
        let q_frames = resolve_quantum_frames(sample_rate, pull_mode, spec.target_latency);
        let buffer = if pull_mode {
            PcmBuffer::empty(spec.format, channels)
        } else {
            PcmBuffer::new(spec.format, sample_rate, channels, capacity_frames)
        };
        let inner = Inner {
            phase: Phase::default(),
            buffer,
            render: RenderState::default(),
            volume: spec.volume,
            muted: spec.muted,
            flush_seq: 0,
            events: VecDeque::new(),
            event_generation: 0,
            #[cfg(not(target_arch = "wasm32"))]
            stop: false,
        };
        (inner, frame_bytes, capacity_frames, q_frames)
    }

    pub(super) fn new_with_device(
        spec: ValidatedSpec,
        device: Box<dyn SinkDevice>,
        reopen: Option<ReopenFn>,
        clock: ClockFn,
    ) -> Result<Arc<Self>, AudioOutputError> {
        let backend = device.backend();
        let sample_rate = spec.sample_rate;
        let channels = spec.channels;
        let pull_mode = spec.render.is_some();
        let reopen_spec = spec.reopen_spec();
        let (inner, frame_bytes, capacity_frames, q_frames) =
            Self::build_inner(&spec, sample_rate, channels);
        let waker = WakerSlot::default();
        if let Some(w) = spec.waker {
            waker.set(w);
        }
        let stopped = Arc::new(AtomicBool::new(false));

        #[cfg(target_arch = "wasm32")]
        {
            let buffers = WorkerBuffers::new(q_frames, frame_bytes, channels, pull_mode);
            Ok(Arc::new(Self {
                format: spec.format,
                backend,
                buffer_duration: spec.buffer_duration,
                target_latency: spec.target_latency,
                negotiate_format: spec.negotiate_format,
                sample_rate: AtomicU32::new(sample_rate),
                channels: AtomicU16::new(channels),
                frame_bytes: AtomicUsize::new(frame_bytes),
                capacity_frames: AtomicUsize::new(capacity_frames),
                quantum_frames: AtomicUsize::new(q_frames),
                render_callback: spec.render,
                clock,
                inner: Arc::new(Mutex::new(inner)),
                waker,
                stopped,
                inline: Mutex::new(InlineDriver {
                    device: Some(device),
                    reopen,
                    reopen_spec,
                    buffers,
                }),
            }))
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let shared = Arc::new(Self {
                format: spec.format,
                backend,
                buffer_duration: spec.buffer_duration,
                target_latency: spec.target_latency,
                negotiate_format: spec.negotiate_format,
                sample_rate: AtomicU32::new(sample_rate),
                channels: AtomicU16::new(channels),
                frame_bytes: AtomicUsize::new(frame_bytes),
                capacity_frames: AtomicUsize::new(capacity_frames),
                quantum_frames: AtomicUsize::new(q_frames),
                render_callback: spec.render,
                clock,
                inner: Arc::new(Mutex::new(inner)),
                waker,
                stopped,
                condvar: Arc::new(Condvar::new()),
            });
            let worker_shared = Arc::downgrade(&shared);
            let worker_inner = shared.inner.clone();
            let worker_condvar = shared.condvar.clone();
            let buffers = WorkerBuffers::new(q_frames, frame_bytes, channels, pull_mode);
            drop(
                std::thread::Builder::new()
                    .name("rune-audio-output".into())
                    .spawn(move || {
                        run_worker(
                            worker_shared,
                            worker_inner,
                            worker_condvar,
                            device,
                            reopen,
                            reopen_spec,
                            buffers,
                            pull_mode,
                        );
                    })
                    .map_err(|e| {
                        AudioOutputError::OpenFailed(format!("couldn't spawn audio worker: {e}"))
                    })?,
            );
            Ok(shared)
        }
    }

    /// Opens the OS backend directly on the dedicated audio worker thread (so COM MTA on Windows
    /// never touches the caller's UI thread), adopts its negotiated `(sample_rate, channels)`, and
    /// retains `opener` for transparent default-device rebinding.
    pub(super) fn new_from_opener(
        spec: ValidatedSpec,
        opener: ReopenFn,
        clock: ClockFn,
    ) -> Result<Arc<Self>, AudioOutputError> {
        #[cfg(target_arch = "wasm32")]
        {
            let reopen_spec = spec.reopen_spec();
            let opened = opener(&reopen_spec)?;
            let mut adjusted = spec;
            if adjusted.negotiate_format {
                adjusted.sample_rate = clamp_rate(opened.sample_rate, adjusted.sample_rate);
                adjusted.channels = clamp_channels(opened.channels, adjusted.channels);
            }
            Self::new_with_device(adjusted, opened.device, Some(opener), clock)
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::mpsc;
            let reopen_spec = spec.reopen_spec();
            let thread_spec = reopen_spec.clone();
            let thread_opener = opener.clone();
            let pull_mode = spec.render.is_some();
            let (ready_tx, ready_rx) =
                mpsc::sync_channel::<Result<(AudioBackend, u32, u16), AudioOutputError>>(1);
            let (init_tx, init_rx) = mpsc::sync_channel::<WorkerInit>(1);

            drop(
                std::thread::Builder::new()
                    .name("rune-audio-output".into())
                    .spawn(move || {
                        #[cfg(target_os = "windows")]
                        let _com = match super::windows::ComGuard::init() {
                            Ok(guard) => guard,
                            Err(err) => {
                                ready_tx.send(Err(err)).ok();
                                return;
                            }
                        };
                        let opened = match thread_opener(&thread_spec) {
                            Ok(o) => o,
                            Err(err) => {
                                ready_tx.send(Err(err)).ok();
                                return;
                            }
                        };
                        let meta = (opened.device.backend(), opened.sample_rate, opened.channels);
                        if ready_tx.send(Ok(meta)).is_err() {
                            return;
                        }
                        let Ok((weak, inner, condvar)) = init_rx.recv() else {
                            return;
                        };
                        let Some(shared) = weak.upgrade() else {
                            return;
                        };
                        let buffers = WorkerBuffers::new(
                            shared.quantum_frames(),
                            shared.frame_bytes(),
                            shared.channels(),
                            pull_mode,
                        );
                        drop(shared);
                        run_worker(
                            weak,
                            inner,
                            condvar,
                            opened.device,
                            Some(thread_opener),
                            thread_spec,
                            buffers,
                            pull_mode,
                        );
                    })
                    .map_err(|e| {
                        AudioOutputError::OpenFailed(format!("couldn't spawn audio worker: {e}"))
                    })?,
            );

            let (backend, raw_rate, raw_channels) = match ready_rx.recv_timeout(OPEN_TIMEOUT) {
                Ok(res) => res?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(AudioOutputError::OpenFailed(
                        "opening audio output timed out".to_owned(),
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(AudioOutputError::OpenFailed(
                        "audio output worker stopped during open".to_owned(),
                    ));
                }
            };
            let sample_rate = if spec.negotiate_format {
                clamp_rate(raw_rate, spec.sample_rate)
            } else {
                spec.sample_rate
            };
            let channels = if spec.negotiate_format {
                clamp_channels(raw_channels, spec.channels)
            } else {
                spec.channels
            };
            let (inner, frame_bytes, capacity_frames, q_frames) =
                Self::build_inner(&spec, sample_rate, channels);
            let waker = WakerSlot::default();
            if let Some(w) = spec.waker {
                waker.set(w);
            }
            let shared = Arc::new(Self {
                format: spec.format,
                backend,
                buffer_duration: spec.buffer_duration,
                target_latency: spec.target_latency,
                negotiate_format: spec.negotiate_format,
                sample_rate: AtomicU32::new(sample_rate),
                channels: AtomicU16::new(channels),
                frame_bytes: AtomicUsize::new(frame_bytes),
                capacity_frames: AtomicUsize::new(capacity_frames),
                quantum_frames: AtomicUsize::new(q_frames),
                render_callback: spec.render,
                clock,
                inner: Arc::new(Mutex::new(inner)),
                waker,
                stopped: Arc::new(AtomicBool::new(false)),
                condvar: Arc::new(Condvar::new()),
            });
            init_tx
                .send((Arc::downgrade(&shared), shared.inner.clone(), shared.condvar.clone()))
                .map_err(|_| {
                    AudioOutputError::OpenFailed(
                        "audio output worker stopped before start".to_owned(),
                    )
                })?;
            Ok(shared)
        }
    }

    pub(super) fn push_with(
        &self,
        check: impl FnOnce() -> Result<(), AudioPushError>,
        push: impl FnOnce(&mut PcmBuffer) -> Result<usize, AudioPushError>,
    ) -> Result<usize, AudioPushError> {
        if self.is_pull_mode() {
            return Err(AudioPushError::PullMode);
        }
        self.sync_inline();
        check()?;
        let rate = self.sample_rate();
        let (result, wake_worker) = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if g.phase.is_lost() {
                return Err(AudioPushError::DeviceLost);
            }
            if g.phase.rejects_push_draining() {
                return Err(AudioPushError::Draining);
            }
            let accepted = push(&mut g.buffer)?;
            let wake = if accepted > 0 {
                apply_event(&mut g, rate, Event::Pushed).wake_worker
            } else {
                false
            };
            (Ok(accepted), wake)
        };
        if wake_worker {
            self.notify_worker();
        }
        self.sync_inline();
        result
    }

    /// Transitions a pull-mode stream to draining/ended from inside its own render callback
    /// without re-entering `sync_inline` (safe on both native worker threads and `wasm32`).
    pub(crate) fn finish_from_callback(&self) {
        let now = (self.clock)();
        let rate = self.sample_rate();
        let outcome = {
            let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let has_buffered = !self.is_pull_mode() && !g.buffer.is_empty();
            apply_event(&mut g, rate, Event::Finish { now, has_buffered })
        };
        self.finish_outcome(outcome);
    }

    pub(super) fn finish_outcome(&self, outcome: StepOutcome) {
        if outcome.wake_worker {
            self.notify_worker();
        }
        if let Some(gen_id) = outcome.tell_waker {
            self.waker.tell(gen_id);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn notify_worker(&self) {
        self.condvar.notify_all();
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn notify_worker(&self) {}

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_inline(&self) {}

    #[cfg(target_arch = "wasm32")]
    pub(super) fn sync_inline(&self) {
        let mut driver = self.inline.lock().unwrap_or_else(PoisonError::into_inner);
        let InlineDriver { device, reopen, reopen_spec, buffers } = &mut *driver;
        for _ in 0..64 {
            match step_device_once(self, device, reopen.as_ref(), reopen_spec, buffers) {
                Work::Again => {}
                Work::Device(_) | Work::Write { .. } | Work::Pull { .. } | Work::Poll { .. } => {}
                Work::Wait | Work::Park | Work::Exit => break,
            }
        }
    }
}

fn clamp_rate(candidate: u32, fallback: u32) -> u32 {
    if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&candidate) {
        candidate
    } else {
        fallback
    }
}

fn clamp_channels(candidate: u16, fallback: u16) -> u16 {
    if (MIN_CHANNELS..=MAX_CHANNELS).contains(&candidate) {
        candidate
    } else if candidate > MAX_CHANNELS {
        MAX_CHANNELS
    } else {
        fallback
    }
}

pub(super) fn apply_event(g: &mut Inner, sample_rate: u32, event: Event) -> StepOutcome {
    let mut wake_worker = false;
    let mut tell_waker = None;
    for effect in step(&mut g.phase, sample_rate, event) {
        match effect {
            Effect::WakeWorker => wake_worker = true,
            Effect::ClearBuffer => {
                g.buffer.clear();
                g.render.reset();
            }
            Effect::RewindTail(unheard) => {
                let _ = g.buffer.rewind_tail(unheard);
            }
            Effect::Emit(audio_event) => {
                g.push_event(audio_event);
                tell_waker = Some(g.event_generation);
            }
        }
    }
    StepOutcome { wake_worker, tell_waker }
}

enum Work {
    Device(PendingDevice),
    Write { frames: usize, flush_seq: u64 },
    Pull { flush_seq: u64 },
    Poll { draining: bool },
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

fn step_device_once(
    shared: &Shared,
    device: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
) -> Work {
    if device.is_none() {
        return Work::Exit;
    }
    match next_work(shared, &mut buffers.scratch) {
        Work::Device(pending) => handle_pending_device(shared, device, reopen, reopen_spec, buffers, pending),
        Work::Write { frames, flush_seq } => {
            write_quantum(shared, device, reopen, reopen_spec, buffers, frames, flush_seq)
        }
        Work::Pull { flush_seq } => pull_quantum(shared, device, reopen, reopen_spec, buffers, flush_seq),
        Work::Poll { draining } => poll_empty(shared, device, reopen, reopen_spec, buffers, draining),
        work => work,
    }
}

fn next_work(shared: &Shared, scratch: &mut [u8]) -> Work {
    let q_frames = shared.quantum_frames();
    let pull_mode = shared.is_pull_mode();
    let g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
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
    match g.phase {
        Phase::Paused { .. } | Phase::Ended { .. } => Work::Park,
        Phase::DeviceLost { .. } => Work::Exit,
        Phase::Playing { started, underrun, .. } => {
            if pull_mode {
                return Work::Pull { flush_seq: g.flush_seq };
            }
            let frames = g.buffer.peek_scaled(q_frames, g.volume, g.muted, scratch);
            if frames > 0 {
                Work::Write { frames, flush_seq: g.flush_seq }
            } else if !started || underrun {
                Work::Park
            } else {
                Work::Poll { draining: false }
            }
        }
        Phase::Draining { .. } => {
            if pull_mode {
                return Work::Poll { draining: true };
            }
            let frames = g.buffer.peek_scaled(q_frames, g.volume, g.muted, scratch);
            if frames > 0 {
                Work::Write { frames, flush_seq: g.flush_seq }
            } else {
                Work::Poll { draining: true }
            }
        }
    }
}

fn pull_quantum(
    shared: &Shared,
    device_slot: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
    flush_seq: u64,
) -> Work {
    let Some(cb) = shared.render_callback.as_ref() else {
        return Work::Park;
    };
    if shared.is_stopped() {
        return Work::Exit;
    }
    let Some(dev) = device_slot.as_deref_mut() else {
        return Work::Exit;
    };
    let q_frames = shared.quantum_frames();
    let max_frames = match dev.available_frames() {
        Ok(Some(0)) => return Work::wait(dev.pace().max(Duration::from_millis(1))),
        Ok(Some(avail)) => avail.min(q_frames),
        Ok(None) => q_frames,
        Err(SinkError::Underrun) => return record_underrun(shared, flush_seq, true),
        Err(SinkError::Rebind(reason)) => {
            return rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason);
        }
        Err(SinkError::Lost(reason)) => return record_lost(shared, reason),
    };

    let sample_rate = shared.sample_rate();
    let channels = shared.channels();
    let frame_bytes = shared.frame_bytes();
    let (info, volume, muted, started) = {
        let now = (shared.clock)();
        let g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(not(target_arch = "wasm32"))]
        if g.stop {
            return Work::Exit;
        }
        if g.phase.is_lost() {
            return Work::Exit;
        }
        let Phase::Playing { started, pending: None, .. } = g.phase else {
            return Work::Again;
        };
        if g.flush_seq != flush_seq {
            return Work::Again;
        }
        let latency = g.phase.latency_at(now, sample_rate);
        (g.render.info(sample_rate, channels, latency), g.volume, g.muted, started)
    };

    let ch = usize::from(channels);
    let sample_count = max_frames.saturating_mul(ch).min(buffers.render.len());
    let capped_frames = sample_count / ch.max(1);
    if capped_frames == 0 {
        return Work::wait(Duration::from_millis(1));
    }
    let out_slice = &mut buffers.render[..capped_frames * ch];
    out_slice.fill(0.0);
    let rendered = catch_unwind(AssertUnwindSafe(|| cb(out_slice, info)))
        .unwrap_or(0)
        .min(capped_frames);

    if shared.is_stopped() {
        return Work::Exit;
    }

    if rendered == 0 {
        let (is_draining, is_ended) = {
            let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if g.flush_seq == flush_seq && g.phase.pending_device().is_none() {
                g.render.commit(0);
            }
            (
                matches!(g.phase, Phase::Draining { .. }),
                matches!(g.phase, Phase::Ended { .. }),
            )
        };
        if is_ended {
            return Work::Park;
        }
        if started || is_draining {
            let poll = poll_empty(shared, device_slot, reopen, reopen_spec, buffers, is_draining);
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
        &buffers.render[..rendered_samples],
        volume,
        muted,
        &mut buffers.scratch[..rendered_bytes],
    );

    let Some(dev) = device_slot.as_deref_mut() else {
        return Work::Exit;
    };
    let write_res = dev.write(&buffers.scratch[..rendered_bytes]);
    let latency_res = if write_res.is_ok() { Some(dev.latency_frames()) } else { None };
    let pace = dev.pace();
    let now = (shared.clock)();

    match write_res {
        Ok(accepted) => {
            let accepted = accepted.min(rendered);
            if let Some(Err(SinkError::Rebind(reason))) = latency_res {
                let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if g.flush_seq == flush_seq && accepted > 0 {
                    record_accepted_before_rebind(&mut g, sample_rate, accepted, now, true);
                }
                drop(g);
                return rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason);
            }
            let (outcome, has_pending, lost) = {
                let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
                let outcome = if g.flush_seq == flush_seq {
                    if accepted > 0 {
                        drop(apply_event(
                            &mut g,
                            sample_rate,
                            Event::WroteWhilePaused { frames: accepted as u64 },
                        ));
                    }
                    if g.phase.pending_device().is_none() && matches!(g.phase, Phase::Playing { .. }) {
                        g.render.commit(accepted);
                    }
                    match latency_res {
                        Some(Ok(latency)) => apply_event(
                            &mut g,
                            sample_rate,
                            Event::Wrote { frames: accepted as u64, latency, now },
                        ),
                        Some(Err(SinkError::Underrun)) => {
                            g.render.mark_underrun();
                            apply_event(&mut g, sample_rate, Event::DeviceUnderrun { now })
                        }
                        Some(Err(SinkError::Lost(reason))) => {
                            apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now })
                        }
                        Some(Err(SinkError::Rebind(_))) | None => {
                            StepOutcome { wake_worker: false, tell_waker: None }
                        }
                    }
                } else {
                    StepOutcome { wake_worker: false, tell_waker: None }
                };
                (outcome, g.phase.pending_device().is_some(), g.phase.is_lost())
            };
            if let Some(gen_id) = outcome.tell_waker {
                shared.waker.tell(gen_id);
            }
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
        Err(SinkError::Underrun) => record_underrun(shared, flush_seq, true),
        Err(SinkError::Rebind(reason)) => {
            rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason)
        }
        Err(SinkError::Lost(reason)) => record_lost(shared, reason),
    }
}

fn write_quantum(
    shared: &Shared,
    device_slot: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
    frames: usize,
    flush_seq: u64,
) -> Work {
    let sample_rate = shared.sample_rate();
    let bytes = frames * shared.frame_bytes();
    let Some(dev) = device_slot.as_deref_mut() else {
        return Work::Exit;
    };
    let write_res = dev.write(&buffers.scratch[..bytes]);
    let latency_res = if write_res.is_ok() { Some(dev.latency_frames()) } else { None };
    let pace = dev.pace();
    let now = (shared.clock)();

    match write_res {
        Ok(accepted) => {
            let accepted = accepted.min(frames);
            if let Some(Err(SinkError::Rebind(reason))) = latency_res {
                let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
                if g.flush_seq == flush_seq && accepted > 0 {
                    g.buffer.commit_read(accepted);
                    record_accepted_before_rebind(&mut g, sample_rate, accepted, now, false);
                }
                drop(g);
                return rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason);
            }
            let (outcome, has_pending, lost) = {
                let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
                let outcome = if g.flush_seq == flush_seq {
                    if accepted > 0 {
                        g.buffer.commit_read(accepted);
                        drop(apply_event(
                            &mut g,
                            sample_rate,
                            Event::WroteWhilePaused { frames: accepted as u64 },
                        ));
                    }
                    match latency_res {
                        Some(Ok(latency)) => apply_event(
                            &mut g,
                            sample_rate,
                            Event::Wrote { frames: accepted as u64, latency, now },
                        ),
                        Some(Err(SinkError::Underrun)) => {
                            apply_event(&mut g, sample_rate, Event::DeviceUnderrun { now })
                        }
                        Some(Err(SinkError::Lost(reason))) => {
                            apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now })
                        }
                        Some(Err(SinkError::Rebind(_))) | None => {
                            StepOutcome { wake_worker: false, tell_waker: None }
                        }
                    }
                } else {
                    StepOutcome { wake_worker: false, tell_waker: None }
                };
                (outcome, g.phase.pending_device().is_some(), g.phase.is_lost())
            };
            if let Some(gen_id) = outcome.tell_waker {
                shared.waker.tell(gen_id);
            }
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
        Err(SinkError::Underrun) => record_underrun(shared, flush_seq, false),
        Err(SinkError::Rebind(reason)) => {
            rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason)
        }
        Err(SinkError::Lost(reason)) => record_lost(shared, reason),
    }
}

/// Records `accepted` frames right before a `Rebind` error on `latency_frames()` without claiming
/// those freshly accepted frames were already heard (so rewind/rollback covers them cleanly).
fn record_accepted_before_rebind(
    g: &mut Inner,
    sample_rate: u32,
    accepted: usize,
    now: rune_core::time::Instant,
    pull_mode: bool,
) {
    drop(apply_event(&mut *g, sample_rate, Event::WroteWhilePaused { frames: accepted as u64 }));
    let prev_latency = g.phase.latency_at(now, sample_rate);
    drop(apply_event(
        &mut *g,
        sample_rate,
        Event::Wrote {
            frames: accepted as u64,
            latency: prev_latency.saturating_add(accepted as u64),
            now,
        },
    ));
    if pull_mode {
        g.render.commit(accepted);
    }
}

fn record_underrun(shared: &Shared, flush_seq: u64, pull_mode: bool) -> Work {
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let tell_waker = {
        let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.flush_seq == flush_seq {
            if pull_mode {
                g.render.mark_underrun();
            }
            apply_event(&mut g, sample_rate, Event::DeviceUnderrun { now }).tell_waker
        } else {
            None
        }
    };
    if let Some(gen_id) = tell_waker {
        shared.waker.tell(gen_id);
    }
    Work::Again
}

fn record_lost(shared: &Shared, reason: String) -> Work {
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let tell_waker = {
        let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now }).tell_waker
    };
    if let Some(gen_id) = tell_waker {
        shared.waker.tell(gen_id);
    }
    Work::Exit
}

fn rebind_device(
    shared: &Shared,
    device_slot: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
    reason: String,
) -> Work {
    // Release the invalidated device before opening the new default endpoint.
    *device_slot = None;
    let Some(opener) = reopen else {
        return record_lost(shared, reason);
    };
    let opened = match opener(reopen_spec) {
        Ok(o) => o,
        Err(err) => {
            return record_lost(shared, format!("{reason}; rebind failed: {err}"));
        }
    };
    let old_rate = shared.sample_rate();
    let old_channels = shared.channels();
    let new_rate = if shared.negotiate_format {
        clamp_rate(opened.sample_rate, old_rate)
    } else {
        old_rate
    };
    let new_channels = if shared.negotiate_format {
        clamp_channels(opened.channels, old_channels)
    } else {
        old_channels
    };
    let format_changed = new_rate != old_rate || new_channels != old_channels;
    let pull_mode = shared.is_pull_mode();
    let new_frame_bytes = shared.format.bytes_per_sample() * usize::from(new_channels);
    let new_q_frames = resolve_quantum_frames(new_rate, pull_mode, shared.target_latency);
    if format_changed {
        buffers.resize(new_q_frames, new_frame_bytes, new_channels, pull_mode);
        shared.sample_rate.store(new_rate, Ordering::Release);
        shared.channels.store(new_channels, Ordering::Release);
        shared.frame_bytes.store(new_frame_bytes, Ordering::Release);
        shared.quantum_frames.store(new_q_frames, Ordering::Release);
    }
    *device_slot = Some(opened.device);

    let now = (shared.clock)();
    let (tell_waker, lost) = {
        let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = apply_event(
            &mut g,
            old_rate,
            Event::DeviceRebound {
                now,
                sample_rate: new_rate,
                channels: new_channels,
                format_changed,
            },
        );
        if format_changed && !pull_mode {
            let new_cap = bounded_capacity_frames(new_rate, new_frame_bytes, shared.buffer_duration);
            g.buffer = PcmBuffer::new(shared.format, new_rate, new_channels, new_cap);
            shared.capacity_frames.store(new_cap, Ordering::Release);
        }
        if pull_mode {
            let floor = g.phase.heard_floor();
            g.render.rollback_to(floor);
        }
        (outcome.tell_waker, g.phase.is_lost())
    };
    if let Some(gen_id) = tell_waker {
        shared.waker.tell(gen_id);
    }
    if lost { Work::Exit } else { Work::Again }
}

fn poll_empty(
    shared: &Shared,
    device_slot: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
    draining: bool,
) -> Work {
    let Some(dev) = device_slot.as_deref_mut() else {
        return Work::Exit;
    };
    let lat_res = dev.latency_frames();
    if let Err(SinkError::Rebind(reason)) = lat_res {
        return rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason);
    }
    let now = (shared.clock)();
    let sample_rate = shared.sample_rate();
    let pull_mode = shared.is_pull_mode();
    let (tell_waker, next_action) = {
        let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = match lat_res {
            Ok(latency) if draining => {
                apply_event(&mut g, sample_rate, Event::DrainPoll { latency, now })
            }
            Ok(latency) => apply_event(&mut g, sample_rate, Event::DryPoll { latency, now }),
            Err(SinkError::Underrun) => {
                if pull_mode {
                    g.render.mark_underrun();
                }
                apply_event(&mut g, sample_rate, Event::DeviceUnderrun { now })
            }
            Err(SinkError::Lost(reason)) => {
                apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now })
            }
            Err(SinkError::Rebind(_)) => StepOutcome { wake_worker: false, tell_waker: None },
        };
        let action = match g.phase {
            Phase::DeviceLost { .. } => Work::Exit,
            Phase::Paused { .. } | Phase::Ended { .. } => Work::Park,
            Phase::Playing { underrun: true, .. } if !pull_mode => Work::Park,
            _ => Work::wait(DRAIN_POLL_INTERVAL),
        };
        (outcome.tell_waker, action)
    };
    if let Some(gen_id) = tell_waker {
        shared.waker.tell(gen_id);
    }
    next_action
}

fn handle_pending_device(
    shared: &Shared,
    device_slot: &mut Option<Box<dyn SinkDevice>>,
    reopen: Option<&ReopenFn>,
    reopen_spec: &ReopenSpec,
    buffers: &mut WorkerBuffers,
    pending: PendingDevice,
) -> Work {
    let Some(dev) = device_slot.as_deref_mut() else {
        return Work::Exit;
    };
    let sample_rate = shared.sample_rate();
    let pull_mode = shared.is_pull_mode();
    match pending {
        PendingDevice::FlushOnly => {
            let res = dev.flush();
            if let Err(SinkError::Rebind(reason)) = res {
                return rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason);
            }
            let now = (shared.clock)();
            let (tell_waker, lost) = {
                let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
                let outcome = match res {
                    Ok(()) | Err(SinkError::Underrun) => {
                        apply_event(&mut g, sample_rate, Event::DeviceFlushed)
                    }
                    Err(SinkError::Lost(reason)) => {
                        apply_event(&mut g, sample_rate, Event::DeviceLost { reason, now })
                    }
                    Err(SinkError::Rebind(_)) => {
                        StepOutcome { wake_worker: false, tell_waker: None }
                    }
                };
                (outcome.tell_waker, g.phase.is_lost())
            };
            if let Some(gen_id) = tell_waker {
                shared.waker.tell(gen_id);
            }
            if lost { Work::Exit } else { Work::Again }
        }
        PendingDevice::PauseRewind { .. } => {
            let lat_res = dev.latency_frames();
            let flush_res = match &lat_res {
                Err(SinkError::Lost(_) | SinkError::Rebind(_)) => Ok(()),
                _ => dev.flush(),
            };
            match (lat_res, flush_res) {
                (Err(SinkError::Rebind(reason)), _) | (_, Err(SinkError::Rebind(reason))) => {
                    rebind_device(shared, device_slot, reopen, reopen_spec, buffers, reason)
                }
                (Err(SinkError::Lost(reason)), _) | (_, Err(SinkError::Lost(reason))) => {
                    record_lost(shared, reason)
                }
                (Ok(latency), _) => finish_pause_flush(shared, sample_rate, pull_mode, latency),
                (Err(SinkError::Underrun), _) => {
                    finish_pause_flush(shared, sample_rate, pull_mode, 0)
                }
            }
        }
    }
}

fn finish_pause_flush(shared: &Shared, sample_rate: u32, pull_mode: bool, latency: u64) -> Work {
    let (tell_waker, lost) = {
        let mut g = shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = apply_event(&mut g, sample_rate, Event::PauseFlushed { latency });
        if pull_mode {
            let floor = g.phase.heard_floor();
            g.render.rollback_to(floor);
        }
        (outcome.tell_waker, g.phase.is_lost())
    };
    if let Some(gen_id) = tell_waker {
        shared.waker.tell(gen_id);
    }
    if lost { Work::Exit } else { Work::Again }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn run_worker(
    weak: std::sync::Weak<Shared>,
    inner: Arc<Mutex<Inner>>,
    condvar: Arc<Condvar>,
    device: Box<dyn SinkDevice>,
    reopen: Option<ReopenFn>,
    reopen_spec: ReopenSpec,
    mut buffers: WorkerBuffers,
    pull_mode: bool,
) {
    let mut device_slot = Some(device);
    loop {
        let action = {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            step_device_once(&shared, &mut device_slot, reopen.as_ref(), &reopen_spec, &mut buffers)
        };
        match action {
            Work::Again => {}
            Work::Wait(delay) => {
                let g = inner.lock().unwrap_or_else(PoisonError::into_inner);
                if g.stop || g.phase.is_lost() {
                    return;
                }
                if g.phase.pending_device().is_some() {
                    continue;
                }
                drop(condvar.wait_timeout(g, delay).unwrap_or_else(PoisonError::into_inner));
            }
            Work::Park => {
                let g = inner.lock().unwrap_or_else(PoisonError::into_inner);
                if g.stop || g.phase.is_lost() {
                    return;
                }
                if g.phase.pending_device().is_some() {
                    continue;
                }
                let still_idle = match g.phase {
                    Phase::Paused { .. } | Phase::Ended { .. } => true,
                    Phase::Playing { started, underrun, .. } => {
                        !pull_mode && g.buffer.is_empty() && (!started || underrun)
                    }
                    Phase::Draining { .. } => false,
                    Phase::DeviceLost { .. } => return,
                };
                if still_idle {
                    drop(condvar.wait(g).unwrap_or_else(PoisonError::into_inner));
                }
            }
            Work::Exit => return,
            Work::Device(_) | Work::Write { .. } | Work::Pull { .. } | Work::Poll { .. } => {}
        }
    }
}