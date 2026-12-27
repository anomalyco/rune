#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::error::Error;

use rune_audio::mp3::{
    ChannelMode, DEFAULT_MAX_BYTES, DEFAULT_MAX_FRAMES, LAYER3_DECODER_DELAY, Mp3Decoder, Mp3Error,
    Mp3Gapless, Mp3Limits, MpegVersion, decode_mp3_into, probe_mp3,
};

/// Real `libmp3lame` MPEG-1 44.1 kHz mono 440 Hz sine (56 kbps `Info` + LAME tag, four 32 kbps
/// audio frames; 600 bytes total).
const TINY_M1_LAME: &[u8] = &[
    255, 251, 64, 192, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 73, 110, 102, 111, 0, 0,
    0, 15, 0, 0, 0, 4, 0, 0, 2, 88, 0, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122,
    122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 122, 166, 166, 166, 166, 166, 166, 166,
    166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 166, 211,
    211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211, 211,
    211, 211, 211, 211, 211, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 76, 97, 118, 99, 54, 51, 46,
    49, 46, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 36, 5, 106, 0, 0, 0, 0, 0, 0, 2, 88, 3, 128, 61,
    106, 0, 0, 0, 0, 0, 255, 251, 16, 196, 0, 0, 4, 116, 19, 85, 84, 144, 128, 48, 166, 9, 175, 55,
    26, 32, 2, 0, 1, 173, 57, 64, 0, 1, 89, 58, 61, 80, 80, 8, 6, 9, 1, 240, 124, 31, 7, 202, 2, 0,
    128, 97, 16, 124, 31, 212, 8, 59, 19, 135, 248, 131, 112, 4, 147, 246, 192, 96, 56, 28, 14, 0,
    0, 0, 0, 0, 40, 137, 42, 153, 20, 100, 8, 233, 2, 72, 22, 163, 247, 133, 1, 240, 19, 27, 240,
    34, 148, 47, 168, 26, 18, 252, 36, 13, 42, 10, 0, 24, 48, 0, 255, 251, 18, 196, 2, 131, 197,
    88, 29, 32, 29, 224, 0, 40, 155, 3, 227, 65, 175, 104, 76, 204, 9, 0, 188, 64, 4, 134, 0, 224,
    120, 103, 238, 246, 166, 99, 3, 150, 97, 196, 17, 38, 12, 0, 126, 96, 66, 6, 6, 5, 32, 76, 96,
    94, 3, 197, 154, 180, 149, 135, 152, 32, 134, 100, 249, 196, 180, 97, 126, 40, 166, 171, 212,
    162, 106, 126, 40, 166, 24, 64, 204, 115, 222, 153, 244, 166, 104, 241, 155, 142, 98, 66, 184,
    148, 224, 155, 190, 154, 48, 39, 0, 243, 0, 16, 1, 255, 251, 16, 196, 3, 128, 5, 100, 33, 28,
    21, 224, 0, 40, 151, 7, 43, 3, 48, 80, 0, 48, 6, 6, 67, 10, 128, 208, 49, 60, 38, 3, 63, 74,
    68, 52, 233, 2, 144, 104, 23, 144, 128, 3, 21, 34, 0, 113, 144, 63, 3, 0, 138, 107, 195, 247,
    196, 92, 33, 227, 75, 45, 52, 203, 250, 153, 158, 137, 47, 195, 197, 174, 253, 236, 233, 173,
    96, 138, 134, 226, 224, 53, 62, 92, 78, 185, 220, 249, 150, 125, 199, 8, 127, 115, 219, 0, 0,
    0, 14, 36, 162, 108, 0, 37, 255, 251, 18, 196, 4, 131, 195, 160, 1, 27, 188, 49, 128, 32, 0, 0,
    52, 128, 0, 0, 4, 5, 78, 136, 143, 113, 21, 235, 203, 30, 163, 172, 234, 58, 195, 95, 167, 233,
    254, 119, 149, 76, 65, 77, 69, 51, 46, 49, 48, 48, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85,
    85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85,
    85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85, 85,
];

/// Real `libmp3lame` MPEG-2 22.05 kHz joint-stereo 440/880 Hz dual sine (six 24 kbps frames with
/// short/start/stop blocks and mid-side stereo; 470 bytes total).
const TINY_M2_JS: &[u8] = &[
    255, 243, 48, 100, 0, 4, 24, 53, 94, 124, 161, 132, 1, 3, 160, 2, 197, 161, 67, 8, 1, 32, 27,
    150, 208, 238, 238, 238, 250, 59, 187, 187, 191, 252, 64, 128, 0, 2, 3, 48, 124, 187, 240, 65,
    216, 62, 254, 114, 143, 63, 202, 59, 64, 127, 208, 0, 128, 120, 121, 254, 6, 30, 30, 31, 255,
    208, 240, 245, 149, 149, 67, 223, 67, 248, 166, 48, 196, 184, 255, 243, 50, 68, 9, 3, 172, 43,
    84, 0, 204, 136, 0, 6, 216, 122, 180, 1, 135, 192, 0, 23, 194, 14, 11, 104, 52, 243, 148, 77,
    84, 226, 73, 98, 20, 4, 7, 131, 71, 181, 130, 167, 29, 227, 97, 223, 26, 130, 223, 143, 7, 41,
    46, 100, 162, 45, 195, 242, 160, 36, 30, 106, 212, 212, 220, 74, 18, 240, 105, 0, 140, 254, 8,
    219, 100, 249, 82, 205, 48, 255, 243, 48, 68, 10, 3, 208, 37, 70, 160, 205, 128, 0, 7, 168,
    142, 96, 1, 128, 232, 0, 121, 70, 118, 106, 39, 234, 22, 97, 117, 231, 68, 40, 138, 99, 87,
    174, 121, 174, 15, 176, 224, 112, 88, 111, 153, 176, 103, 16, 60, 56, 40, 153, 181, 153, 152,
    202, 32, 152, 54, 37, 26, 169, 105, 25, 26, 13, 111, 95, 247, 191, 237, 170, 253, 253, 222,
    110, 208, 255, 243, 50, 68, 5, 3, 132, 51, 92, 0, 204, 8, 0, 6, 192, 142, 180, 1, 129, 152, 0,
    227, 112, 84, 151, 135, 36, 168, 240, 40, 21, 230, 133, 123, 241, 100, 56, 231, 120, 99, 232,
    41, 254, 228, 124, 30, 129, 224, 71, 129, 18, 133, 16, 178, 2, 217, 28, 99, 144, 2, 36, 48,
    191, 39, 221, 220, 185, 15, 171, 254, 228, 85, 155, 230, 128, 175, 0, 161, 63, 255, 243, 48,
    100, 7, 3, 180, 79, 92, 0, 195, 156, 0, 6, 144, 126, 164, 1, 141, 80, 0, 136, 192, 184, 93,
    248, 140, 37, 21, 252, 120, 225, 211, 221, 33, 33, 47, 202, 184, 52, 223, 202, 172, 96, 237,
    28, 190, 63, 6, 215, 128, 234, 19, 175, 21, 130, 168, 12, 254, 42, 139, 36, 188, 168, 105, 188,
    168, 211, 191, 36, 76, 65, 77, 69, 51, 46, 49, 48, 255, 243, 48, 100, 8, 0, 0, 1, 164, 0, 224,
    0, 0, 0, 0, 3, 72, 1, 192, 0, 0, 48, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170,
    170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170,
    170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170, 170,
    170, 170, 170, 170, 170, 170, 170,
];

#[derive(Default)]
struct MsbWriter {
    bits: Vec<u8>,
}

impl MsbWriter {
    fn push(&mut self, val: u32, count: u32) {
        for i in (0..count).rev() {
            let bit = if i < 32 { (val >> i) & 1 } else { 0 };
            self.bits.push(bit as u8);
        }
    }

    fn push_pairs(&mut self, pairs: &[u32]) {
        for pair in pairs.chunks_exact(2) {
            self.push(pair[0], pair[1]);
        }
    }

    fn write_into(&self, dst: &mut [u8]) {
        for (i, &bit) in self.bits.iter().enumerate() {
            if bit != 0 {
                dst[i >> 3] |= 1u8 << (7 - (i & 7));
            }
        }
    }
}

fn make_frame(hdr: [u8; 4], len: usize) -> Vec<u8> {
    let mut frame = vec![0u8; len];
    frame[..4].copy_from_slice(&hdr);
    frame
}

fn repeat_frame(frame: &[u8], count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.len() * count);
    for _ in 0..count {
        out.extend_from_slice(frame);
    }
    out
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |a, &s| a.max(s.abs()))
}

fn crc16_ibm(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn make_synchsafe(size: u32) -> [u8; 4] {
    [
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]
}

fn wrap_id3v2(major: u8, payload: &[u8], footer: bool, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"ID3");
    out.push(major);
    out.push(0);
    out.push(if footer { 0x10 } else { 0x00 });
    out.extend_from_slice(&make_synchsafe(payload.len() as u32));
    out.extend_from_slice(payload);
    if footer {
        out.extend_from_slice(b"3DI");
        out.push(major);
        out.push(0);
        out.push(0x10);
        out.extend_from_slice(&make_synchsafe(payload.len() as u32));
    }
    out.extend_from_slice(body);
    out
}

fn make_silent_m1_mono(has_crc: bool, padded: bool, main_data_begin: u32) -> Vec<u8> {
    let len = if padded { 418 } else { 417 };
    let mut frame = vec![0u8; len];
    frame[0] = 0xFF;
    frame[1] = if has_crc { 0xFA } else { 0xFB };
    frame[2] = if padded { 0x92 } else { 0x90 };
    frame[3] = 0xC0;
    let si_off = if has_crc { 6 } else { 4 };
    if has_crc {
        frame[4] = 0x12;
        frame[5] = 0x34;
    }
    let mut w = MsbWriter::default();
    w.push(main_data_begin, 9);
    w.push(0, 5);
    w.push(0, 4);
    w.write_into(&mut frame[si_off..]);
    frame
}

fn make_silent_m2_mono() -> Vec<u8> {
    make_frame([0xFF, 0xF3, 0x80, 0xC0], 208)
}

fn make_silent_m25_mono() -> Vec<u8> {
    make_frame([0xFF, 0xE3, 0x18, 0xC0], 72)
}

fn make_m1_gr0(p23: u32, bv: u32, ts0: u32, payload: u32, payload_bits: u32) -> Vec<u8> {
    let mut frame = make_frame([0xFF, 0xFB, 0x90, 0xC0], 417);
    let mut w = MsbWriter::default();
    w.push(0, 18);
    let gr0: [u32; 16] = [p23, 12, bv, 9, 190, 8, 0, 5, ts0, 5, 0, 10, 7, 4, 0, 6];
    w.push_pairs(&gr0);
    w.push(0, 59);
    w.push(payload, payload_bits);
    w.write_into(&mut frame[4..]);
    frame
}

fn make_tone_m1_mono_frame() -> Vec<u8> {
    // Table 1: (1, 0) is code 0b01 (2 bits) plus sign bit 0.
    make_m1_gr0(3, 1, 1, 0b010, 3)
}

fn make_mixed_m1_frame() -> Vec<u8> {
    let mut frame = make_frame([0xFF, 0xFB, 0x90, 0xC0], 417);
    let mut w = MsbWriter::default();
    w.push(0, 18);
    let gr: [u32; 28] = [
        59, 12, 20, 9, 190, 8, 5, 4, 1, 1, 2, 2, 1, 1, 1, 5, 1, 5, 1, 3, 2, 3, 0, 4, 1, 1, 0, 1,
    ];
    w.push_pairs(&gr);
    w.push_pairs(&gr);
    for _ in 0..2 {
        for i in 0..35 {
            w.push(u32::from(i == 7 || i == 8), 1);
        }
        for pair in 0..20 {
            if pair == 15 || pair == 18 {
                w.push(0b010, 3);
            } else {
                w.push(1, 1);
            }
        }
    }
    w.write_into(&mut frame[4..]);
    frame
}

fn make_m2_intensity_frame(scale_bit: u32, pos: u32) -> Vec<u8> {
    let mut frame = make_frame([0xFF, 0xF3, 0x80, 0x50], 208);
    let mut w = MsbWriter::default();
    let ch0: [u32; 18] = [0, 10, 3, 12, 1, 9, 185, 8, 0, 10, 1, 5, 0, 10, 7, 4, 0, 5];
    let sfc = (108 << 1) | scale_bit;
    let ch1 = [21, 12, 0, 9, 185, 8, sfc, 9, 0, 16, 7, 4, 0, 5];
    w.push_pairs(&ch0);
    w.push_pairs(&ch1);
    w.push(0b010, 3);
    for _ in 0..7 {
        w.push(pos, 3);
    }
    w.write_into(&mut frame[4..]);
    frame
}

fn make_xing_lame_frame(
    tag: &[u8; 4],
    frames: u32,
    delay: u32,
    padding: u32,
    encoder: &[u8; 9],
    valid_crc: bool,
) -> Vec<u8> {
    let mut frame = make_frame([0xFF, 0xFB, 0x90, 0x00], 417);
    let off = 4 + 32;
    frame[off..off + 4].copy_from_slice(tag);
    frame[off + 4..off + 8].copy_from_slice(&0x0000_0001u32.to_be_bytes());
    frame[off + 8..off + 12].copy_from_slice(&frames.to_be_bytes());
    let lame = off + 12;
    frame[lame..lame + 9].copy_from_slice(encoder);
    let trim = ((delay & 0x0FFF) << 12) | (padding & 0x0FFF);
    frame[lame + 21] = ((trim >> 16) & 0xFF) as u8;
    frame[lame + 22] = ((trim >> 8) & 0xFF) as u8;
    frame[lame + 23] = (trim & 0xFF) as u8;
    let crc = crc16_ibm(&frame[..lame + 34]);
    let stored = if valid_crc { crc } else { crc ^ 0xFFFF };
    frame[lame + 34..lame + 36].copy_from_slice(&stored.to_be_bytes());
    frame
}

fn make_vbri_frame_hdr(hdr: [u8; 4], frames: u32, crc: Option<[u8; 2]>) -> Vec<u8> {
    let mut frame = make_frame(hdr, 417);
    if let Some(c) = crc {
        frame[4..6].copy_from_slice(&c);
    }
    frame[36..40].copy_from_slice(b"VBRI");
    frame[40..42].copy_from_slice(&1u16.to_be_bytes());
    frame[50..54].copy_from_slice(&frames.to_be_bytes());
    frame
}

fn assert_error_trait<E: Error>(err: &E) {
    assert!(!format!("{err}").is_empty());
}

fn assert_ok<T, E: core::fmt::Debug>(res: Result<T, E>) -> T {
    match res {
        Ok(v) => v,
        Err(e) => panic!("expected Ok, got Err({e:?})"),
    }
}

fn ch_peak(samples: &[f32], ch: usize) -> f32 {
    samples
        .iter()
        .skip(ch)
        .step_by(2)
        .fold(0.0f32, |a, &s| a.max(s.abs()))
}

#[test]
fn public_constants_and_error_display() {
    assert_eq!(LAYER3_DECODER_DELAY, 529);
    let d = Mp3Limits::default();
    assert!(d.max_frames == DEFAULT_MAX_FRAMES && d.max_bytes == DEFAULT_MAX_BYTES);
    let g = Mp3Gapless::default();
    assert!(g.encoder_delay == 0 && g.encoder_padding == 0 && g.total_frames.is_none());
    assert!(g.decoder_delay == 529 && g.effective_delay() == 529 && g.effective_padding() == 0);
    assert!(g.trimmed_frames().is_none());

    let errors = [
        Mp3Error::UnexpectedEof,
        Mp3Error::InvalidHeader,
        Mp3Error::InvalidData,
        Mp3Error::UnsupportedFormat,
        Mp3Error::FramesExceeded,
        Mp3Error::MemoryLimitExceeded,
        Mp3Error::OutOfMemory,
    ];
    for err in &errors {
        assert_error_trait(err);
    }
}

#[test]
fn id3v2_and_id3v1_skipping_and_sync_rescan() {
    let frame = make_silent_m1_mono(false, true, 0);
    let payload_v22 = [0u8; 7];
    let payload_v23 = [0xFFu8, 0xFB, 0x90, 0x00, 0x11];
    let payload_v24 = [0xAAu8; 19];

    let v22 = wrap_id3v2(2, &payload_v22, false, &frame);
    let v23 = wrap_id3v2(3, &payload_v23, false, &v22);
    let mut v24 = wrap_id3v2(4, &payload_v24, true, &v23);
    v24.extend_from_slice(b"TAG");
    v24.resize(v24.len() + 125, 0x20);

    let info = assert_ok(probe_mp3(&v24));
    assert_eq!(
        (info.version, info.sample_rate, info.channels),
        (MpegVersion::Mpeg1, 44_100, 1)
    );
    assert_eq!(
        (info.bitrate, info.channel_mode),
        (128_000, ChannelMode::Mono)
    );

    // Leading garbage containing a false Layer II sync and a partial 0xFF 0xE0 is skipped.
    let mut junk = vec![0x00, 0xFF, 0xE0, 0xFF, 0xFD, 0x90, 0x00, 0x42];
    junk.extend_from_slice(&frame);
    junk.extend_from_slice(&frame);
    let mut out = Vec::new();
    let dec_info = assert_ok(decode_mp3_into(&junk, &Mp3Limits::default(), &mut out));
    assert_eq!(dec_info.total_frames, Some(2304));
    assert_eq!(out.len(), 2304);

    // Invalid synchsafe byte or truncated ID3v2 is rejected.
    let bad_sync: [u8; 10] = [b'I', b'D', b'3', 3, 0, 0, 0, 0, 0x80, 0];
    assert_eq!(probe_mp3(&bad_sync), Err(Mp3Error::InvalidHeader));
    let trunc_id3: [u8; 10] = [b'I', b'D', b'3', 4, 0, 0, 0, 0, 1, 0];
    assert_eq!(probe_mp3(&trunc_id3), Err(Mp3Error::UnexpectedEof));
    let short_id3: [u8; 5] = [b'I', b'D', b'3', 3, 0];
    assert_eq!(probe_mp3(&short_id3), Err(Mp3Error::UnexpectedEof));
    let bad_ver: [u8; 10] = [b'I', b'D', b'3', 5, 0, 0, 0, 0, 0, 0];
    assert_eq!(probe_mp3(&bad_ver), Err(Mp3Error::InvalidHeader));
}

#[test]
fn header_modes_and_rejection_cases() {
    let short_cases: &[&[u8]] = &[&[], &[0xFF, 0xFB], &[0xFF, 0xFB, 0x90, 0xC0, 0, 0]];
    for &b in short_cases {
        assert_eq!(probe_mp3(b), Err(Mp3Error::UnexpectedEof));
    }
    let bad_hdrs = [
        ([0xFF, 0xFF, 0x90, 0xC0], Mp3Error::UnsupportedFormat),
        ([0xFF, 0xFD, 0x90, 0xC0], Mp3Error::UnsupportedFormat),
        ([0xFF, 0xFB, 0x00, 0xC0], Mp3Error::UnsupportedFormat),
        ([0xFF, 0xEB, 0x90, 0xC0], Mp3Error::InvalidHeader),
        ([0xFF, 0xF9, 0x90, 0xC0], Mp3Error::InvalidHeader),
        ([0xFF, 0xFB, 0xF0, 0xC0], Mp3Error::InvalidHeader),
        ([0xFF, 0xFB, 0x9C, 0xC0], Mp3Error::InvalidHeader),
        ([0x00, 0x00, 0x00, 0x00], Mp3Error::InvalidHeader),
    ];
    for (hdr, err) in bad_hdrs {
        assert_eq!(probe_mp3(&hdr), Err(err));
    }
    let st = make_frame([0xFF, 0xFB, 0x94, 0x00], 384);
    let si = assert_ok(probe_mp3(&st));
    assert_eq!(
        (si.sample_rate, si.channels, si.channel_mode),
        (48_000, 2, ChannelMode::Stereo)
    );
    let dual = make_frame([0xFF, 0xFB, 0x90, 0x80], 417);
    assert_eq!(
        assert_ok(probe_mp3(&dual)).channel_mode,
        ChannelMode::DualChannel
    );
    let js = make_frame([0xFF, 0xFB, 0x90, 0x70], 417);
    let exp_js = ChannelMode::JointStereo {
        mid_side: true,
        intensity: true,
    };
    assert_eq!(assert_ok(probe_mp3(&js)).channel_mode, exp_js);
    let m2 = assert_ok(probe_mp3(&make_silent_m2_mono()));
    assert_eq!((m2.version, m2.sample_rate), (MpegVersion::Mpeg2, 22_050));
    let m25 = assert_ok(probe_mp3(&make_silent_m25_mono()));
    assert_eq!(
        (m25.version, m25.sample_rate),
        (MpegVersion::Mpeg2p5, 8_000)
    );
}

#[test]
fn xing_info_lame_and_vbri_metadata_frames_are_skipped() {
    let xing = make_xing_lame_frame(b"Xing", 10, 576, 1200, b"LAME3.100", true);
    let audio = make_frame([0xFF, 0xFB, 0x90, 0x00], 417);
    let mut stream = xing;
    stream.extend_from_slice(&audio);
    let g = assert_ok(probe_mp3(&stream)).gapless;
    assert_eq!(
        (g.encoder_delay, g.encoder_padding, g.decoder_delay),
        (576, 1200, 529)
    );
    assert_eq!(
        (g.total_frames, g.effective_delay(), g.effective_padding()),
        (Some(11_520), 1105, 671)
    );
    assert_eq!(g.trimmed_frames(), Some(9744));

    let mut out = Vec::new();
    let dec_info = assert_ok(decode_mp3_into(&stream, &Mp3Limits::default(), &mut out));
    assert_eq!((dec_info.total_frames, out.len()), (Some(1152), 2304));

    let bg = assert_ok(probe_mp3(&make_xing_lame_frame(
        b"Info",
        4,
        576,
        900,
        b"LAME3.100",
        false,
    )))
    .gapless;
    assert_eq!(
        (bg.total_frames, bg.encoder_delay, bg.encoder_padding),
        (Some(4608), 0, 0)
    );

    // VBRI metadata frame reports frame count and is skipped from PCM output.
    let vbri = make_vbri_frame_hdr([0xFF, 0xFB, 0x90, 0x00], 8, None);
    let mut vbri_stream = vbri.clone();
    vbri_stream.extend_from_slice(&audio);
    let vg = assert_ok(probe_mp3(&vbri_stream)).gapless;
    assert_eq!((vg.total_frames, vg.encoder_delay), (Some(9216), 0));
    let mut dec = Mp3Decoder::default();
    let mut v_out = Vec::new();
    assert_eq!(assert_ok(dec.decode_frame(&vbri, &mut v_out)), 0);
    assert!(v_out.is_empty());
    assert_eq!(assert_ok(dec.decode_frame(&audio, &mut v_out)), 1152);
    assert_eq!(v_out.len(), 2304);
}

#[test]
fn real_libmp3lame_mpeg1_and_mpeg2_parity() {
    let i1 = assert_ok(probe_mp3(TINY_M1_LAME));
    let g1 = i1.gapless;
    assert_eq!(
        (i1.version, i1.sample_rate, i1.channels, i1.bitrate),
        (MpegVersion::Mpeg1, 44_100, 1, 32_000)
    );
    assert_eq!(
        (
            g1.encoder_delay,
            g1.encoder_padding,
            g1.total_frames,
            g1.trimmed_frames()
        ),
        (576, 1386, Some(4608), Some(2646))
    );

    let mut out1 = Vec::new();
    let d1 = assert_ok(decode_mp3_into(
        TINY_M1_LAME,
        &Mp3Limits::default(),
        &mut out1,
    ));
    assert_eq!((d1.total_frames, out1.len()), (Some(4608), 4608));
    let t1 = &out1[g1.effective_delay() as usize..out1.len() - g1.effective_padding() as usize];
    assert_eq!(t1.len(), 2646);
    let unified_raw = assert_ok(rune_audio::decode(TINY_M1_LAME));
    assert_eq!(unified_raw.samples(), out1.as_slice());
    let unified_trim = assert_ok(rune_audio::decode_trimmed(TINY_M1_LAME));
    assert_eq!((unified_trim.leading_trimmed, unified_trim.trailing_trimmed), (1_105, 857));
    assert_eq!(unified_trim.audio.samples(), t1);
    for (i, exp) in [
        (100, 0.00492265f32),
        (500, -0.00170068),
        (1200, -0.0202776),
        (2000, -0.0334363),
    ] {
        assert!((t1[i] - exp).abs() < 1e-4, "m1[{i}]: {} vs {exp}", t1[i]);
    }

    let mut out2 = Vec::new();
    let mut dec = Mp3Decoder::new();
    let d2 = assert_ok(dec.decode_all_into(TINY_M2_JS, &mut out2));
    assert_eq!(
        (d2.version, d2.sample_rate, d2.channels, d2.bitrate),
        (MpegVersion::Mpeg2, 22_050, 2, 24_000)
    );
    assert_eq!((d2.total_frames, out2.len()), (Some(3456), 6912));
    for (i, exp) in [
        (1500, 0.00086495f32),
        (1501, 0.00110001),
        (3000, -0.0818716),
        (3001, -0.118134),
        (4000, -0.0914803),
        (4001, -0.116597),
    ] {
        assert!(
            (out2[i] - exp).abs() < 1e-4,
            "m2[{i}]: {} vs {exp}",
            out2[i]
        );
    }
}

#[test]
fn synthetic_frames_reservoir_underflow_crc_mixed_and_intensity() {
    // CRC-protected silent frame emits exact zeros.
    let crc_frame = make_silent_m1_mono(true, false, 0);
    let mut out = Vec::new();
    let _info = assert_ok(decode_mp3_into(&crc_frame, &Mp3Limits::default(), &mut out));
    assert_eq!(out.len(), 1152);
    assert!(out.iter().all(|&s| s.to_bits() == 0));

    // Reservoir underflow on a fresh decoder emits silence instead of failing.
    let underflow = make_silent_m1_mono(false, false, 128);
    let mut dec = Mp3Decoder::new();
    out.clear();
    assert_eq!(assert_ok(dec.decode_frame(&underflow, &mut out)), 1152);
    assert!(out.iter().all(|&s| s.to_bits() == 0));

    // Reset allows switching to MPEG-2 without triggering a stream mismatch.
    let m2 = make_silent_m2_mono();
    assert_eq!(
        dec.decode_frame(&m2, &mut out),
        Err(Mp3Error::InvalidHeader)
    );
    dec.reset();
    out.clear();
    assert_eq!(assert_ok(dec.decode_frame(&m2, &mut out)), 576);
    assert!(out.iter().all(|&s| s.to_bits() == 0));

    // Synthetic MPEG-1 tone and mixed-block frames yield finite non-zero PCM.
    let tone_stream = repeat_frame(&make_tone_m1_mono_frame(), 3);
    let lim = Mp3Limits::default();
    let _info = assert_ok(decode_mp3_into(&tone_stream, &lim, &mut out));
    assert!(out.iter().all(|s| s.is_finite()) && peak(&out) > 1e-3);

    let mixed_stream = repeat_frame(&make_mixed_m1_frame(), 3);
    let _info = assert_ok(decode_mp3_into(&mixed_stream, &lim, &mut out));
    assert!(out.iter().all(|s| s.is_finite()) && peak(&out) > 1e-3);

    // Synthetic MPEG-2 intensity stereo frames (pos=7 with slen=3 is valid in MPEG-2).
    let is_stream = repeat_frame(&make_m2_intensity_frame(0, 7), 2);
    let _info = assert_ok(decode_mp3_into(&is_stream, &Mp3Limits::default(), &mut out));
    assert!(out.iter().all(|s| s.is_finite()));
    assert!(ch_peak(&out, 0) > 1e-3 && ch_peak(&out, 1) > ch_peak(&out, 0));
}

#[test]
fn limits_and_atomic_error_handling() {
    let frame = make_silent_m1_mono(false, false, 0);
    let sentinel: [f32; 3] = [0.25, -0.5, 0.75];
    let mut out = sentinel.to_vec();

    for (mf, mb, err) in [
        (512, DEFAULT_MAX_BYTES, Mp3Error::FramesExceeded),
        (DEFAULT_MAX_FRAMES, 1024, Mp3Error::MemoryLimitExceeded),
    ] {
        let lim = Mp3Limits {
            max_frames: mf,
            max_bytes: mb,
        };
        assert_eq!(decode_mp3_into(&frame, &lim, &mut out), Err(err));
        assert_eq!(out.as_slice(), sentinel.as_slice());
    }

    // Decoder state and output stay untouched on invalid big_values > 288 and truncated frame.
    let mut dec = Mp3Decoder::with_limits(Mp3Limits::default());
    let bad = make_m1_gr0(0, 400, 0, 0, 0);
    assert_eq!(dec.decode_frame(&bad, &mut out), Err(Mp3Error::InvalidData));
    assert_eq!(out.as_slice(), sentinel.as_slice());
    assert_eq!(
        dec.decode_frame(&frame[..100], &mut out),
        Err(Mp3Error::UnexpectedEof)
    );
    assert_eq!(out.as_slice(), sentinel.as_slice());
}

fn make_m25_mixed(
    hdr: [u8; 4],
    len: usize,
    p23: u32,
    bv: u32,
    sfc: u32,
    ts0: u32,
    sfs: u32,
) -> (Vec<u8>, MsbWriter) {
    let mut w = MsbWriter::default();
    let si: [u32; 26] = [
        0, 9, p23, 12, bv, 9, 190, 8, sfc, 9, 1, 1, 2, 2, 1, 1, ts0, 5, 1, 5, 0, 9, sfs, 1, 0, 1,
    ];
    w.push_pairs(&si);
    (make_frame(hdr, len), w)
}

#[test]
fn crc_metadata_offsets_and_vbri() {
    // Xing/Info sits at 4 + side_info_len (21 M1 mono, 13 M2 mono) with non-zero CRC at [4..6].
    let mut m1 = make_frame([0xFF, 0xFA, 0x90, 0xC0], 417);
    m1[4..6].copy_from_slice(&[0x12, 0x34]);
    m1[21..25].copy_from_slice(b"Xing");
    m1[25..29].copy_from_slice(&1u32.to_be_bytes());
    m1[29..33].copy_from_slice(&7u32.to_be_bytes());
    m1[33..42].copy_from_slice(b"LAME3.100");
    let trim: u32 = (576 << 12) | 800;
    m1[54..57].copy_from_slice(&[(trim >> 16) as u8, (trim >> 8) as u8, trim as u8]);
    let crc = crc16_ibm(&m1[..67]);
    m1[67..69].copy_from_slice(&crc.to_be_bytes());
    let p1 = assert_ok(probe_mp3(&m1));
    assert_eq!(
        (
            p1.gapless.total_frames,
            p1.gapless.encoder_delay,
            p1.gapless.encoder_padding
        ),
        (Some(8064), 576, 800)
    );
    let mut dec = Mp3Decoder::new();
    let mut out = Vec::new();
    assert_eq!(assert_ok(dec.decode_frame(&m1, &mut out)), 0);

    // Non-zero byte in side-info region rejects the Xing tag.
    m1[6] = 1;
    assert_eq!(assert_ok(probe_mp3(&m1)).gapless.total_frames, None);

    let mut m2 = make_frame([0xFF, 0xF2, 0x90, 0xC0], 261);
    m2[4..6].copy_from_slice(&[0xAB, 0xCD]);
    m2[13..17].copy_from_slice(b"Info");
    m2[17..21].copy_from_slice(&1u32.to_be_bytes());
    m2[21..25].copy_from_slice(&7u32.to_be_bytes());
    assert_eq!(assert_ok(probe_mp3(&m2)).gapless.total_frames, Some(4032));

    // CRC-protected VBRI at offset 36 across MPEG-1 stereo and MPEG-2.5 mono.
    for (hdr, frames, exp) in [
        ([0xFF, 0xFA, 0x90, 0x00], 5u32, 5760u64),
        ([0xFF, 0xE2, 0x80, 0xC0], 5, 2880),
    ] {
        let vbri = make_vbri_frame_hdr(hdr, frames, Some([0x55, 0xAA]));
        assert_eq!(assert_ok(probe_mp3(&vbri)).gapless.total_frames, Some(exp));
        dec.reset();
        assert_eq!(assert_ok(dec.decode_frame(&vbri, &mut out)), 0);
    }
}

#[test]
fn mpeg25_mixed_region_8khz_switch_and_partial_mixed_is() {
    let limits = Mp3Limits::default();
    let mut out = Vec::new();
    // MPEG-2.5 mixed region1_start: 36 at 11.025 kHz, 72 at 8 kHz (ts=[0, 1]).
    for (hdr, len, bv) in [
        ([0xFF, 0xE3, 0x40, 0xC0], 208, 19),
        ([0xFF, 0xE3, 0x48, 0xC0], 288, 37),
    ] {
        let (mut f, mut w) = make_m25_mixed(hdr, len, 3, bv, 0, 0, 0);
        w.push(0b010, 3);
        w.write_into(&mut f[4..]);
        let stream = repeat_frame(&f, 2);
        let _info = assert_ok(decode_mp3_into(&stream, &limits, &mut out));
        assert!(peak(&out) > 1e-2);
    }

    // 8 kHz mixed scaling: sample 40 uses long band 3; sample 72 uses short band 0 (4x drop for sf=2).
    let run_8k = |idx: u32, sf_long: i32, sf_short: i32, buf: &mut Vec<f32>| {
        let bv = idx / 2 + 2;
        let (mut f, mut w) =
            make_m25_mixed([0xFF, 0xE3, 0x48, 0xC0], 288, 66 + bv + 2, bv, 202, 1, 1);
        for i in 0..33 {
            w.push(
                if i == sf_long || (i >= 6 && i - 6 == sf_short) {
                    2
                } else {
                    0
                },
                2,
            );
        }
        for p in 0..bv {
            let (v, n) = if p == idx / 2 { (0b010, 3) } else { (1, 1) };
            w.push(v, n);
        }
        w.write_into(&mut f[4..]);
        let stream = repeat_frame(&f, 2);
        let _info = assert_ok(decode_mp3_into(&stream, &limits, buf));
        peak(buf)
    };
    assert!((run_8k(40, -1, -1, &mut out) / run_8k(40, 3, -1, &mut out) - 4.0).abs() < 1e-3);
    assert!((run_8k(72, -1, -1, &mut out) / run_8k(72, -1, 0, &mut out) - 4.0).abs() < 1e-3);

    // Mixed IS: long bands only use IS when all 3 short windows are zero in ch1.
    let run_mis = |win0_nz: bool, buf: &mut Vec<f32>| {
        let mut f = make_frame([0xFF, 0xFB, 0x90, 0x50], 417);
        let mut w = MsbWriter::default();
        w.push(0, 20);
        let c0: [u32; 20] = [
            3, 12, 1, 9, 190, 8, 0, 4, 1, 1, 2, 2, 1, 1, 1, 5, 0, 5, 0, 12,
        ];
        let (p1, b1, t1) = if win0_nz { (3, 19, 1) } else { (0, 0, 0) };
        let c1: [u32; 20] = [
            p1, 12, b1, 9, 190, 8, 0, 4, 1, 1, 2, 2, 1, 1, 0, 5, t1, 5, 0, 12,
        ];
        for _ in 0..2 {
            w.push_pairs(&c0);
            w.push_pairs(&c1);
        }
        for _ in 0..2 {
            w.push(0b010, 3);
            if win0_nz {
                w.push(0b010, 3);
            }
        }
        w.write_into(&mut f[4..]);
        let stream = repeat_frame(&f, 2);
        let _info = assert_ok(decode_mp3_into(&stream, &limits, buf));
        ch_peak(buf, 0)
    };
    assert!(run_mis(false, &mut out) < 1e-6 && run_mis(true, &mut out) > 1e-2);
}

#[test]
fn strict_big_values_and_reserved_tables() {
    let sentinel: [f32; 2] = [0.5, -0.25];
    let mut out = sentinel.to_vec();
    let limits = Mp3Limits::default();
    let bad_cases = [
        (2, 1, 1, 0b01, 2), // missing sign bit in table 1
        (0, 1, 1, 0, 0),    // zero bits for mandatory pair
        (3, 1, 4, 0, 3),    // reserved table 4
        (3, 1, 14, 0, 3),   // reserved table 14
    ];
    for (p23, bv, ts0, pay, bits) in bad_cases {
        let frame = make_m1_gr0(p23, bv, ts0, pay, bits);
        assert_eq!(
            decode_mp3_into(&frame, &limits, &mut out),
            Err(Mp3Error::InvalidData)
        );
        assert_eq!(out.as_slice(), sentinel.as_slice());
    }
    // Incomplete count1 stuffing bit stays permissive and decodes cleanly.
    let stuff = make_m1_gr0(1, 0, 0, 0, 1);
    let _info = assert_ok(decode_mp3_into(&stuff, &limits, &mut out));
    assert_eq!(out.len(), 1152);
}

#[test]
fn stereo_reservoir_underflow_only_silences_missing_channel_and_preserves_scfsi() {
    let build = |mdb: u32, p23_00: u32, gr0_bv1: u32, gr1_bv1: u32, sfc: u32, sf: u32| {
        let mut f = make_frame([0xFF, 0xFB, 0x90, 0x00], 417);
        let mut w = MsbWriter::default();
        w.push_pairs(&[mdb, 9, 0, 3, 0, 4, 0b1111, 4]);
        let p23_01 = if sfc == 5 { 21 } else { 0 } + if gr0_bv1 != 0 { 3 } else { 0 };
        let p23_11 = if gr1_bv1 != 0 { 3 } else { 0 };
        w.push_pairs(&[p23_00, 12, 0, 32, 0, 15]);
        w.push_pairs(&[
            p23_01, 12, gr0_bv1, 9, 190, 8, sfc, 4, 0, 1, 1, 5, 0, 10, 7, 4, 0, 6,
        ]);
        w.push_pairs(&[0, 32, 0, 27]);
        w.push_pairs(&[
            p23_11, 12, gr1_bv1, 9, 190, 8, sfc, 4, 0, 1, 1, 5, 0, 10, 7, 4, 0, 6,
        ]);
        let skip_pad = p23_00.saturating_sub(mdb * 8);
        if skip_pad > 0 {
            w.push(0, skip_pad);
        }
        if sfc == 5 {
            for _ in 0..21 {
                w.push(sf, 1);
            }
        }
        if gr0_bv1 != 0 {
            w.push(0b010, 3);
        }
        if gr1_bv1 != 0 {
            w.push(0b010, 3);
        }
        w.write_into(&mut f[4..]);
        f
    };

    let limits = Mp3Limits::default();
    let (mut exact_out, mut partial_out) = (Vec::new(), Vec::new());
    let _ = assert_ok(decode_mp3_into(&build(2, 16, 1, 0, 0, 0), &limits, &mut exact_out));
    let _ = assert_ok(decode_mp3_into(&build(1, 12, 1, 0, 0, 0), &limits, &mut partial_out));
    assert_eq!(exact_out.len(), 1152 * 2);
    assert_eq!(exact_out, partial_out);
    assert_eq!(ch_peak(&exact_out, 0), 0.0);
    assert!(ch_peak(&exact_out, 1) > 1e-4);

    let (mut sf0_out, mut sf1_out) = (Vec::new(), Vec::new());
    let _ = assert_ok(decode_mp3_into(&build(2, 16, 0, 1, 5, 0), &limits, &mut sf0_out));
    let _ = assert_ok(decode_mp3_into(&build(2, 16, 0, 1, 5, 1), &limits, &mut sf1_out));
    assert_eq!(ch_peak(&sf0_out, 0), 0.0);
    assert_eq!(ch_peak(&sf1_out, 0), 0.0);
    let (p0, p1) = (ch_peak(&sf0_out, 1), ch_peak(&sf1_out, 1));
    assert!(p0 > 1e-4 && p1 > 1e-4);
    assert!((p0 / p1 - core::f32::consts::SQRT_2).abs() < 1e-3);
}

#[test]
fn skip_corrupt_packets_handles_truncated_trailing_mp3_and_overlapping_id3v1() {
    let intact_raw = assert_ok(rune_audio::decode(TINY_M1_LAME));
    let intact_trim = assert_ok(rune_audio::decode_trimmed(TINY_M1_LAME));

    // Truncate 40 bytes off the final frame, then append a 128-byte ID3v1 tag overlapping it.
    let truncated_raw = TINY_M1_LAME[..TINY_M1_LAME.len() - 40].to_vec();
    let mut overlapping_id3v1 = truncated_raw.clone();
    overlapping_id3v1.extend_from_slice(b"TAG");
    overlapping_id3v1.resize(overlapping_id3v1.len() + 125, 0);

    let strict_opts = rune_audio::DecodeOptions::default();
    let tolerant_raw_opts = rune_audio::DecodeOptions {
        apply_trim: false,
        skip_corrupt_packets: true,
        ..rune_audio::DecodeOptions::default()
    };
    let tolerant_trim_opts = rune_audio::DecodeOptions {
        apply_trim: true,
        skip_corrupt_packets: true,
        ..rune_audio::DecodeOptions::default()
    };

    for input in [&overlapping_id3v1, &truncated_raw] {
        // Strict entrypoints keep failing with UnexpectedEof.
        let mut out = Vec::new();
        assert_eq!(
            decode_mp3_into(input, &Mp3Limits::default(), &mut out),
            Err(Mp3Error::UnexpectedEof)
        );
        assert_eq!(rune_audio::decode(input), Err(rune_audio::AudioError::UnexpectedEof));
        assert_eq!(
            rune_audio::decode_trimmed(input),
            Err(rune_audio::AudioError::UnexpectedEof)
        );
        assert_eq!(
            rune_audio::decode_with_options(input, &strict_opts),
            Err(rune_audio::AudioError::UnexpectedEof)
        );

        // Tolerant decode stops at EOS after the 3 complete audio frames (3 * 1152 = 3456).
        let raw = assert_ok(rune_audio::decode_with_options(input, &tolerant_raw_opts));
        assert_eq!(raw.audio.frame_count(), 3_456);
        assert_eq!(raw.audio.samples(), &intact_raw.samples()[..3_456]);

        // Gapless trim removes leading delay without over-trimming padding from the dropped frame.
        let trimmed = assert_ok(rune_audio::decode_with_options(input, &tolerant_trim_opts));
        assert_eq!((trimmed.leading_trimmed, trimmed.trailing_trimmed), (1_105, 0));
        assert_eq!(trimmed.audio.frame_count(), 2_351);
        assert_eq!(trimmed.audio.samples(), &intact_trim.audio.samples()[..2_351]);
    }

    // Zero decoded audio frames followed by a truncated frame still fails with UnexpectedEof.
    let info_then_truncated = &TINY_M1_LAME[..182 + 40];
    assert_eq!(
        rune_audio::decode_with_options(info_then_truncated, &tolerant_raw_opts),
        Err(rune_audio::AudioError::UnexpectedEof)
    );

    let bad_frame = make_m1_gr0(0, 400, 0, 0, 0);
    let good_frame = make_silent_m1_mono(false, false, 0);
    let mut corrupt_then_truncated = bad_frame;
    corrupt_then_truncated.extend_from_slice(&good_frame[..100]);
    assert_eq!(
        rune_audio::decode_with_options(&corrupt_then_truncated, &tolerant_raw_opts),
        Err(rune_audio::AudioError::UnexpectedEof)
    );
    assert_eq!(
        rune_audio::decode_with_options(&good_frame[..100], &tolerant_raw_opts),
        Err(rune_audio::AudioError::UnexpectedEof)
    );
}

#[test]
fn lame_tail_trim_handles_partial_trim_skipped_interior_and_short_tail() {
    let make_mono_info = |frames: Option<u32>, delay: u32, padding: u32| {
        let mut frame = make_frame([0xFF, 0xFB, 0x90, 0xC0], 417);
        let off = 4 + 17;
        frame[off..off + 4].copy_from_slice(b"Info");
        let lame = match frames {
            Some(n) => {
                frame[off + 4..off + 8].copy_from_slice(&1u32.to_be_bytes());
                frame[off + 8..off + 12].copy_from_slice(&n.to_be_bytes());
                off + 12
            }
            None => off + 8,
        };
        frame[lame..lame + 9].copy_from_slice(b"LAME3.100");
        let trim = ((delay & 0x0FFF) << 12) | (padding & 0x0FFF);
        frame[lame + 21] = ((trim >> 16) & 0xFF) as u8;
        frame[lame + 22] = ((trim >> 8) & 0xFF) as u8;
        frame[lame + 23] = (trim & 0xFF) as u8;
        let crc = crc16_ibm(&frame[..lame + 34]);
        frame[lame + 34..lame + 36].copy_from_slice(&crc.to_be_bytes());
        frame
    };

    // delay=576 -> effective 1105; padding=2029 -> effective 1500 (> 1152, leaving 348 after 1 drop).
    let good = make_silent_m1_mono(false, false, 0);
    let bad = make_m1_gr0(0, 400, 0, 0, 0);
    let opts = rune_audio::DecodeOptions {
        apply_trim: true,
        skip_corrupt_packets: true,
        ..rune_audio::DecodeOptions::default()
    };

    // Non-saturating trim: 3 good + 1 truncated final frame (3456 - 1105 - 348 = 2003).
    let mut partial = make_mono_info(Some(4), 576, 2_029);
    partial.extend_from_slice(&repeat_frame(&good, 3));
    partial.extend_from_slice(&good[..100]);
    let dec = assert_ok(rune_audio::decode_with_options(&partial, &opts));
    assert_eq!((dec.leading_trimmed, dec.trailing_trimmed, dec.audio.frame_count()), (1_105, 348, 2_003));

    // Skipped interior corrupt frame must not count as a missing tail frame (2304 - 1105 - 348 = 851).
    let mut interior = make_mono_info(Some(4), 576, 2_029);
    for chunk in [good.as_slice(), bad.as_slice(), good.as_slice(), &good[..100]] {
        interior.extend_from_slice(chunk);
    }
    let dec = assert_ok(rune_audio::decode_with_options(&interior, &opts));
    assert_eq!((dec.leading_trimmed, dec.trailing_trimmed, dec.audio.frame_count()), (1_105, 348, 851));

    // 1-3 byte partial trailing headers and non-sync bytes before a truncated frame.
    let mut junk_then_trunc = vec![0x00, 0x00];
    junk_then_trunc.extend_from_slice(&good[..100]);
    for frames in [Some(4), None] {
        for tail in [&good[..1], &good[..2], &good[..3], junk_then_trunc.as_slice()] {
            let mut stream = make_mono_info(frames, 576, 2_029);
            stream.extend_from_slice(&repeat_frame(&good, 3));
            stream.extend_from_slice(tail);
            let dec = assert_ok(rune_audio::decode_with_options(&stream, &opts));
            assert_eq!((dec.leading_trimmed, dec.trailing_trimmed, dec.audio.frame_count()), (1_105, 348, 2_003));
        }
    }

    // Intact stream matching total_frames plus a trailing 0xFF junk byte keeps full padding trim.
    let mut intact_junk = make_mono_info(Some(4), 576, 2_029);
    intact_junk.extend_from_slice(&repeat_frame(&good, 4));
    intact_junk.push(0xFF);
    let dec = assert_ok(rune_audio::decode_with_options(&intact_junk, &opts));
    assert_eq!((dec.leading_trimmed, dec.trailing_trimmed, dec.audio.frame_count()), (1_105, 1_500, 2_003));

    // Real LAME fixture with ID3v1 overlapping 2 bytes into frame 4 (starts at byte 495).
    let mut tiny_short = TINY_M1_LAME[..497].to_vec();
    tiny_short.extend_from_slice(b"TAG");
    tiny_short.resize(tiny_short.len() + 125, 0);
    let dec = assert_ok(rune_audio::decode_with_options(&tiny_short, &opts));
    assert_eq!((dec.leading_trimmed, dec.trailing_trimmed, dec.audio.frame_count()), (1_105, 0, 2_351));
}
