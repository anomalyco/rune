//! RFC 6716 Opus decoder (SILK, CELT, and Hybrid), packet framing, and arithmetic range decoder.
//!
//! Pure `#![no_std]` + `alloc`, zero-dependency, and `#![forbid(unsafe_code)]`:
//! - [`toc`]: RFC 6716 §3 TOC byte decoding and packet framing (codes 0–3, CBR/VBR, padding).
//! - [`range`]: RFC 6716 §4.1 arithmetic range decoder matching libopus `entdec.c`, `entcode.c`,
//!   and `laplace.c` bit-for-bit.
//! - [`silk`]: RFC 6716 §4.2 SILK decoder and delay-compensated 48 kHz resampler.
//! - [`celt`]: RFC 6716 §4.3 float-only CELT decoder (48 kHz, start bands `0` and `17`).
//! - [`decoder`]: Full [`OpusDecoder`] combining SILK, CELT, Hybrid, and transition crossfading.

#![forbid(unsafe_code)]

use core::error::Error;
use core::fmt;

pub mod celt;
pub mod decoder;
pub mod range;
pub mod silk;
pub mod toc;

pub use self::celt::{CeltDecoder, CeltError};
pub use self::decoder::{OpusDecoder, parse_dops};
pub use self::range::{
    BITRES, EC_CODE_BITS, EC_CODE_BOT, EC_CODE_EXTRA, EC_CODE_SHIFT, EC_CODE_TOP, EC_MAX_RAW_BITS,
    EC_SYM_BITS, EC_SYM_MAX, EC_UINT_BITS, EC_WINDOW_SIZE, LAPLACE_LOG_MINP, LAPLACE_MINP,
    LAPLACE_NMIN, RangeDecoder,
};
pub use self::silk::{SilkBandwidth, SilkDecoder, SilkError, SilkFrameInfo};
pub use self::toc::{
    FramePacking, MAX_FRAME_BYTES, MAX_FRAMES_PER_PACKET, MAX_PACKET_SAMPLES_48K, OpusPacket, Toc,
    parse_packet,
};

/// Internal Opus reference sample rate in hertz (48 kHz).
pub const SAMPLE_RATE_HZ: u32 = 48_000;

/// Operating mode selected by the 5-bit TOC configuration number (RFC 6716 Table 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpusMode {
    Silk,
    Hybrid,
    Celt,
}

/// Nominal audio bandwidth encoded in the TOC byte (RFC 6716 Table 1 & Table 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OpusBandwidth {
    Narrowband = 0,
    Mediumband = 1,
    Wideband = 2,
    SuperWideband = 3,
    Fullband = 4,
}

impl OpusBandwidth {
    /// Returns the nominal audio bandpass in hertz (`4_000..=20_000`).
    pub const fn audio_bandwidth_hz(self) -> u32 {
        [4_000, 6_000, 8_000, 12_000, 20_000][self as usize]
    }

    /// Returns the effective sampling rate in hertz (`8_000..=48_000`).
    pub const fn effective_sample_rate_hz(self) -> u32 {
        [8_000, 12_000, 16_000, 24_000, 48_000][self as usize]
    }
}

/// Duration of each frame inside an Opus packet (RFC 6716 Table 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OpusFrameSize {
    Ms2_5 = 0,
    Ms5 = 1,
    Ms10 = 2,
    Ms20 = 3,
    Ms40 = 4,
    Ms60 = 5,
}

impl OpusFrameSize {
    /// Returns samples per channel in one frame at 48 kHz (`120..=2_880`).
    pub const fn samples_48k(self) -> u16 {
        [120, 240, 480, 960, 1_920, 2_880][self as usize]
    }

    /// Returns the frame duration in microseconds (`2_500..=60_000`).
    pub const fn duration_us(self) -> u32 {
        self.samples_48k() as u32 * 1_000 / 48
    }

    /// Returns samples per channel at `sample_rate_hz` (exact for 8/12/16/24/48 kHz).
    pub const fn samples_at(self, sample_rate_hz: u32) -> u32 {
        (sample_rate_hz as u64 * self.samples_48k() as u64 / SAMPLE_RATE_HZ as u64) as u32
    }
}

/// Error returned when parsing an RFC 6716 Opus packet or TOC framing header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpusError {
    EmptyPacket,
    TruncatedPacket,
    InvalidFrameCount,
    InvalidFrameLength,
    FrameTooLarge,
    PacketTooLong,
}

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::EmptyPacket => "opus packet is empty",
            Self::TruncatedPacket => "opus packet is truncated",
            Self::InvalidFrameCount => "opus packet frame count must be in 1..=48",
            Self::InvalidFrameLength => "opus CBR packet payload is not divisible by frame count",
            Self::FrameTooLarge => "opus frame exceeds 1275-byte maximum",
            Self::PacketTooLong => "opus packet duration exceeds 120 ms",
        })
    }
}

impl Error for OpusError {}
