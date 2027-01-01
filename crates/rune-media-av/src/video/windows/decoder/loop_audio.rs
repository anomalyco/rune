//! Bounded cache of a looping video clip's opening decoded PCM so the next pass's audio can be
//! queued as soon as the current pass's audio stream hits EOS.
//!
//! A single `IMFSourceReader` cannot seek its audio stream back to `0.0` while the video stream is
//! still draining its final frames. Because audio reads up to `playout::AHEAD` (1.0 s) ahead while
//! video runs only 2–3 frames ahead (or waits until each frame's display time on a
//! DirectComposition layer), the WASAPI render buffer (100 ms plus device latency) would otherwise
//! run dry at the loop seam and commit irreversible silence before `seek_readers(0.0)` runs.

use super::super::audio::Queue;
use super::super::mf::Sound;
use super::super::state::{loop_audio_skip, next_loop_epoch};
use super::Decoder;

/// Clip-relative seconds of opening decoded PCM retained for seamless loop wraps.
pub(super) const LOOP_HEAD_SECS: f64 = 0.5;
/// Hard byte cap on retained opening PCM (48 kHz stereo f32 is ~192 KiB for 0.5 s).
pub(super) const LOOP_HEAD_MAX_BYTES: usize = 1024 * 1024;
/// Hard packet-count cap on retained opening PCM.
pub(super) const LOOP_HEAD_MAX_CHUNKS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordState {
    /// Current pass did not start at `0.0` (or looping was off on its first packet).
    Idle,
    /// Current pass started at `0.0` and has not seen its first audio packet yet.
    Armed,
    /// Capturing contiguous opening packets from `0.0` until `LOOP_HEAD_SECS`, a cap, or EOS.
    Recording,
    /// Opening PCM is complete and ready to stage at the next loop seam.
    Ready,
}

#[derive(Clone, Debug)]
struct HeadChunk {
    rel_pts: f64,
    samples: Vec<f32>,
}

/// Metadata for opening PCM already pushed into the active [`Queue`] for an upcoming loop wrap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StagedLoop {
    pub(super) epoch: f64,
    pub(super) first_pts: f64,
    pub(super) end: f64,
    pub(super) prev_audio_end: Option<f64>,
    pub(super) prev_queued_end: Option<f64>,
}

/// Bounded opening-PCM cache and staging tracker for one [`Decoder`].
#[derive(Debug)]
pub(super) struct LoopHead {
    state: RecordState,
    sound: Option<Sound>,
    chunks: Vec<HeadChunk>,
    bytes: usize,
    staged: Option<StagedLoop>,
}

impl LoopHead {
    pub(super) fn new(start: f64) -> Self {
        let state = if start <= 0.0 { RecordState::Armed } else { RecordState::Idle };
        Self { state, sound: None, chunks: Vec::new(), bytes: 0, staged: None }
    }

    /// Discards cached PCM and any staged-loop marker (track switch, format change, or audio loss).
    pub(super) fn reset(&mut self) {
        self.state = RecordState::Idle;
        self.sound = None;
        self.chunks.clear();
        self.bytes = 0;
        self.staged = None;
    }

    /// Handles an immediate format change, staying armed if no packet has been read from `0.0` yet
    /// (for example, a packet-0 `CURRENTMEDIATYPECHANGED` notice).
    pub(super) fn on_format_change(&mut self) {
        if self.state == RecordState::Armed {
            self.staged = None;
            return;
        }
        self.reset();
    }

    /// Starts a new pass after a seek or loop wrap. Keeps a completed cache across seeks, drops
    /// any incomplete capture, and clears any staged-loop marker (callers flush on seek or take
    /// the marker before calling this on a loop wrap).
    pub(super) fn on_pass_start(&mut self, start: f64) {
        self.staged = None;
        if self.state == RecordState::Ready {
            return;
        }
        self.sound = None;
        self.chunks.clear();
        self.bytes = 0;
        self.state = if start <= 0.0 { RecordState::Armed } else { RecordState::Idle };
    }

    /// Returns `true` when the caller should decode and pass the packet at `rel_pts` to
    /// [`Self::record`]. Transitions out of `Armed`/`Recording` without allocating when looping is
    /// off or the head window is full.
    pub(super) fn wants_record(&mut self, rel_pts: f64, looping: bool, sound: Option<Sound>) -> bool {
        let Some(sound) = sound else {
            return false;
        };
        if !rel_pts.is_finite() {
            return false;
        }
        match self.state {
            RecordState::Idle | RecordState::Ready => false,
            RecordState::Armed => {
                if !looping || rel_pts >= LOOP_HEAD_SECS {
                    self.state = RecordState::Idle;
                    return false;
                }
                self.sound = Some(sound);
                self.state = RecordState::Recording;
                true
            }
            RecordState::Recording => {
                if !looping || self.sound != Some(sound) {
                    self.reset();
                    return false;
                }
                if rel_pts >= LOOP_HEAD_SECS || self.chunks.len() >= LOOP_HEAD_MAX_CHUNKS {
                    self.finish_recording();
                    return false;
                }
                true
            }
        }
    }

    /// Appends one decoded opening packet after [`Self::wants_record`] returned `true`.
    pub(super) fn record(&mut self, rel_pts: f64, samples: &[f32]) {
        if self.state != RecordState::Recording || samples.is_empty() {
            return;
        }
        let add = samples.len().saturating_mul(size_of::<f32>());
        if self.bytes.saturating_add(add) > LOOP_HEAD_MAX_BYTES
            || self.chunks.len() >= LOOP_HEAD_MAX_CHUNKS
        {
            self.finish_recording();
            return;
        }
        self.bytes += add;
        self.chunks.push(HeadChunk { rel_pts, samples: samples.to_vec() });
    }

    /// Seals a capture when the audio stream hits EOS on a clip shorter than [`LOOP_HEAD_SECS`].
    pub(super) fn on_audio_eos(&mut self) {
        if self.state == RecordState::Recording {
            self.finish_recording();
        }
    }

    fn finish_recording(&mut self) {
        self.state = if self.chunks.is_empty() { RecordState::Idle } else { RecordState::Ready };
    }

    /// Pushes the cached opening PCM into `queue` at `next_epoch` once per pass, returning the
    /// unwrapped end time of the newest staged chunk.
    pub(super) fn stage(
        &mut self,
        queue: &Queue,
        sound: Option<Sound>,
        next_epoch: f64,
        prev_audio_end: Option<f64>,
        prev_queued_end: Option<f64>,
    ) -> Option<f64> {
        if self.staged.is_some()
            || self.state != RecordState::Ready
            || self.sound != sound
            || !next_epoch.is_finite()
        {
            return None;
        }
        let skip = loop_audio_skip(next_epoch, prev_audio_end);
        let mut first_pts: Option<f64> = None;
        let mut end: Option<f64> = None;
        for chunk in &self.chunks {
            let pts = next_epoch + chunk.rel_pts;
            if let Some(chunk_end) = queue.push_pcm(pts, chunk.samples.clone(), skip) {
                first_pts.get_or_insert(pts);
                end = Some(end.map_or(chunk_end, |prev| prev.max(chunk_end)));
            }
        }
        let (first_pts, end) = (first_pts?, end?);
        self.staged = Some(StagedLoop {
            epoch: next_epoch,
            first_pts,
            end,
            prev_audio_end,
            prev_queued_end,
        });
        Some(end)
    }

    pub(super) fn take_staged(&mut self) -> Option<StagedLoop> {
        self.staged.take()
    }

    #[cfg(test)]
    pub(super) fn is_ready(&self) -> bool {
        self.state == RecordState::Ready
    }

    #[cfg(test)]
    pub(super) fn is_staged(&self) -> bool {
        self.staged.is_some()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Decoder {
    /// Stages the cached opening PCM for the next loop pass once a shared-reader video clip's
    /// audio hits EOS while video is still draining, or removes it if looping was turned off.
    pub(super) fn sync_loop_head(
        &mut self,
        looping: bool,
        ended: bool,
        epoch: f64,
        audio_end: Option<f64>,
    ) {
        if !looping {
            self.unstage_loop_head();
            return;
        }
        if ended
            || self.audio_reader.is_some()
            || !self.video.is_open()
            || !self.audio.is_ended()
            || self.output.is_none()
            || !self.pending_audio.is_empty()
            || !self.facts.meta.duration.is_finite()
            || self.facts.meta.duration <= 0.0
        {
            return;
        }
        let Some(queue) = &self.audio_queue else { return };
        let next_epoch = next_loop_epoch(epoch, self.facts.meta.duration, audio_end);
        if let Some(end) = self.loop_head.stage(
            queue,
            self.facts.sound,
            next_epoch,
            audio_end,
            self.audio_queued_end,
        ) {
            self.audio_queued_end = Some(self.audio_queued_end.map_or(end, |prev| prev.max(end)));
        }
    }

    /// Consumes any staged opening PCM when a loop wrap lands at `epoch`, returning
    /// `(initial_audio_end, skip_before)` for the new pass and arming capture if not yet ready.
    pub(super) fn take_loop_head(
        &mut self,
        epoch: f64,
        active_audio_end: Option<f64>,
    ) -> (Option<f64>, f64) {
        let staged_end = match self.loop_head.take_staged() {
            Some(st) if st.epoch == epoch => Some(st.end),
            Some(st) => {
                self.discard_staged(st);
                None
            }
            None => None,
        };
        let skip_end = match (active_audio_end, staged_end) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.loop_head.on_pass_start(0.0);
        (staged_end, loop_audio_skip(epoch, skip_end))
    }

    /// Removes any pre-queued next-loop PCM if looping was disabled before the wrap landed.
    pub(super) fn unstage_loop_head(&mut self) {
        if let Some(st) = self.loop_head.take_staged() {
            self.discard_staged(st);
        }
    }

    fn discard_staged(&mut self, st: StagedLoop) {
        if let Some(queue) = &self.audio_queue {
            queue.discard_staged(st.prev_audio_end, st.first_pts);
        }
        self.audio_queued_end = st.prev_queued_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOUND: Sound = Sound { channels: 2, rate: 1_000 };

    fn pkt(frames: usize, val: f32) -> Vec<f32> {
        vec![val; frames * 2]
    }

    #[test]
    fn records_opening_window_once_and_stages_across_loop_seam() {
        let mut head = LoopHead::new(0.0);
        let queue = Queue::new(SOUND);
        for i in 0..6 {
            let t = i as f64 * 0.1;
            if head.wants_record(t, true, Some(SOUND)) {
                head.record(t, &pkt(100, 0.5));
            }
        }
        assert!(head.is_ready());
        // 5 packets * 100 frames * 2 ch * 4 bytes = 4000 bytes (0.0..0.5 s).
        assert_eq!(head.bytes(), 4_000);

        // Pass 1 ended at 3.008 s (slightly past 3.0 s from AAC padding).
        let pass1_end = queue.push_pcm(2.908, pkt(100, 0.25), 0.0).unwrap();
        let staged_end = head.stage(&queue, Some(SOUND), 3.0, Some(pass1_end), Some(pass1_end));
        assert_eq!(staged_end, Some(3.5));
        assert!(head.is_staged());
        // Staging again in the same pass is a no-op.
        assert_eq!(head.stage(&queue, Some(SOUND), 3.0, Some(pass1_end), Some(3.5)), None);

        // Duplicate packets from the re-seeked pass ending <= 3.5 are dropped on push.
        assert_eq!(queue.push_pcm(3.0, pkt(100, 0.9), 3.5), None);
        assert_eq!(queue.push_pcm(3.4, pkt(100, 0.9), 3.5), None);
        // Next packet at 3.5..3.6 appends seamlessly.
        assert_eq!(queue.push_pcm(3.5, pkt(100, 0.75), 3.5), Some(3.6));

        let st = head.take_staged().unwrap();
        assert_eq!(st.epoch, 3.0);
        assert_eq!(st.first_pts, 3.0);
        assert_eq!(st.end, 3.5);
        // Completed cache survives seeks to mid-clip and loop wraps.
        head.on_pass_start(1.5);
        assert!(head.is_ready());
        assert!(!head.is_staged());
    }

    #[test]
    fn skips_recording_when_not_looping_or_started_mid_clip() {
        let mut mid = LoopHead::new(1.0);
        assert!(!mid.wants_record(1.0, true, Some(SOUND)));
        assert!(!mid.is_ready());
        // Re-arms on the next pass starting at 0.0.
        mid.on_pass_start(0.0);
        assert!(mid.wants_record(0.0, true, Some(SOUND)));
        mid.record(0.0, &pkt(100, 0.2));
        // Short clip EOS seals the capture.
        mid.on_audio_eos();
        assert!(mid.is_ready());

        // Non-looping clip does not record a partial head if looping turns on at 0.2 s.
        let mut late = LoopHead::new(0.0);
        assert!(!late.wants_record(0.0, false, Some(SOUND)));
        assert!(!late.wants_record(0.2, true, Some(SOUND)));
        assert_eq!(late.bytes(), 0);
        assert!(!late.is_ready());
    }

    #[test]
    fn drops_partial_capture_on_seek_and_respects_format_and_byte_caps() {
        let mut head = LoopHead::new(0.0);
        // Packet-0 format change keeps Armed state.
        head.on_format_change();
        assert!(head.wants_record(0.0, true, Some(SOUND)));
        head.record(0.0, &pkt(100, 0.1));
        // Seeking away mid-capture discards the partial head.
        head.on_pass_start(0.5);
        assert_eq!(head.bytes(), 0);
        assert!(!head.is_ready());

        // Byte cap seals recording without exceeding LOOP_HEAD_MAX_BYTES.
        head.on_pass_start(0.0);
        let big = vec![0.1_f32; (LOOP_HEAD_MAX_BYTES / size_of::<f32>()) - 16];
        assert!(head.wants_record(0.0, true, Some(SOUND)));
        head.record(0.0, &big);
        assert!(head.wants_record(0.1, true, Some(SOUND)));
        head.record(0.1, &[0.1_f32; 32]);
        assert!(head.is_ready());
        assert!(head.bytes() <= LOOP_HEAD_MAX_BYTES);

        // Mismatched format refuses to stage; format change clears completed cache.
        let other = Sound { channels: 1, rate: 44_100 };
        let queue = Queue::new(other);
        assert_eq!(head.stage(&queue, Some(other), 3.0, None, None), None);
        head.on_format_change();
        assert!(!head.is_ready());
        assert_eq!(head.bytes(), 0);
    }

    #[test]
    fn unstaging_removes_only_next_pass_chunks() {
        let mut head = LoopHead::new(0.0);
        assert!(head.wants_record(0.0, true, Some(SOUND)));
        head.record(0.0, &pkt(100, 0.5));
        head.on_audio_eos();

        let queue = Queue::new(SOUND);
        let pass1_end = queue.push_pcm(2.908, pkt(100, 0.25), 0.0).unwrap();
        assert_eq!(head.stage(&queue, Some(SOUND), 3.0, Some(pass1_end), Some(pass1_end)), Some(3.1));
        let st = head.take_staged().unwrap();
        queue.discard_staged(st.prev_audio_end, st.first_pts);
        // Re-staging succeeds because only the staged pass-2 chunk was removed.
        assert_eq!(head.stage(&queue, Some(SOUND), 3.0, Some(pass1_end), Some(pass1_end)), Some(3.1));
    }
}
