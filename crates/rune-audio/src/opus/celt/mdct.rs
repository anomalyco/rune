//! `O(N log N)` mixed-radix (2/3/5) Stockham FFT and RFC 6716 §4.3.5 CELT inverse MDCT.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::f64::consts::TAU;
use core::mem::size_of;
#[cfg(feature = "std")]
use std::sync::OnceLock;

use super::math::sin_cos_f64;
use super::tables::WINDOW120;
use super::{CeltError, MAX_FRAME_SIZE, OVERLAP};

const MAX_FFT: usize = MAX_FRAME_SIZE / 2; // 480
const FULL_MDCT_N: usize = MAX_FRAME_SIZE * 2; // 1920
const TRIG_TOTAL: usize = 480 + 240 + 120 + 60;
const TRIG_OFFSETS: [usize; 4] = [0, 480, 720, 840];

/// Fixed heap size in bytes of `MdctPlan`'s precomputed FFT and MDCT twiddle tables.
///
/// Kept unchanged when `std` shares the tables so `DecodeLimits::max_bytes` checks stay exact.
pub(super) const MDCT_HEAP_BYTES: usize = (MAX_FFT + TRIG_TOTAL) * size_of::<(f32, f32)>();

#[derive(Clone, Debug)]
struct SharedCeltMdct {
    fft_tw: Box<[(f32, f32)]>,
    trig: Box<[(f32, f32)]>,
    c3: f32,
    s3: f32,
    c5a: f32,
    s5a: f32,
    c5b: f32,
    s5b: f32,
}

#[cfg(feature = "std")]
fn load_mdct() -> Result<&'static SharedCeltMdct, CeltError> {
    static SHARED: OnceLock<SharedCeltMdct> = OnceLock::new();
    if let Some(inner) = SHARED.get() {
        return Ok(inner);
    }
    let built = SharedCeltMdct::build()?;
    Ok(SHARED.get_or_init(|| built))
}

#[cfg(not(feature = "std"))]
fn load_mdct() -> Result<SharedCeltMdct, CeltError> {
    SharedCeltMdct::build()
}

/// Precomputed twiddle tables for the 480/240/120/60-point FFTs and 1920/960/480/240-point IMDCTs.
///
/// With the `std` feature enabled, all instances share one lazily initialized table set.
#[derive(Clone, Debug)]
pub struct MdctPlan {
    #[cfg(feature = "std")]
    inner: &'static SharedCeltMdct,
    #[cfg(not(feature = "std"))]
    inner: SharedCeltMdct,
}

#[derive(Clone, Copy, Default)]
struct Cpx {
    r: f32,
    i: f32,
}

impl Cpx {
    #[inline]
    const fn new(r: f32, i: f32) -> Self {
        Self { r, i }
    }

    #[inline]
    fn mul_tw(self, tw: (f32, f32)) -> Self {
        Self {
            r: self.r * tw.0 - self.i * tw.1,
            i: self.r * tw.1 + self.i * tw.0,
        }
    }
}

impl SharedCeltMdct {
    fn build() -> Result<Self, CeltError> {
        let mut fft_tw = Vec::new();
        fft_tw
            .try_reserve_exact(MAX_FFT)
            .map_err(|_| CeltError::OutOfMemory)?;
        let fft_scale = TAU / (MAX_FFT as f64);
        for t in 0..MAX_FFT {
            let (s, c) = sin_cos_f64(fft_scale * (t as f64));
            fft_tw.push((c as f32, -s as f32));
        }

        let mut trig = Vec::new();
        trig.try_reserve_exact(TRIG_TOTAL)
            .map_err(|_| CeltError::OutOfMemory)?;
        for shift in 0..4usize {
            let n = FULL_MDCT_N >> shift;
            let n4 = n >> 2;
            let scale = TAU / (n as f64);
            for i in 0..n4 {
                let (s, c) = sin_cos_f64(scale * ((i as f64) + 0.125));
                trig.push((c as f32, -s as f32));
            }
        }

        let (s3, c3) = sin_cos_f64(TAU / 3.0);
        let (s5a, c5a) = sin_cos_f64(TAU / 5.0);
        let (s5b, c5b) = sin_cos_f64(2.0 * TAU / 5.0);

        Ok(Self {
            fft_tw: fft_tw.into_boxed_slice(),
            trig: trig.into_boxed_slice(),
            c3: c3 as f32,
            s3: -s3 as f32,
            c5a: c5a as f32,
            s5a: -s5a as f32,
            c5b: c5b as f32,
            s5b: -s5b as f32,
        })
    }
}

impl MdctPlan {
    /// Builds twiddle tables for all four standard CELT block sizes (`2.5 / 5 / 10 / 20 ms`).
    pub fn new() -> Result<Self, CeltError> {
        Ok(Self { inner: load_mdct()? })
    }

    #[cfg(feature = "std")]
    #[inline]
    fn tables(&self) -> &SharedCeltMdct {
        self.inner
    }

    #[cfg(not(feature = "std"))]
    #[inline]
    fn tables(&self) -> &SharedCeltMdct {
        &self.inner
    }

    /// Computes an unscaled forward complex DFT of length `n` (`n` in `{60, 120, 240, 480}`)
    /// into `dst[..n]` using the Stockham auto-sort mixed-radix (2/3/5) algorithm.
    #[allow(dead_code)] // Used by #[path] integration tests.
    pub fn fft_forward(&self, re: &[f32], im: &[f32], out_re: &mut [f32], out_im: &mut [f32]) {
        let n = re.len();
        let mut buf_a = [Cpx::default(); MAX_FFT];
        let mut buf_b = [Cpx::default(); MAX_FFT];
        for i in 0..n {
            buf_a[i] = Cpx::new(re[i], im[i]);
        }
        let use_b = self.fft_cpx(n, &mut buf_a, &mut buf_b);
        let src = if use_b { &buf_b[..n] } else { &buf_a[..n] };
        for i in 0..n {
            out_re[i] = src[i].r;
            out_im[i] = src[i].i;
        }
    }

    /// Runs Stockham FFT on `buf_a[..n]`, returning `true` when the result lands in `buf_b`.
    fn fft_cpx(&self, n: usize, buf_a: &mut [Cpx; MAX_FFT], buf_b: &mut [Cpx; MAX_FFT]) -> bool {
        let mut rem = n;
        let mut m = 1usize;
        let mut src_is_b = false;
        while rem > 1 {
            let r = if rem % 2 == 0 {
                2
            } else if rem % 3 == 0 {
                3
            } else {
                5
            };
            rem /= r;
            let (src, dst) = if src_is_b {
                (&buf_b[..n], &mut buf_a[..n])
            } else {
                (&buf_a[..n], &mut buf_b[..n])
            };
            self.stockham_stage(n, m, r, src, dst);
            m *= r;
            src_is_b = !src_is_b;
        }
        src_is_b
    }

    fn stockham_stage(&self, n: usize, m: usize, r: usize, src: &[Cpx], dst: &mut [Cpx]) {
        let t = self.tables();
        let rm = r * m;
        let q = n / rm;
        let tw_step = MAX_FFT / rm;
        match r {
            2 => {
                for k in 0..q {
                    let ob = k * rm;
                    for j in 0..m {
                        let a0 = src[k * m + j];
                        let a1 = src[(k + q) * m + j].mul_tw(t.fft_tw[j * tw_step]);
                        dst[ob + j] = Cpx::new(a0.r + a1.r, a0.i + a1.i);
                        dst[ob + j + m] = Cpx::new(a0.r - a1.r, a0.i - a1.i);
                    }
                }
            }
            3 => {
                for k in 0..q {
                    let ob = k * rm;
                    for j in 0..m {
                        let jt = j * tw_step;
                        let a0 = src[k * m + j];
                        let a1 = src[(k + q) * m + j].mul_tw(t.fft_tw[jt]);
                        let a2 = src[(k + 2 * q) * m + j].mul_tw(t.fft_tw[2 * jt]);
                        let tr = a1.r + a2.r;
                        let ti = a1.i + a2.i;
                        let ur = a0.r + t.c3 * tr;
                        let ui = a0.i + t.c3 * ti;
                        let vr = t.s3 * (a1.r - a2.r);
                        let vi = t.s3 * (a1.i - a2.i);
                        dst[ob + j] = Cpx::new(a0.r + tr, a0.i + ti);
                        dst[ob + j + m] = Cpx::new(ur - vi, ui + vr);
                        dst[ob + j + 2 * m] = Cpx::new(ur + vi, ui - vr);
                    }
                }
            }
            _ => {
                for k in 0..q {
                    let ob = k * rm;
                    for j in 0..m {
                        let jt = j * tw_step;
                        let a0 = src[k * m + j];
                        let a1 = src[(k + q) * m + j].mul_tw(t.fft_tw[jt]);
                        let a2 = src[(k + 2 * q) * m + j].mul_tw(t.fft_tw[2 * jt]);
                        let a3 = src[(k + 3 * q) * m + j].mul_tw(t.fft_tw[3 * jt]);
                        let a4 = src[(k + 4 * q) * m + j].mul_tw(t.fft_tw[4 * jt]);
                        let t1r = a1.r + a4.r;
                        let t1i = a1.i + a4.i;
                        let t2r = a2.r + a3.r;
                        let t2i = a2.i + a3.i;
                        let t3r = a1.r - a4.r;
                        let t3i = a1.i - a4.i;
                        let t4r = a2.r - a3.r;
                        let t4i = a2.i - a3.i;
                        dst[ob + j] = Cpx::new(a0.r + t1r + t2r, a0.i + t1i + t2i);
                        let u1r = a0.r + t.c5a * t1r + t.c5b * t2r;
                        let u1i = a0.i + t.c5a * t1i + t.c5b * t2i;
                        let u2r = a0.r + t.c5b * t1r + t.c5a * t2r;
                        let u2i = a0.i + t.c5b * t1i + t.c5a * t2i;
                        let v1r = t.s5a * t3r + t.s5b * t4r;
                        let v1i = t.s5a * t3i + t.s5b * t4i;
                        let v2r = t.s5b * t3r - t.s5a * t4r;
                        let v2i = t.s5b * t3i - t.s5a * t4i;
                        dst[ob + j + m] = Cpx::new(u1r - v1i, u1i + v1r);
                        dst[ob + j + 4 * m] = Cpx::new(u1r + v1i, u1i - v1r);
                        dst[ob + j + 2 * m] = Cpx::new(u2r - v2i, u2i + v2r);
                        dst[ob + j + 3 * m] = Cpx::new(u2r + v2i, u2i - v2r);
                    }
                }
            }
        }
    }

    /// Computes the CELT inverse MDCT for `N = 1920 >> shift` (`N2 = 960 >> shift` input bins)
    /// matching libopus `clt_mdct_backward` with strided interleaved short-block access and
    /// in-place TDAC overlap mirroring against `out[..OVERLAP / 2]`.
    pub fn backward(&self, spec: &[f32], out: &mut [f32], shift: usize, stride: usize) {
        let n = FULL_MDCT_N >> shift;
        let n2 = n >> 1;
        let n4 = n >> 2;
        let trig = &self.tables().trig[TRIG_OFFSETS[shift]..TRIG_OFFSETS[shift] + n4];
        let mut buf_a = [Cpx::default(); MAX_FFT];
        let mut buf_b = [Cpx::default(); MAX_FFT];

        for (i, &(t0, t1)) in trig.iter().enumerate() {
            let x1 = spec[(2 * i) * stride];
            let x2 = spec[(n2 - 1 - 2 * i) * stride];
            let yr = x2 * t0 + x1 * t1;
            let yi = x1 * t0 - x2 * t1;
            // Swap real and imaginary parts so the forward DFT acts as an inverse DFT.
            buf_a[i] = Cpx::new(yi, yr);
        }

        let use_b = self.fft_cpx(n4, &mut buf_a, &mut buf_b);
        let fft_out = if use_b { &buf_b[..n4] } else { &buf_a[..n4] };

        let base = OVERLAP / 2;
        for (i, (&cpx, &(t0, t1))) in fft_out.iter().zip(trig.iter()).enumerate() {
            let re = cpx.i;
            let im = cpx.r;
            out[base + 2 * i] = re * t0 + im * t1;
            out[base + n2 - 1 - 2 * i] = re * t1 - im * t0;
        }

        for i in 0..base {
            let w1 = WINDOW120[i];
            let w2 = WINDOW120[OVERLAP - 1 - i];
            let x1 = out[OVERLAP - 1 - i];
            let x2 = out[i];
            out[i] = w2 * x2 - w1 * x1;
            out[OVERLAP - 1 - i] = w1 * x2 + w2 * x1;
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "std")]
    #[test]
    fn new_and_clone_share_cached_tables() {
        let first = super::MdctPlan::new().expect("first mdct plan");
        let second = super::MdctPlan::new().expect("second mdct plan");
        let cloned = first.clone();
        assert!(core::ptr::eq(first.inner, second.inner));
        assert!(core::ptr::eq(first.inner, cloned.inner));
    }
}
