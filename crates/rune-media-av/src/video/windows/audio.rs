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
mod queue;
mod stream;

use self::endpoint::{
    ACTIVE_WAIT_MS, EndpointRecovery, FaultAction, ReopenDecision, STOPPED_WAIT_MS, StreamEpoch,
    StreamFault, should_fade_out_on_stop, should_start_detached,
};
pub(super) use self::queue::{Clock, Queue};
pub(super) use self::stream::samples;
use self::stream::{
    DeviceMonitor, Stream, WaitResult, create_wake_event, is_rebind_hresult, signal_event,
    wait_audio_or_control, wait_control,
};
use super::super::playout::{Drift, Feed, Playout, is_audible_rate, target_write_frames};
#[cfg(test)]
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


enum FillOutcome {
    Exit,
    Flushed,
    Filled { off: Option<f64>, cursor: Option<f64> },
}

enum RenderStep {
    Exit,
    Flushed,
    Fault(StreamFault),
    Committed { off: Option<f64>, write_epoch: u64, cursor: Option<f64> },
}

#[derive(Clone, Copy)]
enum StopAbort {
    DeviceOnly,
    Pause,
    Flush(u64),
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
    last_cursor: Option<f64>,
    last_rate: f64,
    last_flush_gen: u64,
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
        self.last_cursor = None;
        self.last_rate = 1.0;
        if reset_bias {
            self.drift = Drift::default();
        } else {
            self.drift.reset();
        }
        self.playout.reset_for_start();
        self.clear_feed_cursor();
    }

    fn stop_stream(&mut self, stream: &mut Stream, ramp_pcm: bool, abort: StopAbort) -> bool {
        let drain = if ramp_pcm && !stream.broken && stream.frames > 0 {
            match stream.current_padding() {
                Ok(padding) => {
                    let plan = self.playout.stop_fade_plan(padding, self.rate);
                    plan.drain.then_some((padding, plan.write_frames))
                }
                Err(err) => {
                    if is_rebind_hresult(err) {
                        stream.broken = true;
                    }
                    None
                }
            }
        } else {
            None
        };
        let (monitor, clock, feed, stream_id) =
            (&self.monitor, self.clock, self.feed, self.stream_id);
        let (playout, channels, rate, speed, last_flush_gen) = (
            &mut self.playout,
            self.channels,
            self.rate,
            self.last_rate,
            self.last_flush_gen,
        );
        let mut cursor = self.last_cursor;
        let should_abort = || {
            if monitor.default_changed() {
                return true;
            }
            match abort {
                StopAbort::DeviceOnly => false,
                StopAbort::Pause => clock.get().is_some_and(|a| is_audible_rate(a.rate)),
                StopAbort::Flush(seen) => {
                    let g = lock(feed);
                    g.stream != stream_id || g.flush_gen != seen
                }
            }
        };
        stream.fade_out_and_stop(
            drain,
            rate,
            &mut self.scratch,
            &mut self.written,
            self.wake,
            |buf| {
                let guard = lock(feed);
                // Guard with `flush_gen` so a concurrent seek flush never splices post-seek PCM
                // onto pre-seek `playout.last_frame`, while still allowing `Output::drop` (mute /
                // device switch, which bumps `feed.stream` without flushing `feed.chunks`) to fade
                // out the continuing waveform.
                let safe_cursor = if guard.flush_gen == last_flush_gen { cursor } else { None };
                cursor = guard.fill_fade_out(playout, buf, channels, rate, safe_cursor, speed);
            },
            should_abort,
        )
    }

    fn has_pending_control(&self, seen_flush: u64) -> bool {
        let feed_changed = {
            let guard = lock(self.feed);
            guard.stream != self.stream_id || guard.flush_gen != seen_flush
        };
        feed_changed
            || self.monitor.default_changed()
            || self.clock.get().is_some_and(|a| is_audible_rate(a.rate))
    }

    fn detach_stream(&mut self, fade_if_healthy: bool, now_pos: Option<f64>) {
        if let Some(mut old) = self.device.take()
            && self.started
        {
            let ramp = fade_if_healthy
                && should_fade_out_on_stop(old.broken, false, self.recovery.is_degraded());
            let _interrupted = self.stop_stream(&mut old, ramp, StopAbort::DeviceOnly);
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
            let _interrupted = self.stop_stream(&mut s, ramp, StopAbort::DeviceOnly);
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
        last_cursor: None,
        last_rate: 1.0,
        last_flush_gen: seen_flush,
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
            state.last_cursor = None;
            let mut went_broken = false;
            if state.started && let Some(mut s) = state.device.take() {
                let _interrupted = state.stop_stream(&mut s, true, StopAbort::Flush(seen_flush));
                went_broken = s.broken;
                state.device = Some(s);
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
            if state.started && let Some(mut s) = state.device.take() {
                interrupted = state.stop_stream(&mut s, true, StopAbort::Pause);
                went_broken = s.broken;
                state.device = Some(s);
                state.reset_render_state(false);
            } else {
                state.drift.reset();
                state.playout.reset_for_start();
            }
            if went_broken {
                state.handle_fault(StreamFault::Hresult(AUDCLNT_E_DEVICE_INVALIDATED), now, None);
            }
            if !interrupted && !state.has_pending_control(seen_flush) {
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
        let target_free = target_write_frames(state.rate, frames, padding);
        if target_free == 0 {
            if waited_timeout {
                let now = rune_core::time::now();
                state.handle_fault(
                    StreamFault::StalledWaitTimeout,
                    now,
                    Some(anchor.position(now)),
                );
            }
            continue;
        }
        let free = if state.started {
            let guard = lock(state.feed);
            if guard.stream != state.stream_id || guard.flush_gen != seen_flush {
                continue;
            }
            guard.writable_frames(state.channels, state.rate, anchor.rate, padding, target_free)
        } else {
            target_free
        };
        if free == 0 {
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
                                FillOutcome::Filled { off, cursor: guard.cursor }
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
                            FillOutcome::Filled { off, cursor } => {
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
                                        Ok(()) => {
                                            RenderStep::Committed { off, write_epoch, cursor }
                                        }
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
            RenderStep::Committed { off, write_epoch, cursor } => {
                state.written += u64::from(free);
                state.last_cursor = cursor;
                state.last_rate = anchor.rate;
                state.last_flush_gen = seen_flush;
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