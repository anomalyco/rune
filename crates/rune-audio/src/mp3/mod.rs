//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` MPEG-1/2/2.5 Layer III
//! (MP3) audio decoder with `Xing` / `Info` / LAME / `VBRI` gapless metadata parsing.
//!
//! Supports leading ID3v2 (v2.2/v2.3/v2.4, synchsafe sizes and optional footer) and trailing
//! 128-byte ID3v1 tag skipping, sync rescan, optional 16-bit CRC skipping, bit-reservoir
//! reassembly (emitting silence on reservoir underflow), MPEG-1 and MPEG-2/2.5 scalefactors,
//! ISO/IEC 11172-3 Annex B Huffman tables (0..=31 with `linbits` and `count1` quad tables A/B),
//! `x^(4/3)` requantization, joint stereo (mid-side and intensity stereo), short-block
//! reordering, alias reduction, 36-point/12-point hybrid IMDCT (long, start, short, stop, and
//! mixed blocks), and 32-band polyphase synthesis.
//!
//! Decoded PCM is written as interleaved `f32` samples with non-finite values sanitized to `0.0`.
//! `Xing` / `Info` / `VBRI` metadata frames are skipped from PCM output, while raw encoder delay,
//! encoder padding, and the fixed Layer III decoder delay (`529` samples) are reported in
//! [`Mp3Gapless`] for callers to trim.

#![forbid(unsafe_code)]

mod header;
mod huffman;
mod requant_stereo;
mod synth;

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

pub use self::header::{ChannelMode, MpegVersion};
use self::header::{
    FrameHeader, HEADER_LEN, NextFrame, find_first_frame, find_next_frame, parse_frame_header,
    trailing_truncated_samples,
    parse_info_tag, read_side_info, read_u32_be, strip_id3_tags,
};
use self::huffman::{BitReader, BitReservoir, read_huffman_samples};
use self::requant_stereo::{
    process_stereo, read_scalefactors_mpeg1, read_scalefactors_mpeg2, requantize,
};
use self::synth::{PolyphaseState, antialias, hybrid_synthesis, polyphase_synthesis, reorder};

/// Fixed MPEG Layer III synthesis/decoder delay in PCM samples per channel (matching `symphonia`).
pub const LAYER3_DECODER_DELAY: u32 = 529;
/// Default maximum decoded PCM frames per channel accepted by [`Mp3Limits::default`] (64 Mi).
pub const DEFAULT_MAX_FRAMES: u64 = 64 * 1024 * 1024;
/// Default maximum decoded output allocation in bytes accepted by [`Mp3Limits::default`] (256 MiB).
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024 * 1024;

/// Error returned when probing or decoding an MP3 stream or frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mp3Error {
    /// Input ended before a tag, frame header, frame body, or bitstream field completed.
    UnexpectedEof,
    /// Input lacked a valid MPEG sync word or contained a malformed/reserved header field.
    InvalidHeader,
    /// Frame side information, scalefactors, or Huffman payload was malformed or out of bounds.
    InvalidData,
    /// Stream used an unsupported MPEG layer (Layer I or II) or free-format bitrate.
    UnsupportedFormat,
    /// Decoded PCM frame count would exceed [`Mp3Limits::max_frames`].
    FramesExceeded,
    /// Required output allocation would exceed [`Mp3Limits::max_bytes`] or overflow `usize`.
    MemoryLimitExceeded,
    /// Fallible allocation failed while reserving output capacity.
    OutOfMemory,
}

impl fmt::Display for Mp3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::UnexpectedEof => "unexpected end of MP3 data",
            Self::InvalidHeader => "invalid or missing MP3 frame header",
            Self::InvalidData => "malformed MP3 bitstream payload",
            Self::UnsupportedFormat => "unsupported MPEG audio layer or free-format bitrate",
            Self::FramesExceeded => "MP3 decoded frame count exceeds configured limit",
            Self::MemoryLimitExceeded => "MP3 decoded buffer allocation exceeds configured limit",
            Self::OutOfMemory => "out of memory while reserving MP3 output buffer",
        })
    }
}

impl core::error::Error for Mp3Error {}

/// Resource limits enforced before reserving or writing decoded PCM output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mp3Limits {
    /// Maximum allowed decoded PCM frames per channel (inclusive).
    pub max_frames: u64,
    /// Maximum allowed decoded output buffer length in bytes (inclusive).
    pub max_bytes: usize,
}

impl Default for Mp3Limits {
    #[inline]
    fn default() -> Self {
        Self {
            max_frames: DEFAULT_MAX_FRAMES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// Gapless playback trimming metadata extracted from `Xing` / `Info` / LAME or `VBRI` headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mp3Gapless {
    /// Raw 12-bit LAME `ENC_DELAY` in PCM samples per channel (before adding `decoder_delay`).
    pub encoder_delay: u32,
    /// Raw 12-bit LAME `ENC_PADDING` in PCM samples per channel (before subtracting `decoder_delay`).
    pub encoder_padding: u32,
    /// Total untrimmed PCM frames reported by `Xing` / `Info` / `VBRI`, if present.
    pub total_frames: Option<u64>,
    /// Fixed Layer III decoder delay in PCM samples per channel (`529`).
    pub decoder_delay: u32,
}

impl Default for Mp3Gapless {
    #[inline]
    fn default() -> Self {
        Self {
            encoder_delay: 0,
            encoder_padding: 0,
            total_frames: None,
            decoder_delay: LAYER3_DECODER_DELAY,
        }
    }
}

impl Mp3Gapless {
    /// Returns the total leading PCM samples to discard (`encoder_delay + decoder_delay`).
    #[inline]
    pub const fn effective_delay(self) -> u32 {
        self.encoder_delay.saturating_add(self.decoder_delay)
    }

    /// Returns the trailing PCM samples to discard after accounting for `decoder_delay`.
    #[inline]
    pub const fn effective_padding(self) -> u32 {
        self.encoder_padding.saturating_sub(self.decoder_delay)
    }

    /// Returns the expected PCM frame count remaining after trimming leading delay and trailing
    /// padding, when [`Self::total_frames`] is known.
    #[inline]
    pub const fn trimmed_frames(self) -> Option<u64> {
        let Some(total) = self.total_frames else {
            return None;
        };
        Some(
            total
                .saturating_sub(self.effective_delay() as u64)
                .saturating_sub(self.effective_padding() as u64),
        )
    }
}

/// Metadata describing a probed or decoded MP3 stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mp3Info {
    /// MPEG version of the stream.
    pub version: MpegVersion,
    /// Sample rate in hertz.
    pub sample_rate: u32,
    /// Number of interleaved audio channels (`1` or `2`).
    pub channels: u16,
    /// Bitrate of the first audio frame (or metadata frame if none follows), in bits per second.
    pub bitrate: u32,
    /// Channel mode of the first frame.
    pub channel_mode: ChannelMode,
    /// Total PCM frames per channel (from tag on probe, or exact decoded count on decode).
    pub total_frames: Option<u64>,
    /// Gapless delay, padding, and tag frame-count metadata.
    pub gapless: Mp3Gapless,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BlockType {
    #[default]
    Long,
    Start,
    Short {
        is_mixed: bool,
    },
    End,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GranuleChannel {
    pub(super) part2_3_length: u16,
    pub(super) big_values: u16,
    pub(super) global_gain: u8,
    pub(super) scalefac_compress: u16,
    pub(super) block_type: BlockType,
    pub(super) subblock_gain: [u8; 3],
    pub(super) table_select: [u8; 3],
    pub(super) region1_start: usize,
    pub(super) region2_start: usize,
    pub(super) preflag: bool,
    pub(super) scalefac_scale: bool,
    pub(super) count1_table_select: u8,
    pub(super) scalefacs: [u8; 39],
    pub(super) rzero: usize,
}

impl Default for GranuleChannel {
    fn default() -> Self {
        Self {
            part2_3_length: 0,
            big_values: 0,
            global_gain: 0,
            scalefac_compress: 0,
            block_type: BlockType::Long,
            subblock_gain: [0; 3],
            table_select: [0; 3],
            region1_start: 0,
            region2_start: 0,
            preflag: false,
            scalefac_scale: false,
            count1_table_select: 0,
            scalefacs: [0; 39],
            rzero: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Granule {
    pub(super) channels: [GranuleChannel; 2],
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FrameData {
    pub(super) main_data_begin: usize,
    pub(super) scfsi: [[bool; 4]; 2],
    pub(super) granules: [Granule; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamPhase {
    Initial,
    Active {
        version: MpegVersion,
        sample_rate: u32,
        channels: u16,
    },
}

/// Stateful MPEG-1/2/2.5 Layer III decoder.
///
/// Errors are atomic: if a decode call returns `Err`, the decoder state and the caller's output
/// buffer remain unchanged.
#[derive(Clone, Debug)]
pub struct Mp3Decoder {
    limits: Mp3Limits,
    phase: StreamPhase,
    decoded_frames: u64,
    reservoir: BitReservoir,
    overlap: [[[f32; 18]; 32]; 2],
    synth: [PolyphaseState; 2],
}

impl Default for Mp3Decoder {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Mp3Decoder {
    /// Creates a new decoder using [`Mp3Limits::default`].
    #[inline]
    pub fn new() -> Self {
        Self::with_limits(Mp3Limits::default())
    }

    /// Creates a new decoder enforcing `limits`.
    #[inline]
    pub fn with_limits(limits: Mp3Limits) -> Self {
        Self {
            limits,
            phase: StreamPhase::Initial,
            decoded_frames: 0,
            reservoir: BitReservoir::new(),
            overlap: [[[0.0; 18]; 32]; 2],
            synth: [PolyphaseState::new(), PolyphaseState::new()],
        }
    }

    /// Clears the bit reservoir, IMDCT overlap buffers, polyphase filterbank state, and active
    /// stream parameters so a new MP3 stream can be decoded.
    pub fn reset(&mut self) {
        self.phase = StreamPhase::Initial;
        self.decoded_frames = 0;
        self.reservoir.clear();
        self.overlap = [[[0.0; 18]; 32]; 2];
        self.synth[0].reset();
        self.synth[1].reset();
    }

    /// Decodes a single MP3 frame (starting at its 4-byte sync header) and appends interleaved
    /// `f32` PCM samples to `out`. Returns the number of PCM frames appended per channel (`0` when
    /// an initial `Xing` / `Info` / `VBRI` metadata frame is skipped).
    pub fn decode_frame(&mut self, frame: &[u8], out: &mut Vec<f32>) -> Result<usize, Mp3Error> {
        if frame.len() < HEADER_LEN {
            return Err(Mp3Error::UnexpectedEof);
        }
        let header = parse_frame_header(read_u32_be(frame, 0))?;
        if frame.len() < header.frame_len {
            return Err(Mp3Error::UnexpectedEof);
        }
        let frame_bytes = &frame[..header.frame_len];
        match self.phase {
            StreamPhase::Initial => {
                if parse_info_tag(frame_bytes, &header).is_some() {
                    self.phase = StreamPhase::Active {
                        version: header.version,
                        sample_rate: header.sample_rate,
                        channels: header.channels(),
                    };
                    return Ok(0);
                }
            }
            StreamPhase::Active {
                version,
                sample_rate,
                channels,
            } => {
                if !header.matches_stream(version, sample_rate, channels) {
                    return Err(Mp3Error::InvalidHeader);
                }
            }
        }
        self.decode_audio_frame(frame_bytes, &header, out)
    }

    /// Decodes a complete MP3 byte slice (skipping ID3v2/ID3v1 tags and any leading `Xing` / `Info`
    /// / `VBRI` metadata frame) into `out`, replacing `out` only on success.
    pub fn decode_all_into(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<Mp3Info, Mp3Error> {
        self.decode_all_into_with_options(bytes, false, out)
            .map(|(info, _)| info)
    }

    pub(crate) fn decode_all_into_with_options(
        &mut self,
        bytes: &[u8],
        skip_corrupt_frames: bool,
        out: &mut Vec<f32>,
    ) -> Result<(Mp3Info, u64), Mp3Error> {
        let mut staging = Self::with_limits(self.limits);
        let mut pcm = Vec::new();
        let data = strip_id3_tags(bytes)?;
        let (first_pos, first_hdr) = find_first_frame(data)?;
        let first_slice = &data[first_pos..first_pos + first_hdr.frame_len];

        let (gapless, mut pos, mut info_hdr) =
            if let Some(tag) = parse_info_tag(first_slice, &first_hdr) {
                (tag, first_pos + first_hdr.frame_len, first_hdr)
            } else {
                (Mp3Gapless::default(), first_pos, first_hdr)
            };

        let version = first_hdr.version;
        let sample_rate = first_hdr.sample_rate;
        let channels = first_hdr.channels();
        let mut saw_audio = false;
        let mut skipped_interior_frames = 0u64;
        let mut pending_skipped_frames = 0u64;
        let mut truncated_tail_frames = 0u64;
        let mut partial_tail_frames = 0u64;
        let mut has_trailing_bytes = false;

        loop {
            match find_next_frame(data, pos, version, sample_rate, channels) {
                NextFrame::Found(frame_pos, hdr) => {
                    if !saw_audio {
                        info_hdr = hdr;
                        saw_audio = true;
                    }
                    let slice = &data[frame_pos..frame_pos + hdr.frame_len];
                    match staging.decode_audio_frame(slice, &hdr, &mut pcm) {
                        Ok(_) => {
                            skipped_interior_frames =
                                skipped_interior_frames.saturating_add(pending_skipped_frames);
                            pending_skipped_frames = 0;
                        }
                        Err(Mp3Error::InvalidData | Mp3Error::UnexpectedEof)
                            if skip_corrupt_frames =>
                        {
                            staging.reservoir.clear();
                            pending_skipped_frames = pending_skipped_frames
                                .saturating_add(u64::from(hdr.samples_per_frame()));
                        }
                        Err(e) => return Err(e),
                    }
                    pos = frame_pos + hdr.frame_len;
                }
                NextFrame::Truncated(truncated_samples)
                    if skip_corrupt_frames && staging.decoded_frames > 0 =>
                {
                    truncated_tail_frames = u64::from(truncated_samples);
                    break;
                }
                NextFrame::Truncated(_) => return Err(Mp3Error::UnexpectedEof),
                NextFrame::EndOfStream => {
                    if staging.decoded_frames > 0 && pos < data.len() {
                        has_trailing_bytes = true;
                        partial_tail_frames = u64::from(trailing_truncated_samples(
                            data,
                            pos,
                            version,
                            sample_rate,
                            channels,
                            info_hdr.samples_per_frame(),
                        ));
                    }
                    break;
                }
            }
        }

        // Exclude skipped interior corrupt frames from the missing-tail count so they do not
        // cancel trailing LAME encoder padding; any skipped frames after the last decoded frame
        // remain part of the missing tail.
        let missing_tail_frames = if truncated_tail_frames > 0 || has_trailing_bytes {
            let accounted = staging.decoded_frames.saturating_add(skipped_interior_frames);
            match gapless.total_frames {
                Some(expected) => expected.saturating_sub(accounted).max(truncated_tail_frames),
                None => truncated_tail_frames.max(partial_tail_frames),
            }
        } else {
            0
        };

        let info = Mp3Info {
            version: info_hdr.version,
            sample_rate: info_hdr.sample_rate,
            channels: info_hdr.channels(),
            bitrate: info_hdr.bitrate,
            channel_mode: info_hdr.channel_mode,
            total_frames: Some(staging.decoded_frames),
            gapless,
        };
        *self = staging;
        *out = pcm;
        Ok((info, missing_tail_frames))
    }

    fn decode_audio_frame(
        &mut self,
        frame_bytes: &[u8],
        header: &FrameHeader,
        out: &mut Vec<f32>,
    ) -> Result<usize, Mp3Error> {
        let add_frames = usize::from(header.samples_per_frame());
        let next_frames = self
            .decoded_frames
            .checked_add(add_frames as u64)
            .ok_or(Mp3Error::FramesExceeded)?;
        if next_frames > self.limits.max_frames {
            return Err(Mp3Error::FramesExceeded);
        }
        let add_samples = add_frames
            .checked_mul(header.channel_count())
            .ok_or(Mp3Error::MemoryLimitExceeded)?;
        let max_samples = self.limits.max_bytes / size_of::<f32>();
        let next_samples = out
            .len()
            .checked_add(add_samples)
            .ok_or(Mp3Error::MemoryLimitExceeded)?;
        if next_samples > max_samples {
            return Err(Mp3Error::MemoryLimitExceeded);
        }

        let si_start = HEADER_LEN + header.crc_len();
        let si_end = si_start + header.side_info_len();
        let mut frame_data = FrameData::default();
        read_side_info(&frame_bytes[si_start..si_end], header, &mut frame_data)?;

        let mut next_res = self.reservoir.clone();
        let underflow = next_res.fill(&frame_bytes[si_end..], frame_data.main_data_begin)?;
        let mut samples = [[[0.0f32; 576]; 2]; 2];
        let consumed = read_main_data(
            next_res.as_slice(),
            header,
            underflow.saturating_mul(8),
            &mut frame_data,
            &mut samples,
        )?;
        next_res.consume(consumed);

        let n_gr = header.granules();
        let n_ch = header.channel_count();
        for gr in 0..n_gr {
            for ch in 0..n_ch {
                requantize(
                    header,
                    &frame_data.granules[gr].channels[ch],
                    &mut samples[gr][ch],
                );
            }
            if n_ch == 2 {
                process_stereo(header, &mut frame_data.granules[gr], &mut samples[gr])?;
            }
        }

        try_reserve_bounded(out, add_samples, max_samples)?;

        // Commit point: every remaining step is infallible.
        self.reservoir = next_res;
        self.decoded_frames = next_frames;
        self.phase = StreamPhase::Active {
            version: header.version,
            sample_rate: header.sample_rate,
            channels: header.channels(),
        };

        for gr in 0..n_gr {
            let mut pcm = [[0.0f32; 576]; 2];
            for ch in 0..n_ch {
                let gch = &mut frame_data.granules[gr].channels[ch];
                reorder(header, gch, &mut samples[gr][ch]);
                antialias(gch, &mut samples[gr][ch]);
                hybrid_synthesis(gch, &mut self.overlap[ch], &mut samples[gr][ch]);
                polyphase_synthesis(&mut self.synth[ch], &samples[gr][ch], &mut pcm[ch]);
            }
            for i in 0..576 {
                out.push(sanitize(pcm[0][i]));
                if n_ch == 2 {
                    out.push(sanitize(pcm[1][i]));
                }
            }
        }
        Ok(add_frames)
    }
}

/// Probes MP3 stream metadata (skipping ID3v2/ID3v1 tags and extracting `Xing` / `Info` / LAME /
/// `VBRI` gapless fields when present) without decoding audio frames.
pub fn probe_mp3(bytes: &[u8]) -> Result<Mp3Info, Mp3Error> {
    let data = strip_id3_tags(bytes)?;
    let (pos, first_hdr) = find_first_frame(data)?;
    let slice = &data[pos..pos + first_hdr.frame_len];
    let (gapless, hdr) = if let Some(tag) = parse_info_tag(slice, &first_hdr) {
        let next = match find_next_frame(
            data,
            pos + first_hdr.frame_len,
            first_hdr.version,
            first_hdr.sample_rate,
            first_hdr.channels(),
        ) {
            NextFrame::Found(_, audio_hdr) => audio_hdr,
            NextFrame::Truncated(_) | NextFrame::EndOfStream => first_hdr,
        };
        (tag, next)
    } else {
        (Mp3Gapless::default(), first_hdr)
    };
    Ok(Mp3Info {
        version: hdr.version,
        sample_rate: hdr.sample_rate,
        channels: hdr.channels(),
        bitrate: hdr.bitrate,
        channel_mode: hdr.channel_mode,
        total_frames: gapless.total_frames,
        gapless,
    })
}

/// Decodes a complete MP3 byte slice into `out` while enforcing `limits`. On `Err`, `out` is not
/// modified.
pub fn decode_mp3_into(
    bytes: &[u8],
    limits: &Mp3Limits,
    out: &mut Vec<f32>,
) -> Result<Mp3Info, Mp3Error> {
    let mut decoder = Mp3Decoder::with_limits(*limits);
    decoder.decode_all_into(bytes, out)
}

#[inline]
fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

fn try_reserve_bounded(
    buf: &mut Vec<f32>,
    additional: usize,
    max_elements: usize,
) -> Result<(), Mp3Error> {
    let needed = buf
        .len()
        .checked_add(additional)
        .ok_or(Mp3Error::MemoryLimitExceeded)?;
    if needed > max_elements {
        return Err(Mp3Error::MemoryLimitExceeded);
    }
    if needed <= buf.capacity() {
        return Ok(());
    }
    let target = buf
        .capacity()
        .saturating_mul(2)
        .max(needed)
        .min(max_elements);
    buf.try_reserve_exact(target - buf.len())
        .map_err(|_| Mp3Error::OutOfMemory)
}

fn read_main_data(
    main_data: &[u8],
    header: &FrameHeader,
    underflow_bits: usize,
    frame: &mut FrameData,
    samples: &mut [[[f32; 576]; 2]; 2],
) -> Result<usize, Mp3Error> {
    let total_bits = main_data.len().saturating_mul(8);
    let mut part2_3_begin = 0usize;
    let mut skipped = 0usize;
    let n_gr = header.granules();
    let n_ch = header.channel_count();

    for gr in 0..n_gr {
        for ch in 0..n_ch {
            let p23 = usize::from(frame.granules[gr].channels[ch].part2_3_length);
            if skipped < underflow_bits {
                samples[gr][ch].fill(0.0);
                frame.granules[gr].channels[ch].rzero = 0;
                skipped = skipped.saturating_add(p23);
                if skipped > underflow_bits {
                    part2_3_begin = skipped.saturating_sub(underflow_bits);
                }
                continue;
            }
            let p23_end = part2_3_begin
                .checked_add(p23)
                .ok_or(Mp3Error::InvalidData)?;
            if p23_end > total_bits {
                return Err(Mp3Error::InvalidData);
            }
            let mut bs = BitReader::new(main_data, part2_3_begin, p23_end);
            let part2_len = if header.is_mpeg1() {
                read_scalefactors_mpeg1(&mut bs, gr, ch, frame)?
            } else {
                read_scalefactors_mpeg2(
                    &mut bs,
                    ch > 0 && header.is_intensity_stereo(),
                    &mut frame.granules[gr].channels[ch],
                )?
            };
            let p23_u32 = p23 as u32;
            if part2_len > p23_u32 {
                return Err(Mp3Error::InvalidData);
            }
            let rzero = read_huffman_samples(
                &mut bs,
                &frame.granules[gr].channels[ch],
                p23_u32 - part2_len,
                &mut samples[gr][ch],
            )?;
            frame.granules[gr].channels[ch].rzero = rzero;
            part2_3_begin = p23_end;
        }
    }

    Ok(part2_3_begin.div_ceil(8))
}
