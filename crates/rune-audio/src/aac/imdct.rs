//! Pure-Rust `#![no_std]` AAC-LC math helpers, Sine/KBD windows, and `O(N log N)` IMDCT.

use alloc::vec::Vec;
use core::f64::consts::{FRAC_PI_2, PI, SQRT_2, TAU};
use core::mem::size_of;

use super::{AacError, alloc_zeroed, reserve_exact};

/// Number of PCM output samples per AAC-LC channel frame.
pub(super) const FRAME_SAMPLES: usize = 1024;
const SHORT_SAMPLES: usize = 128;
const SHORT_WIN_POINT0: usize = 448;
const SHORT_WIN_POINT1: usize = 576;

/// AAC-LC window sequence kind (ISO/IEC 14496-3 Table 4.111).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WindowSequence {
    #[default]
    OnlyLong,
    LongStart,
    EightShort,
    LongStop,
}

impl WindowSequence {
    #[inline]
    pub(super) const fn from_bits(bits: u32) -> Self {
        match bits & 0x03 {
            0 => Self::OnlyLong,
            1 => Self::LongStart,
            2 => Self::EightShort,
            _ => Self::LongStop,
        }
    }
}

/// AAC-LC window shape selector (`0` = Sine, `1` = Kaiser-Bessel derived).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WindowShape {
    #[default]
    Sine,
    Kbd,
}

/// Computes `(sin(x), cos(x))` in `f64` without `std` using quadrant reduction and degree-15/16
/// Taylor polynomials (accurate to `< 3e-15` for angles across `[-10π, 10π]`).
#[inline]
pub fn sin_cos_f64(x: f64) -> (f64, f64) {
    let scaled = x / FRAC_PI_2;
    let quadrant = if scaled >= 0.0 {
        (scaled + 0.5) as i64
    } else {
        (scaled - 0.5) as i64
    };
    let r = x - (quadrant as f64) * FRAC_PI_2;
    let r2 = r * r;
    let s = r
        * (1.0
            + r2 * (-1.0 / 6.0
                + r2 * (1.0 / 120.0
                    + r2 * (-1.0 / 5_040.0
                        + r2 * (1.0 / 362_880.0
                            + r2 * (-1.0 / 39_916_800.0
                                + r2 * (1.0 / 6_227_020_800.0 - r2 / 1_307_674_368_000.0)))))));
    let c = 1.0
        + r2 * (-0.5
            + r2 * (1.0 / 24.0
                + r2 * (-1.0 / 720.0
                    + r2 * (1.0 / 40_320.0
                        + r2 * (-1.0 / 3_628_800.0
                            + r2 * (1.0 / 479_001_600.0
                                + r2 * (-1.0 / 87_178_291_200.0 + r2 / 20_922_789_888_000.0)))))));
    match quadrant.rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Computes `sqrt(x)` in `f64` without `std` using exponent halving and Newton-Raphson refinement.
///
/// Returns `0.0` for non-positive or `NaN` inputs.
#[inline]
pub fn sqrt_f64(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    if !x.is_finite() {
        return x;
    }
    let mut bits = x.to_bits();
    let mut xx = x;
    let mut bias = 0i32;
    if ((bits >> 52) & 0x7ff) == 0 {
        // Normalize subnormals by multiplying by 2^54 (exact multiple of 2).
        xx = x * f64::from_bits(0x4350_0000_0000_0000);
        bias = -27;
        bits = xx.to_bits();
    }
    let exp = (((bits >> 52) & 0x7ff) as i32) - 1023;
    let half_exp = exp.div_euclid(2);
    let mut y = f64::from_bits(((half_exp + 1023) as u64) << 52);
    if exp.rem_euclid(2) != 0 {
        y *= SQRT_2;
    }
    for _ in 0..6 {
        y = 0.5 * (y + xx / y);
    }
    if bias != 0 {
        y *= f64::from_bits(((bias + 1023) as u64) << 52);
    }
    y
}

/// Computes `cbrt(x)` in `f64` without `std` using exponent trisection and Halley refinement.
#[inline]
pub fn cbrt_f64(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let neg = x < 0.0;
    let mut a = if neg { -x } else { x };
    let mut bits = a.to_bits();
    let exp_bits = (bits >> 52) & 0x7ff;
    let mut bias = 0i32;
    if exp_bits < 512 {
        // Scale tiny and subnormal inputs up by 2^510 (exact multiple of 3).
        a *= f64::from_bits(0x5fd0_0000_0000_0000);
        bias = -170;
        bits = a.to_bits();
    } else if exp_bits > 1535 {
        // Scale huge inputs down by 2^-510 so Halley's `y^3` and `2*a` cannot overflow `f64::MAX`.
        a *= f64::from_bits(0x2010_0000_0000_0000);
        bias = 170;
        bits = a.to_bits();
    }
    let exp = (((bits >> 52) & 0x7ff) as i32) - 1023;
    let q = exp.div_euclid(3);
    let r_mul = match exp.rem_euclid(3) {
        0 => 1.0,
        1 => 1.259_921_049_894_873_2,
        _ => 1.587_401_051_968_199_4,
    };
    let mut y = f64::from_bits(((q + 1023) as u64) << 52) * r_mul;
    for _ in 0..5 {
        let y3 = y * y * y;
        y *= (y3 + 2.0 * a) / (2.0 * y3 + a);
    }
    if bias != 0 {
        y *= f64::from_bits(((bias + 1023) as u64) << 52);
    }
    if neg { -y } else { y }
}

/// Computes `v^(4/3)` rounded to `f32` without `std`.
#[inline]
pub fn pow43_f32(v: u32) -> f32 {
    if v == 0 {
        return 0.0;
    }
    let xf = f64::from(v);
    (xf * cbrt_f64(xf)) as f32
}

/// Computes `2^(k / 4)` rounded to `f32` using exact IEEE-754 exponent construction.
#[inline]
pub fn exp2_quarter_f32(k: i32) -> f32 {
    const QUARTER_POW2: [f64; 4] = [1.0, 1.189_207_115_002_721, SQRT_2, 1.681_792_830_507_429];
    let q = k.div_euclid(4);
    if q < -150 {
        return 0.0;
    }
    if q > 127 {
        return f32::INFINITY;
    }
    let r = k.rem_euclid(4) as usize;
    (f64::from_bits(((q + 1023) as u64) << 52) * QUARTER_POW2[r]) as f32
}

/// Evaluates the modified Bessel function series `I_0(2 * sqrt(x)) = sum_{n=0}^{63} x^n / (n!)^2`.
#[inline]
fn bessel_i0_sq(x: f64) -> f64 {
    let mut val = 1.0;
    for n in (1..64u32).rev() {
        val = val * (x / f64::from(n * n)) + 1.0;
    }
    val
}

/// Builds the rising half of an AAC sine window of length `n` (ISO/IEC 14496-3 §4.6.11.3.3).
pub fn build_sine_half(n: usize) -> Result<Vec<f32>, AacError> {
    let mut win = Vec::new();
    reserve_exact(&mut win, n)?;
    let step = PI / ((2 * n) as f64);
    for i in 0..n {
        let (s, _) = sin_cos_f64(((i as f64) + 0.5) * step);
        win.push(s as f32);
    }
    Ok(win)
}

/// Builds the rising half of an AAC Kaiser-Bessel derived (KBD) window of length `n`.
pub fn build_kbd_half(n: usize, alpha: f64) -> Result<Vec<f32>, AacError> {
    let mut win = Vec::new();
    reserve_exact(&mut win, n)?;
    let mut partial = Vec::new();
    reserve_exact(&mut partial, n)?;
    let ratio = alpha * PI / (n as f64);
    let alpha2 = ratio * ratio;
    let mut sum = 0.0;
    for i in 0..n {
        sum += bessel_i0_sq(((i * (n - i)) as f64) * alpha2);
        partial.push(sum);
    }
    sum += 1.0;
    for &p in &partial {
        win.push(sqrt_f64(p / sum) as f32);
    }
    Ok(win)
}

/// Precomputed `O(N log N)` inverse MDCT plan backed by an `N / 4`-point radix-2 complex FFT.
#[derive(Clone, Debug)]
pub struct Imdct {
    n: usize,
    tw_re: Vec<f64>,
    tw_im: Vec<f64>,
    fft_re: Vec<f64>,
    fft_im: Vec<f64>,
    bitrev: Vec<u16>,
    buf_re: Vec<f64>,
    buf_im: Vec<f64>,
}

impl Imdct {
    /// Returns the fixed heap bytes allocated by [`Self::build`] for block length `n`.
    #[inline]
    pub(super) const fn heap_bytes(n: usize) -> usize {
        let n4 = n / 4;
        let half_n4 = n4 / 2;
        (4 * n4 + 2 * half_n4)
            .saturating_mul(size_of::<f64>())
            .saturating_add(n4.saturating_mul(size_of::<u16>()))
    }

    /// Creates an inverse MDCT plan for time-domain block length `n` (e.g. `256` or `2048`).
    pub fn build(n: usize) -> Result<Self, AacError> {
        if !(16..=8192).contains(&n) || !n.is_power_of_two() {
            return Err(AacError::InvalidData);
        }
        let n4 = n / 4;
        let log_n4 = n4.trailing_zeros();

        let mut tw_re = Vec::new();
        let mut tw_im = Vec::new();
        reserve_exact(&mut tw_re, n4)?;
        reserve_exact(&mut tw_im, n4)?;
        let scale = TAU / (n as f64);
        for k in 0..n4 {
            let (s, c) = sin_cos_f64(scale * ((k as f64) + 0.125));
            tw_re.push(c);
            tw_im.push(s);
        }

        let half_n4 = n4 / 2;
        let mut fft_re = Vec::new();
        let mut fft_im = Vec::new();
        reserve_exact(&mut fft_re, half_n4)?;
        reserve_exact(&mut fft_im, half_n4)?;
        let fft_scale = TAU / (n4 as f64);
        for k in 0..half_n4 {
            let (s, c) = sin_cos_f64(fft_scale * (k as f64));
            fft_re.push(c);
            fft_im.push(-s);
        }

        let mut bitrev = Vec::new();
        reserve_exact(&mut bitrev, n4)?;
        for i in 0..n4 {
            let mut rev = 0usize;
            let mut v = i;
            for _ in 0..log_n4 {
                rev = (rev << 1) | (v & 1);
                v >>= 1;
            }
            bitrev.push(rev as u16);
        }

        Ok(Self {
            n,
            tw_re,
            tw_im,
            fft_re,
            fft_im,
            bitrev,
            buf_re: alloc_zeroed(n4, 0.0)?,
            buf_im: alloc_zeroed(n4, 0.0)?,
        })
    }

    /// Computes `scale * sum_{k=0}^{N/2-1} spectrum[k] * cos(2π/N * (i + 0.5 + N/4) * (k + 0.5))`.
    pub fn transform(&mut self, spectrum: &[f32], out: &mut [f32], scale: f64) {
        let n = self.n;
        let n2 = n / 2;
        if spectrum.len() != n2 || out.len() != n {
            return;
        }
        let n4 = n / 4;
        let n8 = n / 8;
        let n34 = n - n4;

        for k in 0..n4 {
            let xr = f64::from(spectrum[2 * k]);
            let xi = f64::from(spectrum[n2 - 1 - 2 * k]);
            let c = self.tw_re[k];
            let s = self.tw_im[k];
            let rev = usize::from(self.bitrev[k]);
            self.buf_re[rev] = xr * c + xi * s;
            self.buf_im[rev] = xi * c - xr * s;
        }

        let mut len = 2usize;
        while len <= n4 {
            let half = len / 2;
            let step = n4 / len;
            let mut base = 0usize;
            while base < n4 {
                let mut tw = 0usize;
                for j in 0..half {
                    let wr = self.fft_re[tw];
                    let wi = self.fft_im[tw];
                    tw += step;
                    let u = base + j;
                    let v = u + half;
                    let vr = self.buf_re[v] * wr - self.buf_im[v] * wi;
                    let vi = self.buf_re[v] * wi + self.buf_im[v] * wr;
                    self.buf_re[v] = self.buf_re[u] - vr;
                    self.buf_im[v] = self.buf_im[u] - vi;
                    self.buf_re[u] += vr;
                    self.buf_im[u] += vi;
                }
                base += len;
            }
            len <<= 1;
        }

        for k in 0..n8 {
            let p0r = (self.buf_re[k] * self.tw_re[k] + self.buf_im[k] * self.tw_im[k]) * scale;
            let p0i = (self.buf_im[k] * self.tw_re[k] - self.buf_re[k] * self.tw_im[k]) * scale;
            let k1 = k + n8;
            let p1r = (self.buf_re[k1] * self.tw_re[k1] + self.buf_im[k1] * self.tw_im[k1]) * scale;
            let p1i = (self.buf_im[k1] * self.tw_re[k1] - self.buf_re[k1] * self.tw_im[k1]) * scale;

            let j = 2 * k;
            out[j] = p1r as f32;
            out[n2 - 1 - j] = (-p1r) as f32;
            out[n4 + j] = p0i as f32;
            out[n4 - 1 - j] = (-p0i) as f32;
            out[n2 + j] = p1i as f32;
            out[n - 1 - j] = p1i as f32;
            out[n34 + j] = (-p0r) as f32;
            out[n34 - 1 - j] = (-p0r) as f32;
        }
    }
}

/// Reusable IMDCT filterbank, window tables, and time-domain scratch buffers.
#[derive(Clone, Debug)]
pub(super) struct Dsp {
    sine_long: Vec<f32>,
    sine_short: Vec<f32>,
    kbd_long: Vec<f32>,
    kbd_short: Vec<f32>,
    imdct_long: Imdct,
    imdct_short: Imdct,
    pcm_long: Vec<f32>,
    pcm_short: Vec<f32>,
}

impl Dsp {
    /// Returns the fixed heap bytes allocated by [`Self::build`].
    #[inline]
    pub(super) const fn heap_bytes() -> usize {
        let f32_slots = 2 * (FRAME_SAMPLES + SHORT_SAMPLES) + 2 * FRAME_SAMPLES + 9 * SHORT_SAMPLES;
        f32_slots
            .saturating_mul(size_of::<f32>())
            .saturating_add(Imdct::heap_bytes(2 * FRAME_SAMPLES))
            .saturating_add(Imdct::heap_bytes(2 * SHORT_SAMPLES))
    }

    /// Builds all Sine/KBD half-windows and 2048/256-point IMDCT plans with fallible allocation.
    pub(super) fn build() -> Result<Self, AacError> {
        Ok(Self {
            sine_long: build_sine_half(FRAME_SAMPLES)?,
            sine_short: build_sine_half(SHORT_SAMPLES)?,
            kbd_long: build_kbd_half(FRAME_SAMPLES, 4.0)?,
            kbd_short: build_kbd_half(SHORT_SAMPLES, 6.0)?,
            imdct_long: Imdct::build(2 * FRAME_SAMPLES)?,
            imdct_short: Imdct::build(2 * SHORT_SAMPLES)?,
            pcm_long: alloc_zeroed(2 * FRAME_SAMPLES, 0.0)?,
            pcm_short: alloc_zeroed(9 * SHORT_SAMPLES, 0.0)?,
        })
    }

    /// Runs IMDCT, windowing, and overlap-add for one channel frame (`1024` samples).
    ///
    /// Writes `1024` sanitized finite samples to `dst` and updates `delay` with the next frame's
    /// overlap tail.
    pub(super) fn synth(
        &mut self,
        coeffs: &[f32],
        delay: &mut [f32],
        seq: WindowSequence,
        shape: WindowShape,
        prev_shape: WindowShape,
        dst: &mut [f32],
    ) {
        let (long_win, short_win) = match shape {
            WindowShape::Sine => (self.sine_long.as_slice(), self.sine_short.as_slice()),
            WindowShape::Kbd => (self.kbd_long.as_slice(), self.kbd_short.as_slice()),
        };
        let (prev_long, prev_short) = match prev_shape {
            WindowShape::Sine => (self.sine_long.as_slice(), self.sine_short.as_slice()),
            WindowShape::Kbd => (self.kbd_long.as_slice(), self.kbd_short.as_slice()),
        };

        if seq == WindowSequence::EightShort {
            self.pcm_short.fill(0.0);
            for w in 0..8usize {
                let spec = &coeffs[w * SHORT_SAMPLES..(w + 1) * SHORT_SAMPLES];
                let tmp = &mut self.pcm_long[..2 * SHORT_SAMPLES];
                self.imdct_short.transform(spec, tmp, 1.0 / 256.0);
                let left = if w == 0 { prev_short } else { short_win };
                let base = w * SHORT_SAMPLES;
                for i in 0..SHORT_SAMPLES {
                    self.pcm_short[base + i] += tmp[i] * left[i];
                    self.pcm_short[base + SHORT_SAMPLES + i] +=
                        tmp[SHORT_SAMPLES + i] * short_win[SHORT_SAMPLES - 1 - i];
                }
            }
        } else {
            self.imdct_long
                .transform(coeffs, &mut self.pcm_long, 1.0 / 2048.0);
        }

        match seq {
            WindowSequence::OnlyLong | WindowSequence::LongStart => {
                for i in 0..FRAME_SAMPLES {
                    dst[i] = sanitize(delay[i] + self.pcm_long[i] * prev_long[i]);
                }
            }
            WindowSequence::EightShort => {
                for i in 0..SHORT_WIN_POINT0 {
                    dst[i] = sanitize(delay[i]);
                }
                for i in SHORT_WIN_POINT0..FRAME_SAMPLES {
                    dst[i] = sanitize(delay[i] + self.pcm_short[i - SHORT_WIN_POINT0]);
                }
            }
            WindowSequence::LongStop => {
                for i in 0..SHORT_WIN_POINT0 {
                    dst[i] = sanitize(delay[i]);
                }
                for i in SHORT_WIN_POINT0..SHORT_WIN_POINT1 {
                    dst[i] =
                        sanitize(delay[i] + self.pcm_long[i] * prev_short[i - SHORT_WIN_POINT0]);
                }
                for i in SHORT_WIN_POINT1..FRAME_SAMPLES {
                    dst[i] = sanitize(delay[i] + self.pcm_long[i]);
                }
            }
        }

        match seq {
            WindowSequence::OnlyLong | WindowSequence::LongStop => {
                for i in 0..FRAME_SAMPLES {
                    delay[i] = sanitize(
                        self.pcm_long[FRAME_SAMPLES + i] * long_win[FRAME_SAMPLES - 1 - i],
                    );
                }
            }
            WindowSequence::EightShort => {
                for i in 0..SHORT_WIN_POINT1 {
                    delay[i] = sanitize(self.pcm_short[SHORT_WIN_POINT1 + i]);
                }
                delay[SHORT_WIN_POINT1..FRAME_SAMPLES].fill(0.0);
            }
            WindowSequence::LongStart => {
                for i in 0..SHORT_WIN_POINT0 {
                    delay[i] = sanitize(self.pcm_long[FRAME_SAMPLES + i]);
                }
                for i in SHORT_WIN_POINT0..SHORT_WIN_POINT1 {
                    let tail = SHORT_SAMPLES - 1 - (i - SHORT_WIN_POINT0);
                    delay[i] = sanitize(self.pcm_long[FRAME_SAMPLES + i] * short_win[tail]);
                }
                delay[SHORT_WIN_POINT1..FRAME_SAMPLES].fill(0.0);
            }
        }
    }
}

#[inline]
fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
