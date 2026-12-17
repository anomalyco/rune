//! Real-time JKL shuttle and single-frame scrub audio renderer ([`ShuttleTransport`]) with
//! pure-Rust WSOLA/overlap-add pitch-preserved `±2x` time-scaling, Hann-windowed single-frame
//! scrub blips, and raised-cosine de-click crossfades.

use super::shuttle::{
    ShuttleConfig, ShuttleEffect, ShuttleEffects, ShuttleEvent, ShuttleRate, ShuttleState,
    step_shuttle,
};
use super::{PcmWindowSource, PcmWindowStreamer, ScrubError, sanitize_sample};
use crate::clock::FrameIndex;
use std::f32::consts::PI;

/// Maximum WSOLA correlation search radius in frames.
const MAX_WSOLA_SEARCH_FRAMES: usize = 128;
/// Pre-allocated contiguous read scratch window in frames.
const READ_SCRATCH_FRAMES: usize = 4_096;

/// Real-time JKL shuttle and single-frame scrub audio renderer with pre-allocated scratch and
/// WSOLA/overlap-add grain buffers (zero steady-state heap allocations).
#[derive(Debug)]
pub struct ShuttleTransport {
    config: ShuttleConfig,
    state: ShuttleState,
    channels: usize,
    /// Last rendered interleaved frame, used as the start anchor for raised-cosine de-click ramps.
    last_sample: Box<[f32]>,
    /// Snapshot of `last_sample` taken when a de-click transition begins.
    ramp_from: Box<[f32]>,
    ramp_remaining: usize,
    ramp_total: usize,
    /// Precomputed periodic Hann window of length `ola_window_frames`.
    ola_window: Box<[f32]>,
    ola_half: usize,
    ola_search: usize,
    ola_prev_tail: Box<[f32]>,
    ola_cur_grain: Box<[f32]>,
    ola_search_buf: Box<[f32]>,
    ola_grain_pos: usize,
    ola_primed: bool,
    ola_active_rate: ShuttleRate,
    /// Pre-allocated scratch for contiguous window reads.
    read_scratch: Box<[f32]>,
}

impl ShuttleTransport {
    /// Builds a new transport starting in [`ShuttleState::Paused`] at frame `0`.
    #[must_use]
    pub fn new(config: ShuttleConfig) -> Self {
        let ch = usize::from(config.channels());
        let w = config.ola_window_len();
        let half = w / 2;
        let search = (half / 4).min(MAX_WSOLA_SEARCH_FRAMES);
        let ola_window: Box<[f32]> = (0..w)
            .map(|i| 0.5 * (1.0 - (2.0 * PI * (i as f32) / (w as f32)).cos()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let search_buf_frames = w + 2 * search;
        Self {
            config,
            state: ShuttleState::Paused {
                position_frames: 0.0,
            },
            channels: ch,
            last_sample: vec![0.0; ch].into_boxed_slice(),
            ramp_from: vec![0.0; ch].into_boxed_slice(),
            ramp_remaining: 0,
            ramp_total: 0,
            ola_window,
            ola_half: half,
            ola_search: search,
            ola_prev_tail: vec![0.0; half * ch].into_boxed_slice(),
            ola_cur_grain: vec![0.0; w * ch].into_boxed_slice(),
            ola_search_buf: vec![0.0; search_buf_frames * ch].into_boxed_slice(),
            ola_grain_pos: 0,
            ola_primed: false,
            ola_active_rate: ShuttleRate::Paused,
            read_scratch: vec![0.0; READ_SCRATCH_FRAMES * ch].into_boxed_slice(),
        }
    }

    /// Current transport configuration.
    #[must_use]
    pub const fn config(&self) -> ShuttleConfig {
        self.config
    }

    /// Current explicit [`ShuttleState`].
    #[must_use]
    pub const fn state(&self) -> ShuttleState {
        self.state
    }

    /// Current active [`ShuttleRate`].
    #[must_use]
    pub const fn rate(&self) -> ShuttleRate {
        self.state.rate()
    }

    /// Current timeline playhead position in fractional PCM frames.
    #[must_use]
    pub const fn position_frames(&self) -> f64 {
        self.state.position_frames()
    }

    /// Current timeline playhead quantized to rational video [`FrameIndex`].
    #[must_use]
    pub fn current_video_frame(&self) -> FrameIndex {
        self.config
            .pcm_to_video_frame(self.position_frames().max(0.0).floor() as u64)
    }

    /// Processes a [`ShuttleEvent`], updating the state machine and arming de-click envelopes.
    pub fn handle_event(&mut self, event: ShuttleEvent) -> ShuttleEffects {
        let prev_rate = self.state.rate();
        let effects = step_shuttle(&mut self.state, event, &self.config);
        if effects.contains(ShuttleEffect::DeclickRamp) && self.config.declick_len() > 0 {
            self.ramp_from.copy_from_slice(&self.last_sample);
            self.ramp_total = self.config.declick_len();
            self.ramp_remaining = self.config.declick_len();
        }
        let next_rate = self.state.rate();
        if matches!(event, ShuttleEvent::SeekFrame(_))
            || !next_rate.is_pitch_preserved()
            || next_rate != prev_rate
        {
            self.ola_primed = false;
            self.ola_grain_pos = 0;
            self.ola_active_rate = next_rate;
        }
        effects
    }

    /// Renders `dst.len() / channels` interleaved `f32` frames from `source` into `dst` with zero
    /// heap allocations. Returns the number of whole frames rendered.
    pub fn render(
        &mut self,
        source: &dyn PcmWindowSource,
        dst: &mut [f32],
    ) -> Result<usize, ScrubError> {
        let ch = self.channels;
        if !dst.len().is_multiple_of(ch) {
            return Err(ScrubError::InvalidFormat(format!(
                "render buffer length {} is not a multiple of {ch} channels",
                dst.len()
            )));
        }
        let total_out_frames = dst.len() / ch;
        if total_out_frames == 0 {
            return Ok(0);
        }

        let mut written = 0usize;
        while written < total_out_frames {
            let slice = &mut dst[written * ch..];
            let step_frames = match self.state {
                ShuttleState::Paused { .. } => {
                    slice.fill(0.0);
                    self.apply_declick_in_place(slice);
                    total_out_frames - written
                }
                ShuttleState::Shuttling {
                    rate:
                        rate @ (ShuttleRate::Fwd4x
                        | ShuttleRate::Rev4x
                        | ShuttleRate::Fwd8x
                        | ShuttleRate::Rev8x),
                    ..
                } => {
                    let rem = total_out_frames - written;
                    self.advance_muted_shuttle(rate, rem);
                    slice.fill(0.0);
                    self.apply_declick_in_place(slice);
                    rem
                }
                ShuttleState::Shuttling {
                    rate: ShuttleRate::Fwd1x,
                    ..
                } => self.render_unit_speed(source, slice, false)?,
                ShuttleState::Shuttling {
                    rate: ShuttleRate::Rev1x,
                    ..
                } => self.render_unit_speed(source, slice, true)?,
                ShuttleState::Shuttling {
                    rate: ShuttleRate::Fwd2x,
                    ..
                } => self.render_ola_2x(source, slice, false)?,
                ShuttleState::Shuttling {
                    rate: ShuttleRate::Rev2x,
                    ..
                } => self.render_ola_2x(source, slice, true)?,
                ShuttleState::Shuttling {
                    rate: ShuttleRate::Paused,
                    position_frames,
                } => {
                    self.state = ShuttleState::Paused { position_frames };
                    slice.fill(0.0);
                    self.apply_declick_in_place(slice);
                    total_out_frames - written
                }
                ShuttleState::FrameBlip { .. } => self.render_frame_blip(source, slice)?,
            };
            written += step_frames;
        }
        Ok(total_out_frames)
    }

    /// Updates `streamer`'s prefetch cursor for the current playhead and direction, then renders
    /// one interleaved `f32` quantum from `streamer`'s bounded ring without blocking on I/O.
    pub fn render_from_streamer(
        &mut self,
        streamer: &PcmWindowStreamer,
        dst: &mut [f32],
    ) -> Result<usize, ScrubError> {
        let pos = self.position_frames().max(0.0) as u64;
        let reverse = match self.state {
            ShuttleState::Shuttling { rate, .. } => rate.is_reverse(),
            ShuttleState::FrameBlip { direction, .. } => direction < 0,
            ShuttleState::Paused { .. } => false,
        };
        streamer.set_cursor(pos, reverse);
        self.render(streamer, dst)
    }

    fn advance_muted_shuttle(&mut self, rate: ShuttleRate, frames: usize) {
        let total_f = self.config.total_frames() as f64;
        let next_pos = self.state.position_frames() + rate.speed_f64() * (frames as f64);
        if rate.is_forward() && next_pos >= total_f {
            self.state = ShuttleState::Paused {
                position_frames: total_f,
            };
        } else if rate.is_reverse() && next_pos <= 0.0 {
            self.state = ShuttleState::Paused {
                position_frames: 0.0,
            };
        } else {
            self.state = ShuttleState::Shuttling {
                rate,
                position_frames: next_pos,
            };
        }
    }

    fn render_unit_speed(
        &mut self,
        source: &dyn PcmWindowSource,
        dst: &mut [f32],
        reverse: bool,
    ) -> Result<usize, ScrubError> {
        let ch = self.channels;
        let max_frames = (dst.len() / ch).min(READ_SCRATCH_FRAMES);
        let pos_u64 = self.state.position_frames().max(0.0).floor() as u64;
        let total = self.config.total_frames();

        if !reverse {
            if pos_u64 >= total {
                self.arm_boundary_pause(total as f64);
                return Ok(0);
            }
            let avail = (total - pos_u64).min(max_frames as u64) as usize;
            let read = self.read_clamped(source, pos_u64, avail)?;
            let valid_samples = read * ch;
            let out_slice = &mut dst[..avail * ch];
            for (d, &s) in out_slice[..valid_samples]
                .iter_mut()
                .zip(&self.read_scratch[..valid_samples])
            {
                *d = sanitize_sample(s);
            }
            out_slice[valid_samples..].fill(0.0);
            self.apply_declick_in_place(out_slice);
            let next_pos = pos_u64.saturating_add(avail as u64);
            if next_pos >= total {
                self.arm_boundary_pause(total as f64);
            } else {
                self.state = ShuttleState::Shuttling {
                    rate: ShuttleRate::Fwd1x,
                    position_frames: next_pos as f64,
                };
            }
            Ok(avail)
        } else {
            if pos_u64 == 0 {
                self.arm_boundary_pause(0.0);
                return Ok(0);
            }
            let avail = pos_u64.min(max_frames as u64) as usize;
            let start = pos_u64 - avail as u64;
            let read = self.read_clamped(source, start, avail)?;
            let pad_samples = (avail - read) * ch;
            let out_slice = &mut dst[..avail * ch];
            out_slice[..pad_samples].fill(0.0);
            for (dst_f, src_f) in out_slice[pad_samples..]
                .chunks_exact_mut(ch)
                .zip(self.read_scratch[..read * ch].chunks_exact(ch).rev())
            {
                for (d, &s) in dst_f.iter_mut().zip(src_f) {
                    *d = sanitize_sample(s);
                }
            }
            self.apply_declick_in_place(out_slice);
            if start == 0 {
                self.arm_boundary_pause(0.0);
            } else {
                self.state = ShuttleState::Shuttling {
                    rate: ShuttleRate::Rev1x,
                    position_frames: start as f64,
                };
            }
            Ok(avail)
        }
    }

    fn render_ola_2x(
        &mut self,
        source: &dyn PcmWindowSource,
        dst: &mut [f32],
        reverse: bool,
    ) -> Result<usize, ScrubError> {
        let ch = self.channels;
        let out_frames = dst.len() / ch;
        let total = self.config.total_frames() as f64;
        let rate = if reverse {
            ShuttleRate::Rev2x
        } else {
            ShuttleRate::Fwd2x
        };

        let mut rendered = 0usize;
        while rendered < out_frames {
            let pos = self.state.position_frames();
            if (!reverse && pos >= total) || (reverse && pos <= 0.0) {
                let bound = if reverse { 0.0 } else { total };
                self.arm_boundary_pause(bound);
                break;
            }
            if !self.ola_primed || self.ola_active_rate != rate {
                self.ola_prev_tail.fill(0.0);
                self.load_grain_at(source, pos.round() as i64, reverse, false)?;
                self.ola_grain_pos = 0;
                self.ola_primed = true;
                self.ola_active_rate = rate;
            } else if self.ola_grain_pos >= self.ola_half {
                let tail_start = self.ola_half * ch;
                self.ola_prev_tail
                    .copy_from_slice(&self.ola_cur_grain[tail_start..]);
                self.load_grain_at(source, pos.round() as i64, reverse, true)?;
                self.ola_grain_pos = 0;
            }

            let step = (out_frames - rendered).min(self.ola_half - self.ola_grain_pos);
            let gp0 = self.ola_grain_pos;
            let win_in = &self.ola_window[gp0..gp0 + step];
            let win_out = &self.ola_window[gp0 + self.ola_half..gp0 + self.ola_half + step];
            let prev_frames = self.ola_prev_tail[gp0 * ch..(gp0 + step) * ch].chunks_exact(ch);
            let cur_frames = self.ola_cur_grain[gp0 * ch..(gp0 + step) * ch].chunks_exact(ch);
            let dst_frames = dst[rendered * ch..(rendered + step) * ch].chunks_exact_mut(ch);
            for ((((&w_in, &w_out), prev_f), cur_f), dst_f) in win_in
                .iter()
                .zip(win_out)
                .zip(prev_frames)
                .zip(cur_frames)
                .zip(dst_frames)
            {
                for ((d, &p), &c) in dst_f.iter_mut().zip(prev_f).zip(cur_f) {
                    *d = sanitize_sample(p * w_out + c * w_in);
                }
            }
            self.apply_declick_in_place(&mut dst[rendered * ch..(rendered + step) * ch]);
            self.ola_grain_pos += step;
            rendered += step;

            let next_pos = pos + rate.speed_f64() * (step as f64);
            if (!reverse && next_pos >= total) || (reverse && next_pos <= 0.0) {
                let bound = if reverse { 0.0 } else { total };
                self.arm_boundary_pause(bound);
                break;
            }
            self.state = ShuttleState::Shuttling {
                rate,
                position_frames: next_pos,
            };
        }
        Ok(rendered)
    }

    /// Loads one Hann-overlap grain of length `W` around `anchor_frame`, optionally aligning its
    /// phase to `self.ola_prev_tail` via WSOLA cross-correlation within `±self.ola_search`.
    fn load_grain_at(
        &mut self,
        source: &dyn PcmWindowSource,
        anchor_frame: i64,
        reverse: bool,
        correlate: bool,
    ) -> Result<(), ScrubError> {
        let ch = self.channels;
        let w = self.config.ola_window_len();
        let search = if correlate { self.ola_search } else { 0 };
        let span = w + 2 * search;
        let total = i64::try_from(self.config.total_frames()).unwrap_or(i64::MAX);

        // For forward grains, grain[0..w] reads source[anchor + lag .. anchor + lag + w].
        // For reverse grains, grain[0..w] reads source[anchor + lag - i] for i in 0..w,
        // so the lowest source frame touched is anchor - search - (w - 1).
        let buf_start_i64 = if !reverse {
            anchor_frame - (search as i64)
        } else {
            anchor_frame - (search as i64) - ((w as i64) - 1)
        };

        self.ola_search_buf[..span * ch].fill(0.0);
        let valid_start = buf_start_i64.max(0);
        let valid_end = buf_start_i64.saturating_add(span as i64).min(total);
        if valid_end > valid_start {
            let dst_offset = (valid_start - buf_start_i64) as usize;
            let want = (valid_end - valid_start) as usize;
            let dst_slice = &mut self.ola_search_buf[dst_offset * ch..(dst_offset + want) * ch];
            let read = source.read_window(valid_start as u64, dst_slice)?.min(want);
            for s in &mut dst_slice[..read * ch] {
                *s = sanitize_sample(*s);
            }
            if read < want {
                dst_slice[read * ch..].fill(0.0);
            }
        }

        let best_lag = if correlate && search > 0 {
            self.find_best_wsola_lag(w, search, reverse)
        } else {
            0isize
        };

        let lag_offset = (search as isize + best_lag) as usize;
        let src_start = lag_offset * ch;
        let src_window = &self.ola_search_buf[src_start..src_start + w * ch];
        if !reverse {
            self.ola_cur_grain.copy_from_slice(src_window);
        } else {
            for (dst_f, src_f) in self
                .ola_cur_grain
                .chunks_exact_mut(ch)
                .zip(src_window.chunks_exact(ch).rev())
            {
                dst_f.copy_from_slice(src_f);
            }
        }
        Ok(())
    }

    fn find_best_wsola_lag(&self, w: usize, search: usize, reverse: bool) -> isize {
        let ch = self.channels;
        let half = self.ola_half;
        if ch == 0 || half == 0 {
            return 0;
        }
        let prev = &self.ola_prev_tail[..half * ch];
        let mut ref_energy = 0.0f32;
        for &s in prev.iter().step_by(ch) {
            ref_energy += s * s;
        }
        if ref_energy <= 1e-10 {
            return 0;
        }

        let mut best_lag = 0isize;
        let mut best_score = f32::NEG_INFINITY;
        let stride = (half / 64).max(1);
        let step_samples = stride * ch;
        for lag in -(search as isize)..=(search as isize) {
            let lag_offset = (search as isize + lag) as usize;
            let mut dot = 0.0f32;
            let mut cand_energy = 0.0f32;
            if !reverse {
                let cand = &self.ola_search_buf[lag_offset * ch..(lag_offset + half) * ch];
                for (&r, &c) in prev
                    .iter()
                    .step_by(step_samples)
                    .zip(cand.iter().step_by(step_samples))
                {
                    dot += r * c;
                    cand_energy += c * c;
                }
            } else {
                let high_end = lag_offset + w;
                let cand_frames = self.ola_search_buf[(high_end - half) * ch..high_end * ch]
                    .chunks_exact(ch)
                    .rev()
                    .step_by(stride);
                for (&r, cand_f) in prev.iter().step_by(step_samples).zip(cand_frames) {
                    if let Some(&c) = cand_f.first() {
                        dot += r * c;
                        cand_energy += c * c;
                    }
                }
            }
            let score = if cand_energy > 1e-10 {
                dot / cand_energy.sqrt()
            } else {
                0.0
            };
            if score > best_score {
                best_score = score;
                best_lag = lag;
            }
        }
        best_lag
    }

    fn render_frame_blip(
        &mut self,
        source: &dyn PcmWindowSource,
        dst: &mut [f32],
    ) -> Result<usize, ScrubError> {
        let ShuttleState::FrameBlip {
            target_frame,
            blip_start_frame,
            blip_len_frames,
            emitted_frames,
            direction,
        } = self.state
        else {
            return Ok(0);
        };
        let ch = self.channels;
        let remaining = blip_len_frames.saturating_sub(emitted_frames);
        if remaining == 0 {
            self.state = ShuttleState::Paused {
                position_frames: target_frame as f64,
            };
            return Ok(0);
        }

        let count = (dst.len() / ch).min(remaining).min(READ_SCRATCH_FRAMES);
        let read_start = if direction >= 0 {
            blip_start_frame.saturating_add(emitted_frames as u64)
        } else {
            let end_offset = blip_len_frames - emitted_frames;
            let start_offset = end_offset - count;
            blip_start_frame.saturating_add(start_offset as u64)
        };
        let read = self.read_clamped(source, read_start, count)?;
        let out_slice = &mut dst[..count * ch];
        let scratch_frames = &self.read_scratch[..read * ch];
        let denom = blip_len_frames as f32;

        if direction >= 0 {
            let valid_samples = read * ch;
            for (i, (dst_f, src_f)) in out_slice[..valid_samples]
                .chunks_exact_mut(ch)
                .zip(scratch_frames.chunks_exact(ch))
                .enumerate()
            {
                let blip_idx = emitted_frames + i;
                let env = 0.5 * (1.0 - (2.0 * PI * (blip_idx as f32 + 0.5) / denom).cos());
                for (d, &s) in dst_f.iter_mut().zip(src_f) {
                    *d = sanitize_sample(s) * env;
                }
            }
            out_slice[valid_samples..].fill(0.0);
        } else {
            let pad_frames = count - read;
            let pad_samples = pad_frames * ch;
            out_slice[..pad_samples].fill(0.0);
            for (k, (dst_f, src_f)) in out_slice[pad_samples..]
                .chunks_exact_mut(ch)
                .zip(scratch_frames.chunks_exact(ch).rev())
                .enumerate()
            {
                let blip_idx = emitted_frames + pad_frames + k;
                let env = 0.5 * (1.0 - (2.0 * PI * (blip_idx as f32 + 0.5) / denom).cos());
                for (d, &s) in dst_f.iter_mut().zip(src_f) {
                    *d = sanitize_sample(s) * env;
                }
            }
        }
        self.apply_declick_in_place(out_slice);

        let next_emitted = emitted_frames + count;
        if next_emitted >= blip_len_frames {
            self.state = ShuttleState::Paused {
                position_frames: target_frame as f64,
            };
        } else {
            self.state = ShuttleState::FrameBlip {
                target_frame,
                blip_start_frame,
                blip_len_frames,
                emitted_frames: next_emitted,
                direction,
            };
        }
        Ok(count)
    }

    fn read_clamped(
        &mut self,
        source: &dyn PcmWindowSource,
        start_frame: u64,
        frames: usize,
    ) -> Result<usize, ScrubError> {
        let ch = self.channels;
        let sample_len = frames * ch;
        let read = source.read_window(start_frame, &mut self.read_scratch[..sample_len])?;
        Ok(read.min(frames))
    }

    fn arm_boundary_pause(&mut self, boundary: f64) {
        if self.config.declick_len() > 0 {
            self.ramp_from.copy_from_slice(&self.last_sample);
            self.ramp_total = self.config.declick_len();
            self.ramp_remaining = self.config.declick_len();
        }
        self.ola_primed = false;
        self.ola_grain_pos = 0;
        self.ola_active_rate = ShuttleRate::Paused;
        self.state = ShuttleState::Paused {
            position_frames: boundary,
        };
    }

    fn apply_declick_in_place(&mut self, buf: &mut [f32]) {
        let ch = self.channels;
        let frames = buf.len() / ch;
        if frames == 0 {
            return;
        }
        let ramp_from = &*self.ramp_from;
        if self.ramp_remaining > 0 && self.ramp_total > 0 {
            let n = frames.min(self.ramp_remaining);
            let done_before = self.ramp_total - self.ramp_remaining;
            let denom = self.ramp_total as f32;
            for (i, frame) in buf[..n * ch].chunks_exact_mut(ch).enumerate() {
                let t = (done_before + i + 1) as f32 / denom;
                let w = 0.5 * (1.0 - (PI * t).cos());
                let inv_w = 1.0 - w;
                for (sample, &from) in frame.iter_mut().zip(ramp_from) {
                    *sample = from * inv_w + *sample * w;
                }
            }
            self.ramp_remaining -= n;
        }
        let last_base = (frames - 1) * ch;
        self.last_sample
            .copy_from_slice(&buf[last_base..last_base + ch]);
    }
}

#[cfg(test)]
mod transport_parity_tests {
    use super::*;
    use crate::audio::scrub::CallbackPcmSource;

    #[test]
    fn reverse_unit_and_ola_preserve_distinct_channel_order_and_short_read_padding() {
        // Channel 0 is positive (`+f`), channel 1 is negative (`-2 * f`), plus short-read past frame 12.
        let src = CallbackPcmSource::new(48_000, 2, 16, |start, dst| {
            let avail_in_src = 12u64.saturating_sub(start) as usize;
            let frames = (dst.len() / 2).min(avail_in_src);
            for (k, slot) in dst[..frames * 2].chunks_exact_mut(2).enumerate() {
                let v = (start as usize + k + 1) as f32 * 0.05;
                slot[0] = v;
                slot[1] = -2.0 * v;
            }
            Ok(frames)
        })
        .unwrap();

        let cfg = ShuttleConfig::stereo_48k(16);
        let mut t = ShuttleTransport::new(cfg);
        t.handle_event(ShuttleEvent::SeekFrame(16));
        t.handle_event(ShuttleEvent::SetRate(ShuttleRate::Rev1x));
        // Disable initial ramp distortion from zero by checking channel sign invariant (`ch0 >= 0`, `ch1 == -2 * ch0`).
        let mut out = vec![0.0f32; 8 * 2];
        assert_eq!(t.render(&src, &mut out).unwrap(), 8);
        // Frames 12..16 returned short-read -> first 4 reversed output frames must be zero-padded;
        // frames 8..12 must carry positive L and negative `-2 * L` R.
        for frame in out[..4 * 2].chunks_exact(2) {
            assert_eq!(frame, &[0.0, 0.0]);
        }
        for frame in out[4 * 2..].chunks_exact(2) {
            assert!(frame[0] > 0.0);
            assert!((frame[1] + 2.0 * frame[0]).abs() < 1e-6);
        }
    }
}
