#![forbid(unsafe_code)]

extern crate alloc;

mod error {
    pub use rune_audio::AudioError;
}

#[path = "../src/vorbis/mod.rs"]
mod vorbis;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::f64::consts::{PI, TAU};

use rune_audio::OggPacketReader;

use vorbis::bits::{BitReader, float32_unpack, ilog, lookup1_values};
use vorbis::codebook::HuffmanTree;
use vorbis::floor::{Floor1, MAX_FLOOR1_VALUES, render_line, render_point};
use vorbis::mdct::{Imdct, build_window_slope, sin_cos_f64};
use vorbis::tables::FLOOR1_FROMDB_INVERSE_TABLE;
use vorbis::{
    MAX_CHANNELS, MAX_CODEBOOK_ENTRIES, MAX_CODEBOOK_MULTIPLICANDS, MAX_CODEBOOKS, VorbisDecoder,
    VorbisError,
};

const SINE_VORBIS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-vorbis.ogg");

#[derive(Default)]
struct LsbWriter {
    buf: Vec<u8>,
    cur: u8,
    used: u8,
}

impl LsbWriter {
    fn write(&mut self, val: u32, bits: u32) {
        for i in 0..bits {
            if ((val >> i) & 1) != 0 {
                self.cur |= 1u8 << self.used;
            }
            self.used += 1;
            if self.used == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write(u32::from(b), 8);
        }
    }

    fn write_all(&mut self, fields: &[(u32, u32)]) {
        for &(val, bits) in fields {
            self.write(val, bits);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.buf.push(self.cur);
        }
        self.buf
    }
}

fn pack_vorbis_f32(mant: u32, exp: u32) -> u32 {
    ((exp & 0x03ff) << 21) | (mant & 0x001f_ffff)
}

fn make_ident(channels: u8, sample_rate: u32, bs0_exp: u8, bs1_exp: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(30);
    out.push(1);
    out.extend_from_slice(b"vorbis");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(channels);
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&[0u8; 12]);
    out.push((bs0_exp & 0x0f) | (bs1_exp << 4));
    out.push(1);
    out
}

fn make_comment(vendor: &[u8], comments: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(3);
    out.extend_from_slice(b"vorbis");
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for &c in comments {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c);
    }
    out.push(1);
    out
}

fn make_setup(
    res_type: u32,
    single_class: bool,
    lookup_type: u32,
    ordered_vq: bool,
    sequence_p: bool,
    coupled_stereo: bool,
    mode_count: u32,
) -> Vec<u8> {
    let mut bw = LsbWriter::default();
    bw.write(5, 8);
    bw.write_bytes(b"vorbis");
    bw.write(1, 8); // 2 codebooks

    // Codebook 0: scalar classbook (dims=1, 1 or 2 entries of length 1).
    bw.write(0x564342, 24);
    bw.write(1, 16);
    bw.write(if single_class { 1 } else { 2 }, 24);
    bw.write(0, 1); // unordered
    bw.write(0, 1); // dense
    bw.write(0, 5); // len = 1
    if !single_class {
        bw.write(0, 5); // len = 1
    }
    bw.write(0, 4); // lookup_type = 0

    // Codebook 1: 4-entry, 2-D VQ codebook (all lengths = 2).
    bw.write(0x564342, 24);
    bw.write(2, 16);
    bw.write(4, 24);
    if ordered_vq {
        bw.write(1, 1); // ordered
        bw.write(1, 5); // start length = 2
        bw.write(4, 3); // 4 entries of length 2 (ilog(4) = 3)
    } else {
        bw.write(0, 1); // unordered
        bw.write(0, 1); // dense
        for _ in 0..4 {
            bw.write(1, 5); // len = 2
        }
    }
    bw.write(lookup_type, 4);
    bw.write(pack_vorbis_f32(if sequence_p { 1 } else { 0 }, 788), 32);
    bw.write(pack_vorbis_f32(1, 788), 32);
    bw.write(0, 4); // value_bits = 1
    bw.write(u32::from(sequence_p), 1);
    if lookup_type == 1 {
        bw.write(0, 1);
        bw.write(1, 1);
    } else {
        for v in [0, 0, 1, 0, 0, 1, 1, 1] {
            bw.write(v, 1);
        }
    }

    let end = if sequence_p || coupled_stereo { 2 } else { 4 };
    bw.write_all(&[
        (0, 6),
        (0, 16), // 1 time-domain placeholder
        (0, 6),
        (1, 16),
        (0, 5),
        (0, 2),
        (5, 4), // 1 Floor 1, 0 partitions, mult=1, x1=32
        (0, 6),
        (res_type, 16),
        (0, 24),
        (end, 24),
        (end - 1, 24),
        (0, 6),
        (0, 8),
        (1, 3),
        (0, 1),
        (1, 8),
        (0, 6),
        (0, 16),
        (0, 1), // 1 mapping, type 0, 1 submap
    ]);
    if coupled_stereo {
        bw.write_all(&[(1, 1), (0, 8), (0, 1), (1, 1)]); // 1 coupling step: mag=0, ang=1
    } else {
        bw.write(0, 1);
    }
    bw.write_all(&[(0, 2), (0, 8), (0, 8), (0, 8), (mode_count - 1, 6)]);
    for _ in 0..mode_count {
        bw.write_all(&[(0, 1), (0, 16), (0, 16), (0, 8)]);
    }
    bw.write(1, 1);
    bw.finish()
}

fn flat_pkt(stereo_silent_ch1: bool, syms: &[u8]) -> Vec<u8> {
    let mut bw = LsbWriter::default();
    bw.write_all(&[(0, 1), (1, 1), (255, 8), (255, 8)]);
    if stereo_silent_ch1 {
        bw.write(0, 1);
    }
    bw.write(0, 1); // classbook sym 0
    for &s in syms {
        bw.write(u32::from((s >> 1) & 1), 1);
        bw.write(u32::from(s & 1), 1);
    }
    bw.finish()
}

fn assert_near(actual: f32, expected: f32, tol: f32) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected} ± {tol}, got {actual}"
    );
}

fn with_byte(base: &[u8], idx: usize, val: u8) -> Vec<u8> {
    let mut v = base.to_vec();
    v[idx] = val;
    v
}

#[test]
fn bit_reader_lsb_and_eof() {
    let data = [0b1101_0101u8, 0b0011_1010u8];
    let mut br = BitReader::new(&data, 0);
    assert_eq!(br.read_bits(0), Ok(0));
    assert_eq!(br.read_bits(3), Ok(0b101));
    assert_eq!(br.read_bit(), Ok(false));
    assert_eq!(br.read_bits(8), Ok(0b1010_1101));
    assert_eq!(br.read_bits(4), Ok(0b0011));
    assert_eq!(br.read_bit_or_eof(), None);
    assert_eq!(br.read_bit(), Err(VorbisError::UnexpectedEof));
    assert_eq!(br.read_bits(33), Err(VorbisError::InvalidPacket));

    for (x, exp) in [
        (-5, 0),
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 2),
        (4, 3),
        (7, 3),
        (8, 4),
    ] {
        assert_eq!(ilog(x), exp);
    }
}

#[test]
fn float32_unpack_and_lookup1_values() {
    assert_near(float32_unpack(0), 0.0, 0.0);
    assert_near(float32_unpack(0x8000_0000), 0.0, 0.0);
    assert_near(float32_unpack(pack_vorbis_f32(1, 788)), 1.0, 0.0);
    assert_near(
        float32_unpack(0x8000_0000 | pack_vorbis_f32(1, 788)),
        -1.0,
        0.0,
    );
    assert_near(float32_unpack(pack_vorbis_f32(3, 786)), 0.75, 0.0);
    assert_near(float32_unpack(pack_vorbis_f32(5, 790)), 20.0, 0.0);
    assert_near(
        float32_unpack(pack_vorbis_f32(0x001f_ffff, 788)),
        2_097_151.0,
        0.0,
    );
    assert_near(
        float32_unpack(pack_vorbis_f32(1, 768)),
        1.0 / 1_048_576.0,
        0.0,
    );

    for (e, d, exp) in [
        (0, 2, 0),
        (10, 0, 0),
        (10, 1, 10),
        (16, 2, 4),
        (15, 2, 3),
        (27, 3, 3),
        (26, 3, 2),
        (65_536, 4, 16),
        (65_535, 4, 15),
    ] {
        assert_eq!(lookup1_values(e, d), exp);
    }
}

#[test]
fn huffman_tree_valid_and_invalid() {
    use VorbisError as E;
    let empty = HuffmanTree::from_lengths(&[0, 0]).unwrap();
    let mut br = BitReader::new(&[0], 0);
    assert_eq!(empty.decode_or_eof(&mut br), Err(E::InvalidPacket));

    // Single-entry tree consumes 1 bit and yields its sole symbol for either 0 or 1.
    let single = HuffmanTree::from_lengths(&[0, 1, 0]).unwrap();
    let mut br = BitReader::new(&[0b0000_0110], 0);
    assert_eq!(single.decode_or_eof(&mut br), Ok(Some(1)));
    assert_eq!(single.decode_or_eof(&mut br), Ok(Some(1)));
    assert_eq!(br.read_bits(6), Ok(0b00_0001));
    let mut eof_br = BitReader::new(&[], 0);
    assert_eq!(single.decode_or_eof(&mut eof_br), Ok(None));

    // Symbol-order assignment for [0, 2, 1, 2]: sym1=00, sym2=1, sym3=01.
    // Bits LSB-first: "00101110" = 0x74 -> [1, 2, 3, 2, 2], trailing '0' hits EOF.
    let tree = HuffmanTree::from_lengths(&[0, 2, 1, 2]).unwrap();
    let mut br = BitReader::new(&[0x74], 0);
    let mut syms = Vec::new();
    while let Some(s) = tree.decode_or_eof(&mut br).unwrap() {
        syms.push(s);
    }
    assert_eq!(syms, [1, 2, 3, 2, 2]);

    assert_eq!(
        HuffmanTree::from_lengths(&[2]).unwrap_err(),
        E::InvalidCodebook
    );
    assert_eq!(
        HuffmanTree::from_lengths(&[1, 1, 1]).unwrap_err(),
        E::InvalidCodebook
    );
    assert_eq!(
        HuffmanTree::from_lengths(&[2, 2, 2]).unwrap_err(),
        E::InvalidCodebook
    );
    assert_eq!(
        HuffmanTree::from_lengths(&[1, 2, 2, 3]).unwrap_err(),
        E::InvalidCodebook
    );
    assert_eq!(
        HuffmanTree::from_lengths(&[33]).unwrap_err(),
        E::InvalidCodebook
    );
}

#[test]
fn floor1_table_and_render_line() {
    assert_near(FLOOR1_FROMDB_INVERSE_TABLE[0], 1.064_986_3e-7, 1e-13);
    assert_near(FLOOR1_FROMDB_INVERSE_TABLE[255], 1.0, 0.0);
    for i in 1..256 {
        assert!(FLOOR1_FROMDB_INVERSE_TABLE[i] > FLOOR1_FROMDB_INVERSE_TABLE[i - 1]);
    }
    assert_eq!(render_point(0, 10, 10, 30, 5), 20);
    assert_eq!(render_point(0, 30, 10, 10, 5), 20);
    assert_eq!(render_point(4, 12, 4, 99, 4), 12);

    let mut out = [-1.0f32; 6];
    render_line(0, 0, 4, 255, &mut out);
    assert_near(out[0], FLOOR1_FROMDB_INVERSE_TABLE[0], 0.0);
    assert!(out[3] > out[2] && out[2] > out[1] && out[1] > out[0]);
    assert_near(out[4], -1.0, 0.0);

    // Out-of-range y clamps to [0, 255], x1 beyond slice clamps safely, x1 <= x0 is a no-op.
    render_line(4, -20, 10, 400, &mut out);
    assert_near(out[4], FLOOR1_FROMDB_INVERSE_TABLE[0], 0.0);
    let snapshot = out;
    render_line(5, 100, 3, 200, &mut out);
    assert_eq!(out.map(f32::to_bits), snapshot.map(f32::to_bits));
}

#[test]
fn window_symmetry_and_trig_accuracy() {
    for i in -200..=200 {
        let x = f64::from(i) * (PI / 20.0);
        let (s, c) = sin_cos_f64(x);
        assert!((s - x.sin()).abs() < 1e-12);
        assert!((c - x.cos()).abs() < 1e-12);
    }
    for n in [32usize, 128, 1024] {
        let win = build_window_slope(n).unwrap();
        assert_eq!(win.len(), n);
        for i in 0..n {
            assert!(win[i] > 0.0 && win[i] <= 1.0);
            if i > 0 {
                assert!(win[i] >= win[i - 1]);
            }
            let pb = win[i] * win[i] + win[n - 1 - i] * win[n - 1 - i];
            assert_near(pb, 1.0, 1e-6);
        }
    }
}

#[test]
fn imdct_matches_naive_and_round_trips() {
    assert_eq!(Imdct::new(32).unwrap_err(), VorbisError::InvalidHeader);
    assert_eq!(Imdct::new(96).unwrap_err(), VorbisError::InvalidHeader);
    assert_eq!(Imdct::new(16_384).unwrap_err(), VorbisError::InvalidHeader);

    for n in [64usize, 128, 256] {
        let n2 = n / 2;
        let mut plan = Imdct::new(n).unwrap();
        // Single-bin impulse and multi-bin composite spectrum.
        for is_impulse in [true, false] {
            let mut spec = vec![0.0f32; n2];
            if is_impulse {
                spec[3] = 1.0;
            } else {
                for (k, slot) in spec.iter_mut().enumerate() {
                    *slot = ((k as f64) * 1.1 + 0.3).sin() as f32;
                }
            }
            let mut got = vec![0.0f32; n];
            plan.transform(&spec, &mut got);
            for (i, &val) in got.iter().enumerate() {
                let mut sum = 0.0f64;
                for (k, &xk) in spec.iter().enumerate() {
                    let angle =
                        (PI / (2 * n) as f64) * ((2 * i + 1 + n2) as f64) * ((2 * k + 1) as f64);
                    sum += f64::from(xk) * angle.cos();
                }
                assert_near(val, sum as f32, 1e-4);
            }
        }
    }

    // Two-frame TDAC round-trip on a sine wave using forward MDCT -> IMDCT -> overlap-add.
    let n = 64usize;
    let n2 = n / 2;
    let win = build_window_slope(n2).unwrap();
    let sig: Vec<f64> = (0..128)
        .map(|i| (TAU * 5.0 * (i as f64) / 128.0).sin())
        .collect();
    let fwd = |offset: usize| -> Vec<f32> {
        let mut frame = vec![0.0f64; n];
        for i in 0..n2 {
            frame[i] = sig[offset + i] * f64::from(win[i]);
            frame[n - 1 - i] = sig[offset + n - 1 - i] * f64::from(win[i]);
        }
        (0..n2)
            .map(|k| {
                let mut s = 0.0;
                for (i, &x) in frame.iter().enumerate() {
                    let a =
                        (PI / (2 * n) as f64) * ((2 * i + 1 + n2) as f64) * ((2 * k + 1) as f64);
                    s += x * a.cos();
                }
                (s * 4.0 / (n as f64)) as f32
            })
            .collect()
    };
    let mut plan = Imdct::new(n).unwrap();
    let (mut y0, mut y1) = (vec![0.0f32; n], vec![0.0f32; n]);
    plan.transform(&fwd(0), &mut y0);
    plan.transform(&fwd(n2), &mut y1);
    for i in 0..n2 {
        let rec = y0[n2 + i] * win[n2 - 1 - i] + y1[i] * win[i];
        assert_near(rec, sig[n2 + i] as f32, 1e-5);
    }
}

#[test]
fn header_validation_and_limits() {
    use VorbisError as E;
    assert_eq!(MAX_CHANNELS, 8);
    assert_eq!(MAX_CODEBOOKS, 256);
    assert_eq!(MAX_CODEBOOK_ENTRIES, 65_536);
    assert_eq!(MAX_CODEBOOK_MULTIPLICANDS, 262_144);
    for err in [
        E::UnexpectedEof,
        E::InvalidSignature,
        E::InvalidHeader,
        E::InvalidCodebook,
        E::InvalidPacket,
        E::Unsupported,
        E::LimitExceeded,
        E::OutOfMemory,
    ] {
        let _: &dyn core::error::Error = &err;
        assert!(!format!("{err}").is_empty());
    }

    let id = make_ident(1, 8_000, 6, 6);
    let cm = make_comment(b"test", &[b"TITLE=tone"]);
    let su = make_setup(0, false, 1, false, false, false, 1);
    let ec = make_comment(b"", &[]);
    let chk = |i: &[u8], c: &[u8], s: &[u8], e: E| {
        assert_eq!(VorbisDecoder::from_headers(i, c, s).unwrap_err(), e)
    };

    chk(&id[..29], &cm, &su, E::InvalidHeader);
    chk(&with_byte(&id, 0, 2), &cm, &su, E::InvalidSignature);
    chk(&with_byte(&id, 7, 1), &cm, &su, E::Unsupported);
    chk(&make_ident(0, 8_000, 6, 6), &cm, &su, E::InvalidHeader);
    chk(
        &make_ident(MAX_CHANNELS + 1, 8_000, 6, 6),
        &cm,
        &su,
        E::LimitExceeded,
    );
    chk(&make_ident(1, 0, 6, 6), &cm, &su, E::InvalidHeader);
    chk(&make_ident(1, 8_000, 8, 6), &cm, &su, E::InvalidHeader);
    chk(&with_byte(&id, 29, 0), &cm, &su, E::InvalidHeader);

    chk(&id, &cm[..5], &su, E::UnexpectedEof);
    chk(&id, &with_byte(&cm, 0, 9), &su, E::InvalidSignature);
    let mut bad_c = cm.clone();
    bad_c[7..11].copy_from_slice(&999u32.to_le_bytes());
    chk(&id, &bad_c, &su, E::UnexpectedEof);
    let mut bad_cnt = ec.clone();
    bad_cnt[11..15].copy_from_slice(&u32::MAX.to_le_bytes());
    chk(&id, &bad_cnt, &su, E::UnexpectedEof);
    chk(&id, &with_byte(&ec, ec.len() - 1, 0), &su, E::InvalidHeader);

    chk(&id, &cm, &su[..4], E::UnexpectedEof);
    chk(&id, &cm, &with_byte(&su, 0, 6), E::InvalidSignature);
    chk(
        &id,
        &cm,
        &with_byte(&su, 8, su[8] ^ 0xff),
        E::InvalidCodebook,
    );
    let bad_res = make_setup(3, false, 1, false, false, false, 1);
    chk(&id, &cm, &bad_res, E::Unsupported);

    // Codebook entries = MAX_CODEBOOK_ENTRIES + 1 and unsupported Floor 0.
    let over_entries = [
        0x05, 0x76, 0x6f, 0x72, 0x62, 0x69, 0x73, 0x00, 0x42, 0x43, 0x56, 0x01, 0x00, 0x01, 0x00,
        0x01,
    ];
    chk(&id, &cm, &over_entries, E::LimitExceeded);
    let floor0 = [
        0x05, 0x76, 0x6f, 0x72, 0x62, 0x69, 0x73, 0x00, 0x42, 0x43, 0x56, 0x01, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    chk(&id, &cm, &floor0, E::Unsupported);

    // Residue classbook too small (2^2 = 4 > 2) and overflowing (64^64).
    let mut bad_cls = [
        0x05, 0x76, 0x6f, 0x72, 0x62, 0x69, 0x73, 0x00, 0x42, 0x43, 0x56, 0x02, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x80, 0x00, 0x00, 0x60, 0x00, 0x00, 0x20, 0x00, 0x00,
    ];
    chk(&id, &cm, &bad_cls, E::InvalidHeader);
    bad_cls[11] = 0x40;
    bad_cls[36] = 0xe0;
    bad_cls[37] = 0x07;
    chk(&id, &cm, &bad_cls, E::InvalidHeader);
}

#[test]
fn decode_synthetic_streams_and_error_atomicity() {
    use VorbisError as E;
    let ident = make_ident(1, 8_000, 6, 6);
    let comment = make_comment(b"test", &[]);

    // 1. Minimal silence stream (floor nonzero = 0).
    let setup = make_setup(0, false, 1, false, false, false, 1);
    let mut dec = VorbisDecoder::from_headers(&ident, &comment, &setup).unwrap();
    let silence_pkt = [0u8];
    let mut out = Vec::new();
    assert_eq!(dec.decode_packet(&silence_pkt, &mut out), Ok(0));
    assert_eq!(dec.decode_packet(&silence_pkt, &mut out), Ok(32));
    assert!(out.iter().all(|&s| s == 0.0));

    // Invalid packets leave output and overlap-add state unchanged.
    assert_eq!(dec.decode_packet(&[], &mut out), Err(E::InvalidPacket));
    assert_eq!(dec.decode_packet(&[1], &mut out), Err(E::InvalidPacket));
    assert_eq!(out.len(), 32);
    assert_eq!(dec.decode_packet(&silence_pkt, &mut out), Ok(32));
    dec.reset();
    assert_eq!(dec.decode_packet(&silence_pkt, &mut out), Ok(0));

    // Mode index >= mode_count (3 modes -> 2 bits, mode index 3 is invalid).
    let setup_3m = make_setup(0, false, 1, false, false, false, 3);
    let mut dec_3m = VorbisDecoder::from_headers(&ident, &comment, &setup_3m).unwrap();
    assert_eq!(
        dec_3m.decode_packet(&[0b0000_0110], &mut out),
        Err(E::InvalidPacket)
    );

    // 2. Residue 0/1 with lookup type 1 and 2, verified against libvorbis reference values.
    let pkt = flat_pkt(false, &[0, 1]);

    for (res_type, single, lt, exp0, exp16) in [
        (0, false, 1, 0.652_456_2f32, -0.623_514_1f32),
        (1, false, 1, 0.787_764_0, -0.764_057_4),
        (0, true, 1, 0.652_456_2, -0.623_514_1),
        (0, false, 2, 0.652_456_2, -0.623_514_1),
    ] {
        let su = make_setup(res_type, single, lt, false, false, false, 1);
        let mut d = VorbisDecoder::from_headers(&ident, &comment, &su).unwrap();
        let mut pcm = Vec::new();
        assert_eq!(d.decode_packet(&pkt, &mut pcm), Ok(0));
        assert_eq!(d.decode_packet(&pkt, &mut pcm), Ok(32));
        assert_near(pcm[0], exp0, 1e-4);
        assert_near(pcm[16], exp16, 1e-4);
    }

    // 3. Ordered codebook + sequence_p = true + 1-entry classbook.
    let su_seq = make_setup(1, true, 1, true, true, false, 1);
    let seq_pkt = flat_pkt(false, &[1]);
    let mut d_seq = VorbisDecoder::from_headers(&ident, &comment, &su_seq).unwrap();
    let mut pcm_seq = Vec::new();
    assert_eq!(d_seq.decode_packet(&seq_pkt, &mut pcm_seq), Ok(0));
    assert_eq!(d_seq.decode_packet(&seq_pkt, &mut pcm_seq), Ok(32));
    assert_near(pcm_seq[0], 0.510_179_7, 1e-4);
    assert_near(pcm_seq[16], -3.264_827_5, 1e-4);

    // 4. Stereo coupled (Residue 2) with ch1 floor unused: ch1 must stay silent (Vorbis I §4.3.6).
    let ident_st = make_ident(2, 8_000, 6, 6);
    let su_st = make_setup(2, true, 1, false, false, true, 1);
    let c_pkt = flat_pkt(true, &[1]);
    let mut d_st = VorbisDecoder::from_headers(&ident_st, &comment, &su_st).unwrap();
    let mut pcm_st = Vec::new();
    assert_eq!(d_st.decode_packet(&c_pkt, &mut pcm_st), Ok(0));
    assert_eq!(d_st.decode_packet(&c_pkt, &mut pcm_st), Ok(32));
    assert_eq!(pcm_st.len(), 64);
    assert!(pcm_st.iter().step_by(2).any(|&s| s.abs() > 0.5));
    assert!(pcm_st.iter().skip(1).step_by(2).all(|&s| s == 0.0));
}

#[test]
fn decode_real_sine_vorbis_fixture() {
    let mut ogg = OggPacketReader::new(SINE_VORBIS_OGG);
    let mut packets = Vec::new();
    while let Some(pkt) = ogg.next_packet().unwrap() {
        packets.push(pkt.data);
    }
    assert_eq!(packets.len(), 15);

    let mut dec = VorbisDecoder::from_headers(&packets[0], &packets[1], &packets[2]).unwrap();
    assert_eq!(dec.sample_rate(), 22_050);
    assert_eq!(dec.channels(), 2);
    assert_eq!(dec.blocksize_0(), 2048);
    assert_eq!(dec.blocksize_1(), 2048);

    let mut pcm = Vec::new();
    let mut total_frames = 0usize;
    for (idx, pkt) in packets[3..].iter().enumerate() {
        let frames = dec.decode_packet(pkt, &mut pcm).unwrap();
        if idx == 0 {
            assert_eq!(frames, 0);
        } else {
            assert_eq!(frames, 1024);
        }
        total_frames += frames;
    }
    assert_eq!(total_frames, 11_264);
    assert_eq!(pcm.len(), 22_528);
    assert!(pcm.iter().all(|s| s.is_finite()));

    let rms = (pcm
        .iter()
        .map(|&s| f64::from(s) * f64::from(s))
        .sum::<f64>()
        / (pcm.len() as f64))
        .sqrt() as f32;
    assert_near(rms, 0.061_794, 1e-3);
    assert_near(pcm[0], 0.005_879_239, 1e-4);
    assert_near(pcm[1], 0.005_879_239, 1e-4);
    assert_near(pcm[2000], -0.025_797_436, 1e-4);
    assert_near(pcm[10_000], -0.088_527_486, 1e-4);
}

#[test]
fn floor1_clamping_wide_arithmetic_and_decoder_byte_budget() {
    const MAX_DIAG: i64 = render_point(i64::MIN, i64::MIN, i64::MAX, i64::MAX, i64::MAX);
    const MIN_DIAG: i64 = render_point(i64::MIN, i64::MAX, i64::MAX, i64::MIN, i64::MAX);
    assert_eq!(MAX_DIAG, i64::MAX);
    assert_eq!(MIN_DIAG, i64::MIN);
    assert_eq!(render_point(i64::MIN, i64::MAX, i64::MAX, i64::MIN, 0), -1);
    assert_eq!(render_point(i64::MIN, 0, i64::MIN + 1, i64::MAX, i64::MAX), i64::MAX);
    assert_eq!(render_point(i64::MIN, 0, i64::MIN + 1, i64::MIN, i64::MAX), i64::MIN);

    let mut line = [0.0f32; 4];
    render_line(0, i32::MIN, usize::MAX, i32::MAX, &mut line);
    assert!(line.iter().all(|&v| v == FLOOR1_FROMDB_INVERSE_TABLE[0]));
    render_line(0, i32::MAX, 2, i32::MIN, &mut line);
    assert_eq!(line[0], FLOOR1_FROMDB_INVERSE_TABLE[255]);
    assert_eq!(line[1], FLOOR1_FROMDB_INVERSE_TABLE[0]);

    let mut bw = LsbWriter::default();
    bw.write_all(&[(1, 5), (0, 4), (0, 3), (0, 2), (1, 8), (0, 2), (4, 4), (8, 4)]);
    let fl_bytes = bw.finish();
    let floor = Floor1::parse(&mut BitReader::new(&fl_bytes, 0), 1).unwrap();
    let synth = |y0: u32, y1: u32, y2: u32| {
        let mut y = [0u32; MAX_FLOOR1_VALUES];
        y[0] = y0;
        y[1] = y1;
        y[2] = y2;
        let mut spec = [1.0f32; 16];
        floor.synthesize_and_mul(&y, &mut spec);
        spec
    };
    assert_eq!(synth(999, 0, 0), synth(255, 0, 0));
    assert_eq!(synth(0, 0, 1000), synth(0, 0, 255));
    assert_eq!(synth(255, 255, 1000), synth(255, 255, 255));

    let ident = make_ident(1, 8_000, 6, 6);
    let comment = make_comment(b"", &[]);
    let setup = make_setup(0, true, 1, false, false, false, 1);
    let unbounded = VorbisDecoder::from_headers(&ident, &comment, &setup).unwrap();
    let sb = unbounded.scratch_bytes();
    assert!(sb > 1_000);
    assert!(matches!(
        VorbisDecoder::from_headers_with_limit(&ident, &comment, &setup, sb - 1),
        Err(error::AudioError::MemoryLimitExceeded { .. })
    ));
    let mut bounded = VorbisDecoder::from_headers_with_limit(&ident, &comment, &setup, sb).unwrap();
    let pkt = flat_pkt(false, &[0, 1]);
    let mut pcm = Vec::new();
    assert_eq!(bounded.decode_packet(&pkt, &mut pcm), Err(VorbisError::LimitExceeded));
    bounded.set_max_bytes(sb + 1);
    assert_eq!(bounded.decode_packet(&pkt, &mut pcm), Ok(0));
    assert!(bounded.scratch_bytes() >= sb + 1);
}
