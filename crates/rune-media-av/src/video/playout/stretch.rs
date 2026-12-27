//! Pure-Rust WSOLA (waveform-similarity overlap-add) pitch-preserving time stretcher for
//! non-1x audio playout.
//!
//! Uses a 50%-overlapping periodic Hann window (exact constant overlap-add:
//! `w[i] + w[i + half] == 1.0`) and normalized cross-correlation to align each incoming grain's
//! phase with the natural continuation of the previous grain. Allocated lazily on the first
//! non-1x write so normal 1x playback allocates nothing, and performs zero heap allocations in
//! steady state.

use super::Feed;
use crate::audio::scrub::sanitize_sample;
use std::f32::consts::PI;

/// Target grain window duration in seconds (~40 ms -> 20 ms synthesis hop).
const WINDOW_SECS: f64 = 0.040;
/// Minimum even grain window length in frames (keeps low-rate unit tests accurate).
const MIN_WINDOW_FRAMES: usize = 16;
/// Maximum even grain window length in frames (bounds scratch memory at 384 kHz).
const MAX_WINDOW_FRAMES: usize = 4_096;
/// Maximum WSOLA correlation search radius in frames (~8 ms at 48 kHz).
const MAX_SEARCH_FRAMES: usize = 384;
/// Maximum channels folded into the cross-correlation score.
const MAX_CORR_CHANNELS: usize = 8;
/// Energy floor below which a reference or candidate segment is treated as silence.
const ENERGY_FLOOR: f32 = 1e-10;

/// One contiguous output chunk produced by [`TimeStretch::next_step`].
pub(super) enum StretchStep<'a> {
    /// Blended interleaved PCM for `samples.len() / channels` output frames.
    Audio(&'a [f32]),
    /// Silence for the given number of output frames (gap, underrun, or EOF).
    Silence(usize),
}

/// Stateful WSOLA time stretcher owned lazily by [`super::Playout`].
#[derive(Clone, Debug)]
pub(super) struct TimeStretch {
    channels: usize,
    sample_rate: f64,
    /// Periodic Hann window of length `2 * half`.
    window: Box<[f32]>,
    half: usize,
    search: usize,
    /// Natural continuation (`cur_grain[half..]`) of the previous grain, or `cur_grain[..half]`
    /// on the very first grain so playback enters at full amplitude without a 20 ms dip.
    prev_tail: Box<[f32]>,
    /// Active grain of length `2 * half` frames.
    cur_grain: Box<[f32]>,
    /// Contiguous scratch window of length `2 * half + 2 * search` frames.
    search_buf: Box<[f32]>,
    /// Scratch buffer holding one blended output slice of up to `half` frames.
    mix_buf: Box<[f32]>,
    grain_pos: usize,
    primed: bool,
    /// Whether `cur_grain` contained buffered source PCM so underrun/EOF fades out once and then
    /// returns to [`StretchStep::Silence`].
    cur_has_audio: bool,
}

impl TimeStretch {
    pub(super) fn new(channels: usize, sample_rate: f64) -> Self {
        let raw = (sample_rate * WINDOW_SECS).round();
        let w = if raw.is_finite() {
            (raw.clamp(MIN_WINDOW_FRAMES as f64, MAX_WINDOW_FRAMES as f64) as usize) & !1
        } else {
            MIN_WINDOW_FRAMES
        }
        .max(MIN_WINDOW_FRAMES);
        let half = w / 2;
        let search = (half / 2).min(MAX_SEARCH_FRAMES);
        let window: Box<[f32]> = (0..w)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * (i as f32) / (w as f32)).cos()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let span = w + 2 * search;
        Self {
            channels,
            sample_rate,
            window,
            half,
            search,
            prev_tail: vec![0.0; half * channels].into_boxed_slice(),
            cur_grain: vec![0.0; w * channels].into_boxed_slice(),
            search_buf: vec![0.0; span * channels].into_boxed_slice(),
            mix_buf: vec![0.0; half * channels].into_boxed_slice(),
            grain_pos: 0,
            primed: false,
            cur_has_audio: false,
        }
    }

    pub(super) fn matches(&self, channels: usize, sample_rate: f64) -> bool {
        self.channels == channels && self.sample_rate == sample_rate
    }

    pub(super) fn is_primed(&self) -> bool {
        self.primed
    }

    pub(super) fn reset(&mut self) {
        self.grain_pos = 0;
        self.primed = false;
        self.cur_has_audio = false;
    }

    /// Produces up to `max_frames` output frames anchored at media time `cursor` for playback
    /// speed `speed` (caller advances `cursor` by `frames * speed / sample_rate`).
    pub(super) fn next_step(
        &mut self,
        feed: &Feed,
        cursor: f64,
        max_frames: usize,
        speed: f64,
    ) -> StretchStep<'_> {
        let ch = self.channels;
        let half = self.half;
        if ch == 0 || max_frames == 0 {
            return StretchStep::Silence(0);
        }

        if !self.primed {
            let Some(next_pts) = feed.next_audio_pts(cursor, ch, self.sample_rate) else {
                return StretchStep::Silence(max_frames);
            };
            if next_pts > cursor {
                let gap_out = ((next_pts - cursor) * self.sample_rate / speed).floor();
                if !gap_out.is_finite() {
                    return StretchStep::Silence(max_frames);
                }
                if gap_out >= 1.0 {
                    let gap = gap_out.min(max_frames as f64) as usize;
                    return StretchStep::Silence(gap.max(1).min(max_frames));
                }
            }
            if !feed.read_window(cursor, &mut self.cur_grain, ch, self.sample_rate) {
                return StretchStep::Silence(max_frames.min(half));
            }
            // Match `prev_tail` to the first half so `w_out + w_in == 1.0` enters at full level;
            // `Playout` owns the 8 ms fade-in from silence or crossfade on a discontinuity.
            self.prev_tail.copy_from_slice(&self.cur_grain[..half * ch]);
            self.grain_pos = 0;
            self.primed = true;
            self.cur_has_audio = true;
        } else if self.grain_pos >= half {
            let prev_had_audio = self.cur_has_audio;
            self.prev_tail.copy_from_slice(&self.cur_grain[half * ch..]);
            let has_audio = self.load_aligned_grain(feed, cursor, prev_had_audio);
            if !prev_had_audio && !has_audio {
                self.reset();
                return StretchStep::Silence(max_frames.min(half));
            }
            self.cur_has_audio = has_audio;
            self.grain_pos = 0;
        }

        let step = max_frames.min(half - self.grain_pos);
        let gp0 = self.grain_pos;
        let win_in = &self.window[gp0..gp0 + step];
        let win_out = &self.window[gp0 + half..gp0 + half + step];
        let prev_frames = self.prev_tail[gp0 * ch..(gp0 + step) * ch].chunks_exact(ch);
        let cur_frames = self.cur_grain[gp0 * ch..(gp0 + step) * ch].chunks_exact(ch);
        let dst_frames = self.mix_buf[..step * ch].chunks_exact_mut(ch);
        for ((((&w_in, &w_out), prev_f), cur_f), dst_f) in
            win_in.iter().zip(win_out).zip(prev_frames).zip(cur_frames).zip(dst_frames)
        {
            for ((d, &p), &c) in dst_f.iter_mut().zip(prev_f).zip(cur_f) {
                *d = sanitize_sample(p * w_out + c * w_in);
            }
        }
        self.grain_pos += step;
        StretchStep::Audio(&self.mix_buf[..step * ch])
    }

    fn load_aligned_grain(&mut self, feed: &Feed, anchor_pts: f64, correlate: bool) -> bool {
        let ch = self.channels;
        let w = self.half * 2;
        let window_end = anchor_pts + w as f64 / self.sample_rate;
        if feed.next_audio_pts(anchor_pts, ch, self.sample_rate).is_none_or(|p| p >= window_end) {
            self.cur_grain.fill(0.0);
            return false;
        }
        let search = if correlate { self.search } else { 0 };
        if search == 0 {
            return feed.read_window(anchor_pts, &mut self.cur_grain, ch, self.sample_rate);
        }
        let span = w + 2 * search;
        let start_pts = anchor_pts - search as f64 / self.sample_rate;
        let has_audio =
            feed.read_window(start_pts, &mut self.search_buf[..span * ch], ch, self.sample_rate);
        if !has_audio {
            self.cur_grain.fill(0.0);
            return false;
        }
        let best_lag = self.find_best_lag(search);
        let lag_offset = (search as isize + best_lag) as usize;
        let src_start = lag_offset * ch;
        self.cur_grain.copy_from_slice(&self.search_buf[src_start..src_start + w * ch]);
        true
    }

    fn find_best_lag(&self, search: usize) -> isize {
        let ch = self.channels;
        let half = self.half;
        if ch == 0 || half == 0 || search == 0 {
            return 0;
        }
        let corr_ch = ch.min(MAX_CORR_CHANNELS);
        let stride = (half / 64).max(1);
        let prev = &self.prev_tail[..half * ch];

        let mut ref_energy = 0.0_f32;
        for f in (0..half).step_by(stride) {
            let base = f * ch;
            for c in 0..corr_ch {
                let r = prev[base + c];
                ref_energy += r * r;
            }
        }
        if ref_energy <= ENERGY_FLOOR {
            return 0;
        }

        let mut best_lag = 0_isize;
        let mut best_score = f32::NEG_INFINITY;
        for lag in -(search as isize)..=(search as isize) {
            let lag_offset = (search as isize + lag) as usize;
            let cand = &self.search_buf[lag_offset * ch..(lag_offset + half) * ch];
            let mut dot = 0.0_f32;
            let mut cand_energy = 0.0_f32;
            for f in (0..half).step_by(stride) {
                let base = f * ch;
                for c in 0..corr_ch {
                    let r = prev[base + c];
                    let s = cand[base + c];
                    dot += r * s;
                    cand_energy += s * s;
                }
            }
            let score = if cand_energy > ENERGY_FLOOR { dot / cand_energy.sqrt() } else { 0.0 };
            if score > best_score
                || (score == best_score && lag.unsigned_abs() < best_lag.unsigned_abs())
            {
                best_score = score;
                best_lag = lag;
            }
        }
        best_lag
    }
}
