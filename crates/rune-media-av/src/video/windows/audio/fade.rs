//! Sample-level PCM fade-out and bounded WASAPI buffer drain for pause and output shutdown.

use super::super::super::playout::fade::fade_out_tail_frames;
use super::super::super::playout::{Feed, Playout, is_audible_rate};
use super::WorkerState;
use super::endpoint::should_fade_out_on_stop;
use super::stream::{Stream, WaitResult, is_rebind_hresult, wait_audio_or_control};
use crate::audio::wasapi::OwnedEvent;
use crate::lock::lock;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Extra wall-clock slack added beyond the expected buffer drain time before forcing `Stop()` so a
/// stalled or disappearing audio endpoint cannot hang the worker thread.
const DRAIN_TIMEOUT_SLACK: Duration = Duration::from_millis(60);
/// Hard ceiling on a single fade-out drain regardless of reported buffer size.
pub(super) const MAX_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
/// Wait slice while draining so `GetCurrentPadding` is re-checked promptly even if a driver skips
/// a render event once the buffer empties.
const DRAIN_POLL_MS: u32 = 15;

/// Next action for draining a prepared PCM fade-out tail through a WASAPI render buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DrainStep {
    /// Write the next `usize` frames of the fade-out tail into the render buffer.
    Write(usize),
    /// Wait for the audio engine to consume buffered frames (or for a control wake).
    Wait,
    /// All tail frames were written and `GetCurrentPadding` reached zero.
    Done,
}

/// Computes the next drain step from tail progress and current WASAPI buffer occupancy.
pub(super) fn step_drain(
    written_tail: usize,
    total_tail: usize,
    buffer_frames: u32,
    padding: u32,
) -> DrainStep {
    if written_tail < total_tail {
        let free = buffer_frames.saturating_sub(padding) as usize;
        let chunk = (total_tail - written_tail).min(free);
        if chunk > 0 { DrainStep::Write(chunk) } else { DrainStep::Wait }
    } else if padding > 0 {
        DrainStep::Wait
    } else {
        DrainStep::Done
    }
}

/// Bounded wall-clock deadline for draining `initial_padding` plus `tail_frames` at `rate` Hz.
pub(super) fn drain_timeout(initial_padding: u32, tail_frames: usize, rate: f64) -> Duration {
    if !rate.is_finite() || rate <= 0.0 {
        return DRAIN_TIMEOUT_SLACK;
    }
    let secs = (f64::from(initial_padding) + tail_frames as f64) / rate;
    Duration::try_from_secs_f64(secs)
        .unwrap_or(MAX_DRAIN_TIMEOUT)
        .saturating_add(DRAIN_TIMEOUT_SLACK)
        .min(MAX_DRAIN_TIMEOUT)
}

/// Whether an in-progress pause fade-out drain should stop immediately instead of finishing.
///
/// Stale/duplicate pause wakes and `Output::drop` (such as `set_muted(true)` right before or after
/// `pause()`, or `Player` drop) do not abort the drain, because `Output::drop` never joins the
/// worker thread and interrupting would cut the audio at full level.
pub(super) const fn pause_should_abort(
    default_changed: bool,
    stream_alive: bool,
    flushed: bool,
    clock_audible: bool,
) -> bool {
    if default_changed {
        return true;
    }
    if !stream_alive {
        return false;
    }
    flushed || clock_audible
}

fn prepare_fade_tail(
    feed: &Mutex<Feed>,
    playout: &mut Playout,
    scratch: &mut Vec<f32>,
    channels: usize,
    rate: f64,
    last_cursor: Option<f64>,
    last_speed: f64,
    seen_flush: u64,
) -> usize {
    if playout.is_silent() || channels == 0 || !rate.is_finite() || rate <= 0.0 {
        return 0;
    }
    let frames = fade_out_tail_frames(rate);
    let Some(samples) = frames.checked_mul(channels) else {
        return 0;
    };
    scratch.resize(samples, 0.0);
    let guard = lock(feed);
    let cursor = (guard.flush_gen == seen_flush).then_some(last_cursor).flatten();
    guard.fill_fade_out(playout, &mut scratch[..samples], channels, rate, cursor, last_speed);
    frames
}

/// Appends `tail` (`tail_frames * channels` interleaved `f32` samples) to `stream`, waits until
/// WASAPI consumes the buffer (or `should_abort` / the bounded deadline triggers), then calls
/// `Stop()` + `Reset()`. Returns `true` if a control wake or abort occurred so the caller loops
/// immediately instead of sleeping.
fn drain_pcm_and_stop(
    stream: &mut Stream,
    tail: &[f32],
    tail_frames: usize,
    channels: usize,
    rate: f64,
    restore_volume: bool,
    cancel_wake: &OwnedEvent,
    mut should_abort: impl FnMut() -> bool,
) -> bool {
    if stream.broken || stream.frames == 0 || should_abort() {
        let aborted = !stream.broken && stream.frames > 0;
        stream.stop_and_reset(restore_volume);
        return aborted;
    }
    let initial_padding = match stream.current_padding() {
        Ok(p) => p,
        Err(err) => {
            if is_rebind_hresult(err) {
                stream.broken = true;
            }
            stream.stop_and_reset(restore_volume);
            return false;
        }
    };
    let timeout = drain_timeout(initial_padding, tail_frames, rate);
    let start = rune_core::time::now();
    let deadline = start.checked_add(timeout).unwrap_or(start);
    let mut written_tail = 0usize;
    let mut padding = initial_padding;
    let mut woke = false;

    loop {
        match step_drain(written_tail, tail_frames, stream.frames, padding) {
            DrainStep::Write(chunk) => {
                let start_sample = written_tail * channels;
                let end_sample = (written_tail + chunk) * channels;
                if !stream.write_f32_frames(chunk as u32, &tail[start_sample..end_sample]) {
                    break;
                }
                written_tail += chunk;
            }
            DrainStep::Done => break,
            DrainStep::Wait => {
                let now = rune_core::time::now();
                if now >= deadline {
                    break;
                }
                let rem_ms = u32::try_from(deadline.saturating_duration_since(now).as_millis())
                    .unwrap_or(DRAIN_POLL_MS)
                    .clamp(1, DRAIN_POLL_MS);
                match wait_audio_or_control(stream.event.0, cancel_wake.0, rem_ms) {
                    WaitResult::AudioReady | WaitResult::TimedOut => {}
                    WaitResult::ControlWake => {
                        woke = true;
                        if should_abort() {
                            break;
                        }
                    }
                }
            }
        }
        if should_abort() {
            woke = true;
            break;
        }
        padding = match stream.current_padding() {
            Ok(p) => p,
            Err(err) => {
                if is_rebind_hresult(err) {
                    stream.broken = true;
                }
                break;
            }
        };
    }

    stream.stop_and_reset(restore_volume);
    woke
}

impl WorkerState<'_> {
    /// Fades out and stops the active WASAPI stream on pause/stall/end using a sample-level
    /// raised-cosine PCM ramp, then resets render state. Returns `(woke, went_broken)`.
    pub(super) fn pause_stream(&mut self, seen_flush: u64) -> (bool, bool) {
        let Some(s) = self.device.as_mut() else {
            self.drift.reset();
            self.playout.reset_for_start();
            return (false, false);
        };
        if !self.started {
            self.drift.reset();
            self.playout.reset_for_start();
            return (false, false);
        }
        let cancel = self.monitor.default_changed_flag();
        let default_changed = cancel.load(Ordering::Acquire);
        let ramp = should_fade_out_on_stop(s.broken, default_changed, self.recovery.is_degraded());
        let (feed, stream_id, clock, wake) = (self.feed, self.stream_id, self.clock, self.wake);
        let woke = if ramp {
            let tail_frames = prepare_fade_tail(
                feed,
                &mut self.playout,
                &mut self.scratch,
                self.channels,
                self.rate,
                self.last_cursor,
                self.last_speed,
                seen_flush,
            );
            let tail = &self.scratch[..tail_frames * self.channels];
            drain_pcm_and_stop(s, tail, tail_frames, self.channels, self.rate, true, wake, || {
                let (alive, flushed) = {
                    let guard = lock(feed);
                    (guard.stream == stream_id, guard.flush_gen != seen_flush)
                };
                let audible = alive && clock.get().is_some_and(|a| is_audible_rate(a.rate));
                pause_should_abort(cancel.load(Ordering::Acquire), alive, flushed, audible)
            })
        } else {
            s.stop_and_reset(true);
            default_changed
        };
        let went_broken = s.broken;
        self.reset_render_state(false);
        (woke, went_broken)
    }

    /// Fades out and stops the active WASAPI stream when `Output` is dropped (mute, device
    /// selection, or `Player` drop) without blocking the caller or mutating `Feed`.
    pub(super) fn shutdown(&mut self, seen_flush: u64) {
        let Some(mut s) = self.device.take() else {
            return;
        };
        if !self.started {
            return;
        }
        let cancel = self.monitor.default_changed_flag();
        let ramp = should_fade_out_on_stop(
            s.broken,
            cancel.load(Ordering::Acquire),
            self.recovery.is_degraded(),
        );
        if ramp {
            let tail_frames = prepare_fade_tail(
                self.feed,
                &mut self.playout,
                &mut self.scratch,
                self.channels,
                self.rate,
                self.last_cursor,
                self.last_speed,
                seen_flush,
            );
            let tail = &self.scratch[..tail_frames * self.channels];
            let _ = drain_pcm_and_stop(
                &mut s,
                tail,
                tail_frames,
                self.channels,
                self.rate,
                false,
                self.wake,
                || cancel.load(Ordering::Acquire),
            );
        } else {
            s.stop_and_reset(false);
        }
    }
}
