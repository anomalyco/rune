//! Sound for a clip: a WASAPI shared-mode stream on the default output device, fed by the
//! decoder and timed by the player's clock. Each time the device asks for more, it writes the
//! samples for the moment they'll be heard (from `IAudioClock::GetPosition` when running, else
//! the buffer and stream latency), jumping on large discontinuities (start, seek, stall). While
//! playing on, sound is the master clock: when device clock drift passes `NUDGE`, the player's
//! clock moves to where sound plays so pictures follow what is heard without audio skips.
//!
//! Decoded chunks stay retained briefly behind what has actually been heard so pausing/resuming
//! or switching the Windows default output device mid-clip re-queues exact unheard samples with
//! smooth raised-cosine de-click ramps and zero skipped audio. On invalidated, service-lost, or
//! missing endpoints, the worker stops and releases the broken stream cleanly, lets video advance
//! on its own monotonic clock, and rebinds via device notifications or bounded cancelable backoff.

#![allow(unsafe_code)]

mod endpoint;
mod stream;

use self::endpoint::{
    ACTIVE_WAIT_MS, EndpointRecovery, FaultAction, ReopenDecision, STOPPED_WAIT_MS, StreamEpoch,
    StreamFault, should_fade_out_on_stop, should_start_detached,
};
#[cfg(test)]
use self::stream::is_rebind_hresult;
use self::stream::{
    DeviceMonitor, Stream, WaitResult, create_wake_event, signal_event, wait_audio_or_control,
    wait_control,
};
use super::super::pcm::decode_f32_samples;
use super::super::playout::{Drift, Feed, Playout, is_audible_rate};
use super::machine::Anchor;
use super::mf::Sound;
use crate::audio::wasapi::{
    AUDCLNT_E_DEVICE_INVALIDATED, ComGuard, OwnedEvent, RenderBufferGuard, WasapiErrorKind,
    write_wasapi_f32_buffer,
};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use crate::win_com::mf::IMFSample;

/// The playback clock the UI sets and the sound leads while playing: none while paused, stalled
/// or ended.
#[derive(Default)]
pub(super) struct Clock {
    anchor: Mutex<Option<Anchor>>,
    wake: Mutex<Option<Arc<OwnedEvent>>>,
}

impl Clock {
    pub(super) fn set(&self, anchor: Option<Anchor>) {
        *lock(&self.anchor) = anchor;
        let wake = lock(&self.wake).clone();
        if let Some(wake) = wake {
            signal_event(&wake);
        }
    }

    pub(super) fn get(&self) -> Option<Anchor> {
        *lock(&self.anchor)
    }

    /// Moves the clock `by` seconds to where the sound plays, unless the UI replaced it since
    /// `anchor` was read.
    pub(super) fn nudge(&self, anchor: Anchor, by: f64) {
        let mut current = lock(&self.anchor);
        if *current == Some(anchor) {
            *current = Some(Anchor { pos: anchor.pos + by, ..anchor });
        }
    }

    fn set_wake(&self, wake: Arc<OwnedEvent>) {
        let prev = lock(&self.wake).replace(wake);
        drop(prev);
    }

    fn clear_wake(&self, wake: &Arc<OwnedEvent>) {
        let prev = {
            let mut slot = lock(&self.wake);
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, wake)) {
                slot.take()
            } else {
                None
            }
        };
        drop(prev);
    }
}

/// Decoded sound shared between the decoder and whichever WASAPI [`Output`] is open. Kept across
/// mute and unmute so muting closes the audio device without losing sound already decoded ahead
/// of the clock.
pub(super) struct Queue {
    feed: Arc<Mutex<Feed>>,
    wake: Arc<Mutex<Option<Arc<OwnedEvent>>>>,
    sound: Sound,
}

impl Queue {
    pub(super) fn new(sound: Sound) -> Self {
        Self {
            feed: Arc::new(Mutex::new(Feed::new())),
            wake: Arc::new(Mutex::new(None)),
            sound,
        }
    }

    /// Queues a decoded float sample at `pts` seconds and returns its unwrapped end time; sound
    /// ending at or before `skip_before` (a seek's pre-roll, or behind the clock on unmute) is
    /// dropped.
    pub(super) fn push(&self, sample: &IMFSample, pts: f64, skip_before: f64) -> Option<f64> {
        let samples = samples(sample)?;
        self.push_pcm(pts, samples, skip_before)
    }

    fn push_pcm(&self, pts: f64, samples: Vec<f32>, skip_before: f64) -> Option<f64> {
        lock(&self.feed).push_pcm(
            pts,
            samples,
            usize::from(self.sound.channels),
            f64::from(self.sound.rate),
            skip_before,
        )
    }

    /// Forgets queued sound (a seek) and wakes the sound thread immediately to flush WASAPI.
    pub(super) fn flush(&self) {
        lock(&self.feed).flush();
        let wake = lock(&self.wake).clone();
        if let Some(wake) = wake {
            signal_event(&wake);
        }
    }

    /// Drops queued sound that playback has already passed while muted.
    pub(super) fn discard_before(&self, pos: f64) {
        let mut feed = lock(&self.feed);
        if feed.chunks.is_empty() {
            return;
        }
        feed.discard_before(pos, usize::from(self.sound.channels), f64::from(self.sound.rate));
    }

    pub(super) fn set_gain(&self, gain: f32) {
        lock(&self.feed).set_gain(gain);
    }

    /// Enough future sound is queued past the write cursor; the decoder may wait.
    pub(super) fn full(&self) -> bool {
        lock(&self.feed).is_full(usize::from(self.sound.channels), f64::from(self.sound.rate))
    }

    fn set_wake(&self, wake: Arc<OwnedEvent>) {
        let prev = lock(&self.wake).replace(wake);
        drop(prev);
    }

    fn clear_wake(&self, wake: &Arc<OwnedEvent>) {
        let prev = {
            let mut slot = lock(&self.wake);
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, wake)) {
                slot.take()
            } else {
                None
            }
        };
        drop(prev);
    }
}

/// A clip's sound output; dropping it fades out and stops the WASAPI stream and thread while
/// leaving its [`Queue`] intact for a prompt unmute.
pub(super) struct Output {
    feed: Arc<Mutex<Feed>>,
    queue_wake: Arc<Mutex<Option<Arc<OwnedEvent>>>>,
    clock: Arc<Clock>,
    wake: Arc<OwnedEvent>,
    stream: u64,
}

impl Output {
    pub(super) fn open(
        queue: &Queue,
        clock: Arc<Clock>,
        device_id: Option<String>,
    ) -> Result<Self, String> {
        let wake = create_wake_event()?;
        let stream = {
            let mut feed = lock(&queue.feed);
            feed.stream = feed.stream.wrapping_add(1).max(1);
            feed.cursor = None;
            feed.stream
        };
        queue.set_wake(wake.clone());
        clock.set_wake(wake.clone());
        let (thread_feed, thread_clock, thread_wake, sound) =
            (queue.feed.clone(), clock.clone(), wake.clone(), queue.sound);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new().name("rune-video-sound".into()).spawn(move || {
            let _com = match ComGuard::init() {
                Ok(com) => com,
                Err(e) => {
                    thread_clock.clear_wake(&thread_wake);
                    ready.send(Err(e)).ok();
                    return;
                }
            };
            {
                match DeviceMonitor::new(thread_wake.clone(), device_id.is_none()) {
                    Ok(monitor) => {
                        monitor.set_disconnected(true);
                        let initial = match monitor.open_stream(sound, device_id.as_deref()) {
                            Ok(s) => Ok(Ok(s)),
                            Err(err) if should_start_detached(err.kind) => Ok(Err(err.kind)),
                            Err(err) => Err(err.message),
                        };
                        match initial {
                            Ok(init) if ready.send(Ok(())).is_ok() => run_worker(
                                monitor, init, device_id, &thread_feed, stream, &thread_clock,
                                sound, &thread_wake,
                            ),
                            Ok(_) => {}
                            Err(e) => {
                                ready.send(Err(e)).ok();
                            }
                        }
                    }
                    Err(e) => {
                        ready.send(Err(e)).ok();
                    }
                }
            }
            thread_clock.clear_wake(&thread_wake);
        });
        if let Err(e) = spawned {
            queue.clear_wake(&wake);
            clock.clear_wake(&wake);
            return Err(e.to_string());
        }
        match started.recv_timeout(Duration::from_millis(750)) {
            Ok(Ok(())) => Ok(Self {
                feed: queue.feed.clone(),
                queue_wake: queue.wake.clone(),
                clock,
                wake,
                stream,
            }),
            Ok(Err(e)) => {
                queue.clear_wake(&wake);
                clock.clear_wake(&wake);
                Err(e)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                {
                    let mut feed = lock(&queue.feed);
                    if feed.stream == stream {
                        feed.stream = feed.stream.wrapping_add(1);
                    }
                }
                queue.clear_wake(&wake);
                clock.clear_wake(&wake);
                signal_event(&wake);
                Err("opening sound output timed out".into())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                queue.clear_wake(&wake);
                clock.clear_wake(&wake);
                Err("the sound thread stopped".into())
            }
        }
    }

    /// Nothing plays: paused, stalled or ended.
    pub(super) fn idle(&self) -> bool {
        self.clock.get().is_none()
    }

    /// The decoder reached the end; what's queued still plays out.
    pub(super) fn end(&self, _generation: u32) {}
}

impl Drop for Output {
    fn drop(&mut self) {
        {
            let mut feed = lock(&self.feed);
            if feed.stream == self.stream {
                feed.stream = feed.stream.wrapping_add(1);
            }
        }
        let prev_wake = {
            let mut slot = lock(&self.queue_wake);
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &self.wake)) {
                slot.take()
            } else {
                None
            }
        };
        drop(prev_wake);
        self.clock.clear_wake(&self.wake);
        signal_event(&self.wake);
    }
}

/// A decoded float sample's interleaved values.
fn samples(sample: &IMFSample) -> Option<Vec<f32>> {
    // SAFETY: the buffer is locked for the copy and unlocked unconditionally by
    // `MfBufferLockGuard` on return or unwind; Media Foundation promises neither alignment nor a
    // non-null pointer for an empty buffer, so the bytes are read as bytes.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (mut base, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut base, None, Some(&mut len)).ok()?;
        let _lock = super::mf::MfBufferLockGuard::OneD(&buffer);
        let len = usize::try_from(len).ok().filter(|&n| n <= isize::MAX as usize)?;
        let bytes: &[u8] = if base.is_null() || len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(base, len)
        };
        Some(decode_f32_samples(bytes))
    }
}

enum FillOutcome {
    Exit,
    Flushed,
    Filled(Option<f64>),
}

enum RenderStep {
    Exit,
    Flushed,
    Fault(StreamFault),
    Committed { off: Option<f64>, write_epoch: u64 },
}

struct WorkerState<'a> {
    monitor: DeviceMonitor,
    device: Option<Stream>,
    target_device: Option<String>,
    feed: &'a Mutex<Feed>,
    stream_id: u64,
    clock: &'a Clock,
    wake: &'a OwnedEvent,
    channels: usize,
    rate: f64,
    started: bool,
    written: u64,
    since: Option<Instant>,
    drift: Drift,
    playout: Playout,
    scratch: Vec<f32>,
    recovery: EndpointRecovery,
    epoch: StreamEpoch,
}

impl WorkerState<'_> {
    fn clock_pos(&self, now: Instant) -> Option<f64> {
        self.clock
            .get()
            .filter(|a| is_audible_rate(a.rate))
            .map(|a| a.position(now))
    }

    fn clear_feed_cursor(&self) {
        let mut guard = lock(self.feed);
        if guard.stream == self.stream_id {
            guard.cursor = None;
        }
    }

    fn reset_render_state(&mut self, reset_bias: bool) {
        self.started = false;
        self.written = 0;
        self.since = None;
        if reset_bias {
            self.drift = Drift::default();
        } else {
            self.drift.reset();
        }
        self.playout.reset_for_start();
        self.clear_feed_cursor();
    }

    fn detach_stream(&mut self, fade_if_healthy: bool, now_pos: Option<f64>) {
        if let Some(mut old) = self.device.take()
            && self.started
        {
            let ramp = fade_if_healthy
                && should_fade_out_on_stop(old.broken, false, self.recovery.is_degraded());
            let cancel = self.monitor.default_changed_flag();
            let _interrupted = old.fade_out_and_stop(ramp, false, self.wake, cancel);
        }
        let _ = self.monitor.take_endpoint_available();
        self.monitor.set_disconnected(true);
        self.reset_render_state(true);
        self.epoch.on_endpoint_drop(now_pos);
    }

    fn handle_fault(&mut self, fault: StreamFault, now: Instant, now_pos: Option<f64>) {
        match self.recovery.on_stream_fault(fault, now) {
            FaultAction::WaitCancelable { wait_ms } => {
                if wait_ms > 0 {
                    wait_control(self.wake, wait_ms);
                }
            }
            FaultAction::InvalidateAndBackoff => {
                if let Some(s) = self.device.as_mut() {
                    s.broken = true;
                }
                self.detach_stream(false, now_pos);
            }
        }
    }

    fn discard_disconnected(&mut self, now_pos: f64) {
        let mut guard = lock(self.feed);
        if guard.stream == self.stream_id {
            let _discarded = self.epoch.discard_disconnected_samples(
                &mut guard,
                now_pos,
                self.channels,
                self.rate,
            );
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut s) = self.device.take()
            && self.started
        {
            let ramp = should_fade_out_on_stop(
                s.broken,
                self.monitor.default_changed(),
                self.recovery.is_degraded(),
            );
            let cancel = self.monitor.default_changed_flag();
            let _interrupted = s.fade_out_and_stop(ramp, false, self.wake, cancel);
        }
    }
}

fn run_worker(
    monitor: DeviceMonitor,
    initial: Result<Stream, WasapiErrorKind>,
    target_device: Option<String>,
    feed: &Mutex<Feed>,
    stream_id: u64,
    clock: &Clock,
    sound: Sound,
    wake: &OwnedEvent,
) {
    let channels = usize::from(sound.channels);
    let rate = f64::from(sound.rate);
    let (device, recovery) = match initial {
        Ok(stream) => {
            monitor.set_disconnected(false);
            let _ = monitor.take_endpoint_available();
            (Some(stream), EndpointRecovery::new(true))
        }
        Err(kind) => {
            monitor.set_disconnected(true);
            (None, EndpointRecovery::from_initial_open_failure(rune_core::time::now(), kind))
        }
    };
    let has_stream = device.is_some();
    let mut seen_flush = lock(feed).flush_gen;
    let mut state = WorkerState {
        monitor,
        device,
        target_device,
        feed,
        stream_id,
        clock,
        wake,
        channels,
        rate,
        started: false,
        written: 0,
        since: None,
        drift: Drift::default(),
        playout: Playout::new(channels, rate),
        scratch: Vec::new(),
        recovery,
        epoch: StreamEpoch::new(has_stream),
    };

    loop {
        let (alive, flushed) = {
            let mut guard = lock(state.feed);
            if guard.stream != state.stream_id {
                (false, false)
            } else if guard.flush_gen != seen_flush {
                seen_flush = guard.flush_gen;
                guard.cursor = None;
                (true, true)
            } else {
                (true, false)
            }
        };
        if !alive {
            break;
        }

        let now = rune_core::time::now();

        if flushed {
            let mut went_broken = false;
            if let Some(s) = state.device.as_mut()
                && state.started
            {
                let cancel = state.monitor.default_changed_flag();
                let _interrupted = s.fade_out_and_stop(!s.broken, true, state.wake, cancel);
                went_broken = s.broken;
            }
            state.epoch.on_flush();
            if went_broken {
                state.handle_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), now, None);
            } else {
                state.reset_render_state(false);
            }
        }

        let default_changed = state.monitor.take_default_changed();
        if default_changed && state.device.is_some() && state.target_device.is_none() {
            let current_id = state.device.as_ref().and_then(|s| s.device_id.as_deref());
            if state.monitor.default_endpoint_differs(current_id) {
                let now_pos = state.clock_pos(now);
                state.detach_stream(true, now_pos);
                state.recovery.on_device_switch_requested(now);
            } else {
                let _ = state.monitor.take_endpoint_available();
            }
        }

        let anchor = state.clock.get().filter(|a| is_audible_rate(a.rate));
        let Some(anchor) = anchor else {
            let mut interrupted = false;
            let mut went_broken = false;
            if let Some(s) = state.device.as_mut()
                && state.started
            {
                let cancel = state.monitor.default_changed_flag();
                interrupted = s.fade_out_and_stop(!s.broken, true, state.wake, cancel);
                went_broken = s.broken;
                state.reset_render_state(false);
            } else {
                state.drift.reset();
                state.playout.reset_for_start();
            }
            if went_broken {
                state.handle_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), now, None);
            }
            if !interrupted {
                wait_control(state.wake, STOPPED_WAIT_MS);
            }
            continue;
        };

        if state.device.is_none() {
            let endpoint_notified = state.monitor.take_endpoint_available()
                || (default_changed && state.target_device.is_none());
            let now_pos = anchor.position(now);
            match state.recovery.poll_reopen(now, endpoint_notified) {
                ReopenDecision::Attempt => match state
                    .monitor
                    .open_stream(sound, state.target_device.as_deref())
                {
                    Ok(stream) => {
                        state.device = Some(stream);
                        state.monitor.set_disconnected(false);
                        state.reset_render_state(true);
                        state.epoch.on_endpoint_attached(now_pos);
                        state.recovery.on_stream_opened();
                    }
                    Err(err) => {
                        let wait_ms = state.recovery.on_open_failed(now, err.kind);
                        state.discard_disconnected(now_pos);
                        wait_control(state.wake, wait_ms);
                        continue;
                    }
                }
                ReopenDecision::Wait { wait_ms } => {
                    state.discard_disconnected(now_pos);
                    wait_control(state.wake, wait_ms);
                    continue;
                }
            }
        }

        let mut waited_timeout = false;
        let anchor = if state.started {
            let Some(audio_event) = state.device.as_ref().map(|s| s.event.0) else {
                continue;
            };
            match wait_audio_or_control(audio_event, state.wake.0, ACTIVE_WAIT_MS) {
                WaitResult::AudioReady => {}
                WaitResult::ControlWake => continue,
                WaitResult::TimedOut => {
                    waited_timeout = true;
                }
            }
            let (still_alive, same_flush) = {
                let guard = lock(state.feed);
                (guard.stream == state.stream_id, guard.flush_gen == seen_flush)
            };
            if !still_alive || !same_flush || state.monitor.default_changed() {
                continue;
            }
            let Some(fresh) = state.clock.get().filter(|a| is_audible_rate(a.rate)) else {
                continue;
            };
            fresh
        } else {
            anchor
        };

        let Some((frames, format, padding_res)) =
            state.device.as_ref().map(|s| (s.frames, s.format, s.current_padding()))
        else {
            continue;
        };
        if frames == 0 {
            let now = rune_core::time::now();
            state.handle_fault(StreamFault::ZeroBufferCapacity, now, Some(anchor.position(now)));
            continue;
        }
        let padding = match padding_res {
            Ok(p) => p,
            Err(err) => {
                let now = rune_core::time::now();
                state.handle_fault(
                    StreamFault::Hresult(err.code()),
                    now,
                    Some(anchor.position(now)),
                );
                continue;
            }
        };
        let free = frames.saturating_sub(padding);
        if free == 0 {
            let now = rune_core::time::now();
            let fault = if waited_timeout {
                StreamFault::StalledWaitTimeout
            } else {
                StreamFault::ZeroFree
            };
            state.handle_fault(fault, now, Some(anchor.position(now)));
            continue;
        }
        let Ok(layout) = format.f32_buffer_layout(free as usize) else {
            let now = rune_core::time::now();
            state.handle_fault(StreamFault::BufferWriteRejected, now, Some(anchor.position(now)));
            continue;
        };
        state.scratch.resize(layout.samples, 0.0);

        let write_epoch = state.epoch.id();
        let step = {
            let Some(s) = state.device.as_ref() else {
                continue;
            };
            // SAFETY: `s.render` is owned by this thread and `free` is within `s.frames`.
            match unsafe { s.render.GetBuffer(free) } {
                Err(err) => RenderStep::Fault(StreamFault::Hresult(err.code())),
                Ok(data) => {
                    let buf_guard = RenderBufferGuard::new(&s.render);
                    if data.is_null() {
                        drop(buf_guard);
                        RenderStep::Fault(StreamFault::NullRenderBuffer)
                    } else {
                        let outcome = {
                            let mut guard = lock(state.feed);
                            if guard.stream != state.stream_id {
                                FillOutcome::Exit
                            } else if guard.flush_gen != seen_flush {
                                FillOutcome::Flushed
                            } else {
                                let now = rune_core::time::now();
                                let heard = s.heard(
                                    now,
                                    state.written,
                                    padding,
                                    state.rate,
                                    state.started,
                                    state.drift.bias,
                                );
                                let want = anchor.position(heard);
                                let heard_pos = anchor.position(now);
                                let off = guard.fill_at_rate(
                                    &mut state.playout,
                                    &mut state.scratch,
                                    state.channels,
                                    state.rate,
                                    want, heard_pos, anchor.rate,
                                );
                                FillOutcome::Filled(off)
                            }
                        };
                        match outcome {
                            FillOutcome::Exit => {
                                drop(buf_guard);
                                RenderStep::Exit
                            }
                            FillOutcome::Flushed => {
                                drop(buf_guard);
                                RenderStep::Flushed
                            }
                            FillOutcome::Filled(off) => {
                                // SAFETY: `GetBuffer(free)` succeeded for `format`, so non-null
                                // `data` points to `free * format.block_align` writable bytes
                                // valid until `buf_guard` releases it, disjoint from initialized
                                // `state.scratch`. Never forms `&mut [f32]` over uninitialized or
                                // potentially unaligned WASAPI memory.
                                if unsafe {
                                    write_wasapi_f32_buffer(
                                        data,
                                        free as usize,
                                        format,
                                        &state.scratch,
                                    )
                                }
                                .is_err()
                                {
                                    drop(buf_guard);
                                    RenderStep::Fault(StreamFault::BufferWriteRejected)
                                } else {
                                    match buf_guard.release(free, 0) {
                                        Ok(()) => RenderStep::Committed { off, write_epoch },
                                        Err(err) => {
                                            RenderStep::Fault(StreamFault::Hresult(err.code()))
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };

        let (off, write_epoch) = match step {
            RenderStep::Exit => break,
            RenderStep::Flushed => continue,
            RenderStep::Fault(fault) => {
                let now = rune_core::time::now();
                state.handle_fault(fault, now, Some(anchor.position(now)));
                continue;
            }
            RenderStep::Committed { off, write_epoch } => {
                state.written += u64::from(free);
                (off, write_epoch)
            }
        };

        if !state.started {
            let Some(start_res) = state.device.as_ref().map(|s| {
                // SAFETY: Starts playback on this thread's initialized WASAPI client.
                unsafe { s.client.Start() }
            }) else {
                continue;
            };
            match start_res {
                Ok(()) => {
                    state.started = true;
                    state.since = Some(rune_core::time::now());
                    state.recovery.on_stream_healthy();
                }
                Err(err) => {
                    let now = rune_core::time::now();
                    state.handle_fault(
                        StreamFault::Hresult(err.code()),
                        now,
                        Some(anchor.position(now)),
                    );
                    continue;
                }
            }
        } else {
            state.recovery.on_write_committed();
        }

        if state.epoch.allows_clock_nudge(write_epoch) {
            let since_start =
                state.since.map(|t| rune_core::time::now().saturating_duration_since(t));
            if let Some(nudge) = state.drift.observe(off, since_start) {
                state.clock.nudge(anchor, nudge * anchor.rate);
            }
        }
    }

    state.shutdown();
}

#[cfg(test)]
mod tests;