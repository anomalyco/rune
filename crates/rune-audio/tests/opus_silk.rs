#![forbid(unsafe_code)]

#[allow(dead_code)]
#[path = "../src/opus/range.rs"]
mod range;

#[path = "../src/opus/silk/mod.rs"]
mod silk;

use core::error::Error;

use range::RangeDecoder;
use silk::{SilkBandwidth, SilkDecoder, SilkError, SilkFrameInfo};

const SINE_OPUS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-opus.ogg");

// Real libopus-encoded RFC 6716 §4.2 SILK frame payloads (TOC byte stripped).
const NB10M_0: [u8; 12] = [
    0x82, 0x88, 0x6f, 0x08, 0xf4, 0x92, 0x4e, 0x30, 0xaf, 0x32, 0x70, 0x90,
];
const NB10M_1: [u8; 11] = [
    0xa5, 0xd5, 0x39, 0x93, 0x59, 0x55, 0x36, 0x15, 0xbe, 0xfd, 0x30,
];
const MB10M_0: [u8; 17] = [
    0x82, 0x01, 0x6c, 0x59, 0x4a, 0xb8, 0xd4, 0xdc, 0x2c, 0x47, 0xa0, 0x57, 0x2d, 0x2c, 0x82, 0xac,
    0xa5,
];
const MB10M_1: [u8; 23] = [
    0xa1, 0xfa, 0x06, 0x25, 0xab, 0x70, 0x56, 0x20, 0xdf, 0x7d, 0x55, 0x03, 0x92, 0x9c, 0xb6, 0xa1,
    0x16, 0xde, 0x60, 0xbf, 0xa1, 0x6c, 0x74,
];
const WB20M_0: [u8; 73] = [
    0x81, 0xa7, 0x5d, 0x6c, 0x9e, 0x99, 0xac, 0x00, 0x00, 0x06, 0x7e, 0x56, 0x39, 0xf7, 0x3b, 0x4a,
    0x70, 0x2f, 0xed, 0xff, 0x19, 0x9c, 0x54, 0xe0, 0x06, 0xb6, 0xb0, 0xfd, 0x03, 0xf9, 0x4d, 0x55,
    0xe5, 0x7b, 0x8d, 0xf0, 0x4a, 0x47, 0x9e, 0x14, 0xd6, 0x5f, 0xa1, 0x83, 0x7d, 0x54, 0x65, 0x41,
    0x67, 0x82, 0x7d, 0xc6, 0x54, 0x94, 0x09, 0x26, 0x83, 0x32, 0x07, 0xd7, 0x3f, 0xe2, 0xc6, 0xfe,
    0x1b, 0xf8, 0x35, 0xc7, 0xf8, 0xa7, 0x15, 0x84, 0x4d,
];
const WB20M_1: [u8; 41] = [
    0x9f, 0x66, 0xd7, 0xac, 0x98, 0x85, 0x03, 0x57, 0x20, 0x27, 0x87, 0xac, 0x33, 0xfc, 0x6e, 0xdd,
    0x31, 0x3b, 0x61, 0xf6, 0x60, 0x66, 0x4f, 0x1e, 0x9d, 0x0f, 0xad, 0x4b, 0x3b, 0xce, 0xd0, 0x95,
    0x76, 0x05, 0xda, 0xa8, 0x72, 0x50, 0x4a, 0x76, 0x80,
];
const WB40M_0: [u8; 119] = [
    0xc0, 0xd3, 0xae, 0xb6, 0x4f, 0x4f, 0x03, 0x00, 0x00, 0x03, 0x3f, 0x90, 0x79, 0xec, 0x61, 0x05,
    0xc0, 0x55, 0xf0, 0x02, 0x68, 0x74, 0xf2, 0xe1, 0x68, 0xe3, 0x1d, 0x6b, 0x3a, 0x90, 0x72, 0x87,
    0x04, 0x5d, 0x48, 0x75, 0xc7, 0xbd, 0xe6, 0xf2, 0xe9, 0xd2, 0x91, 0x39, 0xfa, 0xdc, 0xb2, 0x72,
    0x71, 0xb5, 0xd8, 0x54, 0x7f, 0x25, 0xa7, 0xe3, 0x76, 0xdf, 0x7b, 0xcd, 0x32, 0xf3, 0xba, 0x37,
    0x3c, 0x62, 0x10, 0xe8, 0x66, 0xa9, 0x08, 0xd7, 0xb9, 0x04, 0xe6, 0xbf, 0x30, 0x0b, 0xac, 0x0d,
    0x96, 0x0c, 0x0a, 0x07, 0x00, 0xbd, 0xb7, 0xb8, 0x48, 0x5a, 0x9d, 0x6a, 0xe2, 0x90, 0x30, 0x1e,
    0x8a, 0x3e, 0xe3, 0xc3, 0x61, 0x02, 0xe0, 0x96, 0xbc, 0x54, 0xcb, 0xe9, 0x8b, 0x7b, 0x8d, 0xb9,
    0x81, 0xe3, 0x58, 0x19, 0x11, 0x10, 0x40,
];
const WB60M_0: [u8; 165] = [
    0xe0, 0x69, 0xd7, 0x5b, 0x27, 0xa8, 0x99, 0x00, 0x00, 0x01, 0x9f, 0xf8, 0x3e, 0x4e, 0x16, 0xeb,
    0x41, 0x00, 0xe1, 0xc1, 0xe2, 0xb2, 0x57, 0x0f, 0xbb, 0xa8, 0x9f, 0xc7, 0xfd, 0xc2, 0xbf, 0x83,
    0xb0, 0x15, 0x2e, 0xee, 0xe4, 0x7d, 0x6b, 0xea, 0x3d, 0x17, 0x09, 0x43, 0xa6, 0x6d, 0x98, 0x71,
    0xe4, 0xe9, 0x39, 0x4c, 0x89, 0x39, 0xc1, 0x7f, 0xb9, 0xfe, 0xa1, 0xc3, 0x51, 0x6f, 0xc3, 0xbb,
    0x47, 0x75, 0xb8, 0xcf, 0x73, 0x35, 0xa0, 0x12, 0x8d, 0xd8, 0xd6, 0xd2, 0x23, 0x2b, 0xfb, 0xb9,
    0x3b, 0xb6, 0x0f, 0xd5, 0xf8, 0x8d, 0x93, 0xa9, 0x96, 0xc4, 0x93, 0xd4, 0x30, 0x6d, 0x74, 0x0b,
    0x12, 0x39, 0xf3, 0x87, 0x3f, 0x8b, 0x77, 0x48, 0x41, 0xb2, 0x7c, 0x7f, 0x67, 0xfc, 0x47, 0x4d,
    0x64, 0xe1, 0x1e, 0x15, 0x1e, 0x91, 0x0e, 0xbe, 0x0d, 0x5f, 0xa1, 0xce, 0x69, 0x2b, 0x0d, 0x1e,
    0x13, 0xde, 0xa9, 0x69, 0xbd, 0xb5, 0x13, 0x1e, 0xae, 0xc8, 0x51, 0x22, 0x94, 0x44, 0x4b, 0xec,
    0x33, 0xa5, 0xf9, 0x94, 0xb8, 0x65, 0xf6, 0x11, 0xe3, 0x48, 0xbe, 0x0a, 0x75, 0x61, 0xf0, 0xfd,
    0x77, 0xe7, 0x7c, 0x1b, 0xa0,
];
const WB20S_0: [u8; 108] = [
    0xa4, 0x6c, 0x46, 0x44, 0x0d, 0x8d, 0xe0, 0x8b, 0x26, 0x38, 0xef, 0x73, 0x6e, 0xb0, 0x94, 0x05,
    0x14, 0x94, 0x97, 0xc9, 0xf6, 0xe5, 0x16, 0x44, 0x35, 0xd0, 0x39, 0x19, 0x3c, 0xd5, 0x47, 0x80,
    0x74, 0xdb, 0x74, 0xa9, 0x14, 0x7d, 0xfa, 0x33, 0x1a, 0x48, 0xbc, 0x39, 0xe2, 0x5a, 0x6e, 0xd3,
    0x63, 0x7d, 0x68, 0x84, 0xe6, 0xa9, 0xf1, 0xb5, 0xdc, 0x00, 0x0f, 0xa2, 0x2f, 0x6f, 0x17, 0xc3,
    0x1f, 0x89, 0xf9, 0x62, 0x85, 0x19, 0x43, 0xb8, 0x64, 0x27, 0x44, 0x2e, 0xf1, 0xa7, 0xdd, 0x36,
    0x2b, 0x34, 0x21, 0xf5, 0x0d, 0xf0, 0xb2, 0xce, 0xb6, 0xb8, 0xf1, 0xfe, 0xc0, 0x00, 0xe4, 0x69,
    0x87, 0x14, 0xf6, 0xb6, 0xc4, 0x24, 0xaf, 0x57, 0x3e, 0xc1, 0xca, 0x9a,
];
const WB20S_1: [u8; 70] = [
    0xa4, 0x67, 0xf3, 0x1f, 0xb4, 0x56, 0xd6, 0xe3, 0x3c, 0x35, 0x4a, 0xc7, 0x38, 0xb1, 0x6b, 0xe3,
    0x4a, 0x63, 0x8d, 0x7c, 0xe2, 0xcc, 0x08, 0xd5, 0xaf, 0x9a, 0x5f, 0x22, 0xe1, 0xdc, 0x8c, 0x10,
    0x10, 0xca, 0xdb, 0xbd, 0x40, 0x1d, 0xec, 0x65, 0x42, 0x0c, 0x9b, 0x7d, 0x18, 0x28, 0x4b, 0xfe,
    0xcb, 0x59, 0xa3, 0x40, 0xa9, 0x72, 0x3a, 0x5a, 0xd6, 0x47, 0x17, 0x66, 0x89, 0xf4, 0x52, 0x44,
    0x06, 0x24, 0x6f, 0xf7, 0x32, 0x4c,
];
const WB20S_MID_0: [u8; 60] = [
    0x87, 0xfc, 0xb8, 0x4b, 0x84, 0x83, 0xfd, 0x32, 0x68, 0x00, 0x1d, 0x82, 0x7f, 0xce, 0x67, 0x38,
    0xb3, 0xf8, 0xe5, 0xcf, 0x0f, 0x4a, 0xd6, 0x7d, 0x08, 0x3d, 0x97, 0x69, 0x8c, 0x3b, 0x93, 0xda,
    0x24, 0xc9, 0x24, 0x80, 0xaf, 0x9c, 0x6f, 0x32, 0xc2, 0xd3, 0xdf, 0xf5, 0x98, 0xf7, 0x14, 0x01,
    0x8e, 0x8b, 0xa6, 0x46, 0x84, 0xbd, 0xe7, 0xfb, 0xbf, 0xad, 0x3a, 0x4c,
];
const WB20S_MID_1: [u8; 49] = [
    0x87, 0xff, 0x32, 0xc4, 0x01, 0x18, 0xe0, 0x9f, 0x2a, 0x33, 0xc3, 0x58, 0x73, 0x6f, 0x4c, 0xd6,
    0x31, 0x5a, 0x10, 0xf9, 0x33, 0xdf, 0x82, 0x99, 0x27, 0x7a, 0xc5, 0x84, 0x37, 0x43, 0x05, 0x5f,
    0x24, 0xa3, 0x1a, 0x9f, 0x9d, 0x15, 0x89, 0x83, 0x75, 0x96, 0x00, 0x3a, 0x61, 0x4d, 0x7c, 0xa5,
    0xd8,
];
const WB20S_MID_2: [u8; 40] = [
    0x88, 0x02, 0x63, 0xff, 0x52, 0xf6, 0xe2, 0x1e, 0xc1, 0x97, 0xfd, 0x4b, 0xa5, 0xd1, 0xcc, 0xce,
    0xba, 0x76, 0x66, 0x46, 0xb2, 0x31, 0x55, 0x9c, 0xff, 0x90, 0xd8, 0x8b, 0xc7, 0x37, 0xef, 0x5e,
    0xe9, 0x16, 0x60, 0xe4, 0x94, 0xc9, 0x77, 0x6f,
];
const WB20M_LBRR_0: [u8; 96] = [
    0x81, 0x5a, 0x06, 0x11, 0x35, 0x5c, 0x9a, 0x82, 0x9b, 0xa0, 0x05, 0x61, 0xf1, 0xca, 0xe4, 0x35,
    0x81, 0x96, 0x77, 0xaa, 0xbd, 0xb4, 0x45, 0x87, 0xbe, 0x97, 0x91, 0x1d, 0xc7, 0xb4, 0xa9, 0x2a,
    0x6f, 0x5d, 0x95, 0x0d, 0xa1, 0xa6, 0xf1, 0x65, 0x63, 0x15, 0x4d, 0x20, 0x5a, 0x42, 0x69, 0xfb,
    0x47, 0x5a, 0x76, 0x34, 0x45, 0x6d, 0xd0, 0xb5, 0xf7, 0x18, 0x0a, 0x83, 0x5a, 0x0c, 0x8f, 0xba,
    0x6f, 0xf0, 0xd4, 0x29, 0x70, 0xc2, 0x13, 0xbd, 0x6d, 0x7f, 0xcf, 0x12, 0xf4, 0x11, 0xee, 0x2d,
    0x83, 0xb5, 0xf6, 0xd3, 0xad, 0xbc, 0x99, 0x51, 0x91, 0xff, 0xff, 0xf9, 0xbb, 0x94, 0x7d, 0x3c,
];
const WB20M_LBRR_1: [u8; 62] = [
    0xc2, 0x88, 0x5d, 0x6c, 0x11, 0x3b, 0xa0, 0x03, 0xb2, 0x91, 0x7c, 0x3c, 0x6c, 0xce, 0xee, 0x69,
    0xd3, 0x34, 0xe4, 0xc8, 0xb7, 0xdf, 0xbd, 0x63, 0x99, 0xd1, 0x3f, 0x52, 0x32, 0x34, 0x2c, 0x88,
    0xa7, 0x6a, 0x75, 0x5f, 0x95, 0x23, 0xc5, 0x4f, 0x40, 0x0d, 0xd5, 0x88, 0xf3, 0xea, 0x4e, 0x32,
    0x81, 0x7d, 0xfe, 0x08, 0x43, 0x64, 0xc9, 0x56, 0x6d, 0x58, 0x0b, 0x9b, 0x44, 0x80,
];
const DTX_INACTIVE: [u8; 7] = [0x07, 0xc9, 0x79, 0xc8, 0xc9, 0x57, 0xc0];
const CNG_INACTIVE: [u8; 23] = [
    0x3a, 0x8a, 0x05, 0x4b, 0x7f, 0x55, 0xa7, 0x15, 0x86, 0x44, 0xf6, 0xf6, 0xe3, 0xc2, 0x82, 0xa4,
    0xb2, 0xa9, 0x54, 0x06, 0xb6, 0xc7, 0xc4,
];
// NB 10 ms voiced frame selecting LTP codebook 0 entry 1 ([0, 0, 2, 0, 0], gain 256, scale 45_876).
const LOW_LTP_NB10: [u8; 7] = [0xa7, 0x73, 0x64, 0x20, 0x41, 0x5a, 0x60];

fn must_ok(res: Result<usize, SilkError>) -> usize {
    match res {
        Ok(n) => n,
        Err(err) => panic!("unexpected silk error: {err}"),
    }
}

fn assert_error_trait<E: Error>(_: &E) {}

fn checksum(samples: &[f32]) -> i32 {
    let mut acc = 0i32;
    for &s in samples {
        acc = acc.wrapping_mul(31).wrapping_add((s * 32_768.0) as i32);
    }
    acc
}

fn to_i16_vec(samples: &[f32]) -> Vec<i32> {
    samples.iter().map(|&s| (s * 32_768.0) as i32).collect()
}

fn assert_i16_eq(samples: &[f32], expected: &[i32]) {
    assert_eq!(to_i16_vec(samples).as_slice(), expected);
}

fn check_mono_case(
    name: &str,
    bw: SilkBandwidth,
    ms: u8,
    pkts: &[&[u8]],
    expected_csum: i32,
    expected_lag: i32,
) {
    let mut dec = SilkDecoder::new(1);
    let mut out = vec![0.0f32; usize::from(ms) * 48];
    let mut all = Vec::new();
    for pkt in pkts {
        let mut rd = RangeDecoder::new(pkt);
        let n = must_ok(dec.decode_frame(&mut rd, bw, ms, false, false, &mut out));
        assert_eq!(n, usize::from(ms) * 48, "{name}");
        all.extend_from_slice(&out[..n]);
        assert!(dec.last_frame_info().vad, "{name}");
        assert!(!dec.last_frame_info().lbrr, "{name}");
    }
    assert_eq!(checksum(&all), expected_csum, "{name}");
    assert_eq!(dec.prev_pitch_lag(), expected_lag, "{name}");
}

fn rms(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|&s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

fn parse_ogg_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut off = 0usize;
    let mut current = Vec::new();
    let mut packets = Vec::new();
    while off + 27 <= bytes.len() && &bytes[off..off + 4] == b"OggS" {
        let nseg = usize::from(bytes[off + 26]);
        let mut p = off + 27 + nseg;
        for i in 0..nseg {
            let len = usize::from(bytes[off + 27 + i]);
            current.extend_from_slice(&bytes[p..p + len]);
            p += len;
            if len < 255 {
                packets.push(core::mem::take(&mut current));
            }
        }
        off = p;
    }
    packets
}

struct XorShift32(u32);

impl XorShift32 {
    fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
}

#[test]
fn api_metadata_errors_and_traits() {
    assert_eq!(SilkBandwidth::Nb.sample_rate_hz(), 8_000);
    assert_eq!(SilkBandwidth::Mb.sample_rate_hz(), 12_000);
    assert_eq!(SilkBandwidth::Wb.sample_rate_hz(), 16_000);

    let default_info = SilkFrameInfo::default();
    assert!(!default_info.vad);
    assert!(!default_info.lbrr);
    let active_info = SilkFrameInfo {
        vad: true,
        lbrr: false,
    };
    assert!(active_info.vad && !active_info.lbrr);

    let errors = [
        SilkError::InvalidChannels,
        SilkError::InvalidFrameDuration,
        SilkError::InvalidHybridConfig,
        SilkError::BufferTooSmall,
    ];
    for (i, err) in errors.iter().enumerate() {
        assert_error_trait(err);
        let msg = format!("{err}");
        assert!(!msg.is_empty());
        for (j, other) in errors.iter().enumerate() {
            if i != j {
                assert_ne!(msg, format!("{other}"));
            }
        }
    }

    let mut out = vec![0.0f32; 2_880 * 2];
    let dummy = [0x80u8, 0x00];

    for bad_ch in [0usize, 3] {
        let mut dec = SilkDecoder::new(bad_ch);
        assert_eq!(dec.channels(), bad_ch);
        let mut rd = RangeDecoder::new(&dummy);
        assert_eq!(
            dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut out),
            Err(SilkError::InvalidChannels)
        );
        assert_eq!(
            dec.decode_plc(20, &mut out),
            Err(SilkError::InvalidChannels)
        );
    }

    let mut dec = SilkDecoder::new(1);
    assert_eq!(dec.channels(), 1);
    assert_eq!(dec.last_frame_info(), SilkFrameInfo::default());
    assert_eq!(dec.prev_pitch_lag(), 0);
    assert!(!format!("{dec:?}").is_empty());

    for bad_ms in [0u8, 2, 5, 15, 30, 80, 120] {
        let mut rd = RangeDecoder::new(&dummy);
        assert_eq!(
            dec.decode_frame(&mut rd, SilkBandwidth::Wb, bad_ms, false, false, &mut out),
            Err(SilkError::InvalidFrameDuration)
        );
        assert_eq!(
            dec.decode_plc(bad_ms, &mut out),
            Err(SilkError::InvalidFrameDuration)
        );
    }

    for (bw, ms) in [
        (SilkBandwidth::Nb, 10),
        (SilkBandwidth::Nb, 20),
        (SilkBandwidth::Mb, 10),
        (SilkBandwidth::Mb, 20),
        (SilkBandwidth::Wb, 40),
        (SilkBandwidth::Wb, 60),
    ] {
        let mut rd = RangeDecoder::new(&dummy);
        assert_eq!(
            dec.decode_frame(&mut rd, bw, ms, false, true, &mut out),
            Err(SilkError::InvalidHybridConfig)
        );
    }

    let mut short = vec![0.0f32; 959];
    let mut rd = RangeDecoder::new(&dummy);
    assert_eq!(
        dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut short),
        Err(SilkError::BufferTooSmall)
    );
    assert_eq!(
        dec.decode_plc(20, &mut short),
        Err(SilkError::BufferTooSmall)
    );

    // Uninitialized PLC emits exact silence.
    out[..960].fill(0.5);
    assert_eq!(must_ok(dec.decode_plc(20, &mut out)), 960);
    assert!(out[..960].iter().all(|&s| s.to_bits() == 0));
}

#[test]
fn decodes_nb_mb_wb_all_durations_bit_exact() {
    let nb_pkts: [&[u8]; 2] = [&NB10M_0, &NB10M_1];
    let mb_pkts: [&[u8]; 2] = [&MB10M_0, &MB10M_1];
    let wb20_pkts: [&[u8]; 2] = [&WB20M_0, &WB20M_1];
    let wb40_pkts: [&[u8]; 1] = [&WB40M_0];
    let wb60_pkts: [&[u8]; 1] = [&WB60M_0];

    check_mono_case("nb10m", SilkBandwidth::Nb, 10, &nb_pkts, 1_231_060_347, 108);
    check_mono_case("mb10m", SilkBandwidth::Mb, 10, &mb_pkts, 1_557_761_351, 108);
    check_mono_case(
        "wb20m",
        SilkBandwidth::Wb,
        20,
        &wb20_pkts,
        1_091_822_953,
        108,
    );
    check_mono_case(
        "wb40m",
        SilkBandwidth::Wb,
        40,
        &wb40_pkts,
        1_898_362_101,
        108,
    );
    check_mono_case(
        "wb60m",
        SilkBandwidth::Wb,
        60,
        &wb60_pkts,
        -1_366_093_786,
        108,
    );
}

#[test]
fn decodes_stereo_mid_side_mid_only_and_channel_switching() {
    let mut dec = SilkDecoder::new(2);
    let mut out = vec![0.0f32; 960 * 2];
    let mut all = Vec::new();
    let stereo_pkts: [&[u8]; 2] = [&WB20S_0, &WB20S_1];
    for pkt in stereo_pkts {
        let mut rd = RangeDecoder::new(pkt);
        let n = must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, true, false, &mut out));
        assert_eq!(n, 960);
        all.extend_from_slice(&out[..n * 2]);
    }
    assert_eq!(checksum(&all), 1_419_540_165);
    assert_eq!(dec.prev_pitch_lag(), 219);

    // Mid-only stereo frame transition.
    dec.reset();
    let mut mid_all = Vec::new();
    let mid_pkts: [&[u8]; 3] = [&WB20S_MID_0, &WB20S_MID_1, &WB20S_MID_2];
    for pkt in mid_pkts {
        let mut rd = RangeDecoder::new(pkt);
        let n = must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, true, false, &mut out));
        assert_eq!(n, 960);
        mid_all.extend_from_slice(&out[..n * 2]);
    }
    assert_eq!(checksum(&mid_all), 141_284_088);

    // Stereo -> mono -> stereo -> NB -> MB switching on 2-channel API, and 1-channel downmix.
    let mut rd = RangeDecoder::new(&WB20M_0);
    assert_eq!(
        must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut out)),
        960
    );
    let mut rd = RangeDecoder::new(&WB20S_0);
    assert_eq!(
        must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, true, false, &mut out)),
        960
    );
    let mut rd = RangeDecoder::new(&NB10M_0);
    assert_eq!(
        must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Nb, 10, false, false, &mut out)),
        480
    );
    let mut rd = RangeDecoder::new(&MB10M_0);
    assert_eq!(
        must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Mb, 10, false, false, &mut out)),
        480
    );

    let mut mono_dec = SilkDecoder::new(1);
    let mut mono_out = vec![0.0f32; 960];
    let mut rd = RangeDecoder::new(&WB20S_0);
    assert_eq!(
        must_ok(mono_dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, true, false, &mut mono_out)),
        960
    );
    assert!(mono_out.iter().all(|s| s.is_finite()));

    let mut short_stereo = vec![0.0f32; 960 * 2 - 1];
    let mut rd = RangeDecoder::new(&WB20S_0);
    assert_eq!(
        dec.decode_frame(
            &mut rd,
            SilkBandwidth::Wb,
            20,
            true,
            false,
            &mut short_stereo
        ),
        Err(SilkError::BufferTooSmall)
    );
}

#[test]
fn decodes_lbrr_skip_recovery_and_reset_determinism() {
    let mut dec = SilkDecoder::new(1);
    let mut out = vec![0.0f32; 960];

    // Clone before packet 0 so LBRR recovery exercises losing packet 0 and decoding it from pkt 1.
    let mut cloned = dec.clone();

    let mut rd0 = RangeDecoder::new(&WB20M_LBRR_0);
    let n0 = must_ok(dec.decode_frame(&mut rd0, SilkBandwidth::Wb, 20, false, false, &mut out));
    assert!(!dec.last_frame_info().lbrr);
    let mut all = out[..n0].to_vec();

    let mut rd1 = RangeDecoder::new(&WB20M_LBRR_1);
    let n1 = must_ok(dec.decode_frame(&mut rd1, SilkBandwidth::Wb, 20, false, false, &mut out));
    assert!(dec.last_frame_info().vad);
    assert!(dec.last_frame_info().lbrr);
    all.extend_from_slice(&out[..n1]);
    assert_eq!(checksum(&all), -1_683_688_507);

    let mut rd_lbrr = RangeDecoder::new(&WB20M_LBRR_1);
    let nl =
        must_ok(cloned.decode_lbrr(&mut rd_lbrr, SilkBandwidth::Wb, 20, false, false, &mut out));
    assert_eq!(nl, 960);
    assert!(cloned.last_frame_info().lbrr);
    assert_eq!(checksum(&out[..nl]), -385_703_436);
    let peak = to_i16_vec(&out[..nl])
        .into_iter()
        .map(i32::abs)
        .max()
        .unwrap_or(0);
    assert_eq!(peak, 3_984);

    // Reset produces bit-identical output on re-decode.
    dec.reset();
    assert_eq!(dec.prev_pitch_lag(), 0);
    assert_eq!(dec.last_frame_info(), SilkFrameInfo::default());
    let mut replay = Vec::new();
    let pkts: [&[u8]; 2] = [&WB20M_LBRR_0, &WB20M_LBRR_1];
    for pkt in pkts {
        let mut rd = RangeDecoder::new(pkt);
        let n = must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut out));
        replay.extend_from_slice(&out[..n]);
    }
    assert_eq!(to_i16_vec(&replay), to_i16_vec(&all));
}

#[test]
fn decodes_real_sine_opus_fixture_and_plc_cng() {
    let packets = parse_ogg_packets(SINE_OPUS_OGG);
    assert!(packets.len() >= 22);
    assert_eq!(&packets[0][..8], b"OpusHead");
    let audio = &packets[2..];
    assert_eq!(audio[0][0], 0x78);
    assert_eq!(audio[9][0], 0x48);

    let mut dec = SilkDecoder::new(1);
    let mut out = vec![0.0f32; 960];
    let mut all = Vec::with_capacity(20 * 960);

    for (i, pkt) in audio.iter().take(20).enumerate() {
        let hybrid = pkt[0] == 0x78;
        let mut rd = RangeDecoder::new(&pkt[1..]);
        let n = must_ok(dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, hybrid, &mut out));
        assert_eq!(n, 960);
        all.extend_from_slice(&out[..n]);
        match i {
            0 => {
                assert_eq!(rd.tell(), 446);
                assert_eq!(rd.range(), 71_807_008);
                assert_i16_eq(&out[..4], &[0, 0, 0, 0]);
                assert_i16_eq(&out[480..484], &[-946, -1_207, -1_460, -1_696]);
            }
            8 => {
                assert_eq!(rd.tell(), 346);
                assert_eq!(rd.range(), 1_814_184_960);
                assert_i16_eq(&out[..4], &[-1_625, -1_843, -2_054, -2_256]);
            }
            9 => {
                assert_eq!(rd.tell(), 352);
                assert_i16_eq(&out[..4], &[3_076, 2_918, 2_751, 2_575]);
                assert_eq!(dec.prev_pitch_lag(), 108);
            }
            18 => {
                assert_eq!(rd.tell(), 345);
                assert_i16_eq(&out[..4], &[-1_592, -1_808, -2_019, -2_224]);
            }
            _ => {}
        }
    }
    assert_eq!(checksum(&all), 1_701_880_268);

    // Voiced PLC decays smoothly and recovers cleanly.
    let mut plc_dec = SilkDecoder::new(1);
    for pkt in audio.iter().take(4) {
        let mut rd = RangeDecoder::new(&pkt[1..]);
        assert_eq!(
            must_ok(plc_dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, true, &mut out)),
            960
        );
    }
    let rms_good = rms(&out);
    let mut p1 = vec![0.0f32; 960];
    let mut p2 = vec![0.0f32; 960];
    assert_eq!(must_ok(plc_dec.decode_plc(20, &mut p1)), 960);
    assert_eq!(must_ok(plc_dec.decode_plc(20, &mut p2)), 960);
    assert!(rms(&p1) > 0.01 && rms(&p1) < rms_good);
    assert!(rms(&p2) > 0.005 && rms(&p2) < rms(&p1));
    let mut rd_rec = RangeDecoder::new(&audio[6][1..]);
    assert_eq!(
        must_ok(plc_dec.decode_frame(&mut rd_rec, SilkBandwidth::Wb, 20, false, true, &mut out)),
        960
    );

    // Inactive frame (CNG update) + 0-byte and 1-byte DTX delegation to PLC.
    let mut dtx_dec = SilkDecoder::new(1);
    let mut rd_dtx = RangeDecoder::new(&DTX_INACTIVE);
    assert_eq!(
        must_ok(dtx_dec.decode_frame(&mut rd_dtx, SilkBandwidth::Wb, 20, false, false, &mut out)),
        960
    );
    assert_eq!(dtx_dec.last_frame_info(), SilkFrameInfo::default());
    let empty: [u8; 0] = [];
    let one = [0x00u8];
    let mut rd_empty = RangeDecoder::new(&empty);
    assert_eq!(
        must_ok(dtx_dec.decode_frame(&mut rd_empty, SilkBandwidth::Wb, 20, false, false, &mut out)),
        960
    );
    assert_eq!(dtx_dec.last_frame_info(), SilkFrameInfo::default());
    let mut rd_one = RangeDecoder::new(&one);
    assert_eq!(
        must_ok(dtx_dec.decode_frame(&mut rd_one, SilkBandwidth::Wb, 20, false, false, &mut out)),
        960
    );
    assert_eq!(dtx_dec.last_frame_info(), SilkFrameInfo::default());

    // Steady inactive noise frames populate CNG excitation; once PLC decays across 8 DTX frames,
    // synthesized comfort noise (excitation + prediction) stays non-zero and matches libopus.
    let mut cng_dec = SilkDecoder::new(1);
    for _ in 0..6 {
        let mut rd = RangeDecoder::new(&CNG_INACTIVE);
        assert_eq!(
            must_ok(cng_dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut out)),
            960
        );
        assert_eq!(cng_dec.last_frame_info(), SilkFrameInfo::default());
    }
    let mut dtx_checksums = [0i32; 8];
    for (step, slot) in dtx_checksums.iter_mut().enumerate() {
        let slice: &[u8] = if step % 2 == 0 { &empty } else { &one };
        let mut rd = RangeDecoder::new(slice);
        assert_eq!(
            must_ok(cng_dec.decode_frame(&mut rd, SilkBandwidth::Wb, 20, false, false, &mut out)),
            960
        );
        assert_eq!(cng_dec.last_frame_info(), SilkFrameInfo::default());
        *slot = checksum(&out);
    }
    let cng_i16 = to_i16_vec(&out);
    let cng_nonzero = cng_i16.iter().filter(|&&s| s != 0).count();
    let cng_peak = cng_i16.into_iter().map(i32::abs).max().unwrap_or(0);
    assert!(cng_nonzero > 900);
    assert_eq!(cng_peak, 105);
    assert_eq!(dtx_checksums[0], 1_750_218_884);
    assert_eq!(dtx_checksums[1], -1_073_433_647);
    assert_eq!(dtx_checksums[7], -1_025_674_598);

    // PLC low-LTP-gain scaling regression: [0, 0, 2, 0, 0] yields scale_q10 = 45_876 (> i16::MAX).
    let mut low_dec = SilkDecoder::new(1);
    let mut nb_out = vec![0.0f32; 480];
    let mut rd_low = RangeDecoder::new(&LOW_LTP_NB10);
    assert_eq!(
        must_ok(low_dec.decode_frame(
            &mut rd_low,
            SilkBandwidth::Nb,
            10,
            false,
            false,
            &mut nb_out
        )),
        480
    );
    assert_eq!(low_dec.prev_pitch_lag(), 192);
    assert_eq!(must_ok(low_dec.decode_plc(10, &mut nb_out)), 480);
    assert_eq!(checksum(&nb_out), -1_072_943_092);
    let low_peak = to_i16_vec(&nb_out)
        .into_iter()
        .map(i32::abs)
        .max()
        .unwrap_or(0);
    assert_eq!(low_peak, 43);
}

#[test]
fn handles_arbitrary_payloads_without_panic() {
    let mut rng = XorShift32(0xDEAD_BEEF);
    let mut dec1 = SilkDecoder::new(1);
    let mut dec2 = SilkDecoder::new(2);
    let mut out = vec![0.0f32; 2_880 * 2];
    let mut payload = vec![0u8; 128];
    let bws = [SilkBandwidth::Nb, SilkBandwidth::Mb, SilkBandwidth::Wb];
    let durations = [10u8, 20, 40, 60];

    for iter in 0..250usize {
        let len = if iter < 16 {
            iter
        } else {
            (rng.next() as usize) % payload.len()
        };
        for b in &mut payload[..len] {
            *b = if iter % 5 == 0 {
                0x00
            } else if iter % 7 == 0 {
                0xFF
            } else {
                rng.next() as u8
            };
        }
        let bw = bws[(rng.next() as usize) % bws.len()];
        let ms = durations[(rng.next() as usize) % durations.len()];
        let stereo = (rng.next() & 1) != 0;
        let mode = rng.next() % 3;
        let dec = if (rng.next() & 1) == 0 {
            &mut dec1
        } else {
            &mut dec2
        };
        let n = match mode {
            0 => {
                let mut rd = RangeDecoder::new(&payload[..len]);
                must_ok(dec.decode_frame(&mut rd, bw, ms, stereo, false, &mut out))
            }
            1 => must_ok(dec.decode_plc(ms, &mut out)),
            _ => {
                let mut rd = RangeDecoder::new(&payload[..len]);
                must_ok(dec.decode_lbrr(&mut rd, bw, ms, stereo, false, &mut out))
            }
        };
        assert_eq!(n, usize::from(ms) * 48);
        assert!(out[..n * dec.channels()].iter().all(|s| s.is_finite()));
    }
}
