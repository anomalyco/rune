#![forbid(unsafe_code)]

extern crate alloc;

#[path = "../src/mp3/mod.rs"]
mod mp3;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::error::Error;

use mp3::{
    ChannelMode, DEFAULT_MAX_BYTES, DEFAULT_MAX_FRAMES, LAYER3_DECODER_DELAY, Mp3Decoder, Mp3Error,
    Mp3Gapless, Mp3Info, Mp3Limits, MpegVersion, decode_mp3_into, probe_mp3,
};

/// Real `libmp3lame` MPEG-1 44.1 kHz mono 440 Hz sine (56 kbps `Info` + LAME tag, four 32 kbps
/// audio frames; 600 bytes total).
const TINY_M1_LAME: &[u8] = &[
    0xFF, 0xFB, 0x40, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x49, 0x6E, 0x66, 0x6F, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00,
    0x04, 0x00, 0x00, 0x02, 0x58, 0x00, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A,
    0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0x7A, 0xA6, 0xA6,
    0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6,
    0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xA6, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3,
    0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3, 0xD3,
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x4C, 0x61, 0x76,
    0x63, 0x36, 0x33, 0x2E, 0x31, 0x2E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x24, 0x05, 0x6A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x58, 0x03, 0x80, 0x3D,
    0x6A, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFB, 0x10, 0xC4, 0x00, 0x00, 0x04, 0x74, 0x13, 0x55,
    0x54, 0x90, 0x80, 0x30, 0xA6, 0x09, 0xAF, 0x37, 0x1A, 0x20, 0x02, 0x00, 0x01, 0xAD, 0x39, 0x40,
    0x00, 0x01, 0x59, 0x3A, 0x3D, 0x50, 0x50, 0x08, 0x06, 0x09, 0x01, 0xF0, 0x7C, 0x1F, 0x07, 0xCA,
    0x02, 0x00, 0x80, 0x61, 0x10, 0x7C, 0x1F, 0xD4, 0x08, 0x3B, 0x13, 0x87, 0xF8, 0x83, 0x70, 0x04,
    0x93, 0xF6, 0xC0, 0x60, 0x38, 0x1C, 0x0E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x89, 0x2A, 0x99,
    0x14, 0x64, 0x08, 0xE9, 0x02, 0x48, 0x16, 0xA3, 0xF7, 0x85, 0x01, 0xF0, 0x13, 0x1B, 0xF0, 0x22,
    0x94, 0x2F, 0xA8, 0x1A, 0x12, 0xFC, 0x24, 0x0D, 0x2A, 0x0A, 0x00, 0x18, 0x30, 0x00, 0xFF, 0xFB,
    0x12, 0xC4, 0x02, 0x83, 0xC5, 0x58, 0x1D, 0x20, 0x1D, 0xE0, 0x00, 0x28, 0x9B, 0x03, 0xE3, 0x41,
    0xAF, 0x68, 0x4C, 0xCC, 0x09, 0x00, 0xBC, 0x40, 0x04, 0x86, 0x00, 0xE0, 0x78, 0x67, 0xEE, 0xF6,
    0xA6, 0x63, 0x03, 0x96, 0x61, 0xC4, 0x11, 0x26, 0x0C, 0x00, 0x7E, 0x60, 0x42, 0x06, 0x06, 0x05,
    0x20, 0x4C, 0x60, 0x5E, 0x03, 0xC5, 0x9A, 0xB4, 0x95, 0x87, 0x98, 0x20, 0x86, 0x64, 0xF9, 0xC4,
    0xB4, 0x61, 0x7E, 0x28, 0xA6, 0xAB, 0xD4, 0xA2, 0x6A, 0x7E, 0x28, 0xA6, 0x18, 0x40, 0xCC, 0x73,
    0xDE, 0x99, 0xF4, 0xA6, 0x68, 0xF1, 0x9B, 0x8E, 0x62, 0x42, 0xB8, 0x94, 0xE0, 0x9B, 0xBE, 0x9A,
    0x30, 0x27, 0x00, 0xF3, 0x00, 0x10, 0x01, 0xFF, 0xFB, 0x10, 0xC4, 0x03, 0x80, 0x05, 0x64, 0x21,
    0x1C, 0x15, 0xE0, 0x00, 0x28, 0x97, 0x07, 0x2B, 0x03, 0x30, 0x50, 0x00, 0x30, 0x06, 0x06, 0x43,
    0x0A, 0x80, 0xD0, 0x31, 0x3C, 0x26, 0x03, 0x3F, 0x4A, 0x44, 0x34, 0xE9, 0x02, 0x90, 0x68, 0x17,
    0x90, 0x80, 0x03, 0x15, 0x22, 0x00, 0x71, 0x90, 0x3F, 0x03, 0x00, 0x8A, 0x6B, 0xC3, 0xF7, 0xC4,
    0x5C, 0x21, 0xE3, 0x4B, 0x2D, 0x34, 0xCB, 0xFA, 0x99, 0x9E, 0x89, 0x2F, 0xC3, 0xC5, 0xAE, 0xFD,
    0xEC, 0xE9, 0xAD, 0x60, 0x8A, 0x86, 0xE2, 0xE0, 0x35, 0x3E, 0x5C, 0x4E, 0xB9, 0xDC, 0xF9, 0x96,
    0x7D, 0xC7, 0x08, 0x7F, 0x73, 0xDB, 0x00, 0x00, 0x00, 0x0E, 0x24, 0xA2, 0x6C, 0x00, 0x25, 0xFF,
    0xFB, 0x12, 0xC4, 0x04, 0x83, 0xC3, 0xA0, 0x01, 0x1B, 0xBC, 0x31, 0x80, 0x20, 0x00, 0x00, 0x34,
    0x80, 0x00, 0x00, 0x04, 0x05, 0x4E, 0x88, 0x8F, 0x71, 0x15, 0xEB, 0xCB, 0x1E, 0xA3, 0xAC, 0xEA,
    0x3A, 0xC3, 0x5F, 0xA7, 0xE9, 0xFE, 0x77, 0x95, 0x4C, 0x41, 0x4D, 0x45, 0x33, 0x2E, 0x31, 0x30,
    0x30, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
    0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55,
];

/// Real `libmp3lame` MPEG-2 22.05 kHz joint-stereo 440/880 Hz dual sine (six 24 kbps frames with
/// short/start/stop blocks and mid-side stereo; 470 bytes total).
const TINY_M2_JS: &[u8] = &[
    0xFF, 0xF3, 0x30, 0x64, 0x00, 0x04, 0x18, 0x35, 0x5E, 0x7C, 0xA1, 0x84, 0x01, 0x03, 0xA0, 0x02,
    0xC5, 0xA1, 0x43, 0x08, 0x01, 0x20, 0x1B, 0x96, 0xD0, 0xEE, 0xEE, 0xEE, 0xFA, 0x3B, 0xBB, 0xBB,
    0xBF, 0xFC, 0x40, 0x80, 0x00, 0x02, 0x03, 0x30, 0x7C, 0xBB, 0xF0, 0x41, 0xD8, 0x3E, 0xFE, 0x72,
    0x8F, 0x3F, 0xCA, 0x3B, 0x40, 0x7F, 0xD0, 0x00, 0x80, 0x78, 0x79, 0xFE, 0x06, 0x1E, 0x1E, 0x1F,
    0xFF, 0xD0, 0xF0, 0xF5, 0x95, 0x95, 0x43, 0xDF, 0x43, 0xF8, 0xA6, 0x30, 0xC4, 0xB8, 0xFF, 0xF3,
    0x32, 0x44, 0x09, 0x03, 0xAC, 0x2B, 0x54, 0x00, 0xCC, 0x88, 0x00, 0x06, 0xD8, 0x7A, 0xB4, 0x01,
    0x87, 0xC0, 0x00, 0x17, 0xC2, 0x0E, 0x0B, 0x68, 0x34, 0xF3, 0x94, 0x4D, 0x54, 0xE2, 0x49, 0x62,
    0x14, 0x04, 0x07, 0x83, 0x47, 0xB5, 0x82, 0xA7, 0x1D, 0xE3, 0x61, 0xDF, 0x1A, 0x82, 0xDF, 0x8F,
    0x07, 0x29, 0x2E, 0x64, 0xA2, 0x2D, 0xC3, 0xF2, 0xA0, 0x24, 0x1E, 0x6A, 0xD4, 0xD4, 0xDC, 0x4A,
    0x12, 0xF0, 0x69, 0x00, 0x8C, 0xFE, 0x08, 0xDB, 0x64, 0xF9, 0x52, 0xCD, 0x30, 0xFF, 0xF3, 0x30,
    0x44, 0x0A, 0x03, 0xD0, 0x25, 0x46, 0xA0, 0xCD, 0x80, 0x00, 0x07, 0xA8, 0x8E, 0x60, 0x01, 0x80,
    0xE8, 0x00, 0x79, 0x46, 0x76, 0x6A, 0x27, 0xEA, 0x16, 0x61, 0x75, 0xE7, 0x44, 0x28, 0x8A, 0x63,
    0x57, 0xAE, 0x79, 0xAE, 0x0F, 0xB0, 0xE0, 0x70, 0x58, 0x6F, 0x99, 0xB0, 0x67, 0x10, 0x3C, 0x38,
    0x28, 0x99, 0xB5, 0x99, 0x98, 0xCA, 0x20, 0x98, 0x36, 0x25, 0x1A, 0xA9, 0x69, 0x19, 0x1A, 0x0D,
    0x6F, 0x5F, 0xF7, 0xBF, 0xED, 0xAA, 0xFD, 0xFD, 0xDE, 0x6E, 0xD0, 0xFF, 0xF3, 0x32, 0x44, 0x05,
    0x03, 0x84, 0x33, 0x5C, 0x00, 0xCC, 0x08, 0x00, 0x06, 0xC0, 0x8E, 0xB4, 0x01, 0x81, 0x98, 0x00,
    0xE3, 0x70, 0x54, 0x97, 0x87, 0x24, 0xA8, 0xF0, 0x28, 0x15, 0xE6, 0x85, 0x7B, 0xF1, 0x64, 0x38,
    0xE7, 0x78, 0x63, 0xE8, 0x29, 0xFE, 0xE4, 0x7C, 0x1E, 0x81, 0xE0, 0x47, 0x81, 0x12, 0x85, 0x10,
    0xB2, 0x02, 0xD9, 0x1C, 0x63, 0x90, 0x02, 0x24, 0x30, 0xBF, 0x27, 0xDD, 0xDC, 0xB9, 0x0F, 0xAB,
    0xFE, 0xE4, 0x55, 0x9B, 0xE6, 0x80, 0xAF, 0x00, 0xA1, 0x3F, 0xFF, 0xF3, 0x30, 0x64, 0x07, 0x03,
    0xB4, 0x4F, 0x5C, 0x00, 0xC3, 0x9C, 0x00, 0x06, 0x90, 0x7E, 0xA4, 0x01, 0x8D, 0x50, 0x00, 0x88,
    0xC0, 0xB8, 0x5D, 0xF8, 0x8C, 0x25, 0x15, 0xFC, 0x78, 0xE1, 0xD3, 0xDD, 0x21, 0x21, 0x2F, 0xCA,
    0xB8, 0x34, 0xDF, 0xCA, 0xAC, 0x60, 0xED, 0x1C, 0xBE, 0x3F, 0x06, 0xD7, 0x80, 0xEA, 0x13, 0xAF,
    0x15, 0x82, 0xA8, 0x0C, 0xFE, 0x2A, 0x8B, 0x24, 0xBC, 0xA8, 0x69, 0xBC, 0xA8, 0xD3, 0xBF, 0x24,
    0x4C, 0x41, 0x4D, 0x45, 0x33, 0x2E, 0x31, 0x30, 0xFF, 0xF3, 0x30, 0x64, 0x08, 0x00, 0x00, 0x01,
    0xA4, 0x00, 0xE0, 0x00, 0x00, 0x00, 0x00, 0x03, 0x48, 0x01, 0xC0, 0x00, 0x00, 0x30, 0xAA, 0xAA,
    0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
    0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
    0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
    0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
];

#[derive(Default)]
struct MsbWriter {
    bits: Vec<u8>,
}

impl MsbWriter {
    fn push(&mut self, val: u32, count: u32) {
        for i in (0..count).rev() {
            self.bits.push(((val >> i) & 1) as u8);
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
    let mut frame = vec![0u8; 208];
    frame[0] = 0xFF;
    frame[1] = 0xF3;
    frame[2] = 0x80;
    frame[3] = 0xC0;
    frame
}

fn make_silent_m25_mono() -> Vec<u8> {
    let mut frame = vec![0u8; 72];
    frame[0] = 0xFF;
    frame[1] = 0xE3;
    frame[2] = 0x18;
    frame[3] = 0xC0;
    frame
}

fn make_tone_m1_mono_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0xC0;
    let mut w = MsbWriter::default();
    w.push(0, 9);
    w.push(0, 5);
    w.push(0, 4);
    for _ in 0..2 {
        w.push(3, 12);
        w.push(1, 9);
        w.push(190, 8);
        w.push(0, 4);
        w.push(0, 1);
        w.push(1, 5);
        w.push(0, 5);
        w.push(0, 5);
        w.push(7, 4);
        w.push(0, 3);
        w.push(0, 1);
        w.push(0, 1);
        w.push(0, 1);
    }
    // Table 1: (1, 0) is code 0b01 (2 bits) plus sign bit 0.
    w.push(0b01, 2);
    w.push(0, 1);
    w.push(0b01, 2);
    w.push(0, 1);
    w.write_into(&mut frame[4..]);
    frame
}

fn make_mixed_m1_frame() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0xC0;
    let mut w = MsbWriter::default();
    w.push(0, 9);
    w.push(0, 5);
    w.push(0, 4);
    for _ in 0..2 {
        w.push(59, 12);
        w.push(20, 9);
        w.push(190, 8);
        w.push(5, 4);
        w.push(1, 1);
        w.push(2, 2);
        w.push(1, 1);
        w.push(1, 5);
        w.push(1, 5);
        w.push(1, 3);
        w.push(2, 3);
        w.push(0, 3);
        w.push(0, 1);
        w.push(1, 1);
        w.push(0, 1);
    }
    for _ in 0..2 {
        for i in 0..35 {
            w.push(u32::from(i == 7 || i == 8), 1);
        }
        for pair in 0..20 {
            if pair == 15 || pair == 18 {
                w.push(0b01, 2);
                w.push(0, 1);
            } else {
                w.push(0b1, 1);
            }
        }
    }
    w.write_into(&mut frame[4..]);
    frame
}

fn make_m2_intensity_frame(scale_bit: u32, pos: u32) -> Vec<u8> {
    let mut frame = vec![0u8; 208];
    frame[0] = 0xFF;
    frame[1] = 0xF3;
    frame[2] = 0x80;
    frame[3] = 0x50;
    let mut w = MsbWriter::default();
    w.push(0, 8);
    w.push(0, 2);
    w.push(3, 12);
    w.push(1, 9);
    w.push(185, 8);
    w.push(0, 9);
    w.push(0, 1);
    w.push(1, 5);
    w.push(0, 5);
    w.push(0, 5);
    w.push(7, 4);
    w.push(0, 3);
    w.push(0, 1);
    w.push(0, 1);

    w.push(21, 12);
    w.push(0, 9);
    w.push(185, 8);
    w.push((108 << 1) | scale_bit, 9);
    w.push(0, 1);
    w.push(0, 5);
    w.push(0, 5);
    w.push(0, 5);
    w.push(7, 4);
    w.push(0, 3);
    w.push(0, 1);
    w.push(0, 1);

    w.push(0b01, 2);
    w.push(0, 1);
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
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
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

fn make_vbri_frame(frames: u32) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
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

fn touch_info(info: &Mp3Info) {
    let _fields = (
        info.version,
        info.sample_rate,
        info.channels,
        info.bitrate,
        info.channel_mode,
        info.total_frames,
        info.gapless.encoder_delay,
        info.gapless.encoder_padding,
        info.gapless.total_frames,
        info.gapless.decoder_delay,
    );
}

#[test]
fn public_constants_and_error_display() {
    assert_eq!(LAYER3_DECODER_DELAY, 529);
    let defaults = Mp3Limits::default();
    assert_eq!(defaults.max_frames, DEFAULT_MAX_FRAMES);
    assert_eq!(defaults.max_bytes, DEFAULT_MAX_BYTES);

    let gap = Mp3Gapless::default();
    assert_eq!(gap.encoder_delay, 0);
    assert_eq!(gap.encoder_padding, 0);
    assert_eq!(gap.total_frames, None);
    assert_eq!(gap.decoder_delay, 529);
    assert_eq!(gap.effective_delay(), 529);
    assert_eq!(gap.effective_padding(), 0);
    assert_eq!(gap.trimmed_frames(), None);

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
    assert_eq!(info.version, MpegVersion::Mpeg1);
    assert_eq!(info.sample_rate, 44_100);
    assert_eq!(info.channels, 1);
    assert_eq!(info.bitrate, 128_000);
    assert_eq!(info.channel_mode, ChannelMode::Mono);
    touch_info(&info);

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
    let empty: [u8; 0] = [];
    assert_eq!(probe_mp3(&empty), Err(Mp3Error::UnexpectedEof));
    let two: [u8; 2] = [0xFF, 0xFB];
    assert_eq!(probe_mp3(&two), Err(Mp3Error::UnexpectedEof));

    let layer1: [u8; 4] = [0xFF, 0xFF, 0x90, 0xC0];
    assert_eq!(probe_mp3(&layer1), Err(Mp3Error::UnsupportedFormat));
    let layer2: [u8; 4] = [0xFF, 0xFD, 0x90, 0xC0];
    assert_eq!(probe_mp3(&layer2), Err(Mp3Error::UnsupportedFormat));
    let free_fmt: [u8; 4] = [0xFF, 0xFB, 0x00, 0xC0];
    assert_eq!(probe_mp3(&free_fmt), Err(Mp3Error::UnsupportedFormat));

    let res_ver: [u8; 4] = [0xFF, 0xEB, 0x90, 0xC0];
    assert_eq!(probe_mp3(&res_ver), Err(Mp3Error::InvalidHeader));
    let res_lay: [u8; 4] = [0xFF, 0xF9, 0x90, 0xC0];
    assert_eq!(probe_mp3(&res_lay), Err(Mp3Error::InvalidHeader));
    let res_br: [u8; 4] = [0xFF, 0xFB, 0xF0, 0xC0];
    assert_eq!(probe_mp3(&res_br), Err(Mp3Error::InvalidHeader));
    let res_sr: [u8; 4] = [0xFF, 0xFB, 0x9C, 0xC0];
    assert_eq!(probe_mp3(&res_sr), Err(Mp3Error::InvalidHeader));
    let no_sync: [u8; 8] = [0x00; 8];
    assert_eq!(probe_mp3(&no_sync), Err(Mp3Error::InvalidHeader));

    let trunc_frame: [u8; 16] = [0xFF, 0xFB, 0x90, 0xC0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(probe_mp3(&trunc_frame), Err(Mp3Error::UnexpectedEof));

    // Stereo, DualChannel, JointStereo, MPEG-2, MPEG-2.5, and CRC flag.
    let mut stereo = vec![0u8; 384];
    stereo[0] = 0xFF;
    stereo[1] = 0xFB;
    stereo[2] = 0x94;
    stereo[3] = 0x00;
    let st_info = assert_ok(probe_mp3(&stereo));
    assert_eq!(st_info.sample_rate, 48_000);
    assert_eq!(st_info.channels, 2);
    assert_eq!(st_info.channel_mode, ChannelMode::Stereo);

    let mut dual = vec![0u8; 417];
    dual[0] = 0xFF;
    dual[1] = 0xFB;
    dual[2] = 0x90;
    dual[3] = 0x80;
    assert_eq!(
        assert_ok(probe_mp3(&dual)).channel_mode,
        ChannelMode::DualChannel
    );

    let mut js = vec![0u8; 417];
    js[0] = 0xFF;
    js[1] = 0xFB;
    js[2] = 0x90;
    js[3] = 0x70;
    assert_eq!(
        assert_ok(probe_mp3(&js)).channel_mode,
        ChannelMode::JointStereo {
            mid_side: true,
            intensity: true,
        }
    );

    let m2 = make_silent_m2_mono();
    let m2_info = assert_ok(probe_mp3(&m2));
    assert_eq!(m2_info.version, MpegVersion::Mpeg2);
    assert_eq!(m2_info.sample_rate, 22_050);

    let m25 = make_silent_m25_mono();
    let m25_info = assert_ok(probe_mp3(&m25));
    assert_eq!(m25_info.version, MpegVersion::Mpeg2p5);
    assert_eq!(m25_info.sample_rate, 8_000);
}

#[test]
fn xing_info_lame_and_vbri_metadata_frames_are_skipped() {
    let xing = make_xing_lame_frame(b"Xing", 10, 576, 1200, b"LAME3.100", true);
    let mut audio = vec![0u8; 417];
    audio[0] = 0xFF;
    audio[1] = 0xFB;
    audio[2] = 0x90;
    audio[3] = 0x00;

    let mut stream = Vec::new();
    stream.extend_from_slice(&xing);
    stream.extend_from_slice(&audio);

    let probed = assert_ok(probe_mp3(&stream));
    assert_eq!(probed.gapless.encoder_delay, 576);
    assert_eq!(probed.gapless.encoder_padding, 1200);
    assert_eq!(probed.gapless.decoder_delay, 529);
    assert_eq!(probed.gapless.total_frames, Some(11_520));
    assert_eq!(probed.gapless.effective_delay(), 1105);
    assert_eq!(probed.gapless.effective_padding(), 671);
    assert_eq!(probed.gapless.trimmed_frames(), Some(9744));

    let mut out = Vec::new();
    let decoded = assert_ok(decode_mp3_into(&stream, &Mp3Limits::default(), &mut out));
    assert_eq!(decoded.total_frames, Some(1152));
    assert_eq!(out.len(), 2304);

    // Bad LAME CRC keeps Xing frame count and skips frame, but zeroes untrusted delay/padding.
    let bad_crc = make_xing_lame_frame(b"Info", 4, 576, 900, b"LAME3.100", false);
    let bad_info = assert_ok(probe_mp3(&bad_crc));
    assert_eq!(bad_info.gapless.total_frames, Some(4608));
    assert_eq!(bad_info.gapless.encoder_delay, 0);
    assert_eq!(bad_info.gapless.encoder_padding, 0);

    // VBRI metadata frame reports frame count and is skipped from PCM output.
    let vbri = make_vbri_frame(8);
    let mut vbri_stream = Vec::new();
    vbri_stream.extend_from_slice(&vbri);
    vbri_stream.extend_from_slice(&audio);
    let v_info = assert_ok(probe_mp3(&vbri_stream));
    assert_eq!(v_info.gapless.total_frames, Some(9216));
    assert_eq!(v_info.gapless.encoder_delay, 0);
    let mut dec = Mp3Decoder::default();
    let mut v_out = Vec::new();
    assert_eq!(assert_ok(dec.decode_frame(&vbri, &mut v_out)), 0);
    assert!(v_out.is_empty());
    assert_eq!(assert_ok(dec.decode_frame(&audio, &mut v_out)), 1152);
    assert_eq!(v_out.len(), 2304);
}

#[test]
fn real_libmp3lame_mpeg1_and_mpeg2_parity() {
    let info1 = assert_ok(probe_mp3(TINY_M1_LAME));
    assert_eq!(info1.version, MpegVersion::Mpeg1);
    assert_eq!(info1.sample_rate, 44_100);
    assert_eq!(info1.channels, 1);
    assert_eq!(info1.bitrate, 32_000);
    assert_eq!(info1.gapless.encoder_delay, 576);
    assert_eq!(info1.gapless.encoder_padding, 1386);
    assert_eq!(info1.gapless.total_frames, Some(4608));
    assert_eq!(info1.gapless.trimmed_frames(), Some(2646));

    let mut out1 = Vec::new();
    let dec1 = assert_ok(decode_mp3_into(
        TINY_M1_LAME,
        &Mp3Limits::default(),
        &mut out1,
    ));
    assert_eq!(dec1.total_frames, Some(4608));
    assert_eq!(out1.len(), 4608);
    let start1 = dec1.gapless.effective_delay() as usize;
    let end1 = out1.len() - dec1.gapless.effective_padding() as usize;
    let trimmed1 = &out1[start1..end1];
    assert_eq!(trimmed1.len(), 2646);
    let cps1 = [
        (100, 0.00492265f32),
        (500, -0.00170068f32),
        (1200, -0.0202776f32),
        (2000, -0.0334363f32),
    ];
    for &(idx, expected) in &cps1 {
        assert!(
            (trimmed1[idx] - expected).abs() < 1e-4,
            "m1[{idx}]: {} vs {expected}",
            trimmed1[idx]
        );
    }

    let mut out2 = Vec::new();
    let mut dec = Mp3Decoder::new();
    let dec2 = assert_ok(dec.decode_all_into(TINY_M2_JS, &mut out2));
    assert_eq!(dec2.version, MpegVersion::Mpeg2);
    assert_eq!(dec2.sample_rate, 22_050);
    assert_eq!(dec2.channels, 2);
    assert_eq!(dec2.bitrate, 24_000);
    assert_eq!(dec2.total_frames, Some(3456));
    assert_eq!(out2.len(), 6912);
    let cps2 = [
        (1500, 0.000864950f32),
        (1501, 0.00110001f32),
        (3000, -0.0818716f32),
        (3001, -0.118134f32),
        (4000, -0.0914803f32),
        (4001, -0.116597f32),
    ];
    for &(idx, expected) in &cps2 {
        assert!(
            (out2[idx] - expected).abs() < 1e-4,
            "m2[{idx}]: {} vs {expected}",
            out2[idx]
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
    let tone = make_tone_m1_mono_frame();
    let mut tone_stream = Vec::new();
    tone_stream.extend_from_slice(&tone);
    tone_stream.extend_from_slice(&tone);
    tone_stream.extend_from_slice(&tone);
    let _info = assert_ok(decode_mp3_into(
        &tone_stream,
        &Mp3Limits::default(),
        &mut out,
    ));
    assert!(out.iter().all(|s| s.is_finite()));
    assert!(out.iter().any(|&s| s.abs() > 1e-3));

    let mixed = make_mixed_m1_frame();
    let mut mixed_stream = Vec::new();
    mixed_stream.extend_from_slice(&mixed);
    mixed_stream.extend_from_slice(&mixed);
    mixed_stream.extend_from_slice(&mixed);
    let _info = assert_ok(decode_mp3_into(
        &mixed_stream,
        &Mp3Limits::default(),
        &mut out,
    ));
    assert!(out.iter().all(|s| s.is_finite()));
    assert!(out.iter().any(|&s| s.abs() > 1e-3));

    // Synthetic MPEG-2 intensity stereo frames (pos=7 with slen=3 is valid in MPEG-2).
    let is_frame = make_m2_intensity_frame(0, 7);
    let mut is_stream = Vec::new();
    is_stream.extend_from_slice(&is_frame);
    is_stream.extend_from_slice(&is_frame);
    let _info = assert_ok(decode_mp3_into(&is_stream, &Mp3Limits::default(), &mut out));
    assert!(out.iter().all(|s| s.is_finite()));
    let left_peak = out.iter().step_by(2).fold(0.0f32, |a, &s| a.max(s.abs()));
    let right_peak = out
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0.0f32, |a, &s| a.max(s.abs()));
    assert!(left_peak > 1e-3 && right_peak > left_peak);
}

#[test]
fn limits_and_atomic_error_handling() {
    let frame = make_silent_m1_mono(false, false, 0);
    let sentinel: [f32; 3] = [0.25, -0.5, 0.75];
    let mut out = sentinel.to_vec();

    let tiny_frames = Mp3Limits {
        max_frames: 512,
        max_bytes: DEFAULT_MAX_BYTES,
    };
    assert_eq!(
        decode_mp3_into(&frame, &tiny_frames, &mut out),
        Err(Mp3Error::FramesExceeded)
    );
    assert_eq!(out.as_slice(), sentinel.as_slice());

    let tiny_bytes = Mp3Limits {
        max_frames: DEFAULT_MAX_FRAMES,
        max_bytes: 1024,
    };
    assert_eq!(
        decode_mp3_into(&frame, &tiny_bytes, &mut out),
        Err(Mp3Error::MemoryLimitExceeded)
    );
    assert_eq!(out.as_slice(), sentinel.as_slice());

    // Decoder state and output stay untouched on invalid big_values > 288 and truncated frame.
    let mut dec = Mp3Decoder::with_limits(Mp3Limits::default());
    let mut bad = make_silent_m1_mono(false, false, 0);
    let mut w = MsbWriter::default();
    w.push(0, 9);
    w.push(0, 5);
    w.push(0, 4);
    w.push(0, 12);
    w.push(400, 9);
    w.write_into(&mut bad[4..]);
    assert_eq!(dec.decode_frame(&bad, &mut out), Err(Mp3Error::InvalidData));
    assert_eq!(out.as_slice(), sentinel.as_slice());
    assert_eq!(
        dec.decode_frame(&frame[..100], &mut out),
        Err(Mp3Error::UnexpectedEof)
    );
    assert_eq!(out.as_slice(), sentinel.as_slice());
}
