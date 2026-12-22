//! Parity and edge-case tests for the fast FLAC CRC-16, Rice partition, predictor, and
//! mono/stereo interleave paths.

use alloc::vec;
use alloc::vec::Vec;

use crate::DecodeLimits;
use crate::error::AudioError;

use super::bits::{BitReader, crc8, crc16, sample_bounds};
use super::subframe::decode_subframe;
use super::{FlacStreamInfo, decode_flac, decode_flac_frame};

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            cur: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, val: u64, count: u32) {
        for shift in (0..count).rev() {
            self.cur = (self.cur << 1) | (((val >> shift) & 1) as u8);
            self.bits += 1;
            if self.bits == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    fn write_signed(&mut self, val: i64, count: u32) {
        self.write_bits(val as u64, count);
    }

    fn write_unary(&mut self, zeros: u32) {
        for _ in 0..zeros {
            self.write_bits(0, 1);
        }
        self.write_bits(1, 1);
    }

    fn write_rice(&mut self, folded: u64, param: u32) {
        self.write_unary((folded >> param) as u32);
        self.write_bits(folded, param);
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        assert_eq!(self.bits, 0);
        self.buf.extend_from_slice(bytes);
    }

    fn align_zero(&mut self) {
        if self.bits != 0 {
            self.buf.push(self.cur << (8 - self.bits));
            self.cur = 0;
            self.bits = 0;
        }
    }
}

fn fold_signed(val: i64) -> u64 {
    ((val << 1) ^ (val >> 63)) as u64
}

fn crc16_ref(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn scale_f64_ref(sample: i64, bps: u16) -> u32 {
    let scale = 1.0f64 / ((1u64 << (bps - 1)) as f64);
    (((sample as f64) * scale) as f32).clamp(-1.0, 1.0).to_bits()
}

fn decode_rice_partition_scalar(
    reader: &mut BitReader<'_>,
    param: u32,
    max_folded: u64,
    dst: &mut [i64],
) -> Result<(), AudioError> {
    if param > 31 {
        return Err(AudioError::InvalidData);
    }
    let min_step = 1u64 + u64::from(param);
    let total_min = (dst.len() as u64).saturating_mul(min_step);
    let rem_bits = reader.remaining_bits();
    if rem_bits < total_min {
        return Err(AudioError::UnexpectedEof);
    }
    let mut slack = rem_bits - total_min;
    let quotient_cap = max_folded >> param;
    for slot in dst {
        let max_q = quotient_cap.min(slack).min(u64::from(u32::MAX)) as u32;
        let folded = reader.read_rice(param, max_q)?;
        slack -= folded >> param;
        if folded > max_folded {
            return Err(AudioError::InvalidData);
        }
        *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
    }
    Ok(())
}

fn make_stream_info(channels: u16, bps: u16, total_samples: u64) -> FlacStreamInfo {
    FlacStreamInfo {
        min_block_size: 16,
        max_block_size: 512,
        min_frame_size: 0,
        max_frame_size: 0,
        sample_rate: 48_000,
        channels,
        bits_per_sample: bps,
        total_samples,
        md5: [0; 16],
    }
}

fn build_frame(
    block_size: usize,
    chan_code: u8,
    write_subframes: impl FnOnce(&mut BitWriter),
) -> Vec<u8> {
    let mut bw = BitWriter::new();
    // Fixed-block sync, block_code = 7 (16-bit block_size - 1), rate_code = 0, bps_code = 0.
    bw.write_bytes(&[0xFF, 0xF8, 0x70, chan_code << 4, 0x00]);
    bw.write_bits((block_size - 1) as u64, 16);
    let hcrc = crc8(&bw.buf);
    bw.write_bits(u64::from(hcrc), 8);
    write_subframes(&mut bw);
    bw.align_zero();
    let fcrc = crc16_ref(&bw.buf);
    bw.write_bits(u64::from(fcrc), 16);
    bw.buf
}

fn build_stream(info: &FlacStreamInfo, frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(42 + frame.len());
    out.extend_from_slice(b"fLaC");
    out.extend_from_slice(&[0x80, 0, 0, 34]);
    out.extend_from_slice(&info.min_block_size.to_be_bytes());
    out.extend_from_slice(&info.max_block_size.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let packed = ((u64::from(info.sample_rate) & 0xF_FFFF) << 44)
        | ((u64::from(info.channels - 1) & 0x07) << 41)
        | ((u64::from(info.bits_per_sample - 1) & 0x1F) << 36)
        | (info.total_samples & 0x0F_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&info.md5);
    out.extend_from_slice(frame);
    out
}

fn write_rice_partition(bw: &mut BitWriter, param: u32, residuals: &[i64]) {
    if param < 15 {
        bw.write_bits(0, 2);
        bw.write_bits(0, 4);
        bw.write_bits(u64::from(param), 4);
    } else {
        bw.write_bits(1, 2);
        bw.write_bits(0, 4);
        bw.write_bits(u64::from(param), 5);
    }
    for &r in residuals {
        bw.write_rice(fold_signed(r), param);
    }
}

fn write_verbatim(bw: &mut BitWriter, samples: &[i64], bps: u32) {
    bw.write_bits(1u64 << 1, 8);
    for &s in samples {
        bw.write_signed(s, bps);
    }
}

#[test]
fn crc16_slicing_by_8_matches_bitwise_all_lengths_and_alignments() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut data = [0u8; 272];
    for b in &mut data {
        *b = (rng.next_u64() & 0xFF) as u8;
    }
    assert_eq!(crc16(&[]), 0);
    for offset in 0..8 {
        for len in 0..=257 {
            let slice = &data[offset..offset + len];
            assert_eq!(crc16(slice), crc16_ref(slice), "offset={offset} len={len}");
        }
    }
    let zeros = [0u8; 260];
    let ones = [0xFFu8; 260];
    assert_eq!(crc16(&zeros), crc16_ref(&zeros));
    assert_eq!(crc16(&ones), crc16_ref(&ones));
}

#[test]
fn rice_partition_fast_matches_scalar_across_params_and_offsets() {
    let mut rng = XorShift64(0xD1B5_4A32_D192_ED03);
    let cap = u64::from(u32::MAX);
    for param in 0..=31u32 {
        let q_limit = (cap >> param).min(5) + 1;
        let rem_mask = (1u64 << param) - 1;
        for pre_bits in [0u32, 1, 7, 8, 9, 31, 55, 56, 57, 63] {
            let count = usize::from(((param as u8) % 13) + 1);
            let mut bw = BitWriter::new();
            let prefix = rng.next_u64();
            bw.write_bits(prefix, pre_bits);
            for _ in 0..count {
                let q = rng.next_u64() % q_limit;
                let rem = rng.next_u64() & rem_mask;
                bw.write_rice((q << param) | rem, param);
            }
            bw.write_bits(0xA55A, 16);
            bw.align_zero();

            let mut rf = BitReader::new(&bw.buf, 0);
            let mut rs = BitReader::new(&bw.buf, 0);
            assert_eq!(rf.read_bits(pre_bits), rs.read_bits(pre_bits));
            let mut fast = vec![0i64; count];
            let mut scalar = vec![0i64; count];
            assert_eq!(rf.read_rice_partition_fast(param, cap, &mut fast), Ok(()));
            assert_eq!(decode_rice_partition_scalar(&mut rs, param, cap, &mut scalar), Ok(()));
            assert_eq!(fast, scalar, "param={param} pre_bits={pre_bits}");
            assert_eq!(rf.remaining_bits(), rs.remaining_bits());
            assert_eq!(rf.read_bits(16), Ok(0xA55A));
        }
    }

    // Empty partition and short (< 8 byte) tail buffer.
    let short = [0xFFu8; 3];
    let mut r = BitReader::new(&short, 0);
    assert_eq!(r.read_rice_partition_fast(0, 16, &mut []), Ok(()));
    let mut out = [0i64; 8];
    assert_eq!(r.read_rice_partition_fast(0, 16, &mut out), Ok(()));
    assert_eq!(out, [0i64; 8]);
}

#[test]
fn rice_partition_fast_long_unary_and_error_parity() {
    for &(param, zeros) in &[
        (0u32, 63u32),
        (0, 64),
        (0, 130),
        (1, 62),
        (1, 63),
        (7, 56),
        (7, 70),
        (20, 43),
        (20, 90),
        (30, 33),
        (31, 32),
    ] {
        let rem = ((1u64 << param) - 1) & 0x5555_5555;
        let mut bw = BitWriter::new();
        bw.write_rice((u64::from(zeros) << param) | rem, param);
        bw.write_rice(3, param);
        bw.write_bits(0xDEAD, 16);
        bw.align_zero();
        bw.write_bytes(&[0x11; 8]);

        let mut rf = BitReader::new(&bw.buf, 0);
        let mut rs = BitReader::new(&bw.buf, 0);
        let mut fast = [0i64; 2];
        let mut scalar = [0i64; 2];
        let cap = u64::MAX;
        assert_eq!(rf.read_rice_partition_fast(param, cap, &mut fast), Ok(()));
        assert_eq!(decode_rice_partition_scalar(&mut rs, param, cap, &mut scalar), Ok(()));
        assert_eq!(fast, scalar, "param={param} zeros={zeros}");
        assert_eq!(rf.read_bits(16), Ok(0xDEAD));
    }

    // Remainder overflow at exact quotient cap and quotient-cap overflow on fast path.
    let mut bw = BitWriter::new();
    bw.write_rice(14, 4);
    bw.align_zero();
    bw.write_bytes(&[0; 8]);
    let mut r = BitReader::new(&bw.buf, 0);
    let mut rs = BitReader::new(&bw.buf, 0);
    assert_eq!(r.read_rice_partition_fast(4, 10, &mut [0; 1]), Err(AudioError::InvalidData));
    assert_eq!(decode_rice_partition_scalar(&mut rs, 4, 10, &mut [0; 1]), Err(AudioError::InvalidData));
    let mut q_over = [0u8; 16];
    q_over[0] = 0x01; // 7 zeros then 1
    let mut rq0 = BitReader::new(&q_over, 0);
    assert_eq!(rq0.read_rice_partition_fast(0, 5, &mut [0; 1]), Err(AudioError::InvalidData));
    let mut rq4 = BitReader::new(&q_over, 0);
    assert_eq!(rq4.read_rice_partition_fast(4, 5 << 4, &mut [0; 1]), Err(AudioError::InvalidData));

    // All-zero buffer exhausts slack before terminating 1.
    let zeros = [0u8; 16];
    let mut rz = BitReader::new(&zeros, 0);
    assert_eq!(rz.read_rice_partition_fast(0, 200, &mut [0; 1]), Err(AudioError::InvalidData));

    // Too few total bits returns UnexpectedEof; param > 31 returns InvalidData.
    let mut re = BitReader::new(&[0xFF; 2], 0);
    assert_eq!(re.read_rice_partition_fast(4, 100, &mut [0; 4]), Err(AudioError::UnexpectedEof));
    let mut rp = BitReader::new(&[0xFF; 16], 0);
    assert_eq!(rp.read_rice_partition_fast(32, 100, &mut [0; 1]), Err(AudioError::InvalidData));

    // Past-end reader stays safe.
    let mut past = BitReader::new(&[0u8; 10], 14);
    assert_eq!(past.read_rice_partition_fast(0, 10, &mut []), Ok(()));
    assert_eq!(past.read_rice_partition_fast(0, 10, &mut [0; 1]), Err(AudioError::UnexpectedEof));
}

#[test]
fn fixed_orders_zero_through_four_roundtrip_and_overflow() {
    let mut rng = XorShift64(0xA076_1D64_78BD_642F);
    for order in 0..=4usize {
        for bps in [4u32, 8, 16, 24, 32, 33] {
            let (min_val, max_val) = sample_bounds(bps);
            for extra in [0usize, 40] {
                let block_size = order + extra;
                if block_size == 0 {
                    continue;
                }
                let mut expected = vec![0i64; block_size];
                for slot in &mut expected[..order] {
                    *slot = ((rng.next_u64() % 11) as i64 - 5).clamp(min_val, max_val);
                }
                let mut residuals = Vec::with_capacity(extra);
                for i in order..block_size {
                    let pred = match order {
                        0 => 0,
                        1 => expected[i - 1],
                        2 => 2 * expected[i - 1] - expected[i - 2],
                        3 => 3 * expected[i - 1] - 3 * expected[i - 2] + expected[i - 3],
                        _ => {
                            4 * expected[i - 1] - 6 * expected[i - 2] + 4 * expected[i - 3]
                                - expected[i - 4]
                        }
                    };
                    let lo = min_val.max(-64);
                    let hi = max_val.min(64);
                    let delta = (rng.next_u64() % 9) as i64 - 4;
                    let sample = (pred + delta).clamp(lo, hi);
                    expected[i] = sample;
                    residuals.push(sample - pred);
                }
                let mut bw = BitWriter::new();
                bw.write_bits(u64::from(((order as u8) + 8) << 1), 8);
                for &w in &expected[..order] {
                    bw.write_signed(w, bps);
                }
                let param = if bps == 33 { 15 } else { 2 };
                write_rice_partition(&mut bw, param, &residuals);
                bw.align_zero();
                let mut r = BitReader::new(&bw.buf, 0);
                let mut decoded = vec![0i64; block_size];
                assert_eq!(decode_subframe(&mut r, block_size, bps, &mut decoded), Ok(()));
                assert_eq!(decoded, expected, "order={order} bps={bps} extra={extra}");
            }
        }

        // Extreme 33-bit min_val warm-up (pred == min_val for orders 1..=4, zero residual).
        if order >= 1 {
            let min33 = -(1i64 << 32);
            let mut bw = BitWriter::new();
            bw.write_bits(u64::from(((order as u8) + 8) << 1), 8);
            for _ in 0..order {
                bw.write_signed(min33, 33);
            }
            write_rice_partition(&mut bw, 0, &[0; 16]);
            bw.align_zero();
            let mut r = BitReader::new(&bw.buf, 0);
            let mut decoded = vec![0i64; order + 16];
            assert_eq!(decode_subframe(&mut r, order + 16, 33, &mut decoded), Ok(()));
            assert!(decoded.iter().all(|&v| v == min33));
        }

        // Overflow one past max_val (7) for 4-bit samples.
        let mut bw = BitWriter::new();
        bw.write_bits(u64::from(((order as u8) + 8) << 1), 8);
        for _ in 0..order {
            bw.write_signed(7, 4);
        }
        let bad_res = if order == 0 { 8 } else { 1 };
        write_rice_partition(&mut bw, 1, &[bad_res]);
        bw.align_zero();
        let mut r = BitReader::new(&bw.buf, 0);
        let mut decoded = vec![0i64; order + 1];
        assert_eq!(decode_subframe(&mut r, order + 1, 4, &mut decoded), Err(AudioError::InvalidData));
    }
}

#[test]
fn lpc_orders_one_through_thirty_two_roundtrip_and_overflow() {
    let mut rng = XorShift64(0xE703_7ED1_A0B4_28DB);
    for order in 1..=32usize {
        let bps = if order % 5 == 0 { 32 } else { 16 };
        let (min_val, max_val) = sample_bounds(bps);
        let precision = 4 + ((order as u32) % 12);
        let shift = 10u32;
        let mut coeffs = [0i64; 32];
        for (j, slot) in coeffs[..order].iter_mut().enumerate() {
            // Asymmetric signed taps so reversed indexing mismatches fail immediately.
            let mag = (((j * 17 + order * 3) % 7) as i64) + 1;
            let raw = if (j + order) % 2 == 0 { mag } else { -mag };
            let (cmin, cmax) = sample_bounds(precision);
            *slot = raw.clamp(cmin, cmax);
        }
        let block_size = order + 36;
        let mut expected = vec![0i64; block_size];
        for slot in &mut expected[..order] {
            *slot = (rng.next_u64() % 201) as i64 - 100;
        }
        let mut residuals = Vec::with_capacity(36);
        for i in order..block_size {
            let mut sum = 0i64;
            for (j, &c) in coeffs[..order].iter().enumerate() {
                sum += c * expected[i - 1 - j];
            }
            let pred = sum >> shift;
            let delta = (rng.next_u64() % 17) as i64 - 8;
            let sample = (pred + delta).clamp(min_val, max_val);
            expected[i] = sample;
            residuals.push(sample - pred);
        }
        let mut bw = BitWriter::new();
        bw.write_bits(u64::from(((order as u8) + 31) << 1), 8);
        for &w in &expected[..order] {
            bw.write_signed(w, bps);
        }
        bw.write_bits(u64::from(precision - 1), 4);
        bw.write_signed(i64::from(shift), 5);
        for &c in &coeffs[..order] {
            bw.write_signed(c, precision);
        }
        write_rice_partition(&mut bw, 3, &residuals);
        bw.align_zero();
        let mut r = BitReader::new(&bw.buf, 0);
        let mut decoded = vec![0i64; block_size];
        assert_eq!(decode_subframe(&mut r, block_size, bps, &mut decoded), Ok(()));
        assert_eq!(decoded, expected, "order={order} bps={bps}");
    }

    // Overflow past 4-bit max_val (7).
    let mut bw = BitWriter::new();
    bw.write_bits(32u64 << 1, 8);
    bw.write_signed(7, 4);
    bw.write_bits(3, 4);
    bw.write_signed(0, 5);
    bw.write_signed(1, 4);
    write_rice_partition(&mut bw, 0, &[1]);
    bw.align_zero();
    let mut r = BitReader::new(&bw.buf, 0);
    let mut decoded = [0i64; 2];
    assert_eq!(decode_subframe(&mut r, 2, 4, &mut decoded), Err(AudioError::InvalidData));
}

#[test]
fn interleave_f32_parity_across_bit_depths_and_chunk_edges() {
    let mut rng = XorShift64(0x8EBC_6AF0_9C88_C6E3);
    let limits = DecodeLimits::default();
    let mut scratch = vec![0x7FFF_FFFF_0000_0000i64; 1024];
    for bps in 4..=32u16 {
        let (min_val, max_val) = sample_bounds(u32::from(bps));
        let edges = [min_val, min_val + 1, -1, 0, 1, max_val - 1, max_val];
        let sizes: &[usize] = if matches!(bps, 8 | 16 | 24 | 25 | 32) {
            &[1, 63, 64, 65, 127, 128, 129, 257]
        } else {
            &[129]
        };
        for channels in [1u16, 2, 3] {
            for &block_size in sizes {
                let mut planar = vec![vec![0i64; block_size]; usize::from(channels)];
                for ch in &mut planar {
                    for (i, slot) in ch.iter_mut().enumerate() {
                        *slot = if i < edges.len() {
                            edges[i]
                        } else {
                            let span = (max_val - min_val).min(1_000_000) as u64 + 1;
                            min_val + (rng.next_u64() % span) as i64
                        };
                    }
                }
                let frame = build_frame(block_size, (channels - 1) as u8, |bw| {
                    for ch in &planar {
                        write_verbatim(bw, ch, u32::from(bps));
                    }
                });
                let info = make_stream_info(channels, bps, block_size as u64);
                let mut out = Vec::new();
                assert_eq!(decode_flac_frame(&frame, &info, &limits, &mut scratch, &mut out), Ok(block_size));
                assert_eq!(out.len(), block_size * usize::from(channels));
                for i in 0..block_size {
                    for (c, ch) in planar.iter().enumerate() {
                        let got = out[i * usize::from(channels) + c].to_bits();
                        let want = scale_f64_ref(ch[i], bps);
                        assert_eq!(got, want, "bps={bps} ch={channels} n={block_size} i={i} c={c}");
                    }
                }
            }
        }
    }
}

#[test]
fn stereo_decorrelation_modes_and_overflow_rejection() {
    let mut rng = XorShift64(0x5899_65CC_7537_4CC3);
    let block_size = 130usize;
    for bps in [16u16, 24, 32] {
        let (min_val, max_val) = sample_bounds(u32::from(bps));
        let mut left = vec![0i64; block_size];
        let mut right = vec![0i64; block_size];
        left[0] = min_val;
        right[0] = max_val;
        left[1] = max_val;
        right[1] = min_val;
        for i in 2..block_size {
            left[i] = ((rng.next_u64() % 4001) as i64 - 2000).clamp(min_val, max_val);
            right[i] = ((rng.next_u64() % 4001) as i64 - 2000).clamp(min_val, max_val);
        }
        let info = make_stream_info(2, bps, block_size as u64);
        for chan_code in [1u8, 8, 9, 10] {
            let frame = build_frame(block_size, chan_code, |bw| {
                let (c0, b0, c1, b1): (Vec<i64>, u32, Vec<i64>, u32) = match chan_code {
                    1 => (left.clone(), u32::from(bps), right.clone(), u32::from(bps)),
                    8 => (
                        left.clone(),
                        u32::from(bps),
                        left.iter().zip(&right).map(|(&l, &r)| l - r).collect(),
                        u32::from(bps) + 1,
                    ),
                    9 => (
                        left.iter().zip(&right).map(|(&l, &r)| l - r).collect(),
                        u32::from(bps) + 1,
                        right.clone(),
                        u32::from(bps),
                    ),
                    _ => (
                        left.iter().zip(&right).map(|(&l, &r)| (l + r) >> 1).collect(),
                        u32::from(bps),
                        left.iter().zip(&right).map(|(&l, &r)| l - r).collect(),
                        u32::from(bps) + 1,
                    ),
                };
                write_verbatim(bw, &c0, b0);
                write_verbatim(bw, &c1, b1);
            });
            let decoded = decode_flac(&build_stream(&info, &frame)).expect("valid stereo FLAC");
            for i in 0..block_size {
                assert_eq!(decoded.samples[i * 2].to_bits(), scale_f64_ref(left[i], bps));
                assert_eq!(decoded.samples[i * 2 + 1].to_bits(), scale_f64_ref(right[i], bps));
            }
        }
    }

    // 24-bit decorrelation overflow must be rejected before interleave.
    let info24 = make_stream_info(2, 24, 1);
    for &(chan_code, s0, b0, s1, b1) in &[
        (8u8, 8_388_607i64, 24u32, -1i64, 25u32),
        (9, -1, 25, -8_388_608, 24),
        (10, 8_388_607, 24, 2, 25),
    ] {
        let frame = build_frame(1, chan_code, |bw| {
            write_verbatim(bw, &[s0], b0);
            write_verbatim(bw, &[s1], b1);
        });
        assert_eq!(decode_flac(&build_stream(&info24, &frame)), Err(AudioError::InvalidData));
    }
}
