//! Pure-Rust, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` MPEG-4 AAC-LC and ADTS decoder.
//!
//! Implements `AudioSpecificConfig` parsing (ISO/IEC 14496-3 §1.6.2.1), ADTS 7/9-byte frame
//! framing and resync iteration (§1.A.2.2), and full AAC-LC (`audioObjectType == 2`)
//! `raw_data_block` decoding: `ID_SCE`, `ID_CPE`, `ID_LFE`, `ID_DSE`, `ID_FIL`, and `ID_END`;
//! all four window sequences with Sine and KBD window shapes; all 12 Huffman codebooks (1–11
//! spectral with escape decoding plus scalefactor codebook 12); `x^(4/3)` inverse quantization;
//! pulse data; Temporal Noise Shaping (TNS); Perceptual Noise Substitution (PNS); Mid/Side and
//! Intensity Stereo; and `O(N log N)` 1024/128-point IMDCT with overlap-add synthesis.
//!
//! Decoded PCM is appended as interleaved `f32` samples normalized to `[-1.0, 1.0]` in
//! ISO/IEC 14496-3 Table 1.19 element order (for example, 5.1 is `FC, FL, FR, BL, BR, LFE`),
//! with non-finite values sanitized to `0.0`. Explicit SBR/PS extensions (`sbrPresentFlag == 1`)
//! are rejected with [`AacError::UnsupportedFormat`] so HE-AAC streams can be handled separately.

#![forbid(unsafe_code)]

pub mod adts;
pub(super) mod codebooks;
mod ics;
pub(super) mod imdct;

pub use self::adts::{
    ADTS_HEADER_CRC_LEN, ADTS_HEADER_LEN, AdtsFrame, AdtsFrameIter, AdtsHeader, find_adts_sync,
};
pub use self::codebooks::SAMPLE_RATES;

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

use self::codebooks::{Codebooks, SubbandInfo, subband_info};
use self::ics::{IcsFrame, Lcg, MAX_SFBS, MAX_WINDOWS, apply_joint_stereo, skip_fill_element};
use self::imdct::{Dsp, FRAME_SAMPLES, WindowShape};

/// Maximum number of output channels supported by [`AacDecoder`] (`1..=6`).
pub const MAX_CHANNELS: u8 = 6;
/// Number of PCM samples emitted per channel for each decoded AAC-LC `raw_data_block`.
pub const SAMPLES_PER_FRAME: usize = FRAME_SAMPLES;

const ID_SCE: u32 = 0;
const ID_CPE: u32 = 1;
const ID_CCE: u32 = 2;
const ID_LFE: u32 = 3;
const ID_DSE: u32 = 4;
const ID_PCE: u32 = 5;
const ID_FIL: u32 = 6;
const ID_END: u32 = 7;

const AOT_AAC_LC: u32 = 2;
const AOT_SBR: u32 = 5;
const SYNC_EXT_SBR: u32 = 0x2b7;
const SYNC_EXT_PS: u32 = 0x548;

/// Error returned while configuring or decoding an AAC-LC or ADTS stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AacError {
    /// Input ended before the header, frame, or bitstream element completed.
    UnexpectedEof,
    /// ADTS input did not begin with the `0xFFF` syncword.
    InvalidSync,
    /// `AudioSpecificConfig` or ADTS header contained an invalid or reserved field.
    InvalidHeader,
    /// Encoded AAC-LC payload was malformed, inconsistent, or out of range.
    InvalidData,
    /// Stream requested an unsupported object type, profile, channel count, or tool.
    UnsupportedFormat,
    /// Fallible allocation failed while preparing decoder buffers or output capacity.
    OutOfMemory,
}

impl fmt::Display for AacError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::UnexpectedEof => "unexpected end of AAC data",
            Self::InvalidSync => "invalid ADTS frame syncword",
            Self::InvalidHeader => "malformed or reserved AAC header",
            Self::InvalidData => "malformed or out-of-range AAC payload",
            Self::UnsupportedFormat => "unsupported AAC object type, layout, or tool",
            Self::OutOfMemory => "out of memory while decoding AAC stream",
        })
    }
}

impl core::error::Error for AacError {}

/// Overflow-safe MSB-first bitstream reader over an immutable byte slice.
#[derive(Clone, Debug)]
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    byte: usize,
    bit: u8,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(super) const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte: 0,
            bit: 0,
        }
    }

    #[inline]
    pub(super) fn bits_left(&self) -> usize {
        self.data
            .len()
            .saturating_sub(self.byte)
            .saturating_mul(8)
            .saturating_sub(usize::from(self.bit))
    }

    #[inline]
    pub(super) fn read_bit(&mut self) -> Result<u8, AacError> {
        let Some(&cur) = self.data.get(self.byte) else {
            return Err(AacError::UnexpectedEof);
        };
        let shift = 7 - self.bit;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.byte += 1;
        }
        Ok((cur >> shift) & 1)
    }

    #[inline]
    pub(super) fn read_bits(&mut self, count: u32) -> Result<u32, AacError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 || self.bits_left() < (count as usize) {
            return Err(AacError::UnexpectedEof);
        }
        let mut value = 0u32;
        let mut remaining = count;
        while remaining > 0 {
            let avail = u32::from(8 - self.bit);
            let take = remaining.min(avail);
            let shift = avail - take;
            let mask = (1u32 << take) - 1;
            let chunk = (u32::from(self.data[self.byte]) >> shift) & mask;
            value = (value << take) | chunk;
            self.bit += take as u8;
            if self.bit == 8 {
                self.bit = 0;
                self.byte += 1;
            }
            remaining -= take;
        }
        Ok(value)
    }

    #[inline]
    pub(super) fn skip_bits(&mut self, count: usize) -> Result<(), AacError> {
        if count > self.bits_left() {
            return Err(AacError::UnexpectedEof);
        }
        let total = usize::from(self.bit)
            .checked_add(count)
            .ok_or(AacError::UnexpectedEof)?;
        self.byte += total / 8;
        self.bit = (total % 8) as u8;
        Ok(())
    }

    #[inline]
    pub(super) fn byte_align(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.byte += 1;
        }
    }
}

#[inline]
pub(super) fn reserve_exact<T>(buf: &mut Vec<T>, additional: usize) -> Result<(), AacError> {
    if additional == 0 {
        return Ok(());
    }
    buf.try_reserve_exact(additional)
        .map_err(|_| AacError::OutOfMemory)
}

#[inline]
pub(super) fn alloc_zeroed<T: Copy>(len: usize, value: T) -> Result<Vec<T>, AacError> {
    let mut buf = Vec::new();
    reserve_exact(&mut buf, len)?;
    buf.resize(len, value);
    Ok(buf)
}

/// Parsed MPEG-4 `AudioSpecificConfig` (ISO/IEC 14496-3 Table 1.15) for AAC-LC streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioSpecificConfig {
    /// MPEG-4 audio object type (`2` for AAC-LC).
    pub object_type: u8,
    /// Sampling frequency in hertz.
    pub sample_rate: u32,
    /// Channel count (`1..=6`).
    pub channels: u8,
    /// PCM samples per channel frame (`1024`).
    pub frame_length: u16,
    /// Whether SBR was signaled as present (always `false` for accepted configs).
    pub sbr_present: bool,
}

impl AudioSpecificConfig {
    /// Parses an MPEG-4 `AudioSpecificConfig` byte slice, accepting AAC-LC (`object_type == 2`),
    /// 1024-sample frames, `1..=6` channels, and optional trailing `0x2b7` SBR-absent sync
    /// extensions (`sbrPresentFlag == 0`).
    pub fn parse(data: &[u8]) -> Result<Self, AacError> {
        let mut br = BitReader::new(data);
        let object_type = read_object_type(&mut br)?;
        if object_type == 0 {
            return Err(AacError::InvalidHeader);
        }
        if object_type != AOT_AAC_LC {
            return Err(AacError::UnsupportedFormat);
        }

        let sr_idx = br.read_bits(4)? as usize;
        let sample_rate = match sr_idx {
            0..=12 => SAMPLE_RATES[sr_idx],
            13 | 14 => return Err(AacError::InvalidHeader),
            _ => {
                let explicit = br.read_bits(24)?;
                if explicit == 0 {
                    return Err(AacError::InvalidHeader);
                }
                explicit
            }
        };

        let ch_cfg = br.read_bits(4)?;
        let channels = match ch_cfg {
            0 | 7 => return Err(AacError::UnsupportedFormat),
            1..=6 => ch_cfg as u8,
            _ => return Err(AacError::InvalidHeader),
        };

        // GASpecificConfig (ISO/IEC 14496-3 Table 4.1) for AAC-LC.
        let short_frame_960 = br.read_bit()? != 0;
        if short_frame_960 {
            return Err(AacError::UnsupportedFormat);
        }
        if br.read_bit()? != 0 {
            br.skip_bits(14)?;
        }
        if br.read_bit()? != 0 && br.read_bit()? != 0 {
            return Err(AacError::UnsupportedFormat);
        }

        // ISO/IEC 14496-3 Table 1.15: inspect trailing 0x2b7 SBR and 0x548 PS sync extensions so
        // explicit SBR-absent signaling (`13 88 56 e5 00`) is accepted while SBR/PS are rejected.
        if br.bits_left() >= 12 {
            let sync_ext = br.read_bits(11)?;
            if sync_ext == SYNC_EXT_SBR && br.bits_left() >= 5 {
                let ext_aot = read_object_type(&mut br)?;
                if ext_aot != AOT_SBR || br.read_bit()? != 0 {
                    return Err(AacError::UnsupportedFormat);
                }
                if br.bits_left() >= 12 && br.read_bits(11)? == SYNC_EXT_PS && br.read_bit()? != 0 {
                    return Err(AacError::UnsupportedFormat);
                }
            } else if sync_ext == SYNC_EXT_PS && br.read_bit()? != 0 {
                return Err(AacError::UnsupportedFormat);
            }
        }

        Ok(Self {
            object_type: AOT_AAC_LC as u8,
            sample_rate,
            channels,
            frame_length: SAMPLES_PER_FRAME as u16,
            sbr_present: false,
        })
    }
}

fn read_object_type(br: &mut BitReader<'_>) -> Result<u32, AacError> {
    let base = br.read_bits(5)?;
    if base == 31 {
        Ok(32 + br.read_bits(6)?)
    } else {
        Ok(base)
    }
}

#[derive(Clone, Debug)]
struct ChannelOverlap {
    delay: Vec<f32>,
    prev_window_shape: WindowShape,
}

impl ChannelOverlap {
    fn build() -> Result<Self, AacError> {
        Ok(Self {
            delay: alloc_zeroed(FRAME_SAMPLES, 0.0)?,
            prev_window_shape: WindowShape::Sine,
        })
    }

    fn reset(&mut self) {
        self.delay.fill(0.0);
        self.prev_window_shape = WindowShape::Sine;
    }

    fn try_clone_fallible(&self) -> Result<Self, AacError> {
        let mut delay = Vec::new();
        reserve_exact(&mut delay, self.delay.len())?;
        delay.extend_from_slice(&self.delay);
        Ok(Self {
            delay,
            prev_window_shape: self.prev_window_shape,
        })
    }
}

fn clone_overlaps(src: &[ChannelOverlap]) -> Result<Vec<ChannelOverlap>, AacError> {
    let mut dst = Vec::new();
    reserve_exact(&mut dst, src.len())?;
    for ov in src {
        dst.push(ov.try_clone_fallible()?);
    }
    Ok(dst)
}

const MAX_ELEMENTS: usize = 4;

/// Default ISO/IEC 14496-3 Table 1.19 syntactic element sequence for channel configs `1..=6`.
const fn expected_elements(channels: u8) -> &'static [u32] {
    match channels {
        1 => &[ID_SCE],
        2 => &[ID_CPE],
        3 => &[ID_SCE, ID_CPE],
        4 => &[ID_SCE, ID_CPE, ID_SCE],
        5 => &[ID_SCE, ID_CPE, ID_CPE],
        6 => &[ID_SCE, ID_CPE, ID_CPE, ID_LFE],
        _ => &[],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElementLayout {
    Unset,
    Fixed([(u8, u8); MAX_ELEMENTS]),
}

#[derive(Clone, Debug)]
struct DecoderCore {
    config: AudioSpecificConfig,
    sb: SubbandInfo,
    codebooks: Codebooks,
    dsp: Dsp,
    overlaps: Vec<ChannelOverlap>,
    scratch_ics: Vec<IcsFrame>,
    scratch_coeffs: Vec<f32>,
    scratch_pcm: Vec<f32>,
    lcg: Lcg,
    elements: ElementLayout,
}

impl DecoderCore {
    fn build(config: AudioSpecificConfig) -> Result<Self, AacError> {
        let channels = usize::from(config.channels);
        let mut overlaps = Vec::new();
        reserve_exact(&mut overlaps, channels)?;
        let mut scratch_ics = Vec::new();
        reserve_exact(&mut scratch_ics, channels)?;
        for _ in 0..channels {
            overlaps.push(ChannelOverlap::build()?);
            scratch_ics.push(IcsFrame::new());
        }
        let sample_slots = channels
            .checked_mul(FRAME_SAMPLES)
            .ok_or(AacError::OutOfMemory)?;
        Ok(Self {
            config,
            sb: subband_info(config.sample_rate),
            codebooks: Codebooks::build()?,
            dsp: Dsp::build()?,
            overlaps,
            scratch_ics,
            scratch_coeffs: alloc_zeroed(sample_slots, 0.0)?,
            scratch_pcm: alloc_zeroed(sample_slots, 0.0)?,
            lcg: Lcg::new(),
            elements: ElementLayout::Unset,
        })
    }

    fn reset(&mut self) {
        for ov in &mut self.overlaps {
            ov.reset();
        }
        self.lcg = Lcg::new();
        self.elements = ElementLayout::Unset;
    }

    fn decode_raw_blocks(
        &mut self,
        payload: &[u8],
        rdb_count: u8,
        has_crc: bool,
        out: &mut Vec<f32>,
    ) -> Result<usize, AacError> {
        let rdb = usize::from(rdb_count);
        let channels = usize::from(self.config.channels);
        let total_frames = rdb
            .checked_mul(FRAME_SAMPLES)
            .ok_or(AacError::OutOfMemory)?;
        let total_samples = total_frames
            .checked_mul(channels)
            .ok_or(AacError::OutOfMemory)?;
        let mut br = BitReader::new(payload);
        let mut lcg = self.lcg;
        let mut layout = self.elements;

        if rdb == 1 {
            self.parse_raw_block(&mut br, &mut lcg, &mut layout)?;
            reserve_exact(out, total_samples)?;
            synth_and_interleave(
                &mut self.dsp,
                self.sb,
                &self.scratch_ics,
                &mut self.scratch_coeffs,
                &mut self.overlaps,
                &mut self.scratch_pcm,
                out,
            );
            self.lcg = lcg;
            self.elements = layout;
            return Ok(total_frames);
        }

        let mut tmp_overlaps = clone_overlaps(&self.overlaps)?;
        let mut tmp_out = Vec::new();
        reserve_exact(&mut tmp_out, total_samples)?;
        for _ in 0..rdb {
            self.parse_raw_block(&mut br, &mut lcg, &mut layout)?;
            br.byte_align();
            if has_crc {
                br.skip_bits(16)?;
            }
            synth_and_interleave(
                &mut self.dsp,
                self.sb,
                &self.scratch_ics,
                &mut self.scratch_coeffs,
                &mut tmp_overlaps,
                &mut self.scratch_pcm,
                &mut tmp_out,
            );
        }
        reserve_exact(out, tmp_out.len())?;
        out.extend_from_slice(&tmp_out);
        self.overlaps = tmp_overlaps;
        self.lcg = lcg;
        self.elements = layout;
        Ok(total_frames)
    }

    fn parse_raw_block(
        &mut self,
        br: &mut BitReader<'_>,
        lcg: &mut Lcg,
        layout: &mut ElementLayout,
    ) -> Result<(), AacError> {
        let channels = usize::from(self.config.channels);
        let expected = expected_elements(self.config.channels);
        let mut cur_ch = 0usize;
        let mut cur_el = 0usize;
        let mut seen = [(0u8, 0u8); MAX_ELEMENTS];
        let mut terminated = false;

        while br.bits_left() >= 3 {
            let id = br.read_bits(3)?;
            match id {
                ID_SCE | ID_LFE => {
                    let tag = br.read_bits(4)?;
                    if cur_ch + 1 > channels || expected.get(cur_el).copied() != Some(id) {
                        return Err(AacError::InvalidData);
                    }
                    let coeffs = &mut self.scratch_coeffs
                        [cur_ch * FRAME_SAMPLES..(cur_ch + 1) * FRAME_SAMPLES];
                    self.scratch_ics[cur_ch].decode(
                        br,
                        &self.codebooks,
                        lcg,
                        self.sb,
                        false,
                        coeffs,
                    )?;
                    seen[cur_el] = (id as u8, tag as u8);
                    cur_el += 1;
                    cur_ch += 1;
                }
                ID_CPE => {
                    let tag = br.read_bits(4)?;
                    if cur_ch + 2 > channels || expected.get(cur_el).copied() != Some(id) {
                        return Err(AacError::InvalidData);
                    }
                    let (left_ics, right_ics) = self.scratch_ics.split_at_mut(cur_ch + 1);
                    let ics0 = &mut left_ics[cur_ch];
                    let ics1 = &mut right_ics[0];
                    let (left_c, right_c) = self
                        .scratch_coeffs
                        .split_at_mut((cur_ch + 1) * FRAME_SAMPLES);
                    let coeffs0 = &mut left_c[cur_ch * FRAME_SAMPLES..];
                    let coeffs1 = &mut right_c[..FRAME_SAMPLES];

                    let common_window = br.read_bit()? != 0;
                    let mut ms_mask_present = 0u8;
                    let mut ms_used = [[false; MAX_SFBS]; MAX_WINDOWS];
                    if common_window {
                        ics0.info.decode(br, self.sb)?;
                        ms_mask_present = br.read_bits(2)? as u8;
                        match ms_mask_present {
                            0 | 2 => {
                                let used = ms_mask_present == 2;
                                for g in 0..ics0.info.window_groups {
                                    ms_used[g][..ics0.info.max_sfb].fill(used);
                                }
                            }
                            1 => {
                                for g in 0..ics0.info.window_groups {
                                    for slot in &mut ms_used[g][..ics0.info.max_sfb] {
                                        *slot = br.read_bit()? != 0;
                                    }
                                }
                            }
                            _ => return Err(AacError::InvalidData),
                        }
                        ics1.info = ics0.info;
                    }

                    ics0.decode(br, &self.codebooks, lcg, self.sb, common_window, coeffs0)?;
                    ics1.decode(br, &self.codebooks, lcg, self.sb, common_window, coeffs1)?;
                    if common_window {
                        apply_joint_stereo(
                            ics0,
                            ics1,
                            self.sb,
                            ms_mask_present,
                            &ms_used,
                            coeffs0,
                            coeffs1,
                        );
                    }
                    seen[cur_el] = (id as u8, tag as u8);
                    cur_el += 1;
                    cur_ch += 2;
                }
                ID_CCE | ID_PCE => return Err(AacError::UnsupportedFormat),
                ID_DSE => {
                    br.skip_bits(4)?;
                    let align = br.read_bit()? != 0;
                    let mut count = br.read_bits(8)? as usize;
                    if count == 255 {
                        count += br.read_bits(8)? as usize;
                    }
                    if align {
                        br.byte_align();
                    }
                    br.skip_bits(count * 8)?;
                }
                ID_FIL => skip_fill_element(br)?,
                ID_END => {
                    terminated = true;
                    break;
                }
                _ => return Err(AacError::InvalidData),
            }
        }

        if !terminated {
            return Err(AacError::UnexpectedEof);
        }
        if cur_ch != channels || cur_el != expected.len() {
            return Err(AacError::InvalidData);
        }
        match *layout {
            ElementLayout::Unset => *layout = ElementLayout::Fixed(seen),
            ElementLayout::Fixed(prev) => {
                if prev != seen {
                    return Err(AacError::InvalidData);
                }
            }
        }
        Ok(())
    }
}

fn synth_and_interleave(
    dsp: &mut Dsp,
    sb: SubbandInfo,
    ics: &[IcsFrame],
    scratch_coeffs: &mut [f32],
    overlaps: &mut [ChannelOverlap],
    scratch_pcm: &mut [f32],
    out: &mut Vec<f32>,
) {
    let channels = ics.len();
    for c in 0..channels {
        let range = c * FRAME_SAMPLES..(c + 1) * FRAME_SAMPLES;
        let coeffs = &mut scratch_coeffs[range.clone()];
        if let Some(ref tns) = ics[c].tns {
            tns.apply(&ics[c].info, sb, coeffs);
        }
        let pcm = &mut scratch_pcm[range];
        dsp.synth(
            coeffs,
            &mut overlaps[c].delay,
            ics[c].info.window_sequence,
            ics[c].info.window_shape,
            overlaps[c].prev_window_shape,
            pcm,
        );
        overlaps[c].prev_window_shape = ics[c].info.window_shape;
    }
    for i in 0..FRAME_SAMPLES {
        for c in 0..channels {
            out.push(scratch_pcm[c * FRAME_SAMPLES + i]);
        }
    }
}

fn parse_adts_packet(packet: &[u8]) -> Result<(AudioSpecificConfig, &[u8], AdtsHeader), AacError> {
    let header = AdtsHeader::parse(packet)?;
    if u32::from(header.object_type) != AOT_AAC_LC {
        return Err(AacError::UnsupportedFormat);
    }
    let Some(channels) = header.channels() else {
        return Err(AacError::UnsupportedFormat);
    };
    if channels > MAX_CHANNELS {
        return Err(AacError::UnsupportedFormat);
    }
    let frame_len = usize::from(header.frame_len);
    if packet.len() < frame_len {
        return Err(AacError::UnexpectedEof);
    }
    let payload = &packet[usize::from(header.header_len)..frame_len];
    let config = AudioSpecificConfig {
        object_type: AOT_AAC_LC as u8,
        sample_rate: header.sample_rate,
        channels,
        frame_length: SAMPLES_PER_FRAME as u16,
        sbr_present: false,
    };
    Ok((config, payload, header))
}

#[derive(Clone, Debug)]
enum DecoderState {
    Raw(DecoderCore),
    AdtsUnconfigured,
    Adts(DecoderCore),
}

/// Stateful packet-at-a-time MPEG-4 AAC-LC decoder supporting raw ASC and ADTS framing.
#[derive(Clone, Debug)]
pub struct AacDecoder {
    state: DecoderState,
}

impl AacDecoder {
    /// Returns the fixed heap bytes allocated by a configured [`AacDecoder`] for `channels`
    /// (`1..=6`), including Huffman codebooks, IMDCT/window tables, and per-channel overlap and
    /// frame scratch.
    #[inline]
    pub const fn scratch_bytes(channels: u8) -> usize {
        let fixed = Codebooks::heap_bytes().saturating_add(Dsp::heap_bytes());
        let per_channel = size_of::<ChannelOverlap>()
            .saturating_add(FRAME_SAMPLES.saturating_mul(size_of::<f32>()))
            .saturating_add(size_of::<IcsFrame>())
            .saturating_add((2 * FRAME_SAMPLES).saturating_mul(size_of::<f32>()));
        fixed.saturating_add((channels as usize).saturating_mul(per_channel))
    }

    /// Returns the extra temporary heap bytes allocated by [`Self::decode_frame`] when decoding a
    /// multi-block ADTS frame (`raw_data_blocks > 1`), or `Some(0)` for single-block frames.
    #[inline]
    #[allow(dead_code)] // Used by crate::container; unused by #[path] integration tests.
    pub(crate) const fn multi_block_temp_bytes(channels: u8, raw_data_blocks: u8) -> Option<usize> {
        if raw_data_blocks <= 1 {
            return Some(0);
        }
        let ch = channels as usize;
        let Some(delay_bytes) = FRAME_SAMPLES.checked_mul(size_of::<f32>()) else {
            return None;
        };
        let Some(overlap_per_ch) = size_of::<ChannelOverlap>().checked_add(delay_bytes) else {
            return None;
        };
        let Some(overlaps) = ch.checked_mul(overlap_per_ch) else {
            return None;
        };
        let Some(frames) = (raw_data_blocks as usize).checked_mul(FRAME_SAMPLES) else {
            return None;
        };
        let Some(samples) = frames.checked_mul(ch) else {
            return None;
        };
        let Some(pcm) = samples.checked_mul(size_of::<f32>()) else {
            return None;
        };
        overlaps.checked_add(pcm)
    }

    /// Creates a raw AAC-LC decoder configured from an MPEG-4 `AudioSpecificConfig` slice.
    pub fn from_asc(asc: &[u8]) -> Result<Self, AacError> {
        let config = AudioSpecificConfig::parse(asc)?;
        Ok(Self {
            state: DecoderState::Raw(DecoderCore::build(config)?),
        })
    }

    /// Creates an ADTS-framed AAC-LC decoder that learns sample rate and channel count from the
    /// first valid frame passed to [`Self::decode_frame`].
    #[inline]
    pub const fn new_adts() -> Self {
        Self {
            state: DecoderState::AdtsUnconfigured,
        }
    }

    /// Returns the configured sampling frequency in hertz, or `0` before the first ADTS frame.
    #[inline]
    pub const fn sample_rate(&self) -> u32 {
        match &self.state {
            DecoderState::Raw(core) | DecoderState::Adts(core) => core.config.sample_rate,
            DecoderState::AdtsUnconfigured => 0,
        }
    }

    /// Returns the configured channel count (`1..=6`), or `0` before the first ADTS frame.
    #[inline]
    pub const fn channels(&self) -> u8 {
        match &self.state {
            DecoderState::Raw(core) | DecoderState::Adts(core) => core.config.channels,
            DecoderState::AdtsUnconfigured => 0,
        }
    }

    /// Clears overlap-add delay buffers, window-shape history, element layout, and PNS PRNG state
    /// while preserving stream sample rate and channel configuration.
    pub fn reset(&mut self) {
        match &mut self.state {
            DecoderState::Raw(core) | DecoderState::Adts(core) => core.reset(),
            DecoderState::AdtsUnconfigured => {}
        }
    }

    /// Decodes one raw AAC-LC access unit or one complete ADTS frame, appending interleaved `f32`
    /// PCM samples to `out` and returning the number of decoded frames per channel (`1024` per
    /// `raw_data_block`).
    ///
    /// On error, neither `out` nor the decoder's overlap, layout, PRNG, or stream configuration
    /// state is modified.
    pub fn decode_frame(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<usize, AacError> {
        match &mut self.state {
            DecoderState::Raw(core) => core.decode_raw_blocks(packet, 1, false, out),
            DecoderState::AdtsUnconfigured => {
                let (config, payload, header) = parse_adts_packet(packet)?;
                let mut core = DecoderCore::build(config)?;
                let frames =
                    core.decode_raw_blocks(payload, header.raw_data_blocks, header.has_crc, out)?;
                self.state = DecoderState::Adts(core);
                Ok(frames)
            }
            DecoderState::Adts(core) => {
                let (config, payload, header) = parse_adts_packet(packet)?;
                if config.sample_rate != core.config.sample_rate
                    || config.channels != core.config.channels
                {
                    return Err(AacError::UnsupportedFormat);
                }
                core.decode_raw_blocks(payload, header.raw_data_blocks, header.has_crc, out)
            }
        }
    }
}
