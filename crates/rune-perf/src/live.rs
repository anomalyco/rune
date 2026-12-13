//! Bounded, allocation-free live performance reducers portable across native and `wasm32`.
//!
//! All [`Duration`] arguments represent monotonic elapsed time or frame work durations, never
//! wall-clock Unix timestamps or simulated frame intervals.

use std::time::Duration;

/// Rolling sample capacity of [`LatencyHistogram`].
pub const LATENCY_WINDOW: usize = 1_000;
const BREACH_WORDS: usize = LATENCY_WINDOW.div_ceil(64);

/// Number of fixed latency bins (`[0, 10 ms)` in 50 µs steps, `[10, 65 ms)` in 1 ms steps,
/// plus `[65 ms, ∞)`).
pub const LATENCY_BINS: usize = 256;

const FINE_BINS: usize = 200; // [0, 10 ms) by 50 µs
const COARSE_BINS: usize = 55; // [10 ms, 65 ms) by 1 ms
const OVERFLOW_BIN: usize = FINE_BINS + COARSE_BINS; // 255: [65 ms, ∞)
const FINE_LIMIT_NS: u32 = 10_000_000;
const COARSE_LIMIT_NS: u32 = 65_000_000;
const FINE_STEP_NS: u32 = 50_000;
const COARSE_STEP_NS: u32 = 1_000_000;

#[inline]
fn dur_to_ns_u32(d: Duration) -> u32 {
    d.as_nanos().min(u128::from(u32::MAX)) as u32
}

const RSS_CAPACITY: usize = 24;
const RSS_MIN_POINTS: usize = 3;

/// Supported nearest-rank quantiles for [`LatencyHistogram`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quantile {
    P50,
    P95,
    P99,
    P995,
}

impl Quantile {
    /// 1-based nearest rank `ceil(n * numerator / denominator)` for `n >= 1`.
    #[inline]
    pub fn rank(self, n: usize) -> usize {
        let (num, den) = match self {
            Self::P50 => (1, 2),
            Self::P95 => (19, 20),
            Self::P99 => (99, 100),
            Self::P995 => (199, 200),
        };
        (n.saturating_mul(num)).div_ceil(den).max(1)
    }
}

/// Half-open duration range `[lower, upper_exclusive)` returned by [`LatencyHistogram::quantile`].
///
/// `upper_exclusive` is `None` for the overflow bin `[65 ms, ∞)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinRange {
    pub lower: Duration,
    pub upper_exclusive: Option<Duration>,
}

/// Budget compliance verdict evaluated against exact breach counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetVerdict {
    /// Fewer than `target` samples have been observed.
    Warming { count: usize, target: usize },
    /// Enough samples observed and the quantile rank stays strictly below budget.
    Calm,
    /// Enough samples observed and the quantile rank is at or above budget.
    Breach,
}

/// Rolling 1,000-sample latency histogram with 256 fixed bins and exact budget/mean/max tracking
/// (samples packed as saturating `u32` nanoseconds up to `4.295 s`, with a per-slot bitset
/// preserving exact raw `work >= budget` breach parity even past `u32::MAX` ns).
#[derive(Clone, Debug)]
pub struct LatencyHistogram {
    budget: Duration,
    samples: [u32; LATENCY_WINDOW],
    breached: [u64; BREACH_WORDS],
    head: usize,
    len: usize,
    bins: [u16; LATENCY_BINS],
    breaches: usize,
    sum_nanos: u128,
}
const _: () = assert!(std::mem::size_of::<LatencyHistogram>() <= 4_736);

impl LatencyHistogram {
    /// Creates an empty histogram comparing each sample against `budget` (`work >= budget` counts
    /// as a breach).
    pub fn new(budget: Duration) -> Self {
        Self {
            budget,
            samples: [0; LATENCY_WINDOW],
            breached: [0; BREACH_WORDS],
            head: 0,
            len: 0,
            bins: [0; LATENCY_BINS],
            breaches: 0,
            sum_nanos: 0,
        }
    }

    #[inline]
    fn is_slot_breached(&self, idx: usize) -> bool {
        (self.breached[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    #[inline]
    fn set_slot_breached(&mut self, idx: usize, is_breach: bool) {
        let mask = 1u64 << (idx % 64);
        if is_breach {
            self.breached[idx / 64] |= mask;
        } else {
            self.breached[idx / 64] &= !mask;
        }
    }

    /// Configured frame work budget.
    #[inline]
    pub fn budget(&self) -> Duration {
        self.budget
    }

    /// Inserts one measured frame work duration in `O(1)` time, evicting the oldest entry when
    /// the 1,000-sample window is full.
    pub fn push(&mut self, work: Duration) {
        let ns = dur_to_ns_u32(work);
        let is_breach = work >= self.budget;
        if self.len == LATENCY_WINDOW {
            let slot = self.head;
            let evicted = self.samples[slot];
            let old_bin = bin_of_ns(evicted);
            self.bins[old_bin] = self.bins[old_bin].saturating_sub(1);
            if self.is_slot_breached(slot) {
                self.breaches = self.breaches.saturating_sub(1);
            }
            self.sum_nanos = self.sum_nanos.saturating_sub(u128::from(evicted));
            self.samples[slot] = ns;
            self.set_slot_breached(slot, is_breach);
            self.head = (self.head + 1) % LATENCY_WINDOW;
        } else {
            let idx = (self.head + self.len) % LATENCY_WINDOW;
            self.samples[idx] = ns;
            self.set_slot_breached(idx, is_breach);
            self.len += 1;
        }
        let bin = bin_of_ns(ns);
        self.bins[bin] = self.bins[bin].saturating_add(1);
        if is_breach {
            self.breaches += 1;
        }
        self.sum_nanos = self.sum_nanos.saturating_add(u128::from(ns));
    }

    /// Updates the most recently pushed sample in `O(1)` time (for example, to fold post-frame
    /// main-thread `FrameStage::A11y` duration into the frame it ran after). Returns `false` when
    /// the histogram is empty.
    pub fn replace_latest(&mut self, work: Duration) -> bool {
        if self.len == 0 {
            return false;
        }
        let slot = (self.head + self.len - 1) % LATENCY_WINDOW;
        let old_ns = self.samples[slot];
        let old_bin = bin_of_ns(old_ns);
        self.bins[old_bin] = self.bins[old_bin].saturating_sub(1);
        if self.is_slot_breached(slot) {
            self.breaches = self.breaches.saturating_sub(1);
        }
        self.sum_nanos = self.sum_nanos.saturating_sub(u128::from(old_ns));

        let ns = dur_to_ns_u32(work);
        let is_breach = work >= self.budget;
        self.samples[slot] = ns;
        self.set_slot_breached(slot, is_breach);
        let bin = bin_of_ns(ns);
        self.bins[bin] = self.bins[bin].saturating_add(1);
        if is_breach {
            self.breaches += 1;
        }
        self.sum_nanos = self.sum_nanos.saturating_add(u128::from(ns));
        true
    }

    /// Number of samples currently in the rolling window (`0..=1_000`).
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Alias for [`Self::len`].
    #[inline]
    pub fn count(&self) -> usize {
        self.len
    }

    /// Whether the rolling window contains no samples.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the half-open bin range containing the nearest-rank quantile `q`, or `None` when
    /// empty. Runs in fixed `O(256)` time.
    pub fn quantile(&self, q: Quantile) -> Option<BinRange> {
        if self.len == 0 {
            return None;
        }
        let rank = q.rank(self.len);
        let mut cumulative = 0usize;
        for (idx, &count) in self.bins.iter().enumerate() {
            cumulative += usize::from(count);
            if cumulative >= rank {
                return Some(bin_range(idx));
            }
        }
        Some(bin_range(OVERFLOW_BIN))
    }

    /// Exact count of samples in the rolling window with `work >= budget`.
    #[inline]
    pub fn breaches(&self) -> usize {
        self.breaches
    }

    /// Exact budget verdict at [`Quantile::P995`] once at least `target` samples have been seen.
    ///
    /// Uses exact threshold comparison (`len - breaches < rank`), so budgets that fall inside a
    /// histogram bin are evaluated without bin quantization error.
    #[inline]
    pub fn verdict(&self, target: usize) -> BudgetVerdict {
        self.verdict_at(Quantile::P995, target)
    }

    /// Exact budget verdict at `quantile` once at least `target` samples have been seen.
    #[inline]
    pub fn verdict_at(&self, quantile: Quantile, target: usize) -> BudgetVerdict {
        if self.len < target || self.len == 0 {
            return BudgetVerdict::Warming { count: self.len, target };
        }
        let rank = quantile.rank(self.len);
        if self.len.saturating_sub(self.breaches) < rank {
            BudgetVerdict::Breach
        } else {
            BudgetVerdict::Calm
        }
    }

    /// Exact arithmetic mean of the samples in the rolling window.
    pub fn mean(&self) -> Option<Duration> {
        if self.len == 0 {
            return None;
        }
        let avg_ns = self.sum_nanos / (self.len as u128);
        let secs = (avg_ns / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
        let subsec_nanos = (avg_ns % 1_000_000_000) as u32;
        Some(Duration::new(secs, subsec_nanos))
    }

    /// Exact maximum sample in the rolling window (scans the active entries).
    pub fn max(&self) -> Option<Duration> {
        if self.len == 0 {
            return None;
        }
        let mut best = 0u32;
        for i in 0..self.len {
            let v = self.samples[(self.head + i) % LATENCY_WINDOW];
            if v > best {
                best = v;
            }
        }
        Some(Duration::from_nanos(u64::from(best)))
    }

    /// Empties all samples and counters while keeping the configured budget.
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.breached = [0; BREACH_WORDS];
        self.bins = [0; LATENCY_BINS];
        self.breaches = 0;
        self.sum_nanos = 0;
    }
}

#[inline]
fn bin_of_ns(ns: u32) -> usize {
    if ns < FINE_LIMIT_NS {
        (ns / FINE_STEP_NS) as usize
    } else if ns < COARSE_LIMIT_NS {
        FINE_BINS + ((ns - FINE_LIMIT_NS) / COARSE_STEP_NS) as usize
    } else {
        OVERFLOW_BIN
    }
}

#[inline]
fn bin_range(idx: usize) -> BinRange {
    if idx < FINE_BINS {
        let idx = idx as u64;
        BinRange {
            lower: Duration::from_micros(idx * 50),
            upper_exclusive: Some(Duration::from_micros((idx + 1) * 50)),
        }
    } else if idx < OVERFLOW_BIN {
        let ms = 10 + (idx - FINE_BINS) as u64;
        BinRange {
            lower: Duration::from_millis(ms),
            upper_exclusive: Some(Duration::from_millis(ms + 1)),
        }
    } else {
        BinRange {
            lower: Duration::from_millis(65),
            upper_exclusive: None,
        }
    }
}

/// Bounded ordinary-least-squares slope estimator for resident memory over monotonic elapsed time.
///
/// Stores up to 24 recent `(elapsed, resident_bytes)` samples within `horizon` and computes signed
/// bytes/second once at least 3 distinct timestamps span at least `minimum_span`.
#[derive(Clone, Debug)]
pub struct RssTrend {
    horizon: Duration,
    minimum_span: Duration,
    points: [(Duration, u64); RSS_CAPACITY],
    head: usize,
    len: usize,
}

impl Default for RssTrend {
    fn default() -> Self {
        Self::new(Duration::from_secs(30), Duration::from_secs(2))
    }
}

impl RssTrend {
    /// Creates an empty trend estimator retaining points within `horizon` and requiring at least
    /// `minimum_span` across 3 distinct timestamps before reporting a slope.
    pub fn new(horizon: Duration, minimum_span: Duration) -> Self {
        Self {
            horizon,
            minimum_span,
            points: [(Duration::ZERO, 0); RSS_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    /// Records a resident byte count at monotonic `elapsed` time.
    ///
    /// Out-of-order timestamps older than the latest point are rejected. A duplicate timestamp
    /// replaces the latest point's byte count in place. Points older than `elapsed - horizon` are
    /// evicted.
    pub fn push(&mut self, elapsed: Duration, resident_bytes: u64) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % RSS_CAPACITY;
            let last_t = self.points[back_idx].0;
            if elapsed < last_t {
                return;
            }
            if elapsed == last_t {
                self.points[back_idx].1 = resident_bytes;
                return;
            }
        }
        while self.len > 0 {
            let front_t = self.points[self.head].0;
            if elapsed.saturating_sub(front_t) > self.horizon {
                self.head = (self.head + 1) % RSS_CAPACITY;
                self.len -= 1;
            } else {
                break;
            }
        }
        if self.len == RSS_CAPACITY {
            self.head = (self.head + 1) % RSS_CAPACITY;
            self.len -= 1;
        }
        let idx = (self.head + self.len) % RSS_CAPACITY;
        self.points[idx] = (elapsed, resident_bytes);
        self.len += 1;
    }

    /// Number of retained distinct-timestamp points.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no points are currently retained.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Signed resident memory trend in bytes per second via centered OLS regression, or `None`
    /// when fewer than 3 points are available, the elapsed span is below `minimum_span`, or the
    /// denominator is singular.
    pub fn bytes_per_second(&self) -> Option<f64> {
        if self.len < RSS_MIN_POINTS {
            return None;
        }
        let (t0, y0) = self.points[self.head];
        let t_last = self.points[(self.head + self.len - 1) % RSS_CAPACITY].0;
        let span = t_last.saturating_sub(t0);
        if span.is_zero() || span < self.minimum_span {
            return None;
        }

        let mut all_equal = true;
        let mut sum_t = 0.0f64;
        let mut sum_y = 0.0f64;
        let n = self.len as f64;
        for i in 0..self.len {
            let (t, y) = self.points[(self.head + i) % RSS_CAPACITY];
            if y != y0 {
                all_equal = false;
            }
            sum_t += t.saturating_sub(t0).as_secs_f64();
            sum_y += (i128::from(y) - i128::from(y0)) as f64;
        }
        if all_equal {
            return Some(0.0);
        }

        let mean_t = sum_t / n;
        let mean_y = sum_y / n;
        let mut sxx = 0.0f64;
        let mut sxy = 0.0f64;
        for i in 0..self.len {
            let (t, y) = self.points[(self.head + i) % RSS_CAPACITY];
            let dt = t.saturating_sub(t0).as_secs_f64() - mean_t;
            let dy = ((i128::from(y) - i128::from(y0)) as f64) - mean_y;
            sxx += dt * dt;
            sxy += dt * dy;
        }
        if !sxx.is_finite() || sxx <= 0.0 || !sxy.is_finite() {
            return None;
        }
        let slope = sxy / sxx;
        if !slope.is_finite() {
            return None;
        }
        Some(if slope == 0.0 { 0.0 } else { slope })
    }

    /// Empties all retained points while keeping `horizon` and `minimum_span`.
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}


/// Generic hit/miss counter pair for cache hit-rate reporting.
///
/// Never invents a fake `0%` or `100%` when no lookups occurred: [`Self::hit_rate`] returns
/// `None` whenever `hits + misses == 0`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheCounts {
    pub hits: u64,
    pub misses: u64,
}

impl CacheCounts {
    /// Creates a counter pair from `hits` and `misses`.
    #[inline]
    pub const fn new(hits: u64, misses: u64) -> Self {
        Self { hits, misses }
    }

    /// Total lookups (`hits + misses`), saturating on overflow.
    #[inline]
    pub const fn total(self) -> u64 {
        self.hits.saturating_add(self.misses)
    }

    /// Hit fraction in `0.0..=1.0`, or `None` when `hits + misses == 0`.
    #[inline]
    pub fn hit_rate(self) -> Option<f64> {
        let total = u128::from(self.hits) + u128::from(self.misses);
        (total > 0).then(|| self.hits as f64 / total as f64)
    }

    /// Component-wise saturating sum.
    #[inline]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self {
            hits: self.hits.saturating_add(rhs.hits),
            misses: self.misses.saturating_add(rhs.misses),
        }
    }

    /// Component-wise saturating difference.
    #[inline]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self {
            hits: self.hits.saturating_sub(rhs.hits),
            misses: self.misses.saturating_sub(rhs.misses),
        }
    }
}
#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
