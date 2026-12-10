//! Bounded circular PCM window ring buffer supporting forward and reverse rolling updates with
//! zero steady-state heap allocations.

use super::{ScrubError, sanitize_sample, validate_pcm_format};
use std::ops::Range;

/// Hard upper bound on a single [`StreamingPcmRing`]'s sample storage (8 MiB of `f32` PCM,
/// roughly 21.8 seconds of 48 kHz stereo audio).
pub(crate) const MAX_SCRUB_RING_BYTES: usize = 8 * 1024 * 1024;

#[cold]
#[inline(never)]
fn oversize_err(byte_len: usize) -> ScrubError {
    ScrubError::InvalidConfig(format!(
        "ring buffer size {byte_len} bytes exceeds cap of {MAX_SCRUB_RING_BYTES} bytes"
    ))
}

#[cold]
#[inline(never)]
fn misaligned_samples_err(len: usize, channels: usize) -> ScrubError {
    ScrubError::InvalidFormat(format!(
        "sample slice length {len} is not a multiple of {channels} channels"
    ))
}

/// Fixed-capacity circular interleaved `f32` PCM buffer tracking a contiguous timeline frame range
/// `[origin_frame, origin_frame + len_frames)`.
///
/// Storage is allocated once at construction so pushing windows, evicting old frames, and reading
/// forward or reverse frames perform zero heap allocations.
#[derive(Clone, Debug)]
pub struct StreamingPcmRing {
    sample_rate: u32,
    channels: usize,
    capacity_frames: usize,
    data: Box<[f32]>,
    head_frame: usize,
    len_frames: usize,
    origin_frame: u64,
}

impl StreamingPcmRing {
    /// Creates an empty bounded ring buffer holding at most `capacity_frames` interleaved frames.
    ///
    /// Returns [`ScrubError::InvalidFormat`] for unsupported sample rates/channels and
    /// [`ScrubError::InvalidConfig`] if `capacity_frames == 0` or exceeds the 8 MiB ceiling.
    pub fn new(sample_rate: u32, channels: u16, capacity_frames: usize) -> Result<Self, ScrubError> {
        validate_pcm_format(sample_rate, channels)?;
        if capacity_frames == 0 {
            return Err(ScrubError::InvalidConfig(
                "ring capacity_frames must be at least 1".into(),
            ));
        }
        let ch = usize::from(channels);
        let sample_count = capacity_frames
            .checked_mul(ch)
            .ok_or_else(|| ScrubError::InvalidConfig("ring sample count overflow".into()))?;
        let byte_len = sample_count
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| ScrubError::InvalidConfig("ring byte size overflow".into()))?;
        if byte_len > MAX_SCRUB_RING_BYTES {
            return Err(oversize_err(byte_len));
        }
        Ok(Self {
            sample_rate,
            channels: ch,
            capacity_frames,
            data: vec![0.0; sample_count].into_boxed_slice(),
            head_frame: 0,
            len_frames: 0,
            origin_frame: 0,
        })
    }

    /// Sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Interleaved channel count per frame.
    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.channels as u16
    }

    /// Maximum number of whole frames this ring can hold.
    #[must_use]
    pub const fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    /// Allocated PCM storage size in bytes (bounded by 8 MiB).
    #[must_use]
    pub const fn capacity_bytes(&self) -> usize {
        self.capacity_frames * self.channels * size_of::<f32>()
    }

    /// Number of valid timeline frames currently resident in the ring.
    #[must_use]
    pub const fn len_frames(&self) -> usize {
        self.len_frames
    }

    /// Remaining unused frame slots before rolling eviction occurs.
    #[must_use]
    pub const fn free_frames(&self) -> usize {
        self.capacity_frames - self.len_frames
    }

    /// Whether the ring currently holds zero frames.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len_frames == 0
    }

    /// Contiguous timeline frame range `[start, end)` currently resident in the ring.
    #[must_use]
    pub const fn buffered_range(&self) -> Range<u64> {
        self.origin_frame..self.origin_frame.saturating_add(self.len_frames as u64)
    }

    /// Returns `true` if `frame` is currently buffered in this ring.
    #[must_use]
    pub const fn contains_frame(&self, frame: u64) -> bool {
        let end = self.origin_frame.saturating_add(self.len_frames as u64);
        frame >= self.origin_frame && frame < end
    }

    /// Clears the ring and anchors its empty range at `origin_frame`.
    pub fn clear_at(&mut self, origin_frame: u64) {
        self.head_frame = 0;
        self.len_frames = 0;
        self.origin_frame = origin_frame;
    }

    /// Appends interleaved `f32` frames at the tail of the buffered range (`buffered_range().end`).
    ///
    /// When the incoming frames exceed remaining free space, the oldest frames at the front are
    /// evicted and `origin_frame` advances accordingly so memory stays strictly bounded. Non-finite
    /// samples are sanitized to `0.0`. Returns the number of frames ingested from `samples`.
    pub fn push_back_rolling(&mut self, samples: &[f32]) -> Result<usize, ScrubError> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err(misaligned_samples_err(samples.len(), self.channels));
        }
        let in_frames = samples.len() / self.channels;
        if in_frames == 0 {
            return Ok(0);
        }
        let cap = self.capacity_frames;
        let ch = self.channels;
        if in_frames >= cap {
            let skip = in_frames - cap;
            self.origin_frame = self
                .origin_frame
                .saturating_add(self.len_frames as u64)
                .saturating_add(skip as u64);
            let src = &samples[skip * ch..];
            for (dst_s, &src_s) in self.data.iter_mut().zip(src.iter()) {
                *dst_s = sanitize_sample(src_s);
            }
            self.head_frame = 0;
            self.len_frames = cap;
            return Ok(in_frames);
        }

        let overflow = (self.len_frames + in_frames).saturating_sub(cap);
        if overflow > 0 {
            self.head_frame = (self.head_frame + overflow) % cap;
            self.len_frames -= overflow;
            self.origin_frame = self.origin_frame.saturating_add(overflow as u64);
        }

        let tail = (self.head_frame + self.len_frames) % cap;
        let first = in_frames.min(cap - tail);
        let first_samples = first * ch;
        for (dst_s, &src_s) in self.data[tail * ch..(tail + first) * ch]
            .iter_mut()
            .zip(samples[..first_samples].iter())
        {
            *dst_s = sanitize_sample(src_s);
        }
        if first < in_frames {
            let rem_samples = (in_frames - first) * ch;
            for (dst_s, &src_s) in self.data[..rem_samples]
                .iter_mut()
                .zip(samples[first_samples..].iter())
            {
                *dst_s = sanitize_sample(src_s);
            }
        }
        self.len_frames += in_frames;
        Ok(in_frames)
    }

    /// Prepends interleaved `f32` frames immediately preceding `buffered_range().start` (for
    /// reverse shuttle lookahead).
    ///
    /// Excess frames at the tail are evicted to preserve the bounded ring capacity. Non-finite
    /// samples are sanitized to `0.0`. Returns the number of frames retained from `samples`.
    pub fn push_front_rolling(&mut self, samples: &[f32]) -> Result<usize, ScrubError> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err(misaligned_samples_err(samples.len(), self.channels));
        }
        let in_frames = samples.len() / self.channels;
        if in_frames == 0 {
            return Ok(0);
        }
        let cap = self.capacity_frames;
        let ch = self.channels;
        let keep = in_frames.min(cap);
        let slice = &samples[(in_frames - keep) * ch..];

        let keep_old = self.len_frames.min(cap - keep);
        self.len_frames = keep_old;
        self.head_frame = (self.head_frame + cap - keep) % cap;

        let first = keep.min(cap - self.head_frame);
        let first_samples = first * ch;
        for (dst_s, &src_s) in self.data[self.head_frame * ch..(self.head_frame + first) * ch]
            .iter_mut()
            .zip(slice[..first_samples].iter())
        {
            *dst_s = sanitize_sample(src_s);
        }
        if first < keep {
            let rem_samples = (keep - first) * ch;
            for (dst_s, &src_s) in self.data[..rem_samples]
                .iter_mut()
                .zip(slice[first_samples..].iter())
            {
                *dst_s = sanitize_sample(src_s);
            }
        }
        self.len_frames += keep;
        self.origin_frame = self.origin_frame.saturating_sub(keep as u64);
        Ok(keep)
    }

    /// Drops up to `frames` oldest frames from the front of the ring and advances `origin_frame`.
    pub fn consume_front(&mut self, frames: usize) {
        let drop_n = frames.min(self.len_frames);
        if drop_n == 0 {
            return;
        }
        self.head_frame = (self.head_frame + drop_n) % self.capacity_frames;
        self.len_frames -= drop_n;
        self.origin_frame = self.origin_frame.saturating_add(drop_n as u64);
        if self.len_frames == 0 {
            self.head_frame = 0;
        }
    }

    /// Drops up to `frames` newest frames from the back of the ring.
    pub fn consume_back(&mut self, frames: usize) {
        let drop_n = frames.min(self.len_frames);
        self.len_frames -= drop_n;
        if self.len_frames == 0 {
            self.head_frame = 0;
        }
    }

    /// Reads one interleaved frame at `timeline_frame` into `out[..channels]`.
    ///
    /// Returns `false` if `timeline_frame` is not buffered or `out.len() < channels`.
    pub fn read_frame(&self, timeline_frame: u64, out: &mut [f32]) -> bool {
        if out.len() < self.channels || !self.contains_frame(timeline_frame) {
            return false;
        }
        let rel = (timeline_frame - self.origin_frame) as usize;
        let slot = (self.head_frame + rel) % self.capacity_frames;
        let start = slot * self.channels;
        out[..self.channels].copy_from_slice(&self.data[start..start + self.channels]);
        true
    }

    /// Reads a linearly interpolated interleaved frame at fractional `timeline_pos` into
    /// `out[..channels]`.
    ///
    /// Returns `false` if `timeline_pos` is non-finite, negative, outside the buffered range, or
    /// `out.len() < channels`.
    pub fn read_interpolated(&self, timeline_pos: f64, out: &mut [f32]) -> bool {
        if !timeline_pos.is_finite()
            || timeline_pos < 0.0
            || self.len_frames == 0
            || out.len() < self.channels
        {
            return false;
        }
        let floor_pos = timeline_pos.floor();
        let base = floor_pos as u64;
        let end = self.origin_frame.saturating_add(self.len_frames as u64);
        if base < self.origin_frame || base >= end {
            return false;
        }
        let next = (base + 1).min(end - 1);
        let frac = (timeline_pos - floor_pos) as f32;
        let rel0 = (base - self.origin_frame) as usize;
        let rel1 = (next - self.origin_frame) as usize;
        let start0 = ((self.head_frame + rel0) % self.capacity_frames) * self.channels;
        let start1 = ((self.head_frame + rel1) % self.capacity_frames) * self.channels;
        for c in 0..self.channels {
            let a = self.data[start0 + c];
            let b = self.data[start1 + c];
            out[c] = a + (b - a) * frac;
        }
        true
    }

    /// Copies up to `dst.len() / channels` contiguous frames starting at `start_frame` into `dst`.
    ///
    /// Returns the number of whole frames copied (0 if `start_frame` is outside the buffered range
    /// or `dst` holds fewer than one frame).
    pub fn copy_range(&self, start_frame: u64, dst: &mut [f32]) -> usize {
        let cap_frames = dst.len() / self.channels;
        if cap_frames == 0 || !self.contains_frame(start_frame) {
            return 0;
        }
        let rel = (start_frame - self.origin_frame) as usize;
        let avail = self.len_frames - rel;
        let count = cap_frames.min(avail);
        let start_slot = (self.head_frame + rel) % self.capacity_frames;
        let first = count.min(self.capacity_frames - start_slot);
        let ch = self.channels;
        let first_samples = first * ch;
        dst[..first_samples]
            .copy_from_slice(&self.data[start_slot * ch..(start_slot + first) * ch]);
        if first < count {
            let rem_samples = (count - first) * ch;
            dst[first_samples..first_samples + rem_samples]
                .copy_from_slice(&self.data[..rem_samples]);
        }
        count
    }
}