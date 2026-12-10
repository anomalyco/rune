//! Sound for a clip: a WASAPI shared-mode stream on the default output device, fed by the
//! decoder and timed by the player's clock. Each time the device asks for more, it writes the
//! samples for the moment they'll be heard (from `IAudioClock::GetPosition` when running, else
//! the buffer and stream latency), jumping on large discontinuities (start, seek, stall). While
//! playing on, sound is the master clock: when device clock drift passes `NUDGE`, the player's
//! clock moves to where sound plays so pictures follow what is heard without audio skips.
//!
//! Decoded chunks stay retained briefly behind what has actually been heard so pausing/resuming
//! or switching the Windows default output device mid-clip re-queues exact unheard samples with
//! smooth raised-cosine de-click ramps and zero skipped audio.

#![allow(unsafe_code)]

mod stream;

use self::stream::{
    DeviceMonitor, Stream, create_wake_event, is_rebind_hresult, signal_event,
    wait_audio_or_control, wait_control,
};
use super::super::pcm::decode_f32_samples;
use super::super::playout::{Drift, Feed, Playout, RETAIN_TAIL};
use super::machine::Anchor;
use super::mf::Sound;
use crate::audio::wasapi::{ComGuard, OwnedEvent, RenderBufferGuard, write_wasapi_f32_buffer};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::IMFSample;

/// Maximum wait while the WASAPI render stream is active (ms).
const ACTIVE_WAIT_MS: u32 = 20;
/// Maximum wait while paused or stopped (ms); control/device changes wake immediately.
const STOPPED_WAIT_MS: u32 = 250;
/// Retry interval when no default render endpoint is temporarily available (ms).
const REOPEN_RETRY_MS: u32 = 250;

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
    pub(super) fn open(queue: &Queue, clock: Arc<Clock>) -> Result<Self, String> {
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
                match DeviceMonitor::new(thread_wake.clone())
                    .and_then(|monitor| monitor.open_stream(sound).map(|s| (monitor, s)))
                {
                    Ok((monitor, s)) if ready.send(Ok(())).is_ok() => {
                        run_worker(
                            monitor,
                            Some(s),
                            &thread_feed,
                            stream,
                            &thread_clock,
                            sound,
                            &thread_wake,
                        );
                    }
                    Ok(_) => {}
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
    // SAFETY: the buffer is locked for the copy and unlocked after it; Media Foundation promises
    // neither alignment nor a non-null pointer for an empty buffer, so the bytes are read as bytes.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (mut base, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut base, None, Some(&mut len)).ok()?;
        let bytes: &[u8] = if base.is_null() || len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(base, len as usize)
        };
        let values = decode_f32_samples(bytes);
        buffer.Unlock().ok();
        Some(values)
    }
}

fn run_worker(
    monitor: DeviceMonitor,
    mut device: Option<Stream>,
    feed: &Mutex<Feed>,
    stream_id: u64,
    clock: &Clock,
    sound: Sound,
    wake: &OwnedEvent,
) {
    let channels = usize::from(sound.channels);
    let rate = f64::from(sound.rate);
    let mut started = false;
    let mut written = 0u64;
    let mut since: Option<Instant> = None;
    let mut drift = Drift::default();
    let mut playout = Playout::new(channels, rate);
    let mut scratch: Vec<f32> = Vec::new();
    let mut seen_flush = lock(feed).flush_gen;
    let mut rebind_needed = false;

    loop {
        let (alive, flushed) = {
            let mut guard = lock(feed);
            if guard.stream != stream_id {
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

        if flushed {
            if let Some(s) = device.as_mut()
                && started
            {
                s.fade_out_and_stop(true, true);
            }
            started = false;
            written = 0;
            since = None;
            drift.reset();
            playout.reset_for_start();
        }

        if monitor.take_default_changed() {
            let current_id = device.as_ref().and_then(|s| s.device_id.as_deref());
            if monitor.default_endpoint_differs(current_id) {
                rebind_needed = true;
            }
        }
        if rebind_needed || device.is_none() {
            let endpoint_broken = rebind_needed && device.as_ref().is_some_and(|s| s.broken);
            if let Some(mut old) = device.take()
                && started
            {
                old.fade_out_and_stop(!endpoint_broken, false);
            }
            started = false;
            written = 0;
            since = None;
            drift.reset();
            playout.reset_for_start();
            {
                let mut guard = lock(feed);
                if guard.stream == stream_id {
                    guard.cursor = None;
                }
            }
            rebind_needed = false;
            device = monitor.open_stream(sound).ok();
        }

        let anchor = clock.get().filter(|a| (a.rate - 1.0).abs() < 1e-6);
        let Some(anchor) = anchor else {
            if let Some(s) = device.as_mut()
                && started
            {
                s.fade_out_and_stop(true, true);
                started = false;
                written = 0;
                since = None;
                let mut guard = lock(feed);
                if guard.stream == stream_id {
                    guard.cursor = None;
                }
            }
            drift.reset();
            playout.reset_for_start();
            wait_control(wake, STOPPED_WAIT_MS);
            continue;
        };

        let Some(s) = device.as_mut() else {
            let now_pos = anchor.position(rune_core::time::now());
            {
                let mut guard = lock(feed);
                if guard.stream == stream_id {
                    guard.discard_before(now_pos - RETAIN_TAIL, channels, rate);
                }
            }
            wait_control(wake, REOPEN_RETRY_MS);
            continue;
        };

        let anchor = if started {
            if !wait_audio_or_control(s.event.0, wake.0, ACTIVE_WAIT_MS) {
                continue;
            }
            let (still_alive, same_flush) = {
                let guard = lock(feed);
                (guard.stream == stream_id, guard.flush_gen == seen_flush)
            };
            if !still_alive || !same_flush || monitor.default_changed() {
                continue;
            }
            let Some(fresh) = clock.get().filter(|a| (a.rate - 1.0).abs() < 1e-6) else {
                continue;
            };
            fresh
        } else {
            anchor
        };

        let padding = match s.current_padding() {
            Ok(p) => p,
            Err(err) => {
                if is_rebind_hresult(err.code()) {
                    s.broken = true;
                    rebind_needed = true;
                } else {
                    wait_control(wake, ACTIVE_WAIT_MS);
                }
                continue;
            }
        };
        let free = s.frames.saturating_sub(padding);
        let Ok(layout) = s.format.f32_buffer_layout(free as usize) else {
            continue;
        };
        scratch.resize(layout.samples, 0.0);

        // SAFETY: `s.render` is owned by this thread and `free` is within `s.frames`.
        let data = match unsafe { s.render.GetBuffer(free) } {
            Ok(ptr) => ptr,
            Err(err) => {
                if is_rebind_hresult(err.code()) {
                    s.broken = true;
                    rebind_needed = true;
                } else {
                    wait_control(wake, ACTIVE_WAIT_MS);
                }
                continue;
            }
        };
        let buf_guard = RenderBufferGuard::new(&s.render);
        if data.is_null() {
            drop(buf_guard);
            continue;
        }
        enum FillOutcome {
            Exit,
            Flushed,
            Filled(Option<f64>),
        }
        let outcome = {
            let mut guard = lock(feed);
            if guard.stream != stream_id {
                FillOutcome::Exit
            } else if guard.flush_gen != seen_flush {
                FillOutcome::Flushed
            } else {
                let now = rune_core::time::now();
                let heard = s.heard(now, written, padding, rate, started, drift.bias);
                let want = anchor.position(heard);
                let heard_pos = anchor.position(now);
                let off = guard.fill(&mut playout, &mut scratch, channels, rate, want, heard_pos);
                FillOutcome::Filled(off)
            }
        };
        let off = match outcome {
            FillOutcome::Exit => {
                drop(buf_guard);
                break;
            }
            FillOutcome::Flushed => {
                drop(buf_guard);
                continue;
            }
            FillOutcome::Filled(off) => off,
        };

        // SAFETY: `GetBuffer(free)` succeeded for `s.format`, so non-null `data` points to
        // `free * s.format.block_align` writable bytes valid until `buf_guard` releases it,
        // disjoint from our thread-local initialized `scratch`. Never forms `&mut [f32]` over
        // uninitialized or potentially unaligned WASAPI memory.
        if unsafe { write_wasapi_f32_buffer(data, free as usize, s.format, &scratch) }.is_err() {
            drop(buf_guard);
            continue;
        }
        match buf_guard.release(free, 0) {
            Ok(()) => written += u64::from(free),
            Err(err) => {
                if is_rebind_hresult(err.code()) {
                    s.broken = true;
                    rebind_needed = true;
                }
                continue;
            }
        }
        if !started {
            // SAFETY: Starts playback on this thread's initialized WASAPI client.
            match unsafe { s.client.Start() } {
                Ok(()) => {
                    started = true;
                    since = Some(rune_core::time::now());
                }
                Err(err) => {
                    if is_rebind_hresult(err.code()) {
                        s.broken = true;
                        rebind_needed = true;
                    } else {
                        wait_control(wake, ACTIVE_WAIT_MS);
                    }
                    continue;
                }
            }
        }
        let since_start = since.map(|t| rune_core::time::now().saturating_duration_since(t));
        if let Some(nudge) = drift.observe(off, since_start) {
            clock.nudge(anchor, nudge);
        }
    }

    if let Some(mut s) = device
        && started
    {
        s.fade_out_and_stop(!s.broken, false);
    }
}

#[cfg(test)]
mod tests;