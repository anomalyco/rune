//! Audio Data Transport Stream (ADTS) 7/9-byte header parser and frame resync iterator
//! (ISO/IEC 14496-3 §1.A.2.2 and ISO/IEC 13818-7 §6.2).

use super::AacError;
use super::codebooks::SAMPLE_RATES;

/// Fixed + variable ADTS header length in bytes when `protection_absent == 1` (no CRC).
pub const ADTS_HEADER_LEN: usize = 7;
/// ADTS header length in bytes when `protection_absent == 0` and `raw_data_blocks == 1`.
pub const ADTS_HEADER_CRC_LEN: usize = 9;

/// Parsed MPEG-2 / MPEG-4 ADTS frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdtsHeader {
    /// `true` for MPEG-2 AAC (`ID == 1`); `false` for MPEG-4 AAC (`ID == 0`).
    pub mpeg2: bool,
    /// `true` when `protection_absent == 0` (16-bit header CRC is present).
    pub has_crc: bool,
    /// MPEG-4 audio object type (`profile_objecttype + 1`; `2` is AAC-LC).
    pub object_type: u8,
    /// Sampling frequency in hertz (from [`SAMPLE_RATES`]).
    pub sample_rate: u32,
    /// Raw 3-bit channel configuration (`0` = PCE, `1..=6` = 1–6 channels, `7` = 8 channels).
    pub channel_config: u8,
    /// Total ADTS frame size in bytes, including header, optional CRC, and payload.
    pub frame_len: u16,
    /// Header size in bytes (`7` without CRC, or `7 + 2 * raw_data_blocks` with CRC).
    pub header_len: u8,
    /// 11-bit ADTS buffer fullness (`0x7ff` indicates variable bitrate).
    pub buffer_fullness: u16,
    /// Number of `raw_data_block` units carried in this frame (`1..=4`).
    pub raw_data_blocks: u8,
}

impl AdtsHeader {
    /// Parses an ADTS header starting at byte 0 of `data`.
    pub fn parse(data: &[u8]) -> Result<Self, AacError> {
        if data.len() < ADTS_HEADER_LEN {
            return Err(AacError::UnexpectedEof);
        }
        if data[0] != 0xff || (data[1] & 0xf0) != 0xf0 {
            return Err(AacError::InvalidSync);
        }
        let mpeg2 = (data[1] & 0x08) != 0;
        let layer = (data[1] >> 1) & 0x03;
        if layer != 0 {
            return Err(AacError::InvalidHeader);
        }
        let has_crc = (data[1] & 0x01) == 0;
        let object_type = ((data[2] >> 6) & 0x03) + 1;
        let sr_idx = usize::from((data[2] >> 2) & 0x0f);
        let Some(&sample_rate) = SAMPLE_RATES.get(sr_idx) else {
            return Err(AacError::InvalidHeader);
        };
        let channel_config = ((data[2] & 0x01) << 2) | ((data[3] >> 6) & 0x03);
        let frame_len = (u16::from(data[3] & 0x03) << 11)
            | (u16::from(data[4]) << 3)
            | u16::from((data[5] >> 5) & 0x07);
        let buffer_fullness = (u16::from(data[5] & 0x1f) << 6) | u16::from((data[6] >> 2) & 0x3f);
        let raw_data_blocks = (data[6] & 0x03) + 1;

        // ISO/IEC 14496-3 Table 1.A.8: when protection_absent == 0 and raw_data_blocks > 1,
        // (raw_data_blocks - 1) 16-bit block positions precede the 16-bit header CRC, and a
        // 16-bit CRC follows each raw_data_block.
        let header_len = if has_crc {
            if raw_data_blocks == 1 {
                ADTS_HEADER_CRC_LEN as u8
            } else {
                (ADTS_HEADER_LEN as u8) + 2 * raw_data_blocks
            }
        } else {
            ADTS_HEADER_LEN as u8
        };
        let trailing_crcs = if has_crc && raw_data_blocks > 1 {
            2 * usize::from(raw_data_blocks)
        } else {
            0
        };
        if usize::from(frame_len) < usize::from(header_len) + trailing_crcs {
            return Err(AacError::InvalidHeader);
        }
        if data.len() < usize::from(header_len) {
            return Err(AacError::UnexpectedEof);
        }

        Ok(Self {
            mpeg2,
            has_crc,
            object_type,
            sample_rate,
            channel_config,
            frame_len,
            header_len,
            buffer_fullness,
            raw_data_blocks,
        })
    }

    /// Returns the payload byte count following the ADTS header (and header CRC, if present).
    #[inline]
    pub const fn payload_len(&self) -> usize {
        (self.frame_len as usize) - (self.header_len as usize)
    }

    /// Maps `channel_config` to a decoded channel count, or `None` when `channel_config == 0`.
    #[inline]
    pub const fn channels(&self) -> Option<u8> {
        match self.channel_config {
            1..=6 => Some(self.channel_config),
            7 => Some(8),
            _ => None,
        }
    }
}

/// Scans `data` for the byte offset of the first valid ADTS syncword and header.
pub fn find_adts_sync(data: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i + ADTS_HEADER_LEN <= data.len() {
        if data[i] == 0xff && (data[i + 1] & 0xf0) == 0xf0 && AdtsHeader::parse(&data[i..]).is_ok()
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// A complete ADTS frame located within a byte slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdtsFrame<'a> {
    /// Byte offset of the `0xFFF` syncword within the source slice.
    pub offset: usize,
    /// Parsed ADTS header.
    pub header: AdtsHeader,
    /// Raw payload bytes immediately following the header (and optional header CRC).
    pub payload: &'a [u8],
}

/// Iterator over complete ADTS frames in a byte slice, skipping non-sync prefix or gap bytes.
///
/// Stops when no further complete ADTS frame remains (including a truncated trailing frame).
#[derive(Clone, Debug)]
pub struct AdtsFrameIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> AdtsFrameIter<'a> {
    /// Creates an iterator starting at byte 0 of `data`.
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl<'a> Iterator for AdtsFrameIter<'a> {
    type Item = AdtsFrame<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rel = find_adts_sync(&self.data[self.pos..])?;
        let start = self.pos + rel;
        let Ok(header) = AdtsHeader::parse(&self.data[start..]) else {
            self.pos = self.data.len();
            return None;
        };
        let frame_len = usize::from(header.frame_len);
        let Some(end) = start.checked_add(frame_len) else {
            self.pos = self.data.len();
            return None;
        };
        if end > self.data.len() {
            self.pos = self.data.len();
            return None;
        }
        let payload_start = start + usize::from(header.header_len);
        self.pos = end;
        Some(AdtsFrame {
            offset: start,
            header,
            payload: &self.data[payload_start..end],
        })
    }
}
