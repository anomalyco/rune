//! Bit-exact parity and edge-case tests for tiled PCM/G.711 decoding, 256-entry stack LUTs, and
//! flat unpadded vs padded WAV/AIFF paths.

use alloc::vec;
use alloc::vec::Vec;

use crate::aiff::{AiffEncoding, decode_aiff, decode_aiff_into};
use crate::error::{AudioError, DecodeLimits};

use super::{
    PCM_TILE, SUBTYPE_ALAW, SUBTYPE_PCM, WAVE_FORMAT_ALAW, WAVE_FORMAT_EXTENSIBLE,
    WAVE_FORMAT_IEEE_FLOAT, WAVE_FORMAT_MULAW, WAVE_FORMAT_PCM, WavEncoding, decode_wav,
    decode_wav_into, decode_wav_with_limits,
};

const RATE_48000_F80: [u8; 10] = [0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];
const SAMPLE_COUNTS: [usize; 11] = [0, 1, 2, 3, 255, 256, 257, 511, 512, 513, 1_000];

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

    fn fill_bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next_u64() >> 24) as u8).collect()
    }
}

fn assert_bits_eq(actual: &[f32], expected: &[f32], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
    for (i, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(a.to_bits(), e.to_bits(), "{label}: sample {i} ({a} vs {e})");
    }
}

fn build_container(magic: &[u8; 4], form: &[u8; 4], chunks: &[(&[u8; 4], &[u8])], be: bool) -> Vec<u8> {
    let enc = |n: usize| if be { (n as u32).to_be_bytes() } else { (n as u32).to_le_bytes() };
    let mut body = Vec::new();
    body.extend_from_slice(form);
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&enc(payload.len()));
        body.extend_from_slice(payload);
        if payload.len() & 1 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&enc(body.len()));
    out.extend_from_slice(&body);
    out
}

fn wav_fmt_bytes(tag: u16, ch: u16, bits: u16, align: u16) -> Vec<u8> {
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&tag.to_le_bytes());
    fmt.extend_from_slice(&ch.to_le_bytes());
    fmt.extend_from_slice(&48_000u32.to_le_bytes());
    fmt.extend_from_slice(&(48_000u32 * u32::from(align)).to_le_bytes());
    fmt.extend_from_slice(&align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    fmt
}

fn build_wav(tag: u16, ch: u16, bits: u16, align: u16, data: &[u8]) -> Vec<u8> {
    let fmt = wav_fmt_bytes(tag, ch, bits, align);
    build_container(b"RIFF", b"WAVE", &[(b"fmt ", &fmt), (b"data", data)], false)
}

fn aiff_comm(ch: u16, frames: u32, bits: u16, comp: Option<&[u8; 4]>) -> Vec<u8> {
    let mut c = Vec::with_capacity(23);
    c.extend_from_slice(&ch.to_be_bytes());
    c.extend_from_slice(&frames.to_be_bytes());
    c.extend_from_slice(&bits.to_be_bytes());
    c.extend_from_slice(&RATE_48000_F80);
    if let Some(tag) = comp {
        c.extend_from_slice(tag);
        c.push(0);
    }
    c
}

fn aiff_ssnd(offset: u32, data: &[u8]) -> Vec<u8> {
    let mut c = Vec::with_capacity(8 + offset as usize + data.len());
    c.extend_from_slice(&offset.to_be_bytes());
    c.extend_from_slice(&0u32.to_be_bytes());
    c.resize(8 + offset as usize, 0xCC);
    c.extend_from_slice(data);
    c
}

fn ref_u8_pcm(b: u8) -> f32 { (f32::from(b) - 128.0) * (1.0 / 128.0) }
fn ref_i8_pcm(b: u8) -> f32 { f32::from(b as i8) * (1.0 / 128.0) }

fn ref_alaw(byte: u8) -> f32 {
    let a = byte ^ 0x55;
    let sign = a & 0x80;
    let exp = (a >> 4) & 0x07;
    let mut sample = (i32::from(a & 0x0F) << 4) + if exp == 0 { 0x08 } else { 0x108 };
    if exp > 1 {
        sample <<= exp - 1;
    }
    f32::from(if sign != 0 { sample as i16 } else { (-sample) as i16 }) * (1.0 / 32_768.0)
}

fn ref_mulaw(byte: u8) -> f32 {
    let u = !byte;
    let exp = (u >> 4) & 0x07;
    let sample = (((i32::from(u & 0x0F) << 3) + 0x84) << exp) - 0x84;
    f32::from(if u & 0x80 != 0 { (-sample) as i16 } else { sample as i16 }) * (1.0 / 32_768.0)
}

fn ref_clamp_f32(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }
}

fn ref_wav_samples(enc: WavEncoding, bits: u16, ch: usize, stride: usize, data: &[u8]) -> Vec<f32> {
    let mut out = Vec::new();
    for frame in data.chunks_exact(stride) {
        let active = &frame[..ch * usize::from(bits / 8)];
        match (enc, bits) {
            (WavEncoding::Pcm, 8) => out.extend(active.iter().map(|&b| ref_u8_pcm(b))),
            (WavEncoding::Alaw, 8) => out.extend(active.iter().map(|&b| ref_alaw(b))),
            (WavEncoding::Mulaw, 8) => out.extend(active.iter().map(|&b| ref_mulaw(b))),
            (WavEncoding::Pcm, 16) => out.extend(active.chunks_exact(2).map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) * (1.0 / 32_768.0))),
            (WavEncoding::Pcm, 24) => out.extend(active.chunks_exact(3).map(|s| ((i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32) * (1.0 / 8_388_608.0))),
            (WavEncoding::Pcm, 32) => out.extend(active.chunks_exact(4).map(|s| (f64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]])) * (1.0 / 2_147_483_648.0)) as f32)),
            (WavEncoding::IeeeFloat, 32) => out.extend(active.chunks_exact(4).map(|s| ref_clamp_f32(f32::from_le_bytes([s[0], s[1], s[2], s[3]])))),
            (WavEncoding::IeeeFloat, 64) => out.extend(active.chunks_exact(8).map(|s| {
                let v = f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
                if v.is_finite() { v.clamp(-1.0, 1.0) as f32 } else { 0.0 }
            })),
            _ => unreachable!(),
        }
    }
    out
}

fn ref_aiff_samples(enc: AiffEncoding, bits: u16, data: &[u8]) -> Vec<f32> {
    match (enc, bits) {
        (AiffEncoding::PcmBe | AiffEncoding::PcmLe, 8) => data.iter().map(|&b| ref_i8_pcm(b)).collect(),
        (AiffEncoding::PcmBe, 16) => data.chunks_exact(2).map(|s| f32::from(i16::from_be_bytes([s[0], s[1]])) * (1.0 / 32_768.0)).collect(),
        (AiffEncoding::PcmLe, 16) => ref_wav_samples(WavEncoding::Pcm, 16, 1, 2, data),
        (AiffEncoding::PcmBe, 24) => data.chunks_exact(3).map(|s| ((i32::from_be_bytes([s[0], s[1], s[2], 0]) >> 8) as f32) * (1.0 / 8_388_608.0)).collect(),
        (AiffEncoding::PcmLe, 24) => ref_wav_samples(WavEncoding::Pcm, 24, 1, 3, data),
        (AiffEncoding::PcmBe, 32) => data.chunks_exact(4).map(|s| (f64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]])) * (1.0 / 2_147_483_648.0)) as f32).collect(),
        (AiffEncoding::PcmLe, 32) => ref_wav_samples(WavEncoding::Pcm, 32, 1, 4, data),
        (AiffEncoding::IeeeFloatBe, 32) => data.chunks_exact(4).map(|s| ref_clamp_f32(f32::from_be_bytes([s[0], s[1], s[2], s[3]]))).collect(),
        _ => unreachable!(),
    }
}

#[test]
fn u8_all_256_bytes_match_direct_and_stack_lut_paths() {
    assert_eq!(PCM_TILE, 256);
    let all: Vec<u8> = (0..=255u8).collect();
    let wav_cases: [(u16, WavEncoding, fn(u8) -> f32); 3] = [
        (WAVE_FORMAT_PCM, WavEncoding::Pcm, ref_u8_pcm),
        (WAVE_FORMAT_ALAW, WavEncoding::Alaw, ref_alaw),
        (WAVE_FORMAT_MULAW, WavEncoding::Mulaw, ref_mulaw),
    ];
    for (tag, enc, ref_fn) in wav_cases {
        let exp_all: Vec<f32> = all.iter().map(|&b| ref_fn(b)).collect();
        for pad in [0u16, 2] {
            let align = 1 + pad;
            let pack = |slice: &[u8]| {
                let mut buf = Vec::with_capacity(slice.len() * usize::from(align));
                for &b in slice {
                    buf.push(b);
                    buf.resize(buf.len() + usize::from(pad), 0xA5);
                }
                buf
            };
            for (half, exp) in [(&all[..128], &exp_all[..128]), (&all[128..], &exp_all[128..])] {
                let wav = build_wav(tag, 1, 8, align, &pack(half));
                assert_bits_eq(decode_wav(&wav).unwrap().samples(), exp, "wav u8 direct");
            }
            for total in [256usize, 513] {
                let seq: Vec<u8> = (0..total).map(|i| all[i & 0xFF]).collect();
                let raw = pack(&seq);
                let wav = build_wav(tag, 1, 8, align, &raw);
                let exp = ref_wav_samples(enc, 8, 1, usize::from(align), &raw);
                assert_bits_eq(decode_wav(&wav).unwrap().samples(), &exp, "wav u8 lut");
            }
        }
    }
    let exp_i8: Vec<f32> = all.iter().map(|&b| ref_i8_pcm(b)).collect();
    let long_i8: Vec<u8> = (0..513usize).map(|i| all[i & 0xFF]).collect();
    let exp_long: Vec<f32> = long_i8.iter().map(|&b| ref_i8_pcm(b)).collect();
    for (slice, exp) in [
        (&all[..128], &exp_i8[..128]),
        (&all[128..], &exp_i8[128..]),
        (all.as_slice(), exp_i8.as_slice()),
        (long_i8.as_slice(), exp_long.as_slice()),
    ] {
        let comm = aiff_comm(1, slice.len() as u32, 8, None);
        let ssnd = aiff_ssnd(3, slice);
        let aiff = build_container(b"FORM", b"AIFF", &[(b"COMM", &comm), (b"SSND", &ssnd)], true);
        assert_bits_eq(decode_aiff(&aiff).unwrap().samples(), exp, "aiff i8");
    }
}

#[test]
fn wav_formats_flat_padded_channels_and_boundaries_match_reference() {
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let formats = [
        (WAVE_FORMAT_PCM, WavEncoding::Pcm, 8u16),
        (WAVE_FORMAT_PCM, WavEncoding::Pcm, 16),
        (WAVE_FORMAT_PCM, WavEncoding::Pcm, 24),
        (WAVE_FORMAT_PCM, WavEncoding::Pcm, 32),
        (WAVE_FORMAT_IEEE_FLOAT, WavEncoding::IeeeFloat, 32),
        (WAVE_FORMAT_IEEE_FLOAT, WavEncoding::IeeeFloat, 64),
        (WAVE_FORMAT_ALAW, WavEncoding::Alaw, 8),
        (WAVE_FORMAT_MULAW, WavEncoding::Mulaw, 8),
    ];
    let mut out = vec![42.0f32; 600];
    for (tag, enc, bits) in formats {
        let bps = usize::from(bits / 8);
        for &count in &SAMPLE_COUNTS {
            let payload = rng.fill_bytes(count * bps);
            let wav = build_wav(tag, 1, bits, bps as u16, &payload);
            decode_wav_into(&wav, &DecodeLimits::default(), &mut out).unwrap();
            assert_bits_eq(&out, &ref_wav_samples(enc, bits, 1, bps, &payload), "wav flat");
        }
        for ch in [2u16, 6] {
            for pad in [0u16, 3] {
                let stride = usize::from(ch) * bps + usize::from(pad);
                for frames in [0usize, 1, 43, 128, 129] {
                    let extra = (frames % (stride - 1)) + 1;
                    let payload = rng.fill_bytes(frames * stride + extra);
                    let wav = build_wav(tag, ch, bits, stride as u16, &payload);
                    decode_wav_into(&wav, &DecodeLimits::default(), &mut out).unwrap();
                    let exp = ref_wav_samples(enc, bits, usize::from(ch), stride, &payload);
                    assert_bits_eq(&out, &exp, "wav multi/padded");
                }
            }
        }
    }
    // Single padded frame wider than PCM_TILE (300 channels) spans multiple tile flushes.
    let wide_raw = rng.fill_bytes(3 * 301);
    let wide = build_wav(WAVE_FORMAT_ALAW, 300, 8, 301, &wide_raw);
    let limits = DecodeLimits { max_channels: 300, ..DecodeLimits::default() };
    let exp = ref_wav_samples(WavEncoding::Alaw, 8, 300, 301, &wide_raw);
    assert_bits_eq(decode_wav_with_limits(&wide, &limits).unwrap().samples(), &exp, "wav wide");
}

#[test]
fn wav_extremes_extensible_and_truncation() {
    let d16: Vec<u8> = [i16::MIN, i16::MAX, 0, -1, 1].into_iter().flat_map(i16::to_le_bytes).collect();
    let w16 = build_wav(WAVE_FORMAT_PCM, 1, 16, 2, &d16);
    assert_bits_eq(decode_wav(&w16).unwrap().samples(), &ref_wav_samples(WavEncoding::Pcm, 16, 1, 2, &d16), "i16");

    let d24 = [0x00u8, 0x00, 0x80, 0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x00];
    let w24 = build_wav(WAVE_FORMAT_PCM, 1, 24, 3, &d24);
    assert_bits_eq(decode_wav(&w24).unwrap().samples(), &[-1.0, 8_388_607.0 * (1.0 / 8_388_608.0), 0.0], "i24");

    let d32: Vec<u8> = [i32::MIN, i32::MAX, 0, -1, 1].into_iter().flat_map(i32::to_le_bytes).collect();
    let w32 = build_wav(WAVE_FORMAT_PCM, 1, 32, 4, &d32);
    assert_bits_eq(decode_wav(&w32).unwrap().samples(), &ref_wav_samples(WavEncoding::Pcm, 32, 1, 4, &d32), "i32");

    let df32: Vec<u8> = [0u32, 0x8000_0000, 0x7FC0_0000, 0xFFC0_0001, 0x7F80_0000, 0xFF80_0000, 1, 2.5f32.to_bits(), (-2.5f32).to_bits()]
        .into_iter().flat_map(u32::to_le_bytes).collect();
    let wf32 = build_wav(WAVE_FORMAT_IEEE_FLOAT, 1, 32, 4, &df32);
    assert_bits_eq(decode_wav(&wf32).unwrap().samples(), &ref_wav_samples(WavEncoding::IeeeFloat, 32, 1, 4, &df32), "f32");

    let df64: Vec<u8> = [0.0f64.to_bits(), (-0.0f64).to_bits(), f64::NAN.to_bits(), 0xFFF8_0000_0000_0001u64, f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits(), 1.5f64.to_bits(), (-1.5f64).to_bits()]
        .into_iter().flat_map(u64::to_le_bytes).collect();
    let wf64 = build_wav(WAVE_FORMAT_IEEE_FLOAT, 1, 64, 8, &df64);
    assert_bits_eq(decode_wav(&wf64).unwrap().samples(), &ref_wav_samples(WavEncoding::IeeeFloat, 64, 1, 8, &df64), "f64");

    // WAVE_FORMAT_EXTENSIBLE (24-bit PCM and A-law) across tile boundary.
    let ext_24 = d24.repeat(86);
    let ext_alaw: Vec<u8> = (0..=255u8).chain([0x55]).collect();
    for (sub, enc, bits, data) in [(SUBTYPE_PCM, WavEncoding::Pcm, 24u16, &ext_24), (SUBTYPE_ALAW, WavEncoding::Alaw, 8, &ext_alaw)] {
        let align = bits / 8;
        let mut fmt = wav_fmt_bytes(WAVE_FORMAT_EXTENSIBLE, 1, bits, align);
        fmt.extend_from_slice(&22u16.to_le_bytes());
        fmt.extend_from_slice(&bits.to_le_bytes());
        fmt.extend_from_slice(&1u32.to_le_bytes());
        fmt.extend_from_slice(&sub);
        let wav = build_container(b"RIFF", b"WAVE", &[(b"fmt ", &fmt), (b"data", data)], false);
        assert_bits_eq(decode_wav(&wav).unwrap().samples(), &ref_wav_samples(enc, bits, 1, usize::from(align), data), "ext");
    }

    // Reuse preserves capacity; truncated input (even-sized data, no RIFF pad) leaves `out` intact.
    let mut reuse = vec![9.0f32; 600];
    let cap = reuse.capacity();
    decode_wav_into(&w16, &DecodeLimits::default(), &mut reuse).unwrap();
    assert_eq!((reuse.len(), reuse.capacity()), (5, cap));
    let mut keep = vec![0.25f32, -0.25];
    assert_eq!(decode_wav_into(&w16[..w16.len() - 1], &DecodeLimits::default(), &mut keep), Err(AudioError::UnexpectedEof));
    assert_bits_eq(&keep, &[0.25, -0.25], "wav err keeps out");
}

#[test]
fn aiff_aifc_variants_boundaries_offsets_and_truncation() {
    let mut rng = XorShift64(0xD1B5_4A32_D192_ED03);
    let variants: [(&[u8; 4], Option<&[u8; 4]>, AiffEncoding, u16); 15] = [
        (b"AIFF", None, AiffEncoding::PcmBe, 8),
        (b"AIFF", None, AiffEncoding::PcmBe, 16),
        (b"AIFF", None, AiffEncoding::PcmBe, 24),
        (b"AIFF", None, AiffEncoding::PcmBe, 32),
        (b"AIFC", Some(b"NONE"), AiffEncoding::PcmBe, 16),
        (b"AIFC", Some(b"twos"), AiffEncoding::PcmBe, 8),
        (b"AIFC", Some(b"twos"), AiffEncoding::PcmBe, 16),
        (b"AIFC", Some(b"twos"), AiffEncoding::PcmBe, 24),
        (b"AIFC", Some(b"twos"), AiffEncoding::PcmBe, 32),
        (b"AIFC", Some(b"sowt"), AiffEncoding::PcmLe, 8),
        (b"AIFC", Some(b"sowt"), AiffEncoding::PcmLe, 16),
        (b"AIFC", Some(b"sowt"), AiffEncoding::PcmLe, 24),
        (b"AIFC", Some(b"sowt"), AiffEncoding::PcmLe, 32),
        (b"AIFC", Some(b"fl32"), AiffEncoding::IeeeFloatBe, 32),
        (b"AIFC", Some(b"FL32"), AiffEncoding::IeeeFloatBe, 32),
    ];
    let mut out = vec![7.0f32; 300];
    for (form, comp, enc, bits) in variants {
        let bps = usize::from(bits / 8);
        for frames in [0usize, 1, 255, 256, 257, 513] {
            let ch = if frames & 1 == 1 { 2u16 } else { 1 };
            let used = frames * usize::from(ch) * bps;
            let mut raw = rng.fill_bytes(used + 5);
            if enc == AiffEncoding::IeeeFloatBe && used >= 16 {
                raw[..4].copy_from_slice(&0x8000_0000u32.to_be_bytes());
                raw[4..8].copy_from_slice(&0xFFC0_0001u32.to_be_bytes());
                raw[8..12].copy_from_slice(&f32::INFINITY.to_be_bytes());
                raw[12..16].copy_from_slice(&(-3.0f32).to_be_bytes());
            }
            let comm = aiff_comm(ch, frames as u32, bits, comp);
            let ssnd = aiff_ssnd((frames as u32) % 9, &raw);
            let aiff = build_container(b"FORM", form, &[(b"COMM", &comm), (b"SSND", &ssnd)], true);
            decode_aiff_into(&aiff, &DecodeLimits::default(), &mut out).unwrap();
            assert_bits_eq(&out, &ref_aiff_samples(enc, bits, &raw[..used]), "aiff parity");
        }
    }
    let short_comm = aiff_comm(2, 4, 16, None);
    let short_ssnd = aiff_ssnd(2, &[0u8; 15]);
    let short = build_container(b"FORM", b"AIFF", &[(b"COMM", &short_comm), (b"SSND", &short_ssnd)], true);
    assert_eq!(decode_aiff(&short), Err(AudioError::UnexpectedEof));
    let empty_comm = aiff_comm(2, 0, 24, None);
    let empty = build_container(b"FORM", b"AIFF", &[(b"COMM", &empty_comm)], true);
    assert!(decode_aiff(&empty).unwrap().samples().is_empty());
}
