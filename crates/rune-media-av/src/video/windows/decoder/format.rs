//! Deferred midstream audio format transitions, pre-warming, and recovery for [`Decoder`].

use super::super::audio::{self, Output, Queue};
use super::super::inbox::{News, Pipe};
use super::super::machine::Anchor;
use super::super::mf::{self, Sound};
use super::super::state::{EosEvent, StreamTrack, step_eos};
use super::{Decoder, Job, log, logging};
use crate::video::Kind;
use crate::video::playout::is_audible_rate;
use crate::win_com::mf::IMFSample;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

/// How far before `drain_until` (wall-clock) to open the next-format WASAPI stream so its
/// initialization completes before the boundary and playback starts without skipping.
pub(super) const PREWARM_LEAD: Duration = Duration::from_millis(80);
/// Minimum aggregate duration (seconds) of next-format PCM to prefetch across all staged queues
/// so a pre-warmed WASAPI stream's 100 ms ring buffer starts filled with real audio.
pub(super) const PREWARM_BUFFER_SECS: f64 = 0.15;
/// Maximum number of distinct staged format queues held concurrently in `pending_audio`.
pub(super) const MAX_PENDING_AUDIO: usize = 8;

/// A decoded audio format change waiting for previously queued audio to finish playing out
/// before its [`Queue`] and optional pre-warmed WASAPI [`Output`] replace the active ones.
pub(super) struct PendingAudio {
    pub(super) next: Sound,
    /// Unwrapped media time through which the preceding format's queued audio extends.
    pub(super) drain_until: f64,
    /// Pre-created queue populated with decoded `next`-format samples before `drain_until`.
    pub(super) queue: Queue,
    /// Unwrapped end time of the newest sample pushed into `queue`, if any.
    pub(super) queued_end: Option<f64>,
    /// Pre-warmed shared-mode WASAPI stream opened shortly before `drain_until` while unmuted.
    pub(super) output: Option<Output>,
    /// Prevents retrying a failed pre-warm on every wakeup until mute/unmute, pause, or re-route.
    pub(super) prewarm_tried: bool,
}

/// Whether a decoded audio format change should happen now or wait for queued PCM to drain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FormatSwap {
    /// No unheard preceding-format audio remains queued (packet 0, or already drained).
    Immediate,
    /// Keep draining the preceding format until the playback clock reaches `drain_until`.
    Stage { drain_until: f64 },
}

/// Next lifecycle transition for the front-most staged [`PendingAudio`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingAction {
    Wait,
    /// Playback paused or left an audible rate while a pre-warmed output was open: drop it and
    /// reopen the active output so `Clock`'s single wake slot returns to the active output.
    DropPrewarm,
    /// Within `PREWARM_LEAD` of `drain_until` while playing at an audible rate and unmuted: open
    /// `next` output.
    Prewarm,
    /// Playback clock reached `drain_until`: promote the staged queue (and pre-warmed output).
    Commit,
}

fn at_audio_rate(clock: Option<Anchor>) -> Option<Anchor> {
    clock.filter(|a| is_audible_rate(a.rate))
}

/// Decides whether switching audio formats should happen immediately or wait for `queued_end`.
///
/// Independent of mute state so a temporary mute preserves queued audio instead of wiping it.
pub(super) fn plan_format_swap(queued_end: Option<f64>, clock: Option<Anchor>, now: Instant) -> FormatSwap {
    let Some(end) = queued_end.filter(|e| e.is_finite()) else {
        return FormatSwap::Immediate;
    };
    match clock {
        Some(anchor) if anchor.position(now) >= end => FormatSwap::Immediate,
        _ => FormatSwap::Stage { drain_until: end },
    }
}

/// Chooses the format to adopt after a seek when a midstream format change was staged.
///
/// Returns `Some(cur)` only when a staged swap was discarded and the reader's active audio format
/// `cur` differs from `current_facts`; never blindly installs `pending.next` (which may no longer
/// match after `Reader::rebuild()`).
pub(super) fn resolve_seek_format(
    current_facts: Option<Sound>,
    had_pending: bool,
    reader_sound: Option<Sound>,
) -> Option<Sound> {
    had_pending.then_some(reader_sound).flatten().filter(|&cur| Some(cur) != current_facts)
}

/// Evaluates the next transition for a staged format change without mutating decoder state.
///
/// Commits only once the playback clock reaches `drain_until` (even while muted), keeping both
/// the old queue and the staged queue intact across temporary mute/unmute transitions.
pub(super) fn next_pending_action(
    drain_until: f64,
    has_output: bool,
    prewarm_tried: bool,
    can_prewarm: bool,
    clock: Option<Anchor>,
    now: Instant,
) -> PendingAction {
    if clock.is_some_and(|anchor| anchor.position(now) >= drain_until) {
        return PendingAction::Commit;
    }
    let Some(anchor) = at_audio_rate(clock) else {
        return if has_output { PendingAction::DropPrewarm } else { PendingAction::Wait };
    };
    if can_prewarm
        && !has_output
        && !prewarm_tried
        && anchor.when(drain_until).saturating_duration_since(now) <= PREWARM_LEAD
    {
        return PendingAction::Prewarm;
    }
    PendingAction::Wait
}

/// Next instant at which [`next_pending_action`] changes while the clock runs forward.
pub(super) fn pending_wake_at(
    drain_until: f64,
    has_output: bool,
    prewarm_tried: bool,
    can_prewarm: bool,
    clock: Option<Anchor>,
) -> Option<Instant> {
    let anchor = clock.filter(|a| a.rate > 0.0 && a.rate.is_finite())?;
    let drain_at = anchor.when(drain_until);
    if can_prewarm && !has_output && !prewarm_tried && at_audio_rate(clock).is_some() {
        Some(drain_at.checked_sub(PREWARM_LEAD).unwrap_or(anchor.at))
    } else {
        Some(drain_at)
    }
}

/// True when a pre-warm attempt (failed `Output::open` or dropped pre-warmed `Output`) cleared
/// `Clock`'s single wake slot while an active output must remain registered on it.
pub(super) const fn should_restore_active_wake(
    has_active_output: bool,
    prewarm_cleared_slot: bool,
) -> bool {
    has_active_output && prewarm_cleared_slot
}

/// Returns the earlier of a video-frame deadline and an optional pending-audio deadline.
pub(super) fn earlier_deadline(video_at: Instant, pending_at: Option<Instant>) -> Instant {
    pending_at.map_or(video_at, |p| video_at.min(p))
}

/// Returns whether another audio packet should be prefetched across all staged format queues.
///
/// Sums each entry's buffered duration (`queued_end - drain_until`, clamped to `>= 0`) and caps
/// the queue count at [`MAX_PENDING_AUDIO`] so rapid consecutive format changes cannot accumulate
/// unbounded queues (including while paused).
pub(super) fn should_prefetch_pending<I>(staged: I) -> bool
where
    I: IntoIterator<Item = (f64, Option<f64>)>,
    I::IntoIter: ExactSizeIterator,
{
    let iter = staged.into_iter();
    if iter.len() == 0 || iter.len() >= MAX_PENDING_AUDIO {
        return false;
    }
    let total: f64 = iter
        .filter_map(|(drain_until, queued_end)| Some((queued_end? - drain_until).max(0.0)))
        .sum();
    total.is_finite() && total < PREWARM_BUFFER_SECS
}

impl PendingAudio {
    fn new(next: Sound, drain_until: f64, gain: Option<f32>) -> Self {
        let queue = Queue::new(next);
        if let Some(gain) = gain {
            queue.set_gain(gain);
        }
        Self { next, drain_until, queue, queued_end: None, output: None, prewarm_tried: false }
    }

    fn push(&mut self, sample: &IMFSample, pts: f64, skip_before: f64) {
        if let Some(end) = self.queue.push(sample, pts, skip_before) {
            self.queued_end = Some(self.queued_end.map_or(end, |prev| prev.max(end)));
        }
    }
}

impl Decoder {
    /// True while aggregate staged PCM is below [`PREWARM_BUFFER_SECS`] and queue count is bounded.
    pub(super) fn wants_pending_prefetch(&self) -> bool {
        self.output.is_some()
            && should_prefetch_pending(self.pending_audio.iter().map(|p| (p.drain_until, p.queued_end)))
    }

    /// Pushes a decoded audio sample into the newest staged queue (if any) or the active queue,
    /// recording the opening PCM of a looping shared-reader video clip for seamless loop wraps.
    pub(super) fn push_audio_sample(
        &mut self,
        sample: &IMFSample,
        rel_pts: f64,
        pts: f64,
        skip_before: f64,
        looping: bool,
        audio_end: &mut Option<f64>,
    ) {
        if let Some(back) = self.pending_audio.back_mut() {
            self.loop_head.reset();
            back.push(sample, pts, skip_before);
            return;
        }
        let record = self.video.is_present()
            && self.audio_reader.is_none()
            && self.loop_head.wants_record(rel_pts, looping, self.facts.sound);
        let pushed = if record {
            let Some(pcm) = audio::samples(sample) else { return };
            self.loop_head.record(rel_pts, &pcm);
            if self.output.is_some() {
                self.audio_queue.as_ref().and_then(|q| q.push_pcm(pts, pcm, skip_before))
            } else {
                None
            }
        } else if self.output.is_some() {
            self.audio_queue.as_ref().and_then(|q| q.push(sample, pts, skip_before))
        } else {
            None
        };
        if let Some(end) = pushed {
            *audio_end = Some(audio_end.map_or(end, |prev| prev.max(end)));
            self.audio_queued_end = Some(self.audio_queued_end.map_or(end, |prev| prev.max(end)));
        }
    }

    /// Forwards gain updates to every staged queue (keeps pre-warmed streams and unmute in sync).
    pub(super) fn set_pending_audio_gain(&self, gain: f32) {
        for pending in &self.pending_audio {
            pending.queue.set_gain(gain);
        }
    }

    /// Closes any pre-warmed staged outputs without discarding their queued PCM.
    /// Returns `true` if at least one pre-warmed output was dropped.
    pub(super) fn drop_pending_outputs(&mut self) -> bool {
        let mut dropped = false;
        for pending in &mut self.pending_audio {
            dropped |= pending.output.take().is_some();
            pending.prewarm_tried = false;
        }
        dropped
    }

    /// Peeks the next transition for the front-most staged format change while `pipe` is locked.
    pub(super) fn peek_pending_action(&self, clock: Option<Anchor>, now: Instant) -> PendingAction {
        let Some(front) = self.pending_audio.front() else {
            return PendingAction::Wait;
        };
        next_pending_action(
            front.drain_until,
            front.output.is_some(),
            front.prewarm_tried,
            self.output.is_some(),
            clock,
            now,
        )
    }

    /// Next instant at which the front-most staged format change needs pre-warming or commit.
    pub(super) fn pending_audio_wake_at(&self, clock: Option<Anchor>) -> Option<Instant> {
        let front = self.pending_audio.front()?;
        pending_wake_at(
            front.drain_until,
            front.output.is_some(),
            front.prewarm_tried,
            self.output.is_some(),
            clock,
        )
    }

    /// Remaining sleep duration until the front-most staged format change needs pre-warming or commit.
    pub(super) fn pending_audio_patience(&self, clock: Option<Anchor>, now: Instant) -> Option<Duration> {
        let at = self.pending_audio_wake_at(clock)?;
        Some(at.saturating_duration_since(now) + Duration::from_millis(1))
    }

    /// Reopens the active output so `Clock`'s single wake slot points back to it after a pre-warm
    /// dropped or failed `Output::open` cleared the slot.
    fn restore_active_output_wake(
        &mut self,
        cleared_slot: bool,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
    ) {
        if should_restore_active_wake(self.output.is_some(), cleared_slot) {
            self.output = None;
            self.set_output(want, want_device, clock);
        }
    }

    /// Applies an output mute/unmute or device change and drops staged pre-warmed outputs when needed.
    pub(super) fn apply_output_change(
        &mut self,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
    ) {
        let device_changed = self.output_device != *want_device;
        self.set_output(want, want_device, clock);
        if (want.is_none() || device_changed) && !self.pending_audio.is_empty() {
            self.drop_pending_outputs();
        }
    }

    /// Applies a pending mute/device change or runs the ready pending-audio transition (used from
    /// `wait_until_due` so `Prewarm` never spins against an un-applied mute in the inbox).
    pub(super) fn step_pending_or_output(
        &mut self,
        cur_clock: Option<Anchor>,
        now: Instant,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
        audio_end: &mut Option<f64>,
    ) {
        if self.output_on != want.is_some() || self.output_device != *want_device {
            self.apply_output_change(want, want_device, clock);
            return;
        }
        let action = self.peek_pending_action(cur_clock, now);
        self.run_pending_action(action, want, want_device, clock, audio_end);
    }

    /// Executes a non-`Wait` [`PendingAction`] with the inbox mutex unlocked.
    pub(super) fn run_pending_action(
        &mut self,
        action: PendingAction,
        want: Option<f32>,
        want_device: &Option<String>,
        clock: &Arc<audio::Clock>,
        audio_end: &mut Option<f64>,
    ) {
        match action {
            PendingAction::Wait => {}
            PendingAction::DropPrewarm => {
                let dropped = self.drop_pending_outputs();
                self.restore_active_output_wake(dropped, want, want_device, clock);
            }
            PendingAction::Prewarm => {
                let failed = if let Some(front) = self.pending_audio.front_mut()
                    && front.output.is_none()
                    && !front.prewarm_tried
                    && let Some(gain) = want
                {
                    front.prewarm_tried = true;
                    front.queue.set_gain(gain);
                    match Output::open(&front.queue, clock.clone(), want_device.clone()) {
                        Ok(output) => {
                            front.output = Some(output);
                            false
                        }
                        Err(e) => {
                            eprintln!("rune: no sound for the clip: {e}");
                            true
                        }
                    }
                } else {
                    false
                };
                // `Output::open` overwrote and cleared `Clock::wake` before returning `Err`.
                self.restore_active_output_wake(failed, want, want_device, clock);
            }
            PendingAction::Commit => {
                let Some(front) = self.pending_audio.pop_front() else { return };
                if logging() {
                    log!("audio format changed {:?} -> {:?}", self.facts.sound, front.next);
                }
                // Drop the old output before moving in the pre-warmed one so its `clear_wake`
                // cannot touch the new stream's wake event (`Arc::ptr_eq`).
                self.output = None;
                self.facts.sound = Some(front.next);
                self.audio_queue = Some(front.queue);
                self.audio_queued_end = front.queued_end;
                *audio_end = front.queued_end;
                self.output = front.output;
                self.set_output(want, want_device, clock);
            }
        }
    }

    /// Applies a pending `Inbox::audio_track` switch with the inbox unlocked, returning a freshly
    /// locked inbox guard.
    pub(super) fn take_audio_track<'a>(
        &mut self,
        pipe: &'a Pipe,
        mut s: std::sync::MutexGuard<'a, super::super::inbox::Inbox>,
        job: &Job,
        audio_end: &mut Option<f64>,
    ) -> std::sync::MutexGuard<'a, super::super::inbox::Inbox> {
        let Some(id) = s.audio_track.take() else { return s };
        let (want, want_device) = (s.sound, s.output_device.clone());
        drop(s);
        let selected = match u32::try_from(id)
            .ok()
            .and_then(|index| mf::select_audio_stream(self.audio_reader.as_mut().unwrap_or(&mut self.reader), index).ok().map(|n| (index, n)))
        {
            Some((index, next)) => {
                self.pending_audio.clear();
                self.loop_head.reset();
                self.audio = StreamTrack::from_index(Some(index));
                self.apply_audio_format(next, want, &want_device, &job.clock, audio_end);
                Some(id)
            }
            None => self.audio.index().map(u64::from),
        };
        let mut s = pipe.lock();
        s.news.push(News::AudioTrackSelected(selected));
        drop(s);
        (job.notify)();
        pipe.lock()
    }

    fn apply_audio_format(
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
        self.loop_head.on_format_change();
        self.output = None;
        self.facts.sound = Some(next);
        self.audio_queue = Some(Queue::new(next));
        self.audio_queued_end = None;
        *audio_end = None;
        self.set_output(want, want_device, clock);
    }

    fn on_audio_format_error(
        &mut self,
        pipe: &Pipe,
        job: &Job,
        generation: u32,
        stream: Option<u32>,
        err: String,
        audio_end: &mut Option<f64>,
    ) -> Result<(), String> {
        if job.kind == Kind::Audio || self.audio_reader.is_some() {
            return Err(err);
        }
        if logging() {
            log!("audio format change failed ({err}); continuing silently");
        }
        if let Some(index) = stream {
            mf::deselect_stream(&mut self.reader, index);
        }
        self.pending_audio.clear();
        self.loop_head.reset();
        self.output = None;
        self.audio_queue = None;
        self.facts.sound = None;
        self.facts.meta.sound = false;
        self.audio = StreamTrack::Absent;
        self.audio_queued_end = None;
        *audio_end = None;
        {
            let mut s = pipe.lock();
            s.news.push(News::AudioLost);
            step_eos(&mut s.eos, EosEvent::AudioMuted { generation });
        }
        (job.notify)();
        Ok(())
    }

    /// Discards stale pre-seek staged audio and reconciles `facts.sound` against the reader's
    /// actual post-seek audio type (instead of blindly installing `pending.next`).
    pub(super) fn flush_pending_audio_for_seek(
        &mut self,
        pipe: &Pipe,
        job: &Job,
        generation: u32,
        audio_end: &mut Option<f64>,
    ) -> Result<(), String> {
        self.audio_queued_end = None;
        let had_pending = !self.pending_audio.is_empty();
        if !had_pending {
            return Ok(());
        }
        let had_prewarmed = self.drop_pending_outputs();
        self.pending_audio.clear();
        let reader_sound = match mf::current_sound_opt(self.audio_reader.as_ref().unwrap_or(&self.reader)) {
            Ok(sound) => sound,
            Err(e) => {
                return self.on_audio_format_error(
                    pipe, job, generation, self.audio.index(), e, audio_end,
                );
            }
        };
        let (want, want_device) = {
            let s = pipe.lock();
            (s.sound, s.output_device.clone())
        };
        if let Some(cur) = resolve_seek_format(self.facts.sound, had_pending, reader_sound) {
            self.apply_audio_format(cur, want, &want_device, &job.clock, audio_end);
        } else {
            self.restore_active_output_wake(had_prewarmed, want, &want_device, &job.clock);
        }
        Ok(())
    }

    /// Re-queries decoded audio format on MF media-type change. Swaps immediately when nothing
    /// unheard is queued (e.g. packet 0 or muted with empty queue), otherwise pre-creates and
    /// populates a staged [`Queue`] so queued PCM finishes draining and pre-warming eliminates
    /// WASAPI startup latency at the boundary.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn refresh_audio_format(
        &mut self,
        pipe: &Pipe,
        job: &Job,
        generation: u32,
        stream: u32,
        flags: i32,
        pts: f64,
        skip_before: f64,
        sample: &mut Option<IMFSample>,
        audio_pts: &mut Option<f64>,
        audio_end: &mut Option<f64>,
    ) -> Result<(), String> {
        let next = match mf::refresh_sound(self.audio_reader.as_ref().unwrap_or(&self.reader), stream, flags) {
            Ok(Some(next)) => next,
            Ok(None) => return Ok(()),
            Err(e) => {
                *sample = None;
                return self.on_audio_format_error(pipe, job, generation, Some(stream), e, audio_end);
            }
        };
        let (want, want_device) = {
            let s = pipe.lock();
            (s.sound, s.output_device.clone())
        };
        // Collapse consecutive zero-sample format notices without dropping any audio.
        let mut dropped_prewarm = false;
        while self.pending_audio.back().is_some_and(|b| b.queued_end.is_none()) {
            if let Some(empty) = self.pending_audio.pop_back() {
                dropped_prewarm |= empty.output.is_some();
            }
        }
        let active = self.pending_audio.back().map_or(self.facts.sound, |b| Some(b.next));
        if active == Some(next) {
            self.restore_active_output_wake(dropped_prewarm, want, &want_device, &job.clock);
            return Ok(());
        }
        let queued_end = self.pending_audio.back().map_or(self.audio_queued_end, |b| b.queued_end);
        let now = rune_core::time::now();
        if self.pending_audio.is_empty()
            && plan_format_swap(queued_end, job.clock.get(), now) == FormatSwap::Immediate
        {
            self.apply_audio_format(next, want, &want_device, &job.clock, audio_end);
            return Ok(());
        }
        self.loop_head.reset();
        self.restore_active_output_wake(dropped_prewarm, want, &want_device, &job.clock);
        let drain_until = queued_end.unwrap_or(pts);
        let mut pending = PendingAudio::new(next, drain_until, want);
        if let Some(s) = sample.take() {
            *audio_pts = Some(pts);
            pending.push(&s, pts, skip_before);
        }
        self.pending_audio.push_back(pending);
        Ok(())
    }

    /// Refreshes video color, nominal range, and HDR peak luminance when the decoder emits
    /// `MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED` (for example, HEVC/AV1 SPS/SEI HDR10 metadata
    /// populated on the first decoded sample) without changing the ring's bit depth or crop.
    pub(super) fn refresh_video_color(&mut self, pipe: &Pipe, job: &Job, stream: u32) {
        let Some(cur) = self.facts.picture else { return };
        let Ok(next) = mf::current_picture(&self.reader, stream) else { return };
        if mf::sample_bytes(next.format) != mf::sample_bytes(cur.format) || next.crop != cur.crop {
            return;
        }
        let hdr_peak_nits = next.hdr_peak_nits.or(cur.hdr_peak_nits);
        if next.format == cur.format && next.color == cur.color && hdr_peak_nits == cur.hdr_peak_nits {
            return;
        }
        let updated = mf::Picture {
            format: next.format,
            color: next.color,
            hdr_peak_nits,
            ..cur
        };
        self.facts.picture = Some(updated);
        let drop_layer = self.layer.is_some()
            && !super::super::machine::layer_supports_picture(updated.format, updated.color);
        if drop_layer {
            self.layer = None;
            self.presented_at = None;
        }
        {
            let mut s = pipe.lock();
            if drop_layer {
                super::super::state::step_layer(&mut s.layer, super::super::state::LayerEvent::Refuse);
            }
            s.news.push(News::Picture(updated));
        }
        (job.notify)();
    }
}
