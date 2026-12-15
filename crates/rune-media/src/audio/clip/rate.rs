//! Exact reduced rational playback rate and sub-frame phase arithmetic for
//! [`AudioClipPlayer`](super::AudioClipPlayer).

/// Minimum supported playback speed multiplier (matching [`Player::set_rate`](crate::Player::set_rate)).
pub(super) const MIN_RATE: f32 = 0.01;
/// Maximum supported playback speed multiplier (matching [`Player::set_rate`](crate::Player::set_rate)).
pub(super) const MAX_RATE: f32 = 64.0;

pub(super) fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}

/// Exact reduced rational sub-frame phase `num / den` (`0 <= num < den`) preserved across rebases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RationalPhase {
    pub(super) num: u64,
    pub(super) den: u64,
}

impl RationalPhase {
    pub(super) const ZERO: Self = Self { num: 0, den: 1 };

    pub(super) fn reduced(num: u128, den: u128) -> Self {
        if num == 0 {
            return Self::ZERO;
        }
        let g = gcd_u128(num, den);
        let (n, d) = (num / g, den / g);
        if d <= u128::from(u64::MAX) {
            Self { num: n as u64, den: d as u64 }
        } else {
            let shift = 128 - d.leading_zeros() - 63;
            let sd = (d >> shift).max(1) as u64;
            let sn = ((n >> shift) as u64).min(sd - 1);
            let g2 = gcd_u128(u128::from(sn), u128::from(sd)) as u64;
            Self { num: sn / g2, den: sd / g2 }
        }
    }
}

/// Converts any finite playback speed in `MIN_RATE..=MAX_RATE` to an exact reduced integer
/// rational `(num, den)`. Every `f32` in `0.01..=64.0` has exponent `>= -7`, so `rate * 2^30`
/// is an exact integer (<= 37 bits).
fn rate_to_rational(rate: f32) -> (u64, u64) {
    let clamped = rate.clamp(MIN_RATE, MAX_RATE);
    let scaled = (f64::from(clamped) * ((1u64 << 30) as f64)).round() as u64;
    let shift = scaled.trailing_zeros().min(30);
    ((scaled >> shift).max(1), 1u64 << (30 - shift))
}

/// Computes the exact reduced rational `(step_num, step_den)` source frames per output frame for
/// `(clip_rate / out_sample_rate) * rate` (e.g. `44_100 / 48_000` at `1.0x` reduces to `147 / 160`).
pub(super) fn compute_step_rational(clip_rate: u32, out_sample_rate: u32, rate: f32) -> (u64, u64) {
    let out_rate = u64::from(out_sample_rate.max(1));
    let (r_num, r_den) = rate_to_rational(rate);
    let (num, den) = (u64::from(clip_rate) * r_num, out_rate * r_den);
    let g = gcd_u128(u128::from(num), u128::from(den)) as u64;
    ((num / g).max(1), (den / g).max(1))
}
