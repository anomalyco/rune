//! Pure-Rust `#![no_std]` inverse MDCT, Vorbis slope window, and `sin`/`cos` helpers.

use alloc::vec::Vec;
use core::cmp::Ordering;
use core::f64::consts::{FRAC_PI_2, TAU};
use core::mem::size_of;

use super::VorbisError;
use super::bits::{alloc_zeroed, reserve_exact};

/// Computes `(sin(x), cos(x))` in `f64` without `std` using quadrant reduction and degree-15/16
/// Taylor polynomials (accurate to `< 1e-14` across angles in `[-10π, 10π]`).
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

/// Evaluates the rising Vorbis window slope `sin(π/2 * sin²((i + 0.5) / n * π/2))`
/// (Vorbis I §4.3.1).
#[inline]
pub fn window_slope_sample(i: usize, n: usize) -> f32 {
    let inner = ((i as f64) + 0.5) / (n as f64) * FRAC_PI_2;
    let (s, _) = sin_cos_f64(inner);
    let (w, _) = sin_cos_f64(FRAC_PI_2 * s * s);
    w as f32
}

/// Builds a precomputed rising Vorbis half-window of length `n`.
pub fn build_window_slope(n: usize) -> Result<Vec<f32>, VorbisError> {
    let mut win = Vec::new();
    reserve_exact(&mut win, n)?;
    for i in 0..n {
        win.push(window_slope_sample(i, n));
    }
    Ok(win)
}

/// Precomputed `O(N log N)` inverse MDCT plan backed by an `N / 4`-point radix-2 complex FFT.
///
/// Supports power-of-two Vorbis block sizes `N` in `64..=8192`. Uses `f64` twiddles and FFT
/// workspace so outputs match reference `libvorbis` to single-precision ULP precision.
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
    /// Returns the fixed heap bytes allocated by [`Self::new`] for block size `n`.
    #[inline]
    pub(super) const fn heap_bytes(n: usize) -> usize {
        let n4 = n / 4;
        let half_n4 = n4 / 2;
        (4 * n4 + 2 * half_n4)
            .saturating_mul(size_of::<f64>())
            .saturating_add(n4.saturating_mul(size_of::<u16>()))
    }

    /// Creates an inverse MDCT plan for block size `n` (a power of two in `64..=8192`).
    pub fn new(n: usize) -> Result<Self, VorbisError> {
        if !(64..=8192).contains(&n) || !n.is_power_of_two() {
            return Err(VorbisError::InvalidHeader);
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

        let buf_re = alloc_zeroed(n4, 0.0)?;
        let buf_im = alloc_zeroed(n4, 0.0)?;

        Ok(Self {
            n,
            tw_re,
            tw_im,
            fft_re,
            fft_im,
            bitrev,
            buf_re,
            buf_im,
        })
    }

    /// Computes the Vorbis I inverse MDCT (Vorbis I §4.3.7):
    /// `out[i] = sum_{k=0}^{N/2-1} spectrum[k] * cos(2π/N * (i + 0.5 + N/4) * (k + 0.5))`.
    ///
    /// Expects `spectrum.len() == N / 2` and `out.len() == N`.
    pub fn transform(&mut self, spectrum: &[f32], out: &mut [f32]) {
        let n = self.n;
        let n2 = n / 2;
        if spectrum.len() != n2 || out.len() != n {
            return;
        }
        let n4 = n / 4;
        let n8 = n / 8;
        let n34 = n - n4;

        // Pre-twiddle and scatter into bit-reversed order for the N/4-point FFT.
        for k in 0..n4 {
            let xr = f64::from(spectrum[2 * k]);
            let xi = f64::from(spectrum[n2 - 1 - 2 * k]);
            let c = self.tw_re[k];
            let s = self.tw_im[k];
            let rev = usize::from(self.bitrev[k]);
            self.buf_re[rev] = xr * c + xi * s;
            self.buf_im[rev] = xi * c - xr * s;
        }

        // Iterative Cooley-Tukey radix-2 forward FFT.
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

        // Post-twiddle and unfold into the four symmetric IMDCT quadrants.
        for k in 0..n8 {
            let p0r = self.buf_re[k] * self.tw_re[k] + self.buf_im[k] * self.tw_im[k];
            let p0i = self.buf_im[k] * self.tw_re[k] - self.buf_re[k] * self.tw_im[k];

            let k1 = k + n8;
            let p1r = self.buf_re[k1] * self.tw_re[k1] + self.buf_im[k1] * self.tw_im[k1];
            let p1i = self.buf_im[k1] * self.tw_re[k1] - self.buf_re[k1] * self.tw_im[k1];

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

/// Applies the Vorbis I §4.3.1 (potentially asymmetric) window in place to `samples[..n]`.
pub fn apply_window(
    samples: &mut [f32],
    long: bool,
    prev_flag: bool,
    next_flag: bool,
    bs0: usize,
    win_short: &[f32],
    win_long: Option<&[f32]>,
) {
    let n = samples.len();
    let n2 = n / 2;
    let (l_start, l_end) = if long && !prev_flag {
        (n / 4 - bs0 / 4, n / 4 + bs0 / 4)
    } else {
        (0, n2)
    };
    let (r_start, r_end) = if long && !next_flag {
        ((3 * n) / 4 - bs0 / 4, (3 * n) / 4 + bs0 / 4)
    } else {
        (n2, n)
    };
    let l_win = if long && prev_flag {
        win_long.unwrap_or(win_short)
    } else {
        win_short
    };
    let r_win = if long && next_flag {
        win_long.unwrap_or(win_short)
    } else {
        win_short
    };
    samples[..l_start].fill(0.0);
    for (dst, &w) in samples[l_start..l_end].iter_mut().zip(l_win.iter()) {
        *dst *= w;
    }
    for (dst, &w) in samples[r_start..r_end].iter_mut().zip(r_win.iter().rev()) {
        *dst *= w;
    }
    samples[r_end..n].fill(0.0);
}

/// Overlaps the saved right half of the previous block (`prev_n`, if primed) with `time`
/// (`n`), appends interleaved `f32` samples to `out` (sanitizing non-finite values to `0.0`),
/// and updates `prev_right` with the new block's right half (Vorbis I §4.3.8).
pub fn overlap_add_and_save(
    prev_right: &mut [f32],
    prev_n: Option<usize>,
    time: &[f32],
    n: usize,
    channels: usize,
    max_half: usize,
    bs1: usize,
    out: &mut Vec<f32>,
) {
    let n2 = n / 2;
    if let Some(prev) = prev_n {
        let (prev_flat, prev_ov, cur_ov, overlap, cur_flat) = match prev.cmp(&n) {
            Ordering::Equal => (0, 0, 0, n2, n2),
            Ordering::Less => {
                let ov = prev / 2;
                let cs = n / 4 - prev / 4;
                (0, 0, cs, ov, cs + ov)
            }
            Ordering::Greater => {
                let fl = prev / 4 - n / 4;
                (fl, fl, 0, n2, n2)
            }
        };
        for i in 0..prev_flat {
            for c in 0..channels {
                out.push(sanitize(prev_right[c * max_half + i]));
            }
        }
        for i in 0..overlap {
            for c in 0..channels {
                let s = prev_right[c * max_half + prev_ov + i] + time[c * bs1 + cur_ov + i];
                out.push(sanitize(s));
            }
        }
        for i in cur_flat..n2 {
            for c in 0..channels {
                out.push(sanitize(time[c * bs1 + i]));
            }
        }
    }
    for c in 0..channels {
        let dst = &mut prev_right[c * max_half..c * max_half + n2];
        dst.copy_from_slice(&time[c * bs1 + n2..c * bs1 + n]);
    }
}

#[inline]
fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
