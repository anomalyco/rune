//! Streaming onset / energy-flux beat marker detector running in bounded `O(1)` working memory
//! alongside waveform mipmap construction.

use crate::audio::scrub::sanitize_sample;

/// Local moving-average window in analysis hops (~430 ms at 10 ms/hop).
const HISTORY_HOPS: usize = 43;
/// Minimum positive energy flux required to consider a transient onset (suppresses silence/noise).
const MIN_ONSET_FLUX: f32 = 0.015;
/// Hard ceiling on stored beat markers per clip so memory stays bounded on multi-hour files.
const MAX_BEAT_MARKERS: usize = 65_536;

/// Detected rhythmic beat or transient onset marker in a [`WaveformMipmap`](super::WaveformMipmap).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeatMarker {
    /// Timeline PCM frame index of the detected onset.
    pub frame: u64,
    /// Normalized relative onset strength in `0.0..=1.0`.
    pub strength: f32,
}

impl BeatMarker {
    /// Timestamp of this marker in seconds at `sample_rate` (`0.0` if `sample_rate == 0`).
    #[must_use]
    pub fn time_secs(self, sample_rate: u32) -> f64 {
        if sample_rate == 0 {
            0.0
        } else {
            (self.frame as f64) / (sample_rate as f64)
        }
    }
}

/// Single-pass streaming beat detector operating on 10 ms RMS energy hops.
pub(super) struct StreamingBeatDetector {
    channels: usize,
    hop_frames: usize,
    min_spacing_frames: u64,
    threshold_mult: f32,
    cur_sq_sum: f64,
    cur_frames: usize,
    hop_start_frame: u64,
    prev_energy: f32,
    has_prev_energy: bool,
    prev_flux: f32,
    prev_prev_flux: f32,
    prev_hop_frame: u64,
    prev_threshold: f32,
    has_prev_flux: bool,
    history: [f32; HISTORY_HOPS],
    hist_idx: usize,
    hist_len: usize,
    hist_sum: f32,
    last_beat_frame: Option<u64>,
    markers: Vec<BeatMarker>,
}

impl StreamingBeatDetector {
    pub(super) fn new(
        sample_rate: u32,
        channels: u16,
        sensitivity: f32,
        min_spacing_ms: u32,
    ) -> Self {
        let hop_frames = ((sample_rate as usize) / 100).clamp(64, 2_048);
        let min_spacing_frames =
            ((sample_rate as u64).saturating_mul(u64::from(min_spacing_ms))) / 1_000;
        let sens = if sensitivity.is_finite() {
            sensitivity.clamp(0.0, 1.0)
        } else {
            0.5
        };
        // Higher sensitivity lowers the adaptive threshold multiplier (3.2x -> 1.4x).
        let threshold_mult = 3.2 - 1.8 * sens;
        Self {
            channels: usize::from(channels).max(1),
            hop_frames,
            min_spacing_frames,
            threshold_mult,
            cur_sq_sum: 0.0,
            cur_frames: 0,
            hop_start_frame: 0,
            prev_energy: 0.0,
            has_prev_energy: false,
            prev_flux: 0.0,
            prev_prev_flux: 0.0,
            prev_hop_frame: 0,
            prev_threshold: MIN_ONSET_FLUX,
            has_prev_flux: false,
            history: [0.0; HISTORY_HOPS],
            hist_idx: 0,
            hist_len: 0,
            hist_sum: 0.0,
            last_beat_frame: None,
            markers: Vec::new(),
        }
    }

    pub(super) fn push_interleaved(&mut self, start_frame: u64, samples: &[f32]) {
        let ch = self.channels;
        let frames = samples.len() / ch;
        let ch_inv = 1.0 / (ch as f64);
        for i in 0..frames {
            if self.cur_frames == 0 {
                self.hop_start_frame = start_frame.saturating_add(i as u64);
            }
            let base = i * ch;
            let mut mono = 0.0f64;
            for c in 0..ch {
                mono += f64::from(sanitize_sample(samples[base + c]));
            }
            mono *= ch_inv;
            self.cur_sq_sum += mono * mono;
            self.cur_frames += 1;
            if self.cur_frames >= self.hop_frames {
                let energy = (self.cur_sq_sum / (self.cur_frames as f64)).sqrt() as f32;
                let hop_frame = self.hop_start_frame;
                self.cur_sq_sum = 0.0;
                self.cur_frames = 0;
                self.push_hop(hop_frame, energy);
            }
        }
    }

    fn push_hop(&mut self, hop_frame: u64, energy: f32) {
        let flux = if self.has_prev_energy {
            (energy - self.prev_energy).max(0.0)
        } else {
            self.has_prev_energy = true;
            energy.max(0.0)
        };
        self.prev_energy = energy;

        let mean_flux = if self.hist_len > 0 {
            self.hist_sum / (self.hist_len as f32)
        } else {
            0.0
        };
        let threshold = (mean_flux * self.threshold_mult).max(MIN_ONSET_FLUX);

        if self.has_prev_flux {
            self.maybe_emit_peak(flux);
        }

        // Record current hop as candidate for next-hop local peak test.
        self.prev_prev_flux = self.prev_flux;
        self.prev_flux = flux;
        self.prev_hop_frame = hop_frame;
        self.prev_threshold = threshold;
        self.has_prev_flux = true;

        // Update bounded rolling history.
        if self.hist_len == HISTORY_HOPS {
            self.hist_sum = (self.hist_sum - self.history[self.hist_idx]).max(0.0);
        } else {
            self.hist_len += 1;
        }
        self.history[self.hist_idx] = flux;
        self.hist_sum += flux;
        self.hist_idx = (self.hist_idx + 1) % HISTORY_HOPS;
    }

    fn maybe_emit_peak(&mut self, next_flux: f32) {
        if self.markers.len() >= MAX_BEAT_MARKERS {
            return;
        }
        let is_peak = self.prev_flux >= self.prev_prev_flux
            && self.prev_flux >= next_flux
            && self.prev_flux > self.prev_threshold
            && self.prev_flux >= MIN_ONSET_FLUX;
        if !is_peak {
            return;
        }
        if let Some(last) = self.last_beat_frame
            && self.prev_hop_frame.saturating_sub(last) < self.min_spacing_frames
        {
            return;
        }
        let denom = (self.prev_threshold * 3.0).max(MIN_ONSET_FLUX);
        let strength = (self.prev_flux / denom).clamp(0.0, 1.0);
        self.last_beat_frame = Some(self.prev_hop_frame);
        self.markers.push(BeatMarker {
            frame: self.prev_hop_frame,
            strength,
        });
    }

    pub(super) fn finish(mut self) -> Box<[BeatMarker]> {
        if self.cur_frames > 0 {
            let energy = (self.cur_sq_sum / (self.cur_frames as f64)).sqrt() as f32;
            let hop_frame = self.hop_start_frame;
            self.cur_sq_sum = 0.0;
            self.cur_frames = 0;
            self.push_hop(hop_frame, energy);
        }
        if self.has_prev_flux {
            self.maybe_emit_peak(0.0);
        }
        self.markers.into_boxed_slice()
    }
}