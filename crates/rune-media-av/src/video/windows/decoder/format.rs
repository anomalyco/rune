//! Deferred midstream audio format transitions and format-change recovery for [`Decoder`].

use super::super::audio::{self, Queue};
use super::super::inbox::{News, Pipe};
use super::super::machine::Anchor;
use super::super::mf::{self, Sound};
use super::super::state::{EosEvent, StreamTrack, step_eos};
use super::{Decoder, Job, log, logging};
use crate::video::Kind;
use crate::win_com::mf::IMFSample;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

/// A decoded audio format change waiting for previously queued audio of the old format to finish
/// playing out before the `Queue` and WASAPI `Output` are replaced.
pub(super) struct PendingAudio<S = IMFSample> {
    pub(super) next: Sound,
    /// Unwrapped media time through which the old format's queued audio extends.
    pub(super) drain_until: f64,
    /// First sample decoded in `next` format (with its unwrapped PTS), held until the swap.
    pub(super) sample: Option<(f64, S)>,
}

/// Whether a decoded audio format change should happen now or wait for queued PCM to drain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FormatSwap {
    /// No unheard old-format audio remains queued (packet 0, muted, or already drained).
    Immediate,
    /// Keep draining the old format until the playback clock reaches `drain_until`.
    Stage { drain_until: f64 },
}

/// Decides whether switching audio formats should happen immediately or wait for `queued_end`.
pub(super) fn plan_format_swap(
    output_open: bool,
    queued_end: Option<f64>,
    clock: Option<Anchor>,
    now: Instant,
) -> FormatSwap {
    if !output_open {
        return FormatSwap::Immediate;
    }
    let Some(end) = queued_end.filter(|e| e.is_finite()) else {
        return FormatSwap::Immediate;
    };
    match clock {
        Some(anchor) if anchor.position(now) >= end => FormatSwap::Immediate,
        _ => FormatSwap::Stage { drain_until: end },
    }
}

impl<S> PendingAudio<S> {
    /// True once the old format has finished draining (or sound output is no longer open).
    pub(super) fn is_ready(&self, output_open: bool, clock: Option<Anchor>, now: Instant) -> bool {
        !output_open || clock.is_some_and(|anchor| anchor.position(now) >= self.drain_until)
    }

    /// Next instant at which [`Self::is_ready`] becomes true while the clock runs forward.
    pub(super) fn wake_at(&self, clock: Option<Anchor>) -> Option<Instant> {
        let anchor = clock.filter(|a| a.rate > 0.0 && a.rate.is_finite())?;
        Some(anchor.when(self.drain_until))
    }

    /// Remaining sleep duration until [`Self::wake_at`], padded by 1 ms to avoid early wake spin.
    pub(super) fn patience(&self, clock: Option<Anchor>, now: Instant) -> Option<Duration> {
        let at = self.wake_at(clock)?;
        Some(at.saturating_duration_since(now) + Duration::from_millis(1))
    }
}

impl Decoder {
    /// Records an accepted audio sample's unwrapped end time across loop wraparounds.
    pub(super) fn record_audio_end(&mut self, end: f64, audio_end: &mut Option<f64>) {
        *audio_end = Some(audio_end.map_or(end, |prev| prev.max(end)));
        self.audio_queued_end = Some(self.audio_queued_end.map_or(end, |prev| prev.max(end)));
    }

    /// Replaces `facts.sound`, `audio_queue`, and (when unmuted) WASAPI `output` with `next`.
    pub(super) fn apply_audio_format(
        &mut self,
        next: Sound,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
        audio_end: &mut Option<f64>,
    ) {
        if logging() {
            log!("audio format changed {:?} -> {:?}", self.facts.sound, next);
        }
        self.output = None;
        self.facts.sound = Some(next);
        self.audio_queue = Some(Queue::new(next));
        self.audio_queued_end = None;
        *audio_end = None;
        self.set_output(want, want_device, clock);
    }

    /// Commits a staged midstream format change once its drain completes (or output closes).
    pub(super) fn commit_pending_audio(
        &mut self,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
        audio_end: &mut Option<f64>,
        skip_before: f64,
    ) {
        let Some(pending) = self.pending_audio.take() else { return };
        self.apply_audio_format(pending.next, want, want_device, clock, audio_end);
        if self.output.is_some()
            && let Some((pts, sample)) = pending.sample
            && let Some(q) = &self.audio_queue
            && let Some(end) = q.push(&sample, pts, skip_before)
        {
            self.record_audio_end(end, audio_end);
        }
    }

    /// Drops stale pre-seek buffered audio state and, if a format change was staged, switches the
    /// queue/output to the reader's new format while discarding the stale staged sample.
    pub(super) fn flush_pending_audio_for_seek(
        &mut self,
        pipe: &Pipe,
        clock: &Arc<audio::Clock>,
        audio_end: &mut Option<f64>,
    ) {
        self.audio_queued_end = None;
        let Some(pending) = self.pending_audio.take() else { return };
        let (want, want_device) = {
            let s = pipe.lock();
            (s.sound, s.output_device.clone())
        };
        self.apply_audio_format(pending.next, want, &want_device, clock, audio_end);
    }

    /// Re-queries decoded audio format on MF media-type change. Applies immediately when nothing
    /// unheard is queued (e.g. packet 0 or muted), otherwise stages the swap and takes `sample`
    /// so previously queued PCM finishes playing before switching formats.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn refresh_audio_format(
        &mut self,
        pipe: &Pipe,
        job: &Job,
        generation: u32,
        stream: u32,
        flags: i32,
        pts: f64,
        sample: &mut Option<IMFSample>,
        audio_pts: &mut Option<f64>,
        audio_end: &mut Option<f64>,
    ) -> Result<(), String> {
        let next = match mf::refresh_sound(&self.reader, stream, flags) {
            Ok(Some(next)) if self.facts.sound != Some(next) => next,
            Ok(_) => return Ok(()),
            Err(e) if job.kind == Kind::Audio => return Err(e),
            Err(e) => {
                if logging() {
                    log!("audio format change failed ({e}); continuing silently");
                }
                mf::deselect_stream(&mut self.reader, stream);
                self.output = None;
                self.audio_queue = None;
                self.facts.sound = None;
                self.facts.meta.sound = false;
                self.audio = StreamTrack::Absent;
                self.pending_audio = None;
                self.audio_queued_end = None;
                *audio_end = None;
                *sample = None;
                {
                    let mut s = pipe.lock();
                    s.news.push(News::AudioLost);
                    step_eos(&mut s.eos, EosEvent::AudioMuted { generation });
                }
                (job.notify)();
                return Ok(());
            }
        };
        match plan_format_swap(
            self.output.is_some(),
            self.audio_queued_end,
            job.clock.get(),
            rune_core::time::now(),
        ) {
            FormatSwap::Immediate => {
                let (want, want_device) = {
                    let s = pipe.lock();
                    (s.sound, s.output_device.clone())
                };
                self.apply_audio_format(next, want, &want_device, &job.clock, audio_end);
            }
            FormatSwap::Stage { drain_until } => {
                let staged = sample.take().map(|s| (pts, s));
                if staged.is_some() {
                    *audio_pts = Some(pts);
                }
                self.pending_audio = Some(PendingAudio { next, drain_until, sample: staged });
            }
        }
        Ok(())
    }
}
