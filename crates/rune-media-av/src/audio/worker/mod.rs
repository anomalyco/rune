//! Background device driver (native detached worker thread on `Condvar`, inline clock-driven step
//! on `wasm32`) bridging [`AudioOutput`](super::AudioOutput), [`PcmBuffer`](super::buffer::PcmBuffer),
//! [`RenderState`](super::render::RenderState), [`machine::step`](super::machine::step), and
//! [`SinkDevice`](super::SinkDevice).
//!
//! `Drop` is strictly non-blocking: it marks shutdown, wakes the worker `Condvar`, and returns
//! without joining so the UI thread never stalls on OS audio driver teardown.

mod device;
mod driver;

#[cfg(target_arch = "wasm32")]
use super::{ReopenSpec, SinkWaker};
use super::buffer::{PcmBuffer, bounded_capacity_frames};
use super::machine::{Effect, Event, Phase, step};
use super::render::{RenderState, resolve_quantum_frames};
use super::{
    AudioBackend, AudioEvent, AudioOutputError, AudioPushError, AudioRenderCallback, ClockFn,
    MAX_CHANNELS, MAX_EVENTS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE, ReopenFn,
    SampleFormat, SinkDevice, ValidatedSpec,
};
use crate::video::WakerSlot;
use driver::DriverState;
#[cfg(not(target_arch = "wasm32"))]
use driver::run_worker;
#[cfg(target_arch = "wasm32")]
use driver::{Work, WorkerBuffers};
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Maximum time [`AudioOutput::open`](super::AudioOutput::open) waits for the worker thread to
/// open the native OS audio backend and report its negotiated format.
#[cfg(not(target_arch = "wasm32"))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Inner {
    pub(super) phase: Phase,
    pub(super) pull_mode: bool,
    pub(super) buffer: PcmBuffer,
    pub(super) render: RenderState,
    pub(super) volume: f32,
    pub(super) muted: bool,
    /// Monotonic counter incremented on every `flush()` so an in-flight `device.write` started
    /// before the flush does not commit stale samples into the cleared buffer or render cursor.
    pub(super) flush_seq: u64,
    pub(super) resume_requested: bool,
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

pub(super) struct Shared {
    pub(super) device_id: Option<String>,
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
    inline: Mutex<DriverState>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Shared {
    fn drop(&mut self) {
        // Non-blocking teardown: signal stop and wake the worker thread without calling `join()`.
        // The worker drops its `SinkDevice` cleanly off the caller / UI thread.
        self.stopped.store(true, Ordering::Release);
        self.lock_inner().stop = true;
        self.condvar.notify_all();
    }
}

#[derive(Default)]
pub(super) struct StepOutcome {
    pub(super) wake_worker: bool,
    pub(super) tell_waker: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
type WorkerInit = (std::sync::Weak<Shared>, Arc<Mutex<Inner>>, Arc<Condvar>);

impl Shared {
    #[inline]
    pub(super) fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        crate::lock::lock(&self.inner)
    }

    #[inline]
    pub(super) fn tell_if(&self, generation: Option<u64>) {
        if let Some(gen_id) = generation {
            self.waker.tell(gen_id);
        }
    }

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
            pull_mode,
            buffer,
            render: RenderState::default(),
            volume: spec.volume,
            muted: spec.muted,
            flush_seq: 0,
            resume_requested: false,
            events: VecDeque::new(),
            event_generation: 0,
            #[cfg(not(target_arch = "wasm32"))]
            stop: false,
        };
        (inner, frame_bytes, capacity_frames, q_frames)
    }

    fn build_shared(
        spec: ValidatedSpec,
        backend: AudioBackend,
        sample_rate: u32,
        channels: u16,
        clock: ClockFn,
        #[cfg(target_arch = "wasm32")] inline_init: (
            Box<dyn SinkDevice>,
            Option<ReopenFn>,
            ReopenSpec,
        ),
    ) -> Arc<Self> {
        let (inner, frame_bytes, capacity_frames, q_frames) =
            Self::build_inner(&spec, sample_rate, channels);
        let waker = WakerSlot::default();
        if let Some(w) = spec.waker {
            waker.set(w);
        }
        #[cfg(target_arch = "wasm32")]
        let inline = {
            let (device, reopen, reopen_spec) = inline_init;
            let buffers =
                WorkerBuffers::new(q_frames, frame_bytes, channels, spec.render.is_some());
            let sink_waker = SinkWaker::new(Arc::new(AtomicBool::new(false)));
            Mutex::new(DriverState::new(
                device,
                reopen,
                reopen_spec,
                buffers,
                sink_waker,
            ))
        };
        Arc::new(Self {
            device_id: spec.device_id,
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
            #[cfg(not(target_arch = "wasm32"))]
            condvar: Arc::new(Condvar::new()),
            #[cfg(target_arch = "wasm32")]
            inline,
        })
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
        let reopen_spec = spec.reopen_spec();

        #[cfg(target_arch = "wasm32")]
        {
            Ok(Self::build_shared(
                spec,
                backend,
                sample_rate,
                channels,
                clock,
                (device, reopen, reopen_spec),
            ))
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let shared = Self::build_shared(spec, backend, sample_rate, channels, clock);
            let pull_mode = shared.is_pull_mode();
            let driver = DriverState::from_shared(&shared, device, reopen, reopen_spec);
            let (worker_shared, worker_inner, worker_condvar) = (
                Arc::downgrade(&shared),
                shared.inner.clone(),
                shared.condvar.clone(),
            );
            spawn_worker_thread(move || {
                run_worker(
                    worker_shared,
                    worker_inner,
                    worker_condvar,
                    driver,
                    pull_mode,
                );
            })?;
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
            let (rate, channels) = negotiate_format(
                adjusted.negotiate_format,
                opened.sample_rate,
                opened.channels,
                adjusted.sample_rate,
                adjusted.channels,
            );
            adjusted.sample_rate = rate;
            adjusted.channels = channels;
            Self::new_with_device(adjusted, opened.device, Some(opener), clock)
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::mpsc;
            let thread_spec = spec.reopen_spec();
            let thread_opener = opener;
            let pull_mode = spec.render.is_some();
            let (ready_tx, ready_rx) =
                mpsc::sync_channel::<Result<(AudioBackend, u32, u16), AudioOutputError>>(1);
            let (init_tx, init_rx) = mpsc::sync_channel::<WorkerInit>(1);

            spawn_worker_thread(move || {
                #[cfg(all(target_os = "windows", feature = "windows-media"))]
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
                let driver = DriverState::from_shared(
                    &shared,
                    opened.device,
                    Some(thread_opener),
                    thread_spec,
                );
                drop(shared);
                run_worker(weak, inner, condvar, driver, pull_mode);
            })?;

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
            let (sample_rate, channels) = negotiate_format(
                spec.negotiate_format,
                raw_rate,
                raw_channels,
                spec.sample_rate,
                spec.channels,
            );
            let shared = Self::build_shared(spec, backend, sample_rate, channels, clock);
            init_tx
                .send((
                    Arc::downgrade(&shared),
                    shared.inner.clone(),
                    shared.condvar.clone(),
                ))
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
            let mut g = self.lock_inner();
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
            let mut g = self.lock_inner();
            let has_buffered = !self.is_pull_mode() && !g.buffer.is_empty();
            apply_event(&mut g, rate, Event::Finish { now, has_buffered })
        };
        self.finish_outcome(outcome);
    }

    pub(super) fn finish_outcome(&self, outcome: StepOutcome) {
        if outcome.wake_worker {
            self.notify_worker();
        }
        self.tell_if(outcome.tell_waker);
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
        let mut driver = crate::lock::lock(&self.inline);
        for _ in 0..64 {
            match driver.step_once(self) {
                Work::Again => {}
                Work::Device(_)
                | Work::Resume
                | Work::Interrupted
                | Work::Write { .. }
                | Work::Pull { .. }
                | Work::Poll { .. } => {}
                Work::Wait | Work::Park | Work::Exit => break,
            }
        }
    }
}

/// Elevates the audio output worker thread on macOS and iOS so locked-screen / background
/// playback keeps feeding CoreAudio without low-priority timer coalescing or throttling.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
fn set_audio_worker_qos() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class.
    let _ = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_worker_thread(run: impl FnOnce() + Send + 'static) -> Result<(), AudioOutputError> {
    drop(
        std::thread::Builder::new()
            .name("rune-audio-output".into())
            .spawn(move || {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                set_audio_worker_qos();
                run();
            })
            .map_err(|e| {
                AudioOutputError::OpenFailed(format!("couldn't spawn audio worker: {e}"))
            })?,
    );
    Ok(())
}

fn negotiate_format(
    negotiate: bool,
    opened_rate: u32,
    opened_channels: u16,
    fallback_rate: u32,
    fallback_channels: u16,
) -> (u32, u16) {
    if negotiate {
        (
            clamp_rate(opened_rate, fallback_rate),
            clamp_channels(opened_channels, fallback_channels),
        )
    } else {
        (fallback_rate, fallback_channels)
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
    let is_finish = matches!(event, Event::Finish { .. });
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
                if g.pull_mode {
                    g.render.rollback_to(g.phase.heard_floor());
                    if unheard > 0 {
                        g.phase.clear_draining_for_pull_rewind();
                    }
                } else {
                    let _ = g.buffer.rewind_tail(unheard);
                }
            }
            Effect::Emit(audio_event) => {
                g.push_event(audio_event);
                tell_waker = Some(g.event_generation);
            }
        }
    }
    if is_finish
        && g.pull_mode
        && g.phase.rejects_push_draining()
        && !matches!(g.phase, Phase::Ended { .. })
    {
        g.render.set_drain_end(g.phase.total_written_frames());
    }
    StepOutcome {
        wake_worker,
        tell_waker,
    }
}
