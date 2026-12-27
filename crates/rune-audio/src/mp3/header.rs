//! ID3v2/ID3v1 tag skipping, MPEG-1/2/2.5 Layer III frame header parsing, sync scanning,
//! `Xing` / `Info` / LAME / `VBRI` metadata detection, and Layer III side-information parsing.

use super::huffman::BitReader;
use super::requant_stereo::SFB_LONG;
use super::{BlockType, FrameData, GranuleChannel, LAYER3_DECODER_DELAY, Mp3Error, Mp3Gapless};

/// Length of an MPEG audio frame header in bytes.
pub(super) const HEADER_LEN: usize = 4;

const ID3V2_HEADER_LEN: usize = 10;
const ID3V2_FOOTER_LEN: usize = 10;
const ID3V1_LEN: usize = 128;
const SYNC_MASK: u32 = 0xFFE0_0000;
const VBRI_OFFSET: usize = 36;
const VBRI_MIN_LEN: usize = 26;
const LAME_MIN_LEN: usize = 24;
const LAME_FULL_LEN: usize = 36;

/// ISO/IEC 11172-3 Layer III bitrates in bits per second (index `0` is free format).
const BITRATES_MPEG1_L3: [u32; 15] = [
    0, 32_000, 40_000, 48_000, 56_000, 64_000, 80_000, 96_000, 112_000, 128_000, 160_000, 192_000,
    224_000, 256_000, 320_000,
];

/// ISO/IEC 13818-3 Layer III bitrates in bits per second (index `0` is free format).
const BITRATES_MPEG2_L3: [u32; 15] = [
    0, 8_000, 16_000, 24_000, 32_000, 40_000, 48_000, 56_000, 64_000, 80_000, 96_000, 112_000,
    128_000, 144_000, 160_000,
];

/// MPEG audio stream version encoded in a Layer III frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MpegVersion {
    /// MPEG-1 (ISO/IEC 11172-3; 32, 44.1, and 48 kHz; two granules per frame).
    Mpeg1,
    /// MPEG-2 (ISO/IEC 13818-3; 16, 22.05, and 24 kHz; one granule per frame).
    Mpeg2,
    /// MPEG-2.5 (unofficial extension; 8, 11.025, and 12 kHz; one granule per frame).
    Mpeg2p5,
}

/// Channel coding mode encoded in a Layer III frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChannelMode {
    /// Two independent stereo channels.
    Stereo,
    /// Joint stereo using mid-side and/or intensity stereo coding.
    JointStereo {
        /// Whether mid-side stereo decorrelation is active.
        mid_side: bool,
        /// Whether intensity stereo coding is active.
        intensity: bool,
    },
    /// Two independent mono channels (emitted as 2 interleaved channels).
    DualChannel,
    /// Single mono channel.
    Mono,
}

impl ChannelMode {
    #[inline]
    pub(super) const fn count(self) -> u16 {
        match self {
            Self::Mono => 1,
            Self::Stereo | Self::JointStereo { .. } | Self::DualChannel => 2,
        }
    }
}

/// Parsed MPEG-1/2/2.5 Layer III frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameHeader {
    pub(super) version: MpegVersion,
    pub(super) bitrate: u32,
    pub(super) sample_rate: u32,
    pub(super) sample_rate_idx: usize,
    pub(super) channel_mode: ChannelMode,
    pub(super) has_crc: bool,
    pub(super) frame_len: usize,
}

impl FrameHeader {
    #[inline]
    pub(super) const fn is_mpeg1(self) -> bool {
        matches!(self.version, MpegVersion::Mpeg1)
    }

    #[inline]
    const fn is_mpeg2p5(self) -> bool {
        matches!(self.version, MpegVersion::Mpeg2p5)
    }

    #[inline]
    pub(super) const fn channels(self) -> u16 {
        self.channel_mode.count()
    }

    #[inline]
    pub(super) const fn channel_count(self) -> usize {
        self.channel_mode.count() as usize
    }

    #[inline]
    pub(super) const fn granules(self) -> usize {
        match self.version {
            MpegVersion::Mpeg1 => 2,
            MpegVersion::Mpeg2 | MpegVersion::Mpeg2p5 => 1,
        }
    }

    #[inline]
    pub(super) const fn samples_per_frame(self) -> u16 {
        match self.version {
            MpegVersion::Mpeg1 => 1152,
            MpegVersion::Mpeg2 | MpegVersion::Mpeg2p5 => 576,
        }
    }

    #[inline]
    pub(super) const fn crc_len(self) -> usize {
        if self.has_crc { 2 } else { 0 }
    }

    #[inline]
    pub(super) const fn side_info_len(self) -> usize {
        match (self.version, self.channel_mode) {
            (MpegVersion::Mpeg1, ChannelMode::Mono) => 17,
            (MpegVersion::Mpeg1, _) => 32,
            (_, ChannelMode::Mono) => 9,
            (_, _) => 17,
        }
    }

    #[inline]
    pub(super) const fn is_intensity_stereo(self) -> bool {
        matches!(
            self.channel_mode,
            ChannelMode::JointStereo {
                intensity: true,
                ..
            }
        )
    }

    #[inline]
    pub(super) const fn matches_stream(
        self,
        version: MpegVersion,
        sample_rate: u32,
        channels: u16,
    ) -> bool {
        let same_ver = matches!(
            (self.version, version),
            (MpegVersion::Mpeg1, MpegVersion::Mpeg1)
                | (MpegVersion::Mpeg2, MpegVersion::Mpeg2)
                | (MpegVersion::Mpeg2p5, MpegVersion::Mpeg2p5)
        );
        same_ver && self.sample_rate == sample_rate && self.channels() == channels
    }
}

/// Reads a big-endian `u32` at `offset`.
#[inline]
pub(super) fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Strips one or more leading ID3v2 (v2.2/v2.3/v2.4) tags and an optional trailing 128-byte ID3v1
/// (`TAG`) tag, returning the bounded audio subslice.
pub(super) fn strip_id3_tags(bytes: &[u8]) -> Result<&[u8], Mp3Error> {
    let mut start = 0usize;
    while bytes.len().saturating_sub(start) >= 3 && &bytes[start..start + 3] == b"ID3" {
        if bytes.len().saturating_sub(start) < ID3V2_HEADER_LEN {
            return Err(Mp3Error::UnexpectedEof);
        }
        let major = bytes[start + 3];
        let minor = bytes[start + 4];
        let flags = bytes[start + 5];
        if !(2..=4).contains(&major) || minor == 0xFF {
            return Err(Mp3Error::InvalidHeader);
        }
        let s0 = bytes[start + 6];
        let s1 = bytes[start + 7];
        let s2 = bytes[start + 8];
        let s3 = bytes[start + 9];
        if ((s0 | s1 | s2 | s3) & 0x80) != 0 {
            return Err(Mp3Error::InvalidHeader);
        }
        let payload =
            ((s0 as usize) << 21) | ((s1 as usize) << 14) | ((s2 as usize) << 7) | (s3 as usize);
        let footer = if major == 4 && (flags & 0x10) != 0 {
            ID3V2_FOOTER_LEN
        } else {
            0
        };
        let total = ID3V2_HEADER_LEN
            .checked_add(payload)
            .and_then(|v| v.checked_add(footer))
            .ok_or(Mp3Error::InvalidHeader)?;
        let next = start.checked_add(total).ok_or(Mp3Error::InvalidHeader)?;
        if next > bytes.len() {
            return Err(Mp3Error::UnexpectedEof);
        }
        start = next;
    }

    let mut end = bytes.len();
    if end.saturating_sub(start) >= ID3V1_LEN
        && &bytes[end - ID3V1_LEN..end - ID3V1_LEN + 3] == b"TAG"
    {
        end -= ID3V1_LEN;
    }
    Ok(&bytes[start..end])
}

/// Parses a 32-bit big-endian MPEG Layer III frame header word.
pub(super) fn parse_frame_header(word: u32) -> Result<FrameHeader, Mp3Error> {
    if (word & SYNC_MASK) != SYNC_MASK {
        return Err(Mp3Error::InvalidHeader);
    }

    let version = match (word >> 19) & 0x3 {
        0b00 => MpegVersion::Mpeg2p5,
        0b10 => MpegVersion::Mpeg2,
        0b11 => MpegVersion::Mpeg1,
        _ => return Err(Mp3Error::InvalidHeader),
    };

    let layer_bits = (word >> 17) & 0x3;
    if layer_bits == 0b00 {
        return Err(Mp3Error::InvalidHeader);
    }

    let br_idx = ((word >> 12) & 0xF) as usize;
    let sr_bits = (word >> 10) & 0x3;
    if br_idx == 15 || sr_bits == 3 {
        return Err(Mp3Error::InvalidHeader);
    }
    if layer_bits != 0b01 || br_idx == 0 {
        return Err(Mp3Error::UnsupportedFormat);
    }

    let has_crc = (word & 0x0001_0000) == 0;
    let bitrate = match version {
        MpegVersion::Mpeg1 => BITRATES_MPEG1_L3[br_idx],
        MpegVersion::Mpeg2 | MpegVersion::Mpeg2p5 => BITRATES_MPEG2_L3[br_idx],
    };

    let (sample_rate, sample_rate_idx) = match (version, sr_bits) {
        (MpegVersion::Mpeg1, 0) => (44_100, 0),
        (MpegVersion::Mpeg1, 1) => (48_000, 1),
        (MpegVersion::Mpeg1, _) => (32_000, 2),
        (MpegVersion::Mpeg2, 0) => (22_050, 3),
        (MpegVersion::Mpeg2, 1) => (24_000, 4),
        (MpegVersion::Mpeg2, _) => (16_000, 5),
        (MpegVersion::Mpeg2p5, 0) => (11_025, 6),
        (MpegVersion::Mpeg2p5, 1) => (12_000, 7),
        (MpegVersion::Mpeg2p5, _) => (8_000, 8),
    };

    let has_padding = (word & 0x0200) != 0;
    let channel_mode = match (word >> 6) & 0x3 {
        0b00 => ChannelMode::Stereo,
        0b01 => ChannelMode::JointStereo {
            mid_side: (word & 0x20) != 0,
            intensity: (word & 0x10) != 0,
        },
        0b10 => ChannelMode::DualChannel,
        _ => ChannelMode::Mono,
    };

    let factor: u32 = match version {
        MpegVersion::Mpeg1 => 144,
        MpegVersion::Mpeg2 | MpegVersion::Mpeg2p5 => 72,
    };
    let frame_len = ((factor * bitrate) / sample_rate) as usize + usize::from(has_padding);
    let hdr = FrameHeader {
        version,
        bitrate,
        sample_rate,
        sample_rate_idx,
        channel_mode,
        has_crc,
        frame_len,
    };
    if frame_len < HEADER_LEN + hdr.crc_len() + hdr.side_info_len() {
        return Err(Mp3Error::InvalidHeader);
    }
    Ok(hdr)
}

/// Scans `data` for the first valid Layer III frame, preferring a frame followed by a compatible
/// second frame sync (or exact end-of-stream) to reject false syncs inside leading garbage.
pub(super) fn find_first_frame(data: &[u8]) -> Result<(usize, FrameHeader), Mp3Error> {
    if data.len() < HEADER_LEN {
        return Err(Mp3Error::UnexpectedEof);
    }
    let last = data.len() - HEADER_LEN;
    let mut fallback: Option<(usize, FrameHeader)> = None;
    let mut saw_unsupported = false;
    let mut saw_truncated = false;

    for pos in 0..=last {
        if data[pos] != 0xFF || (data[pos + 1] & 0xE0) != 0xE0 {
            continue;
        }
        match parse_frame_header(read_u32_be(data, pos)) {
            Ok(hdr) => {
                let end = pos + hdr.frame_len;
                if end > data.len() {
                    if pos == 0 || fallback.is_none() {
                        saw_truncated = true;
                    }
                    continue;
                }
                if end == data.len() {
                    return Ok((pos, hdr));
                }
                if data.len() - end >= HEADER_LEN {
                    if let Ok(next) = parse_frame_header(read_u32_be(data, end))
                        && next.matches_stream(hdr.version, hdr.sample_rate, hdr.channels())
                    {
                        return Ok((pos, hdr));
                    }
                }
                if fallback.is_none() {
                    fallback = Some((pos, hdr));
                }
            }
            Err(Mp3Error::UnsupportedFormat) => {
                saw_unsupported = true;
            }
            Err(_) => {}
        }
    }

    if let Some(found) = fallback {
        Ok(found)
    } else if saw_unsupported {
        Err(Mp3Error::UnsupportedFormat)
    } else if saw_truncated {
        Err(Mp3Error::UnexpectedEof)
    } else {
        Err(Mp3Error::InvalidHeader)
    }
}

/// Result of locating the next frame matching the active stream parameters.
pub(super) enum NextFrame {
    Found(usize, FrameHeader),
    /// A compatible header started at `start`, but its frame extends past `data.len()`.
    /// Carries the truncated frame's PCM samples per channel.
    Truncated(u16),
    EndOfStream,
}

/// Locates the next compatible Layer III frame at or after `start`.
pub(super) fn find_next_frame(
    data: &[u8],
    start: usize,
    version: MpegVersion,
    sample_rate: u32,
    channels: u16,
) -> NextFrame {
    if data.len().saturating_sub(start) < HEADER_LEN {
        return NextFrame::EndOfStream;
    }
    let last = data.len() - HEADER_LEN;
    for pos in start..=last {
        if data[pos] != 0xFF || (data[pos + 1] & 0xE0) != 0xE0 {
            continue;
        }
        if let Ok(hdr) = parse_frame_header(read_u32_be(data, pos))
            && hdr.matches_stream(version, sample_rate, channels)
        {
            if pos + hdr.frame_len > data.len() {
                if pos == start {
                    return NextFrame::Truncated(hdr.samples_per_frame());
                }
                continue;
            }
            return NextFrame::Found(pos, hdr);
        }
    }
    NextFrame::EndOfStream
}

/// Estimates PCM samples dropped in an incomplete trailing frame at or after `start` once
/// [`find_next_frame`] returned [`NextFrame::EndOfStream`], covering 1-3 byte partial sync headers
/// and truncated compatible frames following non-sync bytes.
pub(super) fn trailing_truncated_samples(
    data: &[u8],
    start: usize,
    version: MpegVersion,
    sample_rate: u32,
    channels: u16,
    default_samples: u16,
) -> u16 {
    let Some(tail) = data.get(start..) else {
        return 0;
    };
    if tail.is_empty() {
        return 0;
    }
    let full_end = if tail.len() >= HEADER_LEN {
        let last = tail.len() - HEADER_LEN;
        for pos in 0..=last {
            if tail[pos] != 0xFF || (tail[pos + 1] & 0xE0) != 0xE0 {
                continue;
            }
            if let Ok(hdr) = parse_frame_header(read_u32_be(tail, pos))
                && hdr.matches_stream(version, sample_rate, channels)
                && hdr.frame_len > tail.len() - pos
            {
                return hdr.samples_per_frame();
            }
        }
        last + 1
    } else {
        0
    };
    let rem = &tail[full_end..];
    if rem
        .iter()
        .enumerate()
        .any(|(i, &b)| b == 0xFF && rem.get(i + 1).is_none_or(|&n| (n & 0xE0) == 0xE0))
    {
        default_samples
    } else {
        0
    }
}

/// Reflected CRC-16/IBM (polynomial `0xA001`, initial value `0x0000`) used by LAME info tags.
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

/// Detects a `Xing` / `Info` (with optional LAME delay/padding extension) or `VBRI` metadata
/// frame. Returns `Some(gapless)` when the frame is metadata and must be skipped from PCM output.
pub(super) fn parse_info_tag(frame: &[u8], header: &FrameHeader) -> Option<Mp3Gapless> {
    if let Some(tag) = parse_xing_info(frame, header) {
        return Some(tag);
    }
    parse_vbri(frame, header)
}

fn parse_xing_info(frame: &[u8], header: &FrameHeader) -> Option<Mp3Gapless> {
    let si_start = HEADER_LEN + header.crc_len();
    // Xing/Info sits at 4 + side_info_len (21/36 MPEG-1, 13/21 MPEG-2/2.5) even with CRC;
    // exclude the 2 CRC bytes from the zeroed side-information check below (matches FFmpeg).
    let offset = HEADER_LEN + header.side_info_len();
    if frame.len() < offset + 8 {
        return None;
    }
    let id = &frame[offset..offset + 4];
    if id != b"Xing" && id != b"Info" {
        return None;
    }
    if frame[si_start..offset].iter().any(|&b| b != 0) {
        return None;
    }

    let flags = read_u32_be(frame, offset + 4);
    let mut pos = offset + 8;
    let num_frames = if (flags & 0x1) != 0 {
        if frame.len() < pos + 4 {
            return None;
        }
        let n = read_u32_be(frame, pos);
        pos += 4;
        Some(n)
    } else {
        None
    };
    if (flags & 0x2) != 0 {
        pos = pos.checked_add(4)?;
    }
    if (flags & 0x4) != 0 {
        pos = pos.checked_add(100)?;
    }
    if (flags & 0x8) != 0 {
        pos = pos.checked_add(4)?;
    }
    if pos > frame.len() {
        return None;
    }

    let mut encoder_delay = 0u32;
    let mut encoder_padding = 0u32;
    if frame.len() - pos >= LAME_MIN_LEN {
        let encoder = &frame[pos..pos + 9];
        let known_encoder =
            &encoder[..4] == b"LAME" || &encoder[..4] == b"Lavf" || &encoder[..4] == b"Lavc";
        let crc_ok =
            if frame.len() - pos >= LAME_FULL_LEN && (header.has_crc || &encoder[..4] == b"LAME") {
                let stored = u16::from_be_bytes([frame[pos + 34], frame[pos + 35]]);
                crc16_ibm(&frame[..pos + 34]) == stored
            } else {
                true
            };
        if known_encoder && crc_ok {
            let trim = (u32::from(frame[pos + 21]) << 16)
                | (u32::from(frame[pos + 22]) << 8)
                | u32::from(frame[pos + 23]);
            encoder_delay = (trim >> 12) & 0x0FFF;
            encoder_padding = trim & 0x0FFF;
        }
    }

    let total_frames = num_frames.map(|n| u64::from(n) * u64::from(header.samples_per_frame()));
    Some(Mp3Gapless {
        encoder_delay,
        encoder_padding,
        total_frames,
        decoder_delay: LAYER3_DECODER_DELAY,
    })
}

fn parse_vbri(frame: &[u8], header: &FrameHeader) -> Option<Mp3Gapless> {
    if frame.len() < VBRI_OFFSET + VBRI_MIN_LEN {
        return None;
    }
    if &frame[VBRI_OFFSET..VBRI_OFFSET + 4] != b"VBRI" {
        return None;
    }
    if frame[HEADER_LEN + header.crc_len()..VBRI_OFFSET]
        .iter()
        .any(|&b| b != 0)
    {
        return None;
    }
    let version = u16::from_be_bytes([frame[VBRI_OFFSET + 4], frame[VBRI_OFFSET + 5]]);
    if version != 1 {
        return None;
    }
    let num_frames = read_u32_be(frame, VBRI_OFFSET + 14);
    Some(Mp3Gapless {
        encoder_delay: 0,
        encoder_padding: 0,
        total_frames: Some(u64::from(num_frames) * u64::from(header.samples_per_frame())),
        decoder_delay: LAYER3_DECODER_DELAY,
    })
}

/// Parses MPEG-1 (17/32 B) or MPEG-2/2.5 (9/17 B) Layer III side information.
pub(super) fn read_side_info(
    side_bytes: &[u8],
    header: &FrameHeader,
    frame: &mut FrameData,
) -> Result<(), Mp3Error> {
    let mut bs = BitReader::new(side_bytes, 0, side_bytes.len().saturating_mul(8));
    let n_ch = header.channel_count();
    if header.is_mpeg1() {
        frame.main_data_begin = bs.read_bits(9)? as usize;
        bs.skip_bits(if n_ch == 1 { 5 } else { 3 })?;
        for scfsi in &mut frame.scfsi[..n_ch] {
            for band in scfsi.iter_mut() {
                *band = bs.read_bit()?;
            }
        }
    } else {
        frame.main_data_begin = bs.read_bits(8)? as usize;
        bs.skip_bits(if n_ch == 1 { 1 } else { 2 })?;
    }

    for gr in &mut frame.granules[..header.granules()] {
        for ch in &mut gr.channels[..n_ch] {
            read_granule_channel_side_info(&mut bs, ch, header)?;
        }
    }
    Ok(())
}

fn read_granule_channel_side_info(
    bs: &mut BitReader<'_>,
    ch: &mut GranuleChannel,
    header: &FrameHeader,
) -> Result<(), Mp3Error> {
    ch.part2_3_length = bs.read_bits(12)? as u16;
    ch.big_values = bs.read_bits(9)? as u16;
    if ch.big_values > 288 {
        return Err(Mp3Error::InvalidData);
    }
    ch.global_gain = bs.read_bits(8)? as u8;
    ch.scalefac_compress = bs.read_bits(if header.is_mpeg1() { 4 } else { 9 })? as u16;

    if bs.read_bit()? {
        let bt = bs.read_bits(2)?;
        let is_mixed = bs.read_bit()?;
        ch.block_type = match bt {
            0b01 => BlockType::Start,
            0b10 => BlockType::Short { is_mixed },
            0b11 => BlockType::End,
            _ => return Err(Mp3Error::InvalidData),
        };
        ch.table_select[0] = bs.read_bits(5)? as u8;
        ch.table_select[1] = bs.read_bits(5)? as u8;
        ch.subblock_gain[0] = bs.read_bits(3)? as u8;
        ch.subblock_gain[1] = bs.read_bits(3)? as u8;
        ch.subblock_gain[2] = bs.read_bits(3)? as u8;
        ch.region1_start = if header.is_mpeg2p5() {
            let count = match ch.block_type {
                BlockType::Short { .. } => 6,
                BlockType::Long | BlockType::Start | BlockType::End => 8,
            };
            SFB_LONG[header.sample_rate_idx][count]
        } else if header.is_mpeg1() || bt == 0b10 {
            36
        } else {
            54
        };
        ch.region2_start = 576;
    } else {
        ch.block_type = BlockType::Long;
        ch.table_select[0] = bs.read_bits(5)? as u8;
        ch.table_select[1] = bs.read_bits(5)? as u8;
        ch.table_select[2] = bs.read_bits(5)? as u8;
        let r0 = bs.read_bits(4)? as usize + 1;
        let r01 = bs.read_bits(3)? as usize + r0 + 1;
        ch.region1_start = SFB_LONG[header.sample_rate_idx][r0];
        ch.region2_start = if r01 <= 22 {
            SFB_LONG[header.sample_rate_idx][r01]
        } else {
            576
        };
    }

    ch.preflag = if header.is_mpeg1() {
        bs.read_bit()?
    } else {
        false
    };
    ch.scalefac_scale = bs.read_bit()?;
    ch.count1_table_select = u8::from(bs.read_bit()?);
    Ok(())
}
