#![forbid(unsafe_code)]

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/opus/range.rs"]
mod range;

#[path = "../src/opus/celt/mod.rs"]
mod celt;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::error::Error;
use core::f64::consts::TAU;

use celt::cwrs_vq::{cwrsi, exp_rotation, ncwrs_urow, renormalise_vector};
use celt::math::{bitexact_cos, bitexact_log2tan, exp2_f32, ilog, isqrt32, sin_cos_f64, sqrt_f32};
use celt::mdct::MdctPlan;
use celt::rate::{
    AllocationResult, bits2pulses, clt_compute_allocation, get_pulses, init_caps, pulses2bits,
};
use celt::tables::{E_BANDS, E_PROB_MODEL, WINDOW120};
use celt::{
    CeltDecoder, CeltError, DECODE_BUFFER_SIZE, HYBRID_START_BAND, MAX_CHANNELS, MAX_FRAME_SIZE,
    NB_EBANDS, OVERLAP, SAMPLE_RATE_HZ,
};
use range::{
    BITRES, EC_CODE_BITS, EC_CODE_BOT, EC_CODE_SHIFT, EC_CODE_TOP, EC_SYM_BITS, EC_WINDOW_SIZE,
    LAPLACE_MINP, LAPLACE_NMIN, RangeDecoder,
};
const LAPLACE_MAX_FS0: u32 = 32_768 - LAPLACE_MINP * (2 * LAPLACE_NMIN);

const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
const TAPSET_ICDF: [u8; 3] = [2, 1, 0];
const SMALL_ENERGY_ICDF: [u8; 3] = [2, 1, 0];

fn assert_core_error<E: Error>(_: &E) {}

struct XorShift32(u32);

impl XorShift32 {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for b in dst.iter_mut() {
            *b = (self.next_u32() >> 24) as u8;
        }
    }
}

/// Minimal RFC 6716 §4.1 range encoder for generating synthetic CELT frames in tests.
struct RangeEncoder {
    buf: Vec<u8>,
    offs: usize,
    end_offs: usize,
    end_window: u32,
    nend_bits: u32,
    nbits_total: i32,
    rng: u32,
    val: u32,
    rem: i32,
    ext: u32,
}

impl RangeEncoder {
    fn new(size: usize) -> Self {
        Self {
            buf: vec![0u8; size],
            offs: 0,
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: (EC_CODE_BITS + 1) as i32,
            rng: EC_CODE_TOP,
            val: 0,
            rem: -1,
            ext: 0,
        }
    }

    fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng) as i32
    }

    fn write_byte(&mut self, value: u32) {
        if self.offs + self.end_offs < self.buf.len() {
            self.buf[self.offs] = value as u8;
            self.offs += 1;
        }
    }

    fn write_byte_at_end(&mut self, value: u32) {
        if self.offs + self.end_offs < self.buf.len() {
            self.end_offs += 1;
            let len = self.buf.len();
            self.buf[len - self.end_offs] = value as u8;
        }
    }

    fn carry_out(&mut self, c: i32) {
        if c != 0xFF {
            let carry = c >> EC_SYM_BITS;
            if self.rem >= 0 {
                self.write_byte((self.rem + carry) as u32);
            }
            if self.ext > 0 {
                let sym = (0x100 + carry - 1) & 0xFF;
                while self.ext > 0 {
                    self.write_byte(sym as u32);
                    self.ext -= 1;
                }
            }
            self.rem = c & 0xFF;
        } else {
            self.ext += 1;
        }
    }

    fn normalize(&mut self) {
        while self.rng <= EC_CODE_BOT {
            self.carry_out((self.val >> EC_CODE_SHIFT) as i32);
            self.val = (self.val << EC_SYM_BITS) & (EC_CODE_TOP - 1);
            self.rng <<= EC_SYM_BITS;
            self.nbits_total += EC_SYM_BITS as i32;
        }
    }

    fn encode(&mut self, fl: u32, fh: u32, ft: u32) {
        let r = self.rng / ft;
        if fl > 0 {
            self.val = self.val.wrapping_add(self.rng - r * (ft - fl));
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }

    fn enc_bit_logp(&mut self, val: u32, logp: u32) {
        let mut r = self.rng;
        let s = r >> logp;
        r -= s;
        if val != 0 {
            self.val = self.val.wrapping_add(r);
            self.rng = s;
        } else {
            self.rng = r;
        }
        self.normalize();
    }

    fn enc_icdf(&mut self, s: usize, icdf: &[u8], ftb: u32) {
        let r = self.rng >> ftb;
        if s > 0 {
            self.val = self.val.wrapping_add(self.rng - r * u32::from(icdf[s - 1]));
            self.rng = r * u32::from(icdf[s - 1] - icdf[s]);
        } else {
            self.rng -= r * u32::from(icdf[0]);
        }
        self.normalize();
    }

    fn enc_bits(&mut self, fl: u32, bits: u32) {
        if bits == 0 {
            return;
        }
        let mut window = self.end_window;
        let mut used = self.nend_bits;
        if used + bits > EC_WINDOW_SIZE {
            while used >= EC_SYM_BITS {
                self.write_byte_at_end(window & 0xFF);
                window >>= EC_SYM_BITS;
                used -= EC_SYM_BITS;
            }
        }
        window |= fl << used;
        used += bits;
        self.end_window = window;
        self.nend_bits = used;
        self.nbits_total += bits as i32;
    }

    fn enc_laplace_zero(&mut self, fs: u32) {
        let clamped = fs.min(LAPLACE_MAX_FS0);
        self.rng -= (self.rng >> 15) * (32_768 - clamped);
        self.normalize();
    }

    fn finish(mut self) -> Vec<u8> {
        let mut l = (EC_CODE_BITS - ilog(self.rng)) as i32;
        let mut msk = (EC_CODE_TOP - 1) >> l;
        let mut end = self.val.wrapping_add(msk) & !msk;
        if u64::from(end | msk) >= u64::from(self.val) + u64::from(self.rng) {
            l += 1;
            msk >>= 1;
            end = self.val.wrapping_add(msk) & !msk;
        }
        while l > 0 {
            self.carry_out((end >> EC_CODE_SHIFT) as i32);
            end = (end << EC_SYM_BITS) & (EC_CODE_TOP - 1);
            l -= EC_SYM_BITS as i32;
        }
        if self.rem >= 0 || self.ext > 0 {
            self.carry_out(0);
        }
        let mut window = self.end_window;
        let mut used = self.nend_bits;
        while used >= EC_SYM_BITS {
            self.write_byte_at_end(window & 0xFF);
            window >>= EC_SYM_BITS;
            used -= EC_SYM_BITS;
        }
        let storage = self.buf.len();
        self.buf[self.offs..storage - self.end_offs].fill(0);
        if used > 0 {
            let lsb = -l;
            if self.offs + self.end_offs >= self.buf.len() && lsb < used as i32 {
                window &= (1u32 << lsb.max(0)) - 1;
            }
            let len = self.buf.len();
            if self.end_offs < len {
                self.buf[len - self.end_offs - 1] |= window as u8;
            }
        }
        self.buf
    }
}

fn celt_mdct_forward(inp: &[f32], n2: usize, plan: &MdctPlan) -> Vec<f32> {
    let n = n2 * 2;
    let n4 = n2 / 2;
    let mut f = vec![0.0f32; n2];
    let mut xp1 = OVERLAP / 2;
    let mut xp2 = n2 - 1 + OVERLAP / 2;
    let mut yp = 0usize;
    let mut wp1 = OVERLAP / 2;
    let mut wp2 = OVERLAP / 2 - 1;
    let mut i = 0usize;
    let edge = (OVERLAP + 3) >> 2;
    while i < edge {
        f[yp] = WINDOW120[wp2] * inp[xp1 + n2] + WINDOW120[wp1] * inp[xp2];
        f[yp + 1] = WINDOW120[wp1] * inp[xp1] - WINDOW120[wp2] * inp[xp2 - n2];
        yp += 2;
        xp1 += 2;
        xp2 -= 2;
        wp1 += 2;
        wp2 = wp2.saturating_sub(2);
        i += 1;
    }
    wp1 = 0;
    wp2 = OVERLAP - 1;
    while i < n4 - edge {
        f[yp] = inp[xp2];
        f[yp + 1] = inp[xp1];
        yp += 2;
        xp1 += 2;
        xp2 -= 2;
        i += 1;
    }
    while i < n4 {
        f[yp] = -WINDOW120[wp1] * inp[xp1 - n2] + WINDOW120[wp2] * inp[xp2];
        f[yp + 1] = WINDOW120[wp2] * inp[xp1] + WINDOW120[wp1] * inp[xp2 + n2];
        yp += 2;
        xp1 += 2;
        xp2 = xp2.saturating_sub(2);
        wp1 += 2;
        wp2 = wp2.saturating_sub(2);
        i += 1;
    }

    let mut fr = vec![0.0f32; n4];
    let mut fi = vec![0.0f32; n4];
    let mut trig = vec![(0.0f32, 0.0f32); n4];
    let scale = TAU / (n as f64);
    let inv_n4 = 1.0 / (n4 as f32);
    for k in 0..n4 {
        let (s, c) = sin_cos_f64(scale * ((k as f64) + 0.125));
        let (t0, t1) = (c as f32, -(s as f32));
        trig[k] = (t0, t1);
        let re = f[2 * k];
        let im = f[2 * k + 1];
        fr[k] = (re * t0 - im * t1) * inv_n4;
        fi[k] = (im * t0 + re * t1) * inv_n4;
    }

    let mut or = vec![0.0f32; n4];
    let mut oi = vec![0.0f32; n4];
    plan.fft_forward(&fr, &fi, &mut or, &mut oi);

    let mut out = vec![0.0f32; n2];
    for k in 0..n4 {
        let (t0, t1) = trig[k];
        out[2 * k] = oi[k] * t1 - or[k] * t0;
        out[n2 - 1 - 2 * k] = or[k] * t1 + oi[k] * t0;
    }
    out
}

fn encode_zero_energy_celt_header(
    size: usize,
    lm: usize,
    start: usize,
    end: usize,
    stereo: bool,
    transient: bool,
    with_postfilter: bool,
) -> Vec<u8> {
    let mut enc = RangeEncoder::new(size);
    let total_bits = (size * 8) as i32;
    if start == 0 {
        // Silence bit = 0.
        enc.enc_bit_logp(0, 15);
        if enc.tell() + 16 <= total_bits {
            if with_postfilter {
                enc.enc_bit_logp(1, 1);
                enc.encode(2, 3, 6); // octave = 2 -> base 64
                enc.enc_bits(17, 6); // pitch = 80
                enc.enc_bits(3, 3); // qg = 3
                if enc.tell() + 2 <= total_bits {
                    enc.enc_icdf(1, &TAPSET_ICDF, 2);
                }
            } else {
                enc.enc_bit_logp(0, 1);
            }
        }
    } else {
        // Simulate a 4-bit SILK prefix so tell > 1 (hybrid handoff).
        enc.enc_bits(0b1010, 4);
    }
    if lm > 0 && enc.tell() + 3 <= total_bits {
        enc.enc_bit_logp(u32::from(transient), 3);
    }
    let intra = enc.tell() + 3 <= total_bits;
    if intra {
        enc.enc_bit_logp(1, 3);
    }
    let c_coded = if stereo { 2 } else { 1 };
    let prob = &E_PROB_MODEL[lm][usize::from(intra)];
    for i in start..end {
        for _ in 0..c_coded {
            let left = total_bits - enc.tell();
            if left >= 15 {
                enc.enc_laplace_zero(u32::from(prob[2 * i]) << 7);
            } else if left >= 2 {
                enc.enc_icdf(0, &SMALL_ENERGY_ICDF, 2);
            } else if left >= 1 {
                enc.enc_bit_logp(0, 1);
            }
        }
    }
    let mut tf_budget = total_bits;
    let mut logp = if transient { 2 } else { 4 };
    let tf_rsv = i32::from(lm > 0 && enc.tell() + (logp as i32) + 1 <= tf_budget);
    tf_budget -= tf_rsv;
    for _ in start..end {
        if enc.tell() + (logp as i32) <= tf_budget {
            enc.enc_bit_logp(0, logp);
        }
        logp = if transient { 4 } else { 5 };
    }
    if tf_rsv != 0 && transient && lm >= 2 {
        enc.enc_bit_logp(0, 1);
    }
    if enc.tell() + 4 <= total_bits {
        enc.enc_icdf(2, &SPREAD_ICDF, 5);
    }

    enc.finish()
}

#[test]
fn public_constants_and_tables_invariants() {
    assert_eq!(SAMPLE_RATE_HZ, 48_000);
    assert_eq!(MAX_CHANNELS, 2);
    assert_eq!(NB_EBANDS, 21);
    assert_eq!(HYBRID_START_BAND, 17);
    assert_eq!(OVERLAP, 120);
    assert_eq!(MAX_FRAME_SIZE, 960);
    assert_eq!(DECODE_BUFFER_SIZE, 2_048);

    assert_eq!(E_BANDS[0], 0);
    assert_eq!(E_BANDS[NB_EBANDS], 100);
    for w in E_BANDS.windows(2) {
        assert!(w[0] < w[1]);
    }

    // Princen-Bradley power complementarity for WINDOW120.
    for i in 0..OVERLAP / 2 {
        let a = WINDOW120[i];
        let b = WINDOW120[OVERLAP - 1 - i];
        assert!((a * a + b * b - 1.0).abs() < 1e-6);
    }

    for lm in 0..4 {
        for intra in 0..2 {
            for b in 0..NB_EBANDS {
                let fs = u32::from(E_PROB_MODEL[lm][intra][2 * b]) << 7;
                let decay = u32::from(E_PROB_MODEL[lm][intra][2 * b + 1]) << 6;
                assert!(fs <= LAPLACE_MAX_FS0);
                assert!(decay <= 11_456);
            }
        }
    }
}

#[test]
fn core_math_helpers_accuracy() {
    assert_eq!([ilog(0), ilog(1), ilog(255), ilog(u32::MAX)], [0, 1, 8, 32]);
    for &(v, want) in &[
        (0, 0),
        (1, 1),
        (15, 3),
        (16, 4),
        (16_641, 129),
        (u32::MAX, 65_535),
    ] {
        assert_eq!(isqrt32(v), want);
    }

    assert_eq!(sqrt_f32(-1.0), 0.0);
    assert_eq!(sqrt_f32(f32::NAN), 0.0);
    assert_eq!(sqrt_f32(0.0), 0.0);
    assert!((sqrt_f32(2.0) - core::f32::consts::SQRT_2).abs() < 1e-6);
    assert!((sqrt_f32(176.0) - 13.266_5).abs() < 1e-4);

    assert_eq!(exp2_f32(-200.0), 0.0);
    assert_eq!(exp2_f32(-126.0), f32::MIN_POSITIVE);
    assert!((exp2_f32(0.0) - 1.0).abs() < 1e-6);
    assert!((exp2_f32(3.0) - 8.0).abs() < 1e-6);
    assert!((exp2_f32(-2.0) - 0.25).abs() < 1e-6);
    assert!((exp2_f32(0.5) - core::f32::consts::SQRT_2).abs() < 1e-6);

    let (s0, c0) = sin_cos_f64(0.0);
    assert!(s0.abs() < 1e-14 && (c0 - 1.0).abs() < 1e-14);
    let (s1, c1) = sin_cos_f64(TAU * 0.25);
    assert!((s1 - 1.0).abs() < 1e-14 && c1.abs() < 1e-14);

    let mid = bitexact_cos(8_192);
    assert!((mid - 23_170).abs() <= 2);
    assert_eq!(bitexact_cos(16_384), 0);
    assert_eq!(bitexact_log2tan(mid, mid), 0);
}

#[test]
fn cwrs_vq_exhaustive_small_and_rotation_orthogonality() {
    let cases = [(2usize, 5usize, 20u64), (3, 2, 18), (4, 3, 88)];
    for (n, k, expected_v) in cases {
        let mut u_base = [0u64; 16];
        let v = ncwrs_urow(n, k, &mut u_base);
        assert_eq!(v, expected_v);
        let mut seen: Vec<Vec<i32>> = Vec::with_capacity(expected_v as usize);
        for idx in 0..v {
            let mut u = u_base;
            let mut y = [0i32; 8];
            let ryy = cwrsi(n, k, idx, &mut y, &mut u);
            let l1: usize = y[..n].iter().map(|v| v.unsigned_abs() as usize).sum();
            let l2: f32 = y[..n].iter().map(|&v| (v * v) as f32).sum();
            assert_eq!(l1, k);
            assert_eq!(ryy, l2);
            seen.push(y[..n].to_vec());
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), expected_v as usize);
    }

    let mut vec = [0.0f32; 16];
    vec[0] = 1.0;
    vec[5] = -2.0;
    renormalise_vector(&mut vec, 1.0);
    let orig = vec;
    exp_rotation(&mut vec, 1, 1, 2, 2);
    let norm_sq: f32 = vec.iter().map(|&v| v * v).sum();
    assert!((norm_sq - 1.0).abs() < 1e-5);
    exp_rotation(&mut vec, -1, 1, 2, 2);
    for (a, b) in vec.iter().zip(orig.iter()) {
        assert!((a - b).abs() < 1e-4);
    }
}

#[test]
fn rate_allocation_and_pulse_cache_invariants() {
    for &(i, want) in &[(0, 0), (7, 7), (8, 8), (16, 16), (40, 128)] {
        assert_eq!(get_pulses(i), want);
    }

    for band in 0..NB_EBANDS {
        let q = bits2pulses(band, 3, 64);
        assert_eq!(pulses2bits(band, 3, 0), 0);
        if q > 0 {
            assert!(pulses2bits(band, 3, q) > 0);
        }
    }

    let mut cap = [0i32; NB_EBANDS];
    init_caps(&mut cap, 3, 2);
    for &c in &cap {
        assert!(c > 0);
    }

    let payload = [0xAAu8; 64];
    let mut rd = RangeDecoder::new(&payload);
    let offsets = [0i32; NB_EBANDS];
    let mut pulses = [0i32; NB_EBANDS];
    let mut ebits = [0i32; NB_EBANDS];
    let mut fine_priority = [0u8; NB_EBANDS];
    let res: AllocationResult = clt_compute_allocation(
        0,
        NB_EBANDS,
        &offsets,
        &cap,
        5,
        320 << BITRES,
        &mut pulses,
        &mut ebits,
        &mut fine_priority,
        2,
        3,
        &mut rd,
    );
    assert!(res.coded_bands >= 1 && res.coded_bands <= NB_EBANDS);
    assert!(res.intensity <= res.coded_bands);
    assert!(res.balance >= 0);
    if res.intensity == 0 {
        assert!(!res.dual_stereo);
    }
}

#[test]
fn mdct_and_fft_roundtrip_all_frame_sizes() {
    let plan = MdctPlan::new().expect("MDCT plan allocation");
    for &(shift, n2) in &[(3usize, 120usize), (2, 240), (1, 480), (0, 960)] {
        let total = n2 * 4 + OVERLAP;
        let mut sig = vec![0.0f32; total];
        for (i, slot) in sig.iter_mut().enumerate() {
            let (s, _) = sin_cos_f64((i as f64) * 0.09);
            let (_, c) = sin_cos_f64((i as f64) * 0.27);
            *slot = (s + 0.4 * c) as f32;
        }
        let mut mem = vec![0.0f32; n2 + OVERLAP];
        let mut max_err = 0.0f32;
        for f in 0..3 {
            let spec = celt_mdct_forward(&sig[f * n2..f * n2 + n2 + OVERLAP], n2, &plan);
            plan.backward(&spec, &mut mem, shift, 1);
            if f >= 1 {
                for i in 0..n2 {
                    max_err = max_err.max((mem[i] - sig[f * n2 + i]).abs());
                }
            }
            mem.copy_within(n2..n2 + OVERLAP, 0);
        }
        assert!(max_err < 1e-4, "n2={n2} max_err={max_err}");
    }
}

#[test]
fn error_variants_and_argument_validation() {
    let variants = [
        CeltError::InvalidChannels,
        CeltError::InvalidFrameSize,
        CeltError::InvalidBandRange,
        CeltError::FrameTooLarge,
        CeltError::OutputTooSmall,
        CeltError::OutOfMemory,
        CeltError::BitReaderOverrun,
    ];
    for err in variants {
        assert_core_error(&err);
        assert!(!format!("{err}").is_empty());
    }

    assert_eq!(CeltDecoder::new(0).unwrap_err(), CeltError::InvalidChannels);
    assert_eq!(CeltDecoder::new(3).unwrap_err(), CeltError::InvalidChannels);

    let mut dec = CeltDecoder::new(2).expect("stereo decoder");
    assert_eq!(dec.channels(), 2);
    assert_eq!(dec.last_range(), 0);
    assert!(!dec.had_range_error());

    let buf = [0xFFu8; 4];
    let mut out = [0.0f32; 960 * 2];
    for &(s, e, fs, want) in &[
        (0, 21, 100, CeltError::InvalidFrameSize),
        (5, 21, 480, CeltError::InvalidBandRange),
        (17, 17, 480, CeltError::InvalidBandRange),
        (0, 22, 480, CeltError::InvalidBandRange),
    ] {
        let mut rd = RangeDecoder::new(&buf);
        assert_eq!(
            dec.decode_frame(&mut rd, s, e, fs, true, &mut out),
            Err(want)
        );
    }
    let big = vec![0u8; 1_276];
    let mut rd = RangeDecoder::new(&big);
    let r_big = dec.decode_frame(&mut rd, 0, 21, 480, true, &mut out);
    assert_eq!(r_big, Err(CeltError::FrameTooLarge));
    let mut short_out = [0.0f32; 479 * 2];
    let mut rd = RangeDecoder::new(&buf);
    let r_short = dec.decode_frame(&mut rd, 0, 21, 480, true, &mut short_out);
    assert_eq!(r_short, Err(CeltError::OutputTooSmall));
    let r_plc_sz = dec.decode_plc(300, &mut out);
    let r_plc_out = dec.decode_plc(480, &mut short_out);
    assert_eq!(
        (r_plc_sz, r_plc_out),
        (
            Err(CeltError::InvalidFrameSize),
            Err(CeltError::OutputTooSmall)
        )
    );
}

#[test]
fn decode_silence_hybrid_stereo_and_plc_lifecycle() {
    let silence = [0xFFu8; 2];
    for &ch in &[1usize, 2] {
        let mut dec = CeltDecoder::new(ch).expect("decoder");
        for &fs in &[120usize, 240, 480, 960] {
            let mut out = vec![1.0f32; fs * ch];
            let mut rd = RangeDecoder::new(&silence);
            let n = dec
                .decode_frame(&mut rd, 0, 21, fs, ch == 2, &mut out)
                .expect("silence decode");
            assert_eq!(n, fs);
            assert!(out.iter().all(|&s| s.is_finite() && s.abs() < 1e-6));
        }
    }

    // Synthetic CELT-only (with postfilter, transient, stereo, downmix/upmix) and Hybrid frames.
    let configs = [
        (1, 0, 13, 0, false, false, false),
        (2, 0, 17, 1, true, true, false),
        (1, 0, 19, 2, true, false, true),
        (2, 0, 21, 3, false, false, false),
        (1, HYBRID_START_BAND, 19, 2, false, false, false),
        (1, HYBRID_START_BAND, 21, 3, false, true, false),
        (2, HYBRID_START_BAND, 21, 3, true, false, false),
    ];
    for &(out_ch, start, end, lm, stereo, transient, pf) in &configs {
        let fs = 120usize << lm;
        let payload = encode_zero_energy_celt_header(64, lm, start, end, stereo, transient, pf);
        let mut dec = CeltDecoder::new(out_ch).expect("decoder");
        let mut rd = RangeDecoder::new(&payload);
        if start == HYBRID_START_BAND {
            assert_eq!(rd.dec_bits(4), 0b1010);
        }
        let mut out = vec![0.0f32; fs * out_ch];
        let written = dec
            .decode_frame(&mut rd, start, end, fs, stereo, &mut out)
            .expect("synthetic frame");
        assert_eq!(written, fs);
        assert!(out.iter().all(|s| s.is_finite()));
        assert_ne!(dec.last_range(), 0);

        // Verify reset produces identical output on replay.
        let first_range = dec.last_range();
        let first_out = out.clone();
        dec.reset();
        assert_eq!(dec.last_range(), 0);
        let mut rd2 = RangeDecoder::new(&payload);
        if start == HYBRID_START_BAND {
            assert_eq!(rd2.dec_bits(4), 0b1010);
        }
        out.fill(0.0);
        dec.decode_frame(&mut rd2, start, end, fs, stereo, &mut out)
            .expect("replay frame");
        assert_eq!(dec.last_range(), first_range);
        assert_eq!(out, first_out);
    }

    // 4-byte silence frame advances rd.tell() to full 32-bit budget while keeping output silent.
    let sil4 = [0xFFu8, 0xFF, 0x00, 0x00];
    let mut rd_sil4 = RangeDecoder::new(&sil4);
    let mut sil_dec = CeltDecoder::new(1).expect("mono");
    let mut out = vec![1.0f32; 960];
    let r_sil = sil_dec.decode_frame(&mut rd_sil4, 0, 21, 480, false, &mut out);
    assert_eq!(r_sil, Ok(480));
    assert_eq!(rd_sil4.tell(), 32);
    assert_eq!(sil_dec.last_range(), rd_sil4.range());
    assert!(out[..480].iter().all(|&s| s.is_finite() && s.abs() < 1e-6));

    // Fresh decoder empty/1-byte frames stay pure silence, matching direct decode_plc().
    let mut plc_dec = CeltDecoder::new(1).expect("mono");
    let short_payloads: [&[u8]; 2] = [&[], &[0x01]];
    for &p in &short_payloads {
        let mut rd_p = RangeDecoder::new(p);
        let r_p = plc_dec.decode_frame(&mut rd_p, 0, 21, 960, false, &mut out);
        assert_eq!(r_p, Ok(960));
        assert!(out.iter().all(|&s| s.is_finite() && s.abs() < 1e-6));
    }
    assert_eq!(plc_dec.decode_plc(960, &mut out), Ok(960));
    assert!(out.iter().all(|&s| s.is_finite() && s.abs() < 1e-6));

    // Real libopus-encoded 10 ms FB mono 1 kHz sine frames (TOC 0xF0, 24 kbps CBR, -14 dBFS).
    plc_dec.reset();
    let f0: [u8; 29] = [
        0x9f, 0xda, 0x9e, 0xb9, 0x18, 0x7a, 0xe7, 0x1c, 0x22, 0xfb, 0x77, 0x37, 0x7e, 0xbd, 0x6e,
        0xd3, 0x9e, 0xb5, 0x43, 0x21, 0x03, 0x14, 0x54, 0xc0, 0x9b, 0x18, 0x34, 0x96, 0xb1,
    ];
    let f1: [u8; 29] = [
        0x9d, 0x44, 0xc0, 0x90, 0x63, 0xd9, 0x47, 0xe0, 0xa5, 0xec, 0xe3, 0x83, 0x07, 0x51, 0xde,
        0x9c, 0x40, 0xc9, 0x68, 0x99, 0xd6, 0x49, 0xc4, 0xdb, 0xd3, 0x90, 0x00, 0x00, 0xf1,
    ];
    for frame in [&f0, &f1] {
        let mut rd_f = RangeDecoder::new(frame);
        let r_f = plc_dec.decode_frame(&mut rd_f, 0, 21, 480, false, &mut out);
        assert_eq!(r_f, Ok(480));
        assert!(!plc_dec.had_range_error() && rd_f.tell() <= 232 && plc_dec.last_range() != 0);
    }
    let rms = sqrt_f32(out[..480].iter().map(|&s| s * s).sum::<f32>() / 480.0);
    assert!(rms > 0.04 && rms < 0.18, "unexpected 1 kHz CELT RMS {rms}");
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (i, &s) in out[..480].iter().enumerate() {
        let (sn, cs) = sin_cos_f64(TAU * (i as f64) * 10.0 / 480.0);
        re += f64::from(s) * cs;
        im += f64::from(s) * sn;
    }
    let mag1k = 2.0 * sqrt_f32((re * re + im * im) as f32) / 480.0;
    assert!(mag1k > 0.06, "unexpected 1 kHz tone amplitude {mag1k}");
}

#[test]
fn random_payload_sweep_never_panics_or_emits_non_finite() {
    let mut rng = XorShift32(0xC317_D3C0);
    let mut dec_mono = CeltDecoder::new(1).expect("mono");
    let mut dec_stereo = CeltDecoder::new(2).expect("stereo");
    let mut out = vec![0.0f32; MAX_FRAME_SIZE * MAX_CHANNELS];
    let mut buf = vec![0u8; 160];

    for iter in 0..80usize {
        let len = (rng.next_u32() as usize) % buf.len();
        rng.fill_bytes(&mut buf[..len]);
        let lm = iter % 4;
        let fs = 120usize << lm;
        let hybrid = (iter % 5 == 0) && lm >= 2;
        let start = if hybrid { HYBRID_START_BAND } else { 0 };
        let end = if hybrid {
            19 + (iter & 1) * 2
        } else {
            [13usize, 17, 19, 21][iter % 4]
        };
        let stereo = (iter & 2) != 0;
        let dec = if (iter & 1) != 0 {
            &mut dec_stereo
        } else {
            &mut dec_mono
        };
        let ch = dec.channels();
        let slice = &buf[..len];
        let mut rd = RangeDecoder::new(slice);
        if hybrid && len >= 2 {
            let _prefix = rd.dec_bits(5);
        }
        let res = dec.decode_frame(&mut rd, start, end, fs, stereo, &mut out[..fs * ch]);
        assert!(res == Ok(fs) || res == Err(CeltError::BitReaderOverrun));
        assert!(out[..fs * ch].iter().all(|s| s.is_finite()));
    }
}
