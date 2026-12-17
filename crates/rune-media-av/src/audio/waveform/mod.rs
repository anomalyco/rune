//! Multi-resolution peak/RMS waveform mipmap pyramid and off-UI-thread streaming builder for
//! instant zoomed timeline waveform rendering (with optional streaming beat/onset markers).

mod beats;
mod job;
#[cfg(test)]
mod tests;

pub use beats::BeatMarker;
pub use job::WaveformBuilder;
pub use job::WaveformJob;
pub use job::WaveformProgress;
pub use job::WaveformState;

use super::scrub::{PcmWindowSource, ScrubError, sanitize_sample, validate_pcm_format};
use beats::StreamingBeatDetector;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Default finest mipmap bin resolution (256 frames ≈ 5.33 ms at 48 kHz).
const DEFAULT_BASE_SAMPLES_PER_BIN: usize = 256;
/// Minimum finest mipmap bin resolution.
const MIN_BASE_SAMPLES_PER_BIN: usize = 16;
/// Maximum finest mipmap bin resolution.
const MAX_BASE_SAMPLES_PER_BIN: usize = 65_536;
/// Default maximum pyramid levels (covers over 20 hours of 48 kHz audio from 256 fpb).
const DEFAULT_MAX_LEVELS: usize = 16;
/// Default streaming read chunk size (16,384 frames ≈ 128 KiB stereo `f32`).
const DEFAULT_CHUNK_FRAMES: usize = 16_384;

/// Error returned when configuring or building a [`WaveformMipmap`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaveformError {
    /// Sample rate or channel count is outside supported bounds.
    InvalidFormat(String),
    /// Mipmap configuration (bin size, level cap, or chunk size) is invalid.
    InvalidConfig(String),
    /// Underlying [`PcmWindowSource`] failed during streaming extraction.
    Source(ScrubError),
    /// Off-thread mipmap build was cancelled via [`WaveformJob::cancel`].
    Cancelled,
}

impl fmt::Display for WaveformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(msg) => write!(f, "invalid waveform audio format: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid waveform mipmap config: {msg}"),
            Self::Source(err) => write!(f, "waveform source read error: {err}"),
            Self::Cancelled => f.write_str("waveform mipmap build was cancelled"),
        }
    }
}

impl std::error::Error for WaveformError {}

impl From<ScrubError> for WaveformError {
    fn from(err: ScrubError) -> Self {
        Self::Source(err)
    }
}

/// Peak (`min`/`max`) and root-mean-square (`rms`) summary for a contiguous span of PCM frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaveformBin {
    /// Minimum sample amplitude across all channels and frames in this bin.
    pub min: f32,
    /// Maximum sample amplitude across all channels and frames in this bin.
    pub max: f32,
    /// Root-mean-square amplitude across all samples in this bin (`>= 0.0`).
    pub rms: f32,
}

impl WaveformBin {
    /// Silent zero bin.
    pub const SILENT: Self = Self {
        min: 0.0,
        max: 0.0,
        rms: 0.0,
    };

    /// Peak absolute amplitude (`max(|min|, |max|)`).
    #[must_use]
    pub fn peak(self) -> f32 {
        self.min.abs().max(self.max.abs())
    }
}

/// One power-of-two resolution level inside a [`WaveformMipmap`].
#[derive(Clone, Debug, PartialEq)]
pub struct WaveformLevel {
    samples_per_bin: usize,
    bins: Box<[WaveformBin]>,
}

impl WaveformLevel {
    /// Number of timeline PCM frames summarized by each full bin at this level.
    #[must_use]
    pub const fn samples_per_bin(&self) -> usize {
        self.samples_per_bin
    }

    /// All peak/RMS bins at this resolution level.
    #[must_use]
    pub fn bins(&self) -> &[WaveformBin] {
        &self.bins
    }

    /// Number of bins at this level.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bins.len()
    }

    /// Whether this level contains zero bins.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bins.is_empty()
    }

    /// Returns bin `index`, or `None` if out of bounds.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<WaveformBin> {
        self.bins.get(index).copied()
    }
}

/// Configuration builder for [`WaveformMipmap`] and [`WaveformBuilder`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveformConfig {
    base_samples_per_bin: usize,
    max_levels: usize,
    chunk_frames: usize,
    detect_beats: bool,
    beat_sensitivity: f32,
    min_beat_spacing_ms: u32,
}

impl Default for WaveformConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl WaveformConfig {
    /// Creates default mipmap configuration: 256 frames/bin base level, up to 16 levels,
    /// 16,384-frame streaming chunks, and beat detection disabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            base_samples_per_bin: DEFAULT_BASE_SAMPLES_PER_BIN,
            max_levels: DEFAULT_MAX_LEVELS,
            chunk_frames: DEFAULT_CHUNK_FRAMES,
            detect_beats: false,
            beat_sensitivity: 0.5,
            min_beat_spacing_ms: 200,
        }
    }

    /// Sets the finest mipmap bin resolution (rounded up to a power of two in `16..=65_536`).
    #[must_use]
    pub fn base_samples_per_bin(mut self, samples: usize) -> Self {
        let clamped = samples.clamp(MIN_BASE_SAMPLES_PER_BIN, MAX_BASE_SAMPLES_PER_BIN);
        self.base_samples_per_bin = clamped.next_power_of_two().min(MAX_BASE_SAMPLES_PER_BIN);
        self
    }

    /// Sets the maximum number of pyramid levels (`1..=24`).
    #[must_use]
    pub const fn max_levels(mut self, levels: usize) -> Self {
        self.max_levels = if levels == 0 {
            1
        } else if levels > 24 {
            24
        } else {
            levels
        };
        self
    }

    /// Sets the bounded streaming window chunk size in frames (`256..=131_072`).
    #[must_use]
    pub const fn chunk_frames(mut self, frames: usize) -> Self {
        self.chunk_frames = if frames < 256 {
            256
        } else if frames > 131_072 {
            131_072
        } else {
            frames
        };
        self
    }

    /// Enables or disables single-pass streaming beat/onset marker detection.
    #[must_use]
    pub const fn detect_beats(mut self, enable: bool) -> Self {
        self.detect_beats = enable;
        self
    }

    /// Sets beat detection sensitivity in `0.0..=1.0` (higher detects softer transients).
    #[must_use]
    pub fn beat_sensitivity(mut self, sensitivity: f32) -> Self {
        if sensitivity.is_finite() {
            self.beat_sensitivity = sensitivity.clamp(0.0, 1.0);
        }
        self
    }

    /// Sets the minimum spacing between consecutive beat markers in milliseconds (`50..=5_000`).
    #[must_use]
    pub const fn min_beat_spacing_ms(mut self, ms: u32) -> Self {
        self.min_beat_spacing_ms = if ms < 50 {
            50
        } else if ms > 5_000 {
            5_000
        } else {
            ms
        };
        self
    }
}

struct MipmapInner {
    sample_rate: u32,
    channels: u16,
    total_frames: u64,
    base_samples_per_bin: usize,
    levels: Box<[WaveformLevel]>,
    beat_markers: Box<[BeatMarker]>,
}

/// Immutable, cheap-to-clone multi-resolution peak/RMS waveform mipmap pyramid (and optional beat
/// markers) for instant zoomed timeline rendering.
#[derive(Clone)]
pub struct WaveformMipmap {
    inner: Arc<MipmapInner>,
}

impl fmt::Debug for WaveformMipmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaveformMipmap")
            .field("sample_rate", &self.inner.sample_rate)
            .field("channels", &self.inner.channels)
            .field("total_frames", &self.inner.total_frames)
            .field("base_samples_per_bin", &self.inner.base_samples_per_bin)
            .field("level_count", &self.inner.levels.len())
            .field("beat_marker_count", &self.inner.beat_markers.len())
            .finish()
    }
}

impl WaveformMipmap {
    /// Synchronously builds a waveform mipmap by streaming bounded chunks from `source`.
    pub fn build_from_source(
        source: &dyn PcmWindowSource,
        config: WaveformConfig,
    ) -> Result<Self, WaveformError> {
        build_pyramid_streaming(source, config, None, |_, _| {})
    }

    /// Synchronously builds a waveform mipmap directly from an interleaved `f32` PCM slice.
    pub fn from_pcm_f32(
        sample_rate: u32,
        channels: u16,
        samples: &[f32],
        config: WaveformConfig,
    ) -> Result<Self, WaveformError> {
        validate_pcm_format(sample_rate, channels)
            .map_err(|e| WaveformError::InvalidFormat(e.to_string()))?;
        let ch = usize::from(channels);
        if !samples.len().is_multiple_of(ch) {
            return Err(WaveformError::InvalidFormat(format!(
                "sample length {} is not a multiple of {channels} channels",
                samples.len()
            )));
        }
        let total_frames = (samples.len() / ch) as u64;
        let slice_source = SlicePcmSource {
            sample_rate,
            channels,
            total_frames,
            samples,
        };
        build_pyramid_streaming(&slice_source, config, None, |_, _| {})
    }

    /// Source sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.inner.sample_rate
    }

    /// Source channel count (`1..=8`).
    #[must_use]
    pub fn channels(&self) -> u16 {
        self.inner.channels
    }

    /// Total timeline PCM frames represented by this mipmap.
    #[must_use]
    pub fn total_frames(&self) -> u64 {
        self.inner.total_frames
    }

    /// Finest level's frames-per-bin resolution.
    #[must_use]
    pub fn base_samples_per_bin(&self) -> usize {
        self.inner.base_samples_per_bin
    }

    /// Number of mipmap resolution levels (`0` when `total_frames == 0`).
    #[must_use]
    pub fn level_count(&self) -> usize {
        self.inner.levels.len()
    }

    /// All mipmap levels ordered from finest (index `0`) to coarsest.
    #[must_use]
    pub fn levels(&self) -> &[WaveformLevel] {
        &self.inner.levels
    }

    /// Returns resolution level `index`, or `None` if out of bounds.
    #[must_use]
    pub fn level(&self, index: usize) -> Option<&WaveformLevel> {
        self.inner.levels.get(index)
    }

    /// Detected beat/onset markers (empty when [`WaveformConfig::detect_beats`] is `false`).
    #[must_use]
    pub fn beat_markers(&self) -> &[BeatMarker] {
        &self.inner.beat_markers
    }

    /// Selects the coarsest mipmap level whose `samples_per_bin <= frames_per_pixel` so zoomed
    /// timeline queries aggregate `O(1)` bins per screen pixel without upsampling blur.
    #[must_use]
    pub fn level_for_frames_per_pixel(&self, frames_per_pixel: f64) -> Option<&WaveformLevel> {
        let first = self.inner.levels.first()?;
        if !frames_per_pixel.is_finite() || frames_per_pixel <= (first.samples_per_bin as f64) {
            return Some(first);
        }
        let mut chosen = first;
        for level in &self.inner.levels[1..] {
            if (level.samples_per_bin as f64) <= frames_per_pixel {
                chosen = level;
            } else {
                break;
            }
        }
        Some(chosen)
    }

    /// Samples `[start_frame, end_frame)` into `out` (one [`WaveformBin`] per output pixel/column)
    /// using the optimal mipmap level. Zero heap allocations; returns `out.len()`.
    pub fn query_range_into(
        &self,
        start_frame: u64,
        end_frame: u64,
        out: &mut [WaveformBin],
    ) -> usize {
        if out.is_empty() {
            return 0;
        }
        let total = self.inner.total_frames;
        if total == 0 || start_frame >= end_frame {
            out.fill(WaveformBin::SILENT);
            return out.len();
        }
        let span = end_frame - start_frame;
        let out_len = out.len();
        let fpp = (span as f64) / (out_len as f64);
        let Some(level) = self.level_for_frames_per_pixel(fpp) else {
            out.fill(WaveformBin::SILENT);
            return out_len;
        };
        if level.bins.is_empty() {
            out.fill(WaveformBin::SILENT);
            return out_len;
        }

        let spb = level.samples_per_bin as u64;
        let max_bin = level.bins.len() - 1;
        let span_u128 = u128::from(span);
        let cols_u128 = out_len as u128;

        for (col, slot) in out.iter_mut().enumerate() {
            let px_start = start_frame.saturating_add(((col as u128 * span_u128) / cols_u128) as u64);
            let px_end = start_frame
                .saturating_add((((col + 1) as u128 * span_u128) / cols_u128) as u64)
                .max(px_start.saturating_add(1));

            if px_start >= total {
                *slot = WaveformBin::SILENT;
                continue;
            }
            let clamped_end = px_end.min(total);
            let b0 = ((px_start / spb) as usize).min(max_bin);
            let b1 = (((clamped_end - 1) / spb) as usize).min(max_bin);
            if b0 == b1 {
                *slot = level.bins[b0];
            } else {
                *slot = fold_level_bins(level, total, b0, b1);
            }
        }
        out_len
    }

    /// Allocates and returns `target_bins` [`WaveformBin`] values covering
    /// `[start_frame, end_frame)` at the optimal mipmap resolution.
    #[must_use]
    pub fn query_range(
        &self,
        start_frame: u64,
        end_frame: u64,
        target_bins: usize,
    ) -> Vec<WaveformBin> {
        let mut out = vec![WaveformBin::SILENT; target_bins];
        let _ = self.query_range_into(start_frame, end_frame, &mut out);
        out
    }
}

fn bin_frame_weight(bin_index: usize, samples_per_bin: u64, total_frames: u64) -> u64 {
    let start = (bin_index as u64).saturating_mul(samples_per_bin);
    let end = start.saturating_add(samples_per_bin).min(total_frames);
    end.saturating_sub(start).max(1)
}

fn fold_level_bins(level: &WaveformLevel, total_frames: u64, b0: usize, b1: usize) -> WaveformBin {
    let spb = level.samples_per_bin as u64;
    let first = level.bins[b0];
    let mut min_v = first.min;
    let mut max_v = first.max;
    let w0 = bin_frame_weight(b0, spb, total_frames) as f64;
    let mut sq_sum = f64::from(first.rms) * f64::from(first.rms) * w0;
    let mut weight_sum = w0;
    for idx in (b0 + 1)..=b1 {
        let bin = level.bins[idx];
        min_v = min_v.min(bin.min);
        max_v = max_v.max(bin.max);
        let w = bin_frame_weight(idx, spb, total_frames) as f64;
        sq_sum += f64::from(bin.rms) * f64::from(bin.rms) * w;
        weight_sum += w;
    }
    let rms = if weight_sum > 0.0 {
        (sq_sum / weight_sum).sqrt() as f32
    } else {
        0.0
    };
    WaveformBin {
        min: min_v,
        max: max_v,
        rms,
    }
}

struct SlicePcmSource<'a> {
    sample_rate: u32,
    channels: u16,
    total_frames: u64,
    samples: &'a [f32],
}

impl PcmWindowSource for SlicePcmSource<'_> {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn total_frames(&self) -> u64 {
        self.total_frames
    }

    fn read_window(&self, start_frame: u64, dst: &mut [f32]) -> Result<usize, ScrubError> {
        let ch = usize::from(self.channels);
        if start_frame >= self.total_frames || dst.len() < ch {
            return Ok(0);
        }
        let avail = (self.total_frames - start_frame).min((dst.len() / ch) as u64) as usize;
        let start_s = (start_frame as usize).saturating_mul(ch);
        let count_s = avail.saturating_mul(ch);
        let Some(src) = self.samples.get(start_s..start_s + count_s) else {
            return Ok(0);
        };
        dst[..count_s].copy_from_slice(src);
        Ok(avail)
    }
}

pub(super) fn build_pyramid_streaming(
    source: &dyn PcmWindowSource,
    config: WaveformConfig,
    cancel: Option<&AtomicBool>,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<WaveformMipmap, WaveformError> {
    let sample_rate = source.sample_rate();
    let channels = source.channels();
    validate_pcm_format(sample_rate, channels)
        .map_err(|e| WaveformError::InvalidFormat(e.to_string()))?;
    if !config.base_samples_per_bin.is_power_of_two()
        || config.base_samples_per_bin < MIN_BASE_SAMPLES_PER_BIN
        || config.base_samples_per_bin > MAX_BASE_SAMPLES_PER_BIN
    {
        return Err(WaveformError::InvalidConfig(format!(
            "base_samples_per_bin {} must be a power of two in {MIN_BASE_SAMPLES_PER_BIN}..={MAX_BASE_SAMPLES_PER_BIN}",
            config.base_samples_per_bin
        )));
    }

    let total_frames = source.total_frames();
    if total_frames == 0 {
        on_progress(0, 0);
        return Ok(WaveformMipmap {
            inner: Arc::new(MipmapInner {
                sample_rate,
                channels,
                total_frames: 0,
                base_samples_per_bin: config.base_samples_per_bin,
                levels: Box::new([]),
                beat_markers: Box::new([]),
            }),
        });
    }

    let ch = usize::from(channels);
    let spb = config.base_samples_per_bin;
    let est_bins = total_frames.div_ceil(spb as u64);
    let est_cap = usize::try_from(est_bins).unwrap_or(0).min(1_048_576);
    let mut level0_bins: Vec<WaveformBin> = Vec::with_capacity(est_cap);
    let mut level0_weights: Vec<u64> = Vec::with_capacity(est_cap);

    let mut scratch = vec![0.0f32; config.chunk_frames * ch].into_boxed_slice();
    let mut beat_detector = config.detect_beats.then(|| {
        StreamingBeatDetector::new(
            sample_rate,
            channels,
            config.beat_sensitivity,
            config.min_beat_spacing_ms,
        )
    });

    let mut cur_min = f32::INFINITY;
    let mut cur_max = f32::NEG_INFINITY;
    let mut cur_sq_sum = 0.0f64;
    let mut cur_frames = 0usize;
    let mut cur_samples = 0usize;

    let mut cursor = 0u64;
    while cursor < total_frames {
        if let Some(flag) = cancel
            && flag.load(Ordering::Acquire)
        {
            return Err(WaveformError::Cancelled);
        }
        let want = (total_frames - cursor).min(config.chunk_frames as u64) as usize;
        let read = source
            .read_window(cursor, &mut scratch[..want * ch])?
            .min(want);
        if read == 0 {
            break;
        }
        let chunk = &scratch[..read * ch];
        if let Some(detector) = beat_detector.as_mut() {
            detector.push_interleaved(cursor, chunk);
        }

        for frame_idx in 0..read {
            let base = frame_idx * ch;
            for c in 0..ch {
                let s = sanitize_sample(chunk[base + c]);
                if s < cur_min {
                    cur_min = s;
                }
                if s > cur_max {
                    cur_max = s;
                }
                cur_sq_sum += f64::from(s) * f64::from(s);
                cur_samples += 1;
            }
            cur_frames += 1;
            if cur_frames == spb {
                let rms = (cur_sq_sum / (cur_samples as f64)).sqrt() as f32;
                level0_bins.push(WaveformBin {
                    min: cur_min,
                    max: cur_max,
                    rms,
                });
                level0_weights.push(cur_frames as u64);
                cur_min = f32::INFINITY;
                cur_max = f32::NEG_INFINITY;
                cur_sq_sum = 0.0;
                cur_frames = 0;
                cur_samples = 0;
            }
        }

        cursor = cursor.saturating_add(read as u64);
        on_progress(cursor, total_frames);
    }

    if cur_frames > 0 && cur_samples > 0 {
        let rms = (cur_sq_sum / (cur_samples as f64)).sqrt() as f32;
        level0_bins.push(WaveformBin {
            min: cur_min,
            max: cur_max,
            rms,
        });
        level0_weights.push(cur_frames as u64);
    }

    let processed_frames = cursor;
    let beat_markers = beat_detector
        .map(StreamingBeatDetector::finish)
        .unwrap_or_else(|| Box::new([]));

    let mut levels: Vec<WaveformLevel> = Vec::with_capacity(config.max_levels);
    if !level0_bins.is_empty() {
        levels.push(WaveformLevel {
            samples_per_bin: spb,
            bins: level0_bins.into_boxed_slice(),
        });
        let mut prev_weights = level0_weights;
        let mut next_spb = spb;

        while levels.len() < config.max_levels {
            let Some(prev_level) = levels.last() else {
                break;
            };
            if prev_level.bins.len() <= 1 {
                break;
            }
            let Some(doubled_spb) = next_spb.checked_mul(2) else {
                break;
            };
            next_spb = doubled_spb;

            let next_len = prev_level.bins.len().div_ceil(2);
            let mut next_bins = Vec::with_capacity(next_len);
            let mut next_weights = Vec::with_capacity(next_len);

            let mut i = 0usize;
            while i < prev_level.bins.len() {
                let left = prev_level.bins[i];
                let w_left = prev_weights[i];
                if i + 1 < prev_level.bins.len() {
                    let right = prev_level.bins[i + 1];
                    let w_right = prev_weights[i + 1];
                    let w_sum = w_left.saturating_add(w_right);
                    let rms = if w_sum > 0 {
                        let sq = f64::from(left.rms) * f64::from(left.rms) * (w_left as f64)
                            + f64::from(right.rms) * f64::from(right.rms) * (w_right as f64);
                        (sq / (w_sum as f64)).sqrt() as f32
                    } else {
                        0.0
                    };
                    next_bins.push(WaveformBin {
                        min: left.min.min(right.min),
                        max: left.max.max(right.max),
                        rms,
                    });
                    next_weights.push(w_sum);
                } else {
                    next_bins.push(left);
                    next_weights.push(w_left);
                }
                i += 2;
            }

            levels.push(WaveformLevel {
                samples_per_bin: next_spb,
                bins: next_bins.into_boxed_slice(),
            });
            prev_weights = next_weights;
        }
    }

    Ok(WaveformMipmap {
        inner: Arc::new(MipmapInner {
            sample_rate,
            channels,
            total_frames: processed_frames,
            base_samples_per_bin: spb,
            levels: levels.into_boxed_slice(),
            beat_markers,
        }),
    })
}