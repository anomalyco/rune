#![forbid(unsafe_code)]

extern crate alloc;

#[path = "../src/aac/mod.rs"]
mod aac;

use alloc::format;
use alloc::vec::Vec;
use core::f64::consts::{PI, TAU};

use aac::codebooks::{Codebooks, NUM_CODEBOOKS, packed_table};
use aac::imdct::{
    Imdct, build_kbd_half, build_sine_half, cbrt_f64, exp2_quarter_f32, pow43_f32, sin_cos_f64,
    sqrt_f64,
};
use aac::{
    ADTS_HEADER_CRC_LEN, ADTS_HEADER_LEN, AacDecoder, AacError, AdtsFrame, AdtsFrameIter,
    AdtsHeader, AudioSpecificConfig, BitReader, MAX_CHANNELS, SAMPLE_RATES, SAMPLES_PER_FRAME,
    find_adts_sync,
};

const SILENCE_M4A: &[u8] = include_bytes!("../../rune/tests/fixtures/silence.m4a");

// FFmpeg-verified AAC-LC raw_data_block fixtures (44.1 kHz).
const PULSE_RAW: [u8; 14] = [
    0x81, 0x02, 0xaa, 0xbb, 0x01, 0x90, 0x01, 0x04, 0x20, 0x14, 0x00, 0x06, 0x43, 0x80,
];
// Reverse-direction TNS with nonzero coefficient at index 3 so disabling TNS fails parity.
const TNS_RAW: [u8; 10] = [0x01, 0x90, 0x02, 0x04, 0x20, 0x32, 0xf1, 0x16, 0xba, 0x9c];
const IS_MASK2_RAW: [u8; 9] = [0x21, 0x00, 0x56, 0x40, 0x84, 0x21, 0x91, 0xe1, 0x0e];
const CPE_RAW: [u8; 12] = [
    0x21, 0x10, 0x8f, 0x90, 0x22, 0x04, 0x21, 0x90, 0x21, 0xf0, 0x82, 0x3c,
];
const ESC_RAW: [u8; 8] = [0x01, 0x40, 0x00, 0xac, 0x21, 0xc2, 0xc5, 0x0e];
const WIN_START_RAW: [u8; 6] = [0x01, 0x68, 0x60, 0x84, 0x21, 0x0e];
const WIN_SHORT_RAW: [u8; 7] = [0x01, 0x68, 0x83, 0xfc, 0x48, 0x40, 0x07];
const WIN_STOP_RAW: [u8; 4] = [0x01, 0x68, 0xc0, 0x07];

const ASC_44K_MONO: [u8; 2] = [0x12, 0x08];
const ASC_44K_STEREO: [u8; 2] = [0x12, 0x10];
const ASC_SILENCE_SBR_ABSENT: [u8; 5] = [0x13, 0x88, 0x56, 0xe5, 0x00];

#[derive(Default)]
struct MsbWriter {
    buf: Vec<u8>,
    cur: u8,
    used: u8,
}

impl MsbWriter {
    fn write(&mut self, val: u32, bits: u32) {
        for shift in (0..bits).rev() {
            if ((val >> shift) & 1) != 0 {
                self.cur |= 1u8 << (7 - self.used);
            }
            self.used += 1;
            if self.used == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }
    }

    fn write_all(&mut self, fields: &[(u32, u32)]) {
        for &(val, bits) in fields {
            self.write(val, bits);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.used != 0 {
            self.buf.push(self.cur);
        }
        self.buf
    }
}

fn bits_to_bytes(fields: &[(u32, u32)]) -> Vec<u8> {
    let mut w = MsbWriter::default();
    w.write_all(fields);
    w.finish()
}

fn write_zero_ics(w: &mut MsbWriter) {
    // global_gain(8), res(1), ONLY_LONG(2), Sine(1), max_sfb=0(6), pred/pulse/tns/gain=0(4).
    let fields = [(160, 8), (0, 14)];
    w.write_all(&fields);
}

fn make_silence_sce() -> Vec<u8> {
    let mut w = MsbWriter::default();
    let head = [(0, 3), (0, 4)];
    w.write_all(&head);
    write_zero_ics(&mut w);
    w.write(7, 3);
    w.finish()
}

fn wrap_adts(payload: &[u8], sr_idx: u8, ch_cfg: u8, mpeg2: bool, crc: bool) -> Vec<u8> {
    let hlen = if crc {
        ADTS_HEADER_CRC_LEN
    } else {
        ADTS_HEADER_LEN
    };
    let flen = hlen + payload.len();
    let mut out = Vec::with_capacity(flen);
    let hdr = [
        0xff,
        0xf0 | (u8::from(mpeg2) << 3) | u8::from(!crc),
        (1u8 << 6) | ((sr_idx & 0x0f) << 2) | ((ch_cfg >> 2) & 0x01),
        ((ch_cfg & 0x03) << 6) | (((flen >> 11) & 0x03) as u8),
        ((flen >> 3) & 0xff) as u8,
        (((flen & 0x07) << 5) as u8) | 0x1f,
        0xfc,
    ];
    out.extend_from_slice(&hdr);
    if crc {
        let crc_bytes = [0x12u8, 0x34];
        out.extend_from_slice(&crc_bytes);
    }
    out.extend_from_slice(payload);
    out
}

fn assert_close_f32(actual: f32, expected: f32, tol: f32, label: &str) {
    let diff = actual - expected;
    let mag = if diff < 0.0 { -diff } else { diff };
    assert!(
        actual.is_finite() && mag <= tol,
        "{label}: actual={actual} expected={expected} diff={mag} tol={tol}"
    );
}

fn assert_close_f64(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = actual - expected;
    let mag = if diff < 0.0 { -diff } else { diff };
    assert!(
        actual.is_finite() && mag <= tol,
        "{label}: actual={actual} expected={expected} diff={mag} tol={tol}"
    );
}

fn assert_core_error<E: core::error::Error>(err: E) {
    let text = format!("{err}");
    assert!(!text.is_empty());
}

fn must_ok<T>(res: Result<T, AacError>, ctx: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{ctx}: unexpected error {err:?}"),
    }
}

fn read_be_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[test]
fn asc_parses_standard_explicit_and_sbr_absent_extension() {
    assert_eq!(MAX_CHANNELS, 6);
    assert_eq!(SAMPLES_PER_FRAME, 1024);

    let cfg = must_ok(AudioSpecificConfig::parse(&ASC_SILENCE_SBR_ABSENT), "asc");
    assert_eq!(
        (
            cfg.object_type,
            cfg.sample_rate,
            cfg.channels,
            cfg.frame_length,
            cfg.sbr_present
        ),
        (2, 22_050, 1, 1024, false)
    );

    for (idx, &rate) in SAMPLE_RATES.iter().enumerate() {
        let fields = [(2, 5), (idx as u32, 4), (2, 4), (0, 3)];
        let bytes = bits_to_bytes(&fields);
        let parsed = must_ok(AudioSpecificConfig::parse(&bytes), "rate asc");
        assert_eq!((parsed.sample_rate, parsed.channels), (rate, 2));
    }

    let exp_fields = [(2, 5), (0x0f, 4), (24_576, 24), (1, 4), (0, 3)];
    let exp_bytes = bits_to_bytes(&exp_fields);
    assert_eq!(
        must_ok(AudioSpecificConfig::parse(&exp_bytes), "exp").sample_rate,
        24_576
    );

    for ch in 1..=MAX_CHANNELS {
        let f = [
            (2, 5),
            (3, 4),
            (u32::from(ch), 4),
            (0, 1),
            (1, 1),
            (0x1234, 14),
            (1, 1),
            (0, 17),
        ];
        let bytes = bits_to_bytes(&f);
        let parsed = must_ok(AudioSpecificConfig::parse(&bytes), "ch asc");
        assert_eq!((parsed.sample_rate, parsed.channels), (48_000, ch));
    }
}

#[test]
fn asc_rejects_sbr_ps_960_pce_and_malformed() {
    let empty: [u8; 0] = [];
    let one = [0x12u8];
    let trunc_sbr = [0x13u8, 0x88, 0x56, 0xe5];
    let sbr_on = [0x13u8, 0x88, 0x56, 0xe5, 0x80];
    let aot0 = [0x01u8, 0x88];
    let aot1 = [0x09u8, 0x88];
    let aot5 = [0x29u8, 0x88];
    let ch0 = [0x12u8, 0x00];
    let ch7 = [0x12u8, 0x38];
    let ch8 = [0x12u8, 0x40];
    let fl960 = [0x12u8, 0x0c];
    let ef3 = [0x12u8, 0x09, 0x80];
    let ps_only = [0x13u8, 0x88, 0xa9, 0x10];
    let ps_off = [0x13u8, 0x88, 0xa9, 0x00];
    assert_eq!(
        must_ok(AudioSpecificConfig::parse(&ps_off), "ps off").sample_rate,
        22_050
    );
    let cases: [(&[u8], AacError); 13] = [
        (&empty, AacError::UnexpectedEof),
        (&one, AacError::UnexpectedEof),
        (&trunc_sbr, AacError::UnexpectedEof),
        (&sbr_on, AacError::UnsupportedFormat),
        (&ps_only, AacError::UnsupportedFormat),
        (&aot0, AacError::InvalidHeader),
        (&aot1, AacError::UnsupportedFormat),
        (&aot5, AacError::UnsupportedFormat),
        (&ch0, AacError::UnsupportedFormat),
        (&ch7, AacError::UnsupportedFormat),
        (&ch8, AacError::InvalidHeader),
        (&fl960, AacError::UnsupportedFormat),
        (&ef3, AacError::UnsupportedFormat),
    ];
    for (bytes, want) in cases {
        assert_eq!(AudioSpecificConfig::parse(bytes), Err(want));
    }

    let ps_f = [(0x1388, 16), (0x2b7, 11), (29, 5), (0, 8)];
    let ps2_f = [
        (0x1388, 16),
        (0x2b7, 11),
        (5, 5),
        (0, 1),
        (0x548, 11),
        (1, 1),
    ];
    let eld_f = [(31, 5), (7, 6)];
    let sr13_f = [(2, 5), (13, 4), (1, 4), (0, 3)];
    let sr0_f = [(2, 5), (15, 4), (0, 24), (1, 4), (0, 3)];
    let ps_b = bits_to_bytes(&ps_f);
    let ps2_b = bits_to_bytes(&ps2_f);
    let eld_b = bits_to_bytes(&eld_f);
    let sr13_b = bits_to_bytes(&sr13_f);
    let sr0_b = bits_to_bytes(&sr0_f);
    let ext_cases: [(&[u8], AacError); 5] = [
        (&ps_b, AacError::UnsupportedFormat),
        (&ps2_b, AacError::UnsupportedFormat),
        (&eld_b, AacError::UnsupportedFormat),
        (&sr13_b, AacError::InvalidHeader),
        (&sr0_b, AacError::InvalidHeader),
    ];
    for (bytes, want) in ext_cases {
        assert_eq!(AudioSpecificConfig::parse(bytes), Err(want));
    }
}

#[test]
fn adts_parsing_resync_and_error_cases() {
    let payload = make_silence_sce();
    let f_mp4 = wrap_adts(&payload, 4, 1, false, false);
    let f_mp2 = wrap_adts(&payload, 3, 2, true, true);

    let h1 = must_ok(AdtsHeader::parse(&f_mp4), "mp4 adts");
    assert_eq!(
        (
            h1.mpeg2,
            h1.has_crc,
            h1.object_type,
            h1.sample_rate,
            h1.channel_config
        ),
        (false, false, 2, 44_100, 1)
    );
    assert_eq!(
        (
            h1.channels(),
            h1.header_len as usize,
            h1.payload_len(),
            h1.buffer_fullness,
            h1.raw_data_blocks
        ),
        (Some(1), ADTS_HEADER_LEN, payload.len(), 0x7ff, 1)
    );
    assert_eq!(h1.frame_len as usize, ADTS_HEADER_LEN + payload.len());

    let h2 = must_ok(AdtsHeader::parse(&f_mp2), "mp2 crc adts");
    assert!(h2.mpeg2 && h2.has_crc);
    assert_eq!(
        (h2.sample_rate, h2.channels(), h2.header_len as usize),
        (48_000, Some(2), ADTS_HEADER_CRC_LEN)
    );
    assert_eq!(h2.payload_len(), payload.len());

    let prefix = [0x00u8, 0x11, 0xff, 0x00, 0x42];
    let mut stream = Vec::new();
    stream.extend_from_slice(&prefix);
    let off1 = stream.len();
    stream.extend_from_slice(&f_mp4);
    let off2 = stream.len();
    stream.extend_from_slice(&f_mp2);
    stream.extend_from_slice(&f_mp4[..f_mp4.len() - 1]);

    assert_eq!(find_adts_sync(&stream), Some(off1));
    let frames: Vec<AdtsFrame<'_>> = AdtsFrameIter::new(&stream).collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        (frames[0].offset, frames[0].header, frames[0].payload),
        (off1, h1, payload.as_slice())
    );
    assert_eq!(
        (frames[1].offset, frames[1].header, frames[1].payload),
        (off2, h2, payload.as_slice())
    );

    let short = [0xffu8, 0xf1, 0x50];
    let bad_sync = [0x00u8, 0xf1, 0x50, 0x40, 0x01, 0x00, 0xfc];
    let bad_layer = [0xffu8, 0xf3, 0x50, 0x40, 0x01, 0x00, 0xfc];
    let bad_sr = [0xffu8, 0xf1, 0x7c, 0x40, 0x01, 0x00, 0xfc];
    let bad_len = [0xffu8, 0xf1, 0x50, 0x40, 0x00, 0xc0, 0xfc];
    let trunc_crc = [0xffu8, 0xf0, 0x50, 0x40, 0x01, 0xbf, 0xfc];
    let trunc_crc2 = [0xffu8, 0xf0, 0x50, 0x40, 0x03, 0xff, 0xfd, 0x00, 0x00];
    let bad_cases: [(&[u8], AacError); 7] = [
        (&short, AacError::UnexpectedEof),
        (&trunc_crc, AacError::UnexpectedEof),
        (&trunc_crc2, AacError::UnexpectedEof),
        (&bad_sync, AacError::InvalidSync),
        (&bad_layer, AacError::InvalidHeader),
        (&bad_sr, AacError::InvalidHeader),
        (&bad_len, AacError::InvalidHeader),
    ];
    for (bytes, want) in bad_cases {
        assert_eq!(AdtsHeader::parse(bytes), Err(want));
    }
    assert_eq!(find_adts_sync(&bad_sync), None);
    assert_eq!(find_adts_sync(&trunc_crc), None);

    let pce_adts = wrap_adts(&payload, 4, 0, false, false);
    let ch8_adts = wrap_adts(&payload, 4, 7, false, false);
    assert_eq!(
        must_ok(AdtsHeader::parse(&pce_adts), "pce").channels(),
        None
    );
    assert_eq!(
        must_ok(AdtsHeader::parse(&ch8_adts), "8ch").channels(),
        Some(8)
    );

    let all_errors = [
        AacError::UnexpectedEof,
        AacError::InvalidSync,
        AacError::InvalidHeader,
        AacError::InvalidData,
        AacError::UnsupportedFormat,
        AacError::OutOfMemory,
    ];
    for err in all_errors {
        assert_core_error(err);
    }
}

#[test]
fn decodes_silence_m4a_fixture_all_23_frames() {
    assert_eq!(&SILENCE_M4A[489..493], b"esds");
    assert_eq!(&SILENCE_M4A[603..607], b"stsz");
    assert_eq!(&SILENCE_M4A[715..719], b"stco");
    let asc = &SILENCE_M4A[528..533];
    assert_eq!(asc, &ASC_SILENCE_SBR_ABSENT);

    let count = read_be_u32(SILENCE_M4A, 615) as usize;
    assert_eq!(count, 23);
    let mut offset = read_be_u32(SILENCE_M4A, 727) as usize;

    let mut dec = must_ok(AacDecoder::from_asc(asc), "silence dec");
    assert_eq!((dec.sample_rate(), dec.channels()), (22_050, 1));
    let mut out = Vec::new();
    for i in 0..count {
        let size = read_be_u32(SILENCE_M4A, 619 + i * 4) as usize;
        let pkt = &SILENCE_M4A[offset..offset + size];
        offset += size;
        assert_eq!(
            must_ok(dec.decode_frame(pkt, &mut out), "frame"),
            SAMPLES_PER_FRAME
        );
    }
    assert_eq!(
        (offset, out.len()),
        (SILENCE_M4A.len(), 23 * SAMPLES_PER_FRAME)
    );
    assert!(out.iter().all(|&s| s == 0.0));
}

#[test]
fn matches_ffmpeg_parity_on_pulse_tns_cpe_esc_and_windows() {
    let mut dec_p = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "pulse");
    let mut out_p = Vec::new();
    assert_eq!(
        must_ok(dec_p.decode_frame(&PULSE_RAW, &mut out_p), "p"),
        1024
    );
    assert_close_f32(out_p[0], 0.003_441_03, 1e-5, "pulse[0]");
    assert_close_f32(out_p[1], 0.010_307_20, 1e-5, "pulse[1]");
    assert_close_f32(out_p[2], 0.017_152_15, 1e-5, "pulse[2]");
    assert_close_f32(out_p[512], -0.003_446_31, 1e-5, "pulse[512]");

    let pulse_crc = wrap_adts(&PULSE_RAW, 4, 1, false, true);
    let mut dec_adts = AacDecoder::new_adts();
    assert_eq!((dec_adts.sample_rate(), dec_adts.channels()), (0, 0));
    dec_adts.reset();
    let mut out_adts = Vec::new();
    assert_eq!(
        must_ok(dec_adts.decode_frame(&pulse_crc, &mut out_adts), "crc"),
        1024
    );
    assert_eq!((dec_adts.sample_rate(), dec_adts.channels()), (44_100, 1));
    assert_eq!(out_adts, out_p);

    let mut dec_t = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "tns");
    let mut out_t = Vec::new();
    assert_eq!(must_ok(dec_t.decode_frame(&TNS_RAW, &mut out_t), "t"), 1024);
    assert_close_f32(out_t[0], 0.000_478_86, 1e-5, "tns[0]");
    assert_close_f32(out_t[1], 0.001_447_90, 1e-5, "tns[1]");
    assert_close_f32(out_t[512], 0.005_265_03, 1e-5, "tns[512]");

    let mut dec_is = must_ok(AacDecoder::from_asc(&ASC_44K_STEREO), "is2");
    let mut out_is = Vec::new();
    assert_eq!(
        must_ok(dec_is.decode_frame(&IS_MASK2_RAW, &mut out_is), "is"),
        1024
    );
    assert_close_f32(out_is[0], 0.000_541_93, 1e-5, "is[0]");
    assert_close_f32(out_is[512], 0.146_446_03, 1e-5, "is[512]");
    for pair in out_is.chunks_exact(2) {
        assert_close_f32(pair[0] + pair[1], 0.0, 1e-6, "is opp");
    }

    let mut dec_c = must_ok(AacDecoder::from_asc(&ASC_44K_STEREO), "cpe");
    let mut out_c = Vec::new();
    assert_eq!(must_ok(dec_c.decode_frame(&CPE_RAW, &mut out_c), "c"), 1024);
    assert_eq!(out_c.len(), 2048);
    assert_close_f32(out_c[0], 0.000_538_59, 1e-5, "cpe[0]");
    assert_close_f32(out_c[1], 0.000_545_27, 1e-5, "cpe[1]");
    assert_close_f32(out_c[1024], -0.004_884_80, 1e-5, "cpe[1024]");
    assert_close_f32(out_c[1025], 0.003_799_28, 1e-5, "cpe[1025]");

    let mut dec_e = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "esc");
    let mut out_e = Vec::new();
    assert_eq!(must_ok(dec_e.decode_frame(&ESC_RAW, &mut out_e), "e"), 1024);
    assert_close_f32(out_e[0], -0.000_065_25, 1e-5, "esc[0]");
    assert_close_f32(out_e[3], -0.000_454_63, 1e-5, "esc[3]");

    let mut dec_w = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "win");
    let mut out_w = Vec::new();
    for pkt in [&WIN_START_RAW[..], &WIN_SHORT_RAW[..], &WIN_STOP_RAW[..]] {
        assert_eq!(must_ok(dec_w.decode_frame(pkt, &mut out_w), "w"), 1024);
    }
    assert_close_f32(out_w[512], -0.000_016_96, 1e-5, "win[512]");
    assert_close_f32(out_w[1524], -0.011_373_47, 1e-5, "win[1524]");
    assert_close_f32(out_w[2148], 0.0, 1e-7, "win[2148]");
}

#[test]
fn multi_rdb_adts_atomicity_and_reset() {
    let silence = make_silence_sce();
    let mut two_rdb = Vec::new();
    two_rdb.extend_from_slice(&PULSE_RAW);
    two_rdb.extend_from_slice(&silence);
    let mut adts2 = wrap_adts(&two_rdb, 4, 1, false, false);
    adts2[6] |= 0x01; // raw_data_blocks = 2

    let mut dec2 = AacDecoder::new_adts();
    let mut out2 = Vec::new();
    assert_eq!(must_ok(dec2.decode_frame(&adts2, &mut out2), "2-rdb"), 2048);

    let mut ref_dec = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "ref");
    let mut ref_out = Vec::new();
    assert_eq!(
        must_ok(ref_dec.decode_frame(&PULSE_RAW, &mut ref_out), "r0"),
        1024
    );
    assert_eq!(
        must_ok(ref_dec.decode_frame(&silence, &mut ref_out), "r1"),
        1024
    );
    assert_eq!(out2, ref_out);
    assert!(ref_out[1024..].iter().any(|&s| s != 0.0));

    let mut primed = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "primed");
    let mut scratch = Vec::new();
    assert_eq!(
        must_ok(primed.decode_frame(&PULSE_RAW, &mut scratch), "prime"),
        1024
    );
    let sentinel = [0.25f32, -0.5f32];
    let mut guarded = sentinel.to_vec();

    let empty: [u8; 0] = [];
    let cce = [0x40u8];
    let pce = [0xa0u8];
    let errs: [(&[u8], AacError); 4] = [
        (&empty, AacError::UnexpectedEof),
        (&cce, AacError::UnsupportedFormat),
        (&pce, AacError::UnsupportedFormat),
        (&CPE_RAW, AacError::InvalidData),
    ];
    for (pkt, want) in errs {
        assert_eq!(primed.decode_frame(pkt, &mut guarded), Err(want));
    }
    assert_eq!(guarded.as_slice(), &sentinel);

    let mut tail = Vec::new();
    assert_eq!(
        must_ok(primed.decode_frame(&silence, &mut tail), "tail"),
        1024
    );
    assert_eq!(tail.as_slice(), &ref_out[1024..]);

    primed.reset();
    let mut post = Vec::new();
    assert_eq!(
        must_ok(primed.decode_frame(&silence, &mut post), "reset"),
        1024
    );
    assert!(post.iter().all(|&s| s == 0.0));

    let rate48 = wrap_adts(&silence, 3, 1, false, false);
    assert_eq!(
        dec2.decode_frame(&rate48, &mut guarded),
        Err(AacError::UnsupportedFormat)
    );
    assert_eq!((dec2.sample_rate(), dec2.channels()), (44_100, 1));
    assert_eq!(guarded.as_slice(), &sentinel);
}

#[test]
fn rejects_invalid_tools_and_adts_mismatches() {
    let mut dec = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "err");
    let mut out = Vec::new();

    let pred_f = [(0, 7), (160, 8), (0, 10), (1, 1)];
    let gain_f = [(0, 7), (160, 8), (0, 13), (1, 1)];
    let res_f = [(0, 7), (160, 8), (0, 4), (1, 6), (0, 1), (12, 4), (1, 5)];
    let sp_f = [(0, 7), (160, 8), (0, 1), (2, 2), (0, 12), (1, 1)];
    let pred_b = bits_to_bytes(&pred_f);
    let gain_b = bits_to_bytes(&gain_f);
    let res_b = bits_to_bytes(&res_f);
    let sp_b = bits_to_bytes(&sp_f);
    let cases: [(&[u8], AacError); 4] = [
        (&pred_b, AacError::UnsupportedFormat),
        (&gain_b, AacError::UnsupportedFormat),
        (&res_b, AacError::InvalidData),
        (&sp_b, AacError::InvalidData),
    ];
    for (pkt, want) in cases {
        assert_eq!(dec.decode_frame(pkt, &mut out), Err(want));
    }
    assert!(out.is_empty());

    let silence = make_silence_sce();
    let mut bad_prof = wrap_adts(&silence, 4, 1, false, false);
    bad_prof[2] &= 0x3f;
    let mut adts_dec = AacDecoder::new_adts();
    let r_prof = adts_dec.decode_frame(&bad_prof, &mut out);
    assert_eq!(r_prof, Err(AacError::UnsupportedFormat));
    assert_eq!(adts_dec.sample_rate(), 0);
    let good = wrap_adts(&silence, 4, 1, false, false);
    let r_trunc = adts_dec.decode_frame(&good[..good.len() - 1], &mut out);
    assert_eq!(r_trunc, Err(AacError::UnexpectedEof));
}

#[test]
fn decodes_pns_deterministically_and_six_channel_layout() {
    let mut w = MsbWriter::default();
    let cpe_head = [(1, 3), (0, 4), (1, 1), (0, 4), (1, 6), (0, 1), (2, 2)];
    w.write_all(&cpe_head);
    for _ in 0..2 {
        let ch_f = [(160, 8), (13, 4), (1, 5), (256, 9), (0, 3)];
        w.write_all(&ch_f);
    }
    w.write(7, 3);
    let pns = w.finish();

    let mut d1 = must_ok(AacDecoder::from_asc(&ASC_44K_STEREO), "pns");
    let mut o1 = Vec::new();
    let mut o2 = Vec::new();
    assert_eq!(must_ok(d1.decode_frame(&pns, &mut o1), "pns a"), 1024);
    assert!(o1.iter().all(|s| s.is_finite()) && o1.iter().any(|&s| s != 0.0));
    for pair in o1.chunks_exact(2) {
        assert_close_f32(pair[0], pair[1], 1e-7, "pns corr");
    }
    d1.reset();
    assert_eq!(must_ok(d1.decode_frame(&pns, &mut o2), "pns b"), 1024);
    assert_eq!(o1, o2);

    let asc_51 = [0x11u8, 0xb0];
    let mut d51 = must_ok(AacDecoder::from_asc(&asc_51), "5.1");
    assert_eq!(d51.channels(), 6);
    let mut w51 = MsbWriter::default();
    let sce_h = [(0, 3), (0, 4)];
    w51.write_all(&sce_h);
    write_zero_ics(&mut w51);
    for tag in 0..2u32 {
        let cpe_h = [(1, 3), (tag, 4), (0, 1)];
        w51.write_all(&cpe_h);
        write_zero_ics(&mut w51);
        write_zero_ics(&mut w51);
    }
    let lfe_h = [(3, 3), (0, 4)];
    w51.write_all(&lfe_h);
    write_zero_ics(&mut w51);
    w51.write(7, 3);
    let frame_51 = w51.finish();
    let mut out_51 = Vec::new();
    assert_eq!(
        must_ok(d51.decode_frame(&frame_51, &mut out_51), "5.1"),
        1024
    );
    assert_eq!(out_51.len(), 6 * SAMPLES_PER_FRAME);

    // Reject swapped center/LFE, altered instance tag, and swapped CPE tags on subsequent frames.
    let build_elems = |elems: &[(u32, u32)]| -> Vec<u8> {
        let mut bw = MsbWriter::default();
        for &(id, tag) in elems {
            let hdr = [(id, 3), (tag, 4)];
            bw.write_all(&hdr);
            if id == 1 {
                bw.write(0, 1);
                write_zero_ics(&mut bw);
            }
            write_zero_ics(&mut bw);
        }
        bw.write(7, 3);
        bw.finish()
    };
    let swap_lfe = [(3, 0), (1, 0), (1, 1), (0, 0)];
    let bad_tag = [(0, 1), (1, 0), (1, 1), (3, 0)];
    let swap_cpe = [(0, 0), (1, 1), (1, 0), (3, 0)];
    let swap_lfe_b = build_elems(&swap_lfe);
    let bad_tag_b = build_elems(&bad_tag);
    let swap_cpe_b = build_elems(&swap_cpe);
    let bad_51: [&[u8]; 3] = [&swap_lfe_b, &bad_tag_b, &swap_cpe_b];
    for pkt in bad_51 {
        assert_eq!(
            d51.decode_frame(pkt, &mut out_51),
            Err(AacError::InvalidData)
        );
    }
    assert_eq!(out_51.len(), 6 * SAMPLES_PER_FRAME);

    // Reject two SCEs for stereo and LFE for mono.
    let mut d_st = must_ok(AacDecoder::from_asc(&ASC_44K_STEREO), "st");
    let two_sce = [(0, 0), (0, 1)];
    let two_sce_b = build_elems(&two_sce);
    assert_eq!(
        d_st.decode_frame(&two_sce_b, &mut out_51),
        Err(AacError::InvalidData)
    );
    let mut d_mo = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "mo");
    let one_lfe = [(3, 0)];
    let one_lfe_b = build_elems(&one_lfe);
    assert_eq!(
        d_mo.decode_frame(&one_lfe_b, &mut out_51),
        Err(AacError::InvalidData)
    );
}

#[test]
fn roundtrips_all_12_huffman_codebooks_and_verifies_dsp_math() {
    let cb = must_ok(Codebooks::build(), "codebooks");
    for tree in 0..NUM_CODEBOOKS {
        for (sym, &entry) in packed_table(tree).iter().enumerate() {
            let fields = [(entry & 0x000f_ffff, entry >> 20)];
            let bytes = bits_to_bytes(&fields);
            let mut br = BitReader::new(&bytes);
            let decoded = must_ok(cb.decode_symbol(tree, &mut br), "huff");
            assert_eq!(usize::from(decoded), sym);
        }
    }

    for (n, alpha) in [(1024usize, 4.0f64), (128usize, 6.0f64)] {
        let sine = must_ok(build_sine_half(n), "sine");
        let kbd = must_ok(build_kbd_half(n, alpha), "kbd");
        for i in 0..n {
            let sp = sine[i] * sine[i] + sine[n - 1 - i] * sine[n - 1 - i];
            let kp = kbd[i] * kbd[i] + kbd[n - 1 - i] * kbd[n - 1 - i];
            assert_close_f32(sp, 1.0, 1e-6, "sine pb");
            assert_close_f32(kp, 1.0, 1e-6, "kbd pb");
        }
    }

    let (s, c) = sin_cos_f64(PI / 6.0);
    assert_close_f64(s, 0.5, 1e-14, "sin(pi/6)");
    assert_close_f64(c, sqrt_f64(3.0) * 0.5, 1e-14, "cos(pi/6)");
    assert_close_f64(cbrt_f64(-27.0), -3.0, 1e-14, "cbrt(-27)");
    assert_close_f32(pow43_f32(8), 16.0, 1e-6, "pow43(8)");
    assert_close_f32(pow43_f32(8191), 165_113.5, 1e-1, "pow43(8191)");
    assert_close_f32(exp2_quarter_f32(-8), 0.25, 1e-7, "exp2(-2)");
    assert_close_f32(exp2_quarter_f32(4), 2.0, 1e-7, "exp2(1)");
    assert_eq!(sqrt_f64(-1.0), 0.0);
    assert!(sqrt_f64(f64::from_bits(1)) > 0.0);
    assert!(cbrt_f64(f64::from_bits(1)) > 0.0);
    assert_close_f64(
        cbrt_f64(f64::MAX) / 1e102,
        5.643_803_094_122_362,
        1e-13,
        "cbrt max",
    );
    assert_close_f64(
        cbrt_f64(-f64::MAX) / 1e102,
        -5.643_803_094_122_362,
        1e-13,
        "cbrt -max",
    );
    assert_eq!(exp2_quarter_f32(-600), 0.0);
    for k in -599..=-596 {
        assert_eq!(exp2_quarter_f32(k).to_bits(), 1);
    }
    assert!(exp2_quarter_f32(512).is_infinite());

    let mut imdct = must_ok(Imdct::build(256), "imdct 256");
    let mut spec = [0.0f32; 128];
    spec[5] = 1.5;
    let mut out = [0.0f32; 256];
    let scale = 2.0 / 256.0;
    imdct.transform(&spec, &mut out, scale);
    for (i, &sample) in out.iter().enumerate() {
        let angle = (TAU / 256.0) * ((i as f64) + 64.5) * 5.5;
        let expected = (1.5 * sin_cos_f64(angle).1 * scale) as f32;
        assert_close_f32(sample, expected, 1e-6, "imdct 256");
    }
    assert_eq!(Imdct::build(12).err(), Some(AacError::InvalidData));
}

#[test]
fn rejects_out_of_range_or_special_band_pulses_and_reports_scratch_bytes() {
    let mono = AacDecoder::scratch_bytes(1);
    assert!(mono > 80_000);
    assert!(AacDecoder::scratch_bytes(2) > mono);
    assert!(AacDecoder::scratch_bytes(u8::MAX) >= AacDecoder::scratch_bytes(MAX_CHANNELS));

    let make_pulse = |sections: &[(u32, u32)], start_sfb: u32, offsets: &[u32]| -> Vec<u8> {
        let max_sfb: u32 = sections.iter().map(|&(_, len)| len).sum();
        let mut w = MsbWriter::default();
        w.write_all(&[
            (0, 3),
            (0, 4),
            (160, 8),
            (0, 1),
            (0, 2),
            (0, 1),
            (max_sfb, 6),
            (0, 1),
        ]);
        for &(hcb, len) in sections {
            w.write_all(&[(hcb, 4), (len, 5)]);
        }
        let mut noise_pcm = true;
        for &(hcb, len) in sections {
            if hcb == 0 {
                continue;
            }
            for _ in 0..len {
                if hcb == 13 && noise_pcm {
                    noise_pcm = false;
                    w.write(256, 9);
                } else {
                    w.write(0, 1);
                }
            }
        }
        w.write_all(&[(1, 1), ((offsets.len() - 1) as u32, 2), (start_sfb, 6)]);
        for &off in offsets {
            w.write_all(&[(off, 5), (1, 4)]);
        }
        w.write_all(&[(0, 1), (0, 1), (7, 3)]);
        w.finish()
    };

    let cases = [
        make_pulse(&[], 0, &[0]),              // max_sfb == 0
        make_pulse(&[(1, 1)], 1, &[0]),        // start_sfb == max_sfb
        make_pulse(&[(1, 1)], 0, &[4]),        // pos == bands[1] (4 at 44.1 kHz)
        make_pulse(&[(1, 1)], 0, &[2, 2]),     // cumulative pos == bands[1]
        make_pulse(&[(13, 1)], 0, &[0]),       // NOISE_HCB
        make_pulse(&[(1, 1), (13, 1)], 0, &[4]), // crosses into NOISE_HCB band
        make_pulse(&[(14, 1)], 0, &[0]),       // INTENSITY_HCB2
        make_pulse(&[(15, 1)], 0, &[0]),       // INTENSITY_HCB
    ];
    let mut dec = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "aac");
    let mut out = Vec::new();
    for pkt in &cases {
        assert_eq!(dec.decode_frame(pkt, &mut out), Err(AacError::InvalidData));
        assert!(out.is_empty());
    }
}

#[test]
fn cached_and_dynamic_imdct_and_cloned_decoders_match_and_stay_isolated() {
    for n in [16usize, 64, 256, 2048] {
        let mut plan = must_ok(Imdct::build(n), "imdct");
        let mut spec = alloc::vec![0.0f32; n / 2];
        spec[3] = 1.25;
        let mut out = alloc::vec![0.0f32; n];
        let scale = 2.0 / (n as f64);
        plan.transform(&spec, &mut out, scale);
        for (i, &sample) in out.iter().enumerate() {
            let angle = (TAU / (n as f64)) * ((i as f64) + 0.5 + (n as f64) * 0.25) * 3.5;
            let expected = (1.25 * sin_cos_f64(angle).1 * scale) as f32;
            assert_close_f32(sample, expected, 1e-6, "imdct size parity");
        }
        let mut cloned = plan.clone();
        let mut out_clone = alloc::vec![0.0f32; n];
        cloned.transform(&spec, &mut out_clone, scale);
        assert_eq!(out, out_clone);
    }
    for bad in [0usize, 8, 12, 48, 16_384] {
        assert_eq!(Imdct::build(bad).err(), Some(AacError::InvalidData));
    }

    let cb_a = must_ok(Codebooks::build(), "cb a");
    let cb_b = cb_a.clone();
    let mut br_a = BitReader::new(&[0x00, 0x00, 0x00, 0x00]);
    let mut br_b = BitReader::new(&[0x00, 0x00, 0x00, 0x00]);
    assert_eq!(
        must_ok(cb_a.decode_symbol(0, &mut br_a), "sym a"),
        must_ok(cb_b.decode_symbol(0, &mut br_b), "sym b"),
    );

    let frames: [&[u8]; 4] = [&TNS_RAW, &WIN_START_RAW, &WIN_SHORT_RAW, &WIN_STOP_RAW];
    let mut dec_a = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "dec a");
    let mut dec_b = must_ok(AacDecoder::from_asc(&ASC_44K_MONO), "dec b");
    let mut dec_c = dec_a.clone();
    let (mut out_a, mut out_b, mut out_c) = (Vec::new(), Vec::new(), Vec::new());
    for pkt in frames {
        assert_eq!(must_ok(dec_a.decode_frame(pkt, &mut out_a), "a"), 1024);
        assert_eq!(must_ok(dec_b.decode_frame(pkt, &mut out_b), "b"), 1024);
        assert_eq!(must_ok(dec_c.decode_frame(pkt, &mut out_c), "c"), 1024);
    }
    assert_eq!(out_a, out_b);
    assert_eq!(out_a, out_c);
}
