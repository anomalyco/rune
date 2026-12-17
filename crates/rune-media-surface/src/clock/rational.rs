//! Exact rational frame rates, signed integer frame indices, and overflow-safe rational timestamps.

use std::cmp::Ordering;
use std::fmt;
use std::time::Duration;

const NANOS_PER_SEC: u128 = 1_000_000_000;

/// Monotonic playback position snapshot reported by `AudioOutput::position`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioPosition {
    heard_frames: u64,
    accepted_frames: u64,
    sample_rate: u32,
    queued_frames: u64,
    latency: Duration,
}

impl AudioPosition {
    /// Constructs a raw `AudioPosition` snapshot for internal media-crate producers.
    #[doc(hidden)]
    #[must_use]
    pub const fn new_raw(
        heard_frames: u64,
        accepted_frames: u64,
        sample_rate: u32,
        queued_frames: u64,
        latency: Duration,
    ) -> Self {
        Self {
            heard_frames,
            accepted_frames,
            sample_rate,
            queued_frames,
            latency,
        }
    }

    /// Monotonic count of frames heard at the speakers since open or the last `AudioOutput::flush`.
    pub fn heard_frames(&self) -> u64 {
        self.heard_frames
    }

    /// Cumulative frames confirmed accepted by the OS output device since open or the last
    /// `AudioOutput::flush`. Distinct from app-ring acceptance in push mode; rolls back to
    /// [`heard_frames`](Self::heard_frames) on pause or default output device handoff.
    pub fn accepted_frames(&self) -> u64 {
        self.accepted_frames
    }

    /// Playback time corresponding to [`heard_frames`](Self::heard_frames).
    pub fn duration(&self) -> Duration {
        frames_to_duration(self.heard_frames, self.sample_rate)
    }

    /// Unread frames still buffered in the app push ring waiting to be written to the device
    /// (always `0` in pull / render callback mode).
    pub fn queued_frames(&self) -> u64 {
        self.queued_frames
    }

    /// Estimated latency of audio already accepted by the device and not yet heard.
    pub fn latency(&self) -> Duration {
        self.latency
    }
}

/// Converts a frame count at `sample_rate` Hz into an exact `Duration` using integer math.
#[doc(hidden)]
pub fn frames_to_duration(frames: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 || frames == 0 {
        return Duration::ZERO;
    }
    let rate = u128::from(sample_rate);
    let f = u128::from(frames);
    let secs = f / rate;
    let rem = f % rate;
    let nanos = (rem * NANOS_PER_SEC) / rate;
    Duration::new(secs.min(u128::from(u64::MAX)) as u64, nanos as u32)
}

/// Exact rational frame rate represented as a reduced positive integer pair `num / den` frames per
/// second.
///
/// Storing the numerator and denominator as integers prevents cumulative floating-point drift on
/// fractional NTSC rates such as `24000 / 1001` (23.976 fps) and `30000 / 1001` (29.97 fps).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameRate {
    num: u32,
    den: u32,
}

impl FrameRate {
    /// NTSC film rate: `24000 / 1001` (~23.976 fps).
    pub const NTSC_23_976: Self = Self {
        num: 24_000,
        den: 1_001,
    };
    /// NTSC broadcast rate: `30000 / 1001` (~29.97 fps).
    pub const NTSC_29_97: Self = Self {
        num: 30_000,
        den: 1_001,
    };
    /// NTSC double rate: `60000 / 1001` (~59.94 fps).
    pub const NTSC_59_94: Self = Self {
        num: 60_000,
        den: 1_001,
    };
    /// Cinema integer rate: `24 / 1` fps.
    pub const FPS_24: Self = Self { num: 24, den: 1 };
    /// PAL broadcast rate: `25 / 1` fps.
    pub const FPS_25: Self = Self { num: 25, den: 1 };
    /// Integer `30 / 1` fps.
    pub const FPS_30: Self = Self { num: 30, den: 1 };
    /// PAL double rate: `50 / 1` fps.
    pub const FPS_50: Self = Self { num: 50, den: 1 };
    /// Integer `60 / 1` fps.
    pub const FPS_60: Self = Self { num: 60, den: 1 };
    /// High-refresh integer `120 / 1` fps.
    pub const FPS_120: Self = Self { num: 120, den: 1 };

    /// Creates a reduced frame rate `num / den` frames per second.
    ///
    /// Returns `None` if `num == 0` or `den == 0`.
    #[must_use]
    pub const fn new(num: u32, den: u32) -> Option<Self> {
        if num == 0 || den == 0 {
            return None;
        }
        let g = gcd_u32(num, den);
        Some(Self {
            num: num / g,
            den: den / g,
        })
    }

    /// Creates an integer frame rate `fps / 1`.
    ///
    /// Returns `None` if `fps == 0`.
    #[must_use]
    pub const fn from_integer(fps: u32) -> Option<Self> {
        Self::new(fps, 1)
    }

    /// Reduced numerator (`fps_num`, always `>= 1`).
    #[must_use]
    pub const fn num(self) -> u32 {
        self.num
    }

    /// Reduced denominator (`fps_den`, always `>= 1`).
    #[must_use]
    pub const fn den(self) -> u32 {
        self.den
    }

    /// Approximate frames per second as `f64`, for display or diagnostics only.
    #[must_use]
    pub const fn as_f64(self) -> f64 {
        (self.num as f64) / (self.den as f64)
    }

    /// Exact duration of a single frame in seconds (`den / num`).
    #[must_use]
    pub const fn frame_duration_rational(self) -> RationalTime {
        RationalTime::new_reduced(self.den as i128, self.num as u128)
    }

    /// Duration of one frame rounded to the nearest nanosecond.
    #[must_use]
    pub fn frame_duration(self) -> Duration {
        self.frame_duration_rational()
            .to_duration_round()
            .unwrap_or(Duration::ZERO)
    }

    /// Exact presentation timestamp of `frame` (`frame * den / num` seconds).
    #[must_use]
    pub const fn frame_time(self, frame: FrameIndex) -> RationalTime {
        RationalTime::new_reduced((frame.0 as i128) * (self.den as i128), self.num as u128)
    }

    /// Computes `floor(time * fps_num / fps_den)` using exact integer arithmetic, clamped to
    /// `i64::MIN..=i64::MAX`.
    #[must_use]
    pub const fn frame_at_time(self, time: RationalTime) -> FrameIndex {
        let rate_num = self.num as u128;
        let rate_den = self.den as u128;
        let abs_time_num = time.num.unsigned_abs();
        let g1 = gcd_u128(abs_time_num, rate_den);
        let g2 = gcd_u128(rate_num, time.den);

        let a = abs_time_num / g1;
        let b = rate_num / g2;
        let c = time.den / g2;
        let d = rate_den / g1;

        let num_wide = mul_u128_wide(a, b);
        let den_wide = mul_u128_wide(c, d);
        let (q, rem) = div_rem_u256(num_wide, den_wide);
        let rem_nonzero = rem.0 != 0 || rem.1 != 0;

        if time.num >= 0 {
            if q.0 > 0 || q.1 >= i64::MAX as u128 {
                FrameIndex(i64::MAX)
            } else {
                FrameIndex(q.1 as i64)
            }
        } else {
            let min_abs = (i64::MIN as i128).unsigned_abs();
            if q.0 > 0 {
                return FrameIndex(i64::MIN);
            }
            let mag = if rem_nonzero {
                q.1.saturating_add(1)
            } else {
                q.1
            };
            if mag >= min_abs {
                FrameIndex(i64::MIN)
            } else {
                FrameIndex(-(mag as i64))
            }
        }
    }

    /// Computes `floor(duration * fps_num / fps_den)` directly from a non-negative [`Duration`]
    /// using exact `u128` nanosecond arithmetic without overflow.
    #[must_use]
    pub const fn frame_at_duration(self, duration: Duration) -> FrameIndex {
        let nanos = duration.as_nanos();
        let num = nanos * (self.num as u128);
        let den = NANOS_PER_SEC * (self.den as u128);
        let q = num / den;
        if q >= i64::MAX as u128 {
            FrameIndex(i64::MAX)
        } else {
            FrameIndex(q as i64)
        }
    }

    /// Computes `floor((samples / sample_rate) * fps_num / fps_den)` directly from an audio
    /// sample count and sample rate, avoiding nanosecond quantization.
    ///
    /// Returns `None` if `sample_rate == 0`.
    #[must_use]
    pub const fn frame_at_audio_samples(
        self,
        samples: u64,
        sample_rate: u32,
    ) -> Option<FrameIndex> {
        if sample_rate == 0 {
            return None;
        }
        let num = (samples as u128) * (self.num as u128);
        let den = (sample_rate as u128) * (self.den as u128);
        let q = num / den;
        let idx = if q >= i64::MAX as u128 {
            i64::MAX
        } else {
            q as i64
        };
        Some(FrameIndex(idx))
    }
}

impl Ord for FrameRate {
    fn cmp(&self, other: &Self) -> Ordering {
        let lhs = (self.num as u64) * (other.den as u64);
        let rhs = (other.num as u64) * (self.den as u64);
        lhs.cmp(&rhs)
    }
}

impl PartialOrd for FrameRate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{} fps", self.num)
        } else {
            write!(f, "{}/{} fps", self.num, self.den)
        }
    }
}

/// Signed integer timeline frame index.
///
/// Supports non-negative timeline frames as well as negative pre-roll indices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameIndex(pub i64);

impl FrameIndex {
    /// Frame `0`, the start of a timeline.
    pub const ZERO: Self = Self(0);

    /// Wraps an `i64` frame index.
    #[must_use]
    pub const fn new(index: i64) -> Self {
        Self(index)
    }

    /// Returns the raw signed integer frame number.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// Returns `true` when the index is `>= 0`.
    #[must_use]
    pub const fn is_non_negative(self) -> bool {
        self.0 >= 0
    }

    /// Clamps negative indices up to [`FrameIndex::ZERO`].
    #[must_use]
    pub const fn clamp_non_negative(self) -> Self {
        if self.0 < 0 { Self::ZERO } else { self }
    }

    /// Checked signed frame offset (`self + delta`).
    #[must_use]
    pub const fn checked_add(self, delta: i64) -> Option<Self> {
        match self.0.checked_add(delta) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Saturating signed frame offset (`self + delta`).
    #[must_use]
    pub const fn saturating_add(self, delta: i64) -> Self {
        Self(self.0.saturating_add(delta))
    }

    /// Checked signed frame subtraction (`self - delta`).
    #[must_use]
    pub const fn checked_sub(self, delta: i64) -> Option<Self> {
        match self.0.checked_sub(delta) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Saturating signed frame subtraction (`self - delta`).
    #[must_use]
    pub const fn saturating_sub(self, delta: i64) -> Self {
        Self(self.0.saturating_sub(delta))
    }

    /// Steps forward by one frame (saturating at `i64::MAX`).
    #[must_use]
    pub const fn next(self) -> Self {
        self.saturating_add(1)
    }

    /// Steps backward by one frame (saturating at `i64::MIN`).
    #[must_use]
    pub const fn prev(self) -> Self {
        self.saturating_sub(1)
    }

    /// Exact signed distance `self - other` without overflow.
    #[must_use]
    pub const fn diff(self, other: Self) -> i128 {
        (self.0 as i128) - (other.0 as i128)
    }
}

impl From<i64> for FrameIndex {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<u32> for FrameIndex {
    fn from(value: u32) -> Self {
        Self(value as i64)
    }
}

impl fmt::Display for FrameIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Exact signed rational timestamp in seconds, stored in canonical reduced form (`num / den` with
/// `den > 0`, `gcd(|num|, den) == 1`, and zero represented as `0 / 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RationalTime {
    num: i128,
    den: u128,
}

impl RationalTime {
    /// Zero seconds (`0 / 1`).
    pub const ZERO: Self = Self { num: 0, den: 1 };

    /// Creates a reduced rational timestamp `num / den` seconds.
    ///
    /// Returns `None` when `den == 0`.
    #[must_use]
    pub const fn new(num: i128, den: u128) -> Option<Self> {
        if den == 0 {
            return None;
        }
        Some(Self::new_reduced(num, den))
    }

    /// Internal constructor when `den > 0` is guaranteed.
    pub(crate) const fn new_reduced(num: i128, den: u128) -> Self {
        if num == 0 {
            return Self::ZERO;
        }
        let abs = num.unsigned_abs();
        let g = gcd_u128(abs, den);
        let reduced_abs = abs / g;
        let reduced_den = den / g;
        let reduced_num = if num < 0 {
            if reduced_abs == (1u128 << 127) {
                i128::MIN
            } else {
                -(reduced_abs as i128)
            }
        } else {
            reduced_abs as i128
        };
        Self {
            num: reduced_num,
            den: reduced_den,
        }
    }

    /// Exact whole seconds.
    #[must_use]
    pub const fn from_secs(secs: i64) -> Self {
        Self {
            num: secs as i128,
            den: 1,
        }
    }

    /// Exact milliseconds (`millis / 1_000` seconds).
    #[must_use]
    pub const fn from_millis(millis: i64) -> Self {
        Self::new_reduced(millis as i128, 1_000)
    }

    /// Exact microseconds (`micros / 1_000_000` seconds).
    #[must_use]
    pub const fn from_micros(micros: i64) -> Self {
        Self::new_reduced(micros as i128, 1_000_000)
    }

    /// Exact nanoseconds (`nanos / 1_000_000_000` seconds).
    #[must_use]
    pub const fn from_nanos(nanos: i128) -> Self {
        Self::new_reduced(nanos, NANOS_PER_SEC)
    }

    /// Exact timestamp from a non-negative [`Duration`].
    #[must_use]
    pub const fn from_duration(duration: Duration) -> Self {
        // `Duration::MAX.as_nanos()` is ~1.84e28, well below `i128::MAX` (~1.70e38).
        Self::new_reduced(duration.as_nanos() as i128, NANOS_PER_SEC)
    }

    /// Exact playback timestamp from an audio sample count and sample rate
    /// (`samples / sample_rate` seconds).
    ///
    /// Returns `None` if `sample_rate == 0`.
    #[must_use]
    pub const fn from_audio_samples(samples: u64, sample_rate: u32) -> Option<Self> {
        if sample_rate == 0 {
            return None;
        }
        Some(Self::new_reduced(samples as i128, sample_rate as u128))
    }

    /// Exact playback timestamp from an [`AudioPosition`] snapshot using its native sample rate
    /// (`heard_frames / sample_rate`), avoiding nanosecond quantization.
    #[must_use]
    pub fn from_audio_position(pos: AudioPosition) -> Self {
        if pos.sample_rate > 0 {
            Self::new_reduced(pos.heard_frames as i128, pos.sample_rate as u128)
        } else {
            Self::from_duration(pos.duration())
        }
    }

    /// Reduced numerator.
    #[must_use]
    pub const fn num(self) -> i128 {
        self.num
    }

    /// Reduced positive denominator.
    #[must_use]
    pub const fn den(self) -> u128 {
        self.den
    }

    /// Returns `true` when this timestamp equals `0`.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.num == 0
    }

    /// Returns `true` when this timestamp is strictly negative.
    #[must_use]
    pub const fn is_negative(self) -> bool {
        self.num < 0
    }

    /// Approximate seconds as `f64`, for display or diagnostics only.
    #[must_use]
    pub const fn as_secs_f64(self) -> f64 {
        (self.num as f64) / (self.den as f64)
    }

    /// Checked negation (`-self`).
    #[must_use]
    pub const fn checked_neg(self) -> Option<Self> {
        match self.num.checked_neg() {
            Some(neg) => Some(Self {
                num: neg,
                den: self.den,
            }),
            None => None,
        }
    }

    /// Checked addition (`self + rhs`).
    #[must_use]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        let g = gcd_u128(self.den, rhs.den);
        let lhs_scale = rhs.den / g;
        let rhs_scale = self.den / g;
        let lcm_den = rhs_scale.checked_mul(rhs.den)?;
        let lhs_num = self.num.checked_mul(i128::try_from(lhs_scale).ok()?)?;
        let rhs_num = rhs.num.checked_mul(i128::try_from(rhs_scale).ok()?)?;
        let sum = lhs_num.checked_add(rhs_num)?;
        Some(Self::new_reduced(sum, lcm_den))
    }

    /// Checked subtraction (`self - rhs`).
    #[must_use]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        let g = gcd_u128(self.den, rhs.den);
        let lhs_scale = rhs.den / g;
        let rhs_scale = self.den / g;
        let lcm_den = rhs_scale.checked_mul(rhs.den)?;
        let lhs_num = self.num.checked_mul(i128::try_from(lhs_scale).ok()?)?;
        let rhs_num = rhs.num.checked_mul(i128::try_from(rhs_scale).ok()?)?;
        let diff = lhs_num.checked_sub(rhs_num)?;
        Some(Self::new_reduced(diff, lcm_den))
    }

    /// Checked absolute difference `|self - other|`.
    #[must_use]
    pub fn abs_diff(self, other: Self) -> Option<Self> {
        if self >= other {
            self.checked_sub(other)
        } else {
            other.checked_sub(self)
        }
    }

    /// Converts a non-negative timestamp to a [`Duration`], rounding down (floor) to whole
    /// nanoseconds.
    ///
    /// Returns `None` if negative or greater than [`Duration::MAX`].
    #[must_use]
    pub fn to_duration_floor(self) -> Option<Duration> {
        self.to_duration_with_mode(RoundMode::Floor)
    }

    /// Converts a non-negative timestamp to a [`Duration`], rounding half-up to the nearest
    /// nanosecond.
    ///
    /// Returns `None` if negative or greater than [`Duration::MAX`].
    #[must_use]
    pub fn to_duration_round(self) -> Option<Duration> {
        self.to_duration_with_mode(RoundMode::HalfUp)
    }

    /// Converts a non-negative timestamp to a [`Duration`], rounding up (ceiling) to whole
    /// nanoseconds.
    ///
    /// Rounding up guarantees that `rate.frame_at_duration(rate.frame_time(f).to_duration_ceil()?)`
    /// recovers `f` for fractional rates whose frame boundary falls between integer nanoseconds.
    /// Returns `None` if negative or greater than [`Duration::MAX`].
    #[must_use]
    pub fn to_duration_ceil(self) -> Option<Duration> {
        self.to_duration_with_mode(RoundMode::Ceil)
    }

    fn to_duration_with_mode(self, mode: RoundMode) -> Option<Duration> {
        if self.num < 0 {
            return None;
        }
        let n = self.num as u128;
        let d = self.den;
        let mut secs = n / d;
        let rem = n % d;

        let (mut nanos, sub_rem) = match rem.checked_mul(NANOS_PER_SEC) {
            Some(scaled) => (scaled / d, scaled % d),
            None => {
                let (q, r) = div_rem_u256(mul_u128_wide(rem, NANOS_PER_SEC), (0, d));
                (q.1, r.1)
            }
        };

        let round_up = match mode {
            RoundMode::Floor => false,
            RoundMode::Ceil => sub_rem > 0,
            RoundMode::HalfUp => sub_rem > 0 && sub_rem >= d - sub_rem,
        };
        if round_up {
            nanos += 1;
            if nanos == NANOS_PER_SEC {
                nanos = 0;
                secs = secs.checked_add(1)?;
            }
        }

        let secs_u64 = u64::try_from(secs).ok()?;
        Some(Duration::new(secs_u64, nanos as u32))
    }
}

#[derive(Clone, Copy)]
enum RoundMode {
    Floor,
    HalfUp,
    Ceil,
}

impl Default for RationalTime {
    fn default() -> Self {
        Self::ZERO
    }
}

impl Ord for RationalTime {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.num.cmp(&0), other.num.cmp(&0)) {
            (Ordering::Less, Ordering::Equal | Ordering::Greater)
            | (Ordering::Equal, Ordering::Greater) => Ordering::Less,
            (Ordering::Equal, Ordering::Equal) => Ordering::Equal,
            (Ordering::Equal, Ordering::Less)
            | (Ordering::Greater, Ordering::Less | Ordering::Equal) => Ordering::Greater,
            (Ordering::Greater, Ordering::Greater) => {
                let lhs = mul_u128_wide(self.num.unsigned_abs(), other.den);
                let rhs = mul_u128_wide(other.num.unsigned_abs(), self.den);
                lhs.cmp(&rhs)
            }
            (Ordering::Less, Ordering::Less) => {
                let lhs = mul_u128_wide(self.num.unsigned_abs(), other.den);
                let rhs = mul_u128_wide(other.num.unsigned_abs(), self.den);
                rhs.cmp(&lhs)
            }
        }
    }
}

impl PartialOrd for RationalTime {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for RationalTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}s", self.num)
        } else {
            write!(f, "{}/{}s", self.num, self.den)
        }
    }
}

const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Exact 128x128 -> 256-bit unsigned multiplication returning `(hi, lo)`.
const fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
    let mask = u64::MAX as u128;
    let a_lo = a & mask;
    let a_hi = a >> 64;
    let b_lo = b & mask;
    let b_hi = b >> 64;

    let ll = a_lo * b_lo;
    let lh = a_lo * b_hi;
    let hl = a_hi * b_lo;
    let hh = a_hi * b_hi;

    let mid = (ll >> 64) + (lh & mask) + (hl & mask);
    let lo = (ll & mask) | ((mid & mask) << 64);
    let hi = hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
    (hi, lo)
}

/// Exact 256-bit unsigned division `(n_hi, n_lo) / (d_hi, d_lo)` when `n_hi < (1 << 127)` and
/// `d_hi < (1 << 127)` and `d != (0, 0)`.
const fn div_rem_u256(n: (u128, u128), d: (u128, u128)) -> ((u128, u128), (u128, u128)) {
    if n.0 == 0 && d.0 == 0 {
        return ((0, n.1 / d.1), (0, n.1 % d.1));
    }
    let mut q_hi: u128 = 0;
    let mut q_lo: u128 = 0;
    let mut r_hi: u128 = 0;
    let mut r_lo: u128 = 0;

    let mut bit: u32 = 256;
    while bit > 0 {
        bit -= 1;
        let n_bit = if bit >= 128 {
            (n.0 >> (bit - 128)) & 1
        } else {
            (n.1 >> bit) & 1
        };
        r_hi = (r_hi << 1) | (r_lo >> 127);
        r_lo = (r_lo << 1) | n_bit;

        let ge = r_hi > d.0 || (r_hi == d.0 && r_lo >= d.1);
        if ge {
            let (new_lo, borrow) = r_lo.overflowing_sub(d.1);
            r_lo = new_lo;
            r_hi = r_hi - d.0 - (borrow as u128);
            if bit >= 128 {
                q_hi |= 1u128 << (bit - 128);
            } else {
                q_lo |= 1u128 << bit;
            }
        }
    }
    ((q_hi, q_lo), (r_hi, r_lo))
}
