//! Bounded circular `f32` PCM sample ring buffer with drop-oldest backpressure and lock-free
//! level calculation helpers. All storage is allocated once at construction so steady-state
//! capture pushes and UI/consumer reads perform zero heap allocations.

/// Default input ring capacity in `f32` samples (~0.5 s mono at 48 kHz).
pub(crate) const DEFAULT_INPUT_BUFFER_SAMPLES: usize = 24_000;
/// Hard upper bound on input ring capacity in `f32` samples (4 MiB).
pub(crate) const MAX_INPUT_BUFFER_SAMPLES: usize = 1_048_576;

/// Fixed-capacity circular buffer of interleaved `f32` PCM samples.
///
/// When the producer outruns the consumer, the oldest complete frames are dropped to make room
/// for incoming live audio so meters and voice pipelines stay low-latency.
pub(crate) struct SampleRing {
    data: Box<[f32]>,
    head: usize,
    len: usize,
    channels: usize,
    dropped: u64,
}

impl SampleRing {
    /// Allocates a bounded frame-aligned ring buffer for `channels` interleaved channels.
    pub(crate) fn new(requested_samples: usize, channels: u16) -> Self {
        let channels = usize::from(channels.max(1));
        let max_aligned = (MAX_INPUT_BUFFER_SAMPLES / channels).max(1) * channels;
        let requested_frames = requested_samples.div_ceil(channels).max(1);
        let capacity = requested_frames.saturating_mul(channels).clamp(channels, max_aligned);
        Self {
            data: vec![0.0; capacity].into_boxed_slice(),
            head: 0,
            len: 0,
            channels,
            dropped: 0,
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")), allow(dead_code))]
    pub(crate) fn record_dropped(&mut self, samples: u64) -> u64 {
        self.dropped = self.dropped.saturating_add(samples);
        self.dropped
    }

    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Appends whole interleaved frames from `samples`, dropping the oldest buffered frames if
    /// capacity would be exceeded. Returns the number of samples dropped by this push.
    pub(crate) fn push_drop_oldest(&mut self, samples: &[f32]) -> u64 {
        let aligned_len = samples.len() - (samples.len() % self.channels);
        if aligned_len == 0 {
            return 0;
        }
        let samples = &samples[..aligned_len];
        let cap = self.data.len();

        if samples.len() >= cap {
            let overflow = self.len + (samples.len() - cap);
            let keep_start = samples.len() - cap;
            self.data.copy_from_slice(&samples[keep_start..]);
            self.head = 0;
            self.len = cap;
            let dropped = overflow as u64;
            self.dropped = self.dropped.saturating_add(dropped);
            return dropped;
        }

        let overflow = (self.len + samples.len()).saturating_sub(cap);
        if overflow > 0 {
            // `cap`, `self.len`, and `samples.len()` are all multiples of `self.channels`, so
            // `overflow` is guaranteed frame-aligned.
            self.head = (self.head + overflow) % cap;
            self.len -= overflow;
            self.dropped = self.dropped.saturating_add(overflow as u64);
        }

        let tail = (self.head + self.len) % cap;
        let first = samples.len().min(cap - tail);
        self.data[tail..tail + first].copy_from_slice(&samples[..first]);
        if first < samples.len() {
            self.data[..samples.len() - first].copy_from_slice(&samples[first..]);
        }
        self.len += samples.len();
        overflow as u64
    }

    /// Pops up to `dst.len()` samples (rounded down to whole interleaved frames) without blocking.
    /// Returns the number of samples copied into `dst`.
    pub(crate) fn try_read(&mut self, dst: &mut [f32]) -> usize {
        let max_readable = dst.len() - (dst.len() % self.channels);
        let n = max_readable.min(self.len);
        if n == 0 {
            return 0;
        }
        let cap = self.data.len();
        let first = n.min(cap - self.head);
        dst[..first].copy_from_slice(&self.data[self.head..self.head + first]);
        if first < n {
            dst[first..n].copy_from_slice(&self.data[..n - first]);
        }
        self.head = (self.head + n) % cap;
        self.len -= n;
        if self.len == 0 {
            self.head = 0;
        }
        n
    }
}

/// Computes linear `(rms, peak)` in `0.0..=1.0` for a slice of PCM samples, ignoring non-finite
/// values so corrupt driver data cannot poison meters.
pub(crate) fn chunk_rms_peak(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut sum_sq = 0.0f64;
    let mut peak = 0.0f64;
    for &sample in samples {
        let s = if sample.is_finite() { f64::from(sample).abs() } else { 0.0 };
        if s > peak {
            peak = s;
        }
        sum_sq += s * s;
    }
    let rms = (sum_sq / samples.len() as f64).sqrt();
    ((rms as f32).clamp(0.0, 1.0), (peak as f32).clamp(0.0, 1.0))
}

/// Decodes little-endian `f32` PCM samples from `bytes` into `out`, reusing `out`'s capacity
/// and ignoring any trailing partial sample (< 4 bytes).
#[cfg_attr(
    not(any(
        all(target_os = "windows", feature = "windows-media"),
        target_os = "macos",
        target_os = "linux"
    )),
    allow(dead_code)
)]
pub(crate) fn decode_f32_le_into(bytes: &[u8], out: &mut Vec<f32>) {
    out.clear();
    let (chunks, _) = bytes.as_chunks::<4>();
    out.reserve(chunks.len());
    out.extend(chunks.iter().map(|b| f32::from_le_bytes(*b)));
}
