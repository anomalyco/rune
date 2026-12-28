//! AV1 sequence and frame header checks for AVIF image items.
#![forbid(unsafe_code)]

use super::bmff::{check_dimensions, invalid, read_u8};
use crate::{ImageError, ImageLimits};

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdaptiveBool {
    Off,
    On,
    Adaptive,
}

struct SeqHdr {
    reduced: bool,
    decoder_model_info_present: bool,
    equal_picture_interval: bool,
    buffer_removal_delay_length: u8,
    frame_presentation_delay_length: u8,
    operating_points: Vec<(u16, bool)>,
    width_bits: u8,
    height_bits: u8,
    max_width: u32,
    max_height: u32,
    frame_id_numbers_present: bool,
    delta_frame_id_bits: u8,
    frame_id_bits: u8,
    order_hint: bool,
    order_hint_bits: u8,
    screen_content_tools: AdaptiveBool,
    force_integer_mv: AdaptiveBool,
    high_bit_depth: bool,
    monochrome: bool,
}

pub(super) fn check_bitstream(data: &[u8], is_alpha: bool, has_alpha: bool, limits: ImageLimits) -> Result<(), ImageError> {
    let mut seq: Option<(SeqHdr, u64)> = None;
    check_obus(data, &mut seq, is_alpha, has_alpha, limits)?;
    if seq.is_none() { return Err(invalid("missing AV1 sequence header")); }
    Ok(())
}

/// Validates optional `av1C` configuration OBUs followed by every sample in an `avis` track,
/// carrying the active AV1 sequence header across inter-frames and rejecting any oversized
/// sequence header or `frame_size_override` before invoking a native decoder.
#[cfg_attr(not(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(crate) fn check_sequence_samples<'a>(
    config_obus: &[u8],
    samples: impl IntoIterator<Item = &'a [u8]>,
    is_alpha: bool,
    has_alpha: bool,
    limits: ImageLimits,
) -> Result<(), ImageError> {
    let mut seq: Option<(SeqHdr, u64)> = None;
    if !config_obus.is_empty() {
        check_obus(config_obus, &mut seq, is_alpha, has_alpha, limits)?;
    }
    for sample in samples {
        check_obus(sample, &mut seq, is_alpha, has_alpha, limits)?;
    }
    if seq.is_none() { return Err(invalid("missing AV1 sequence header")); }
    Ok(())
}

fn check_obus(
    mut data: &[u8],
    seq: &mut Option<(SeqHdr, u64)>,
    is_alpha: bool,
    has_alpha: bool,
    limits: ImageLimits,
) -> Result<(), ImageError> {
    while !data.is_empty() {
        let b0 = read_u8(&mut data)?;
        if b0 & 0x80 != 0 { return Err(invalid("invalid AV1 OBU forbidden bit")); }
        let obu_type = (b0 >> 3) & 0x0f;
        let has_extension = b0 & 0x04 != 0;
        let has_size = b0 & 0x02 != 0;
        let (temporal_id, spatial_id) = if has_extension {
            let ext = read_u8(&mut data)?;
            ((ext >> 5) & 0x07, (ext >> 3) & 0x03)
        } else {
            (0, 0)
        };
        let obu_size = if has_size {
            read_leb128(&mut data)?
        } else {
            data.len()
        };
        let payload = data.get(..obu_size).ok_or_else(|| invalid("truncated AV1 OBU"))?;
        data = &data[obu_size..];

        match obu_type {
            1 => {
                let hdr = parse_seq_hdr(payload)?;
                let sample_bytes = if hdr.high_bit_depth { 2u64 } else { 1 };
                // Budget the planes the AV1 decoder actually allocates: an alpha item is mono by spec but
                // may declare 4:2:0/4:2:2/4:4:4, which costs three samples a pixel at its bit
                // depth, and the primary carries one more plane when an alpha item exists.
                let plane_channels = if hdr.monochrome { 1u64 } else { 3 };
                let bpp = if is_alpha {
                    plane_channels * sample_bytes
                } else {
                    ((plane_channels + u64::from(has_alpha)) * sample_bytes).max(4)
                };
                check_dimensions(hdr.max_width, hdr.max_height, bpp, limits)?;
                *seq = Some((hdr, bpp));
            }
            3 | 6 | 7 => {
                let (hdr, bpp) = seq.as_ref().ok_or_else(|| invalid("AV1 frame before sequence header"))?;
                check_frame_hdr(payload, hdr, temporal_id, spatial_id, *bpp, limits)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_seq_hdr(payload: &[u8]) -> Result<SeqHdr, ImageError> {
    let mut b = Bits::new(payload);
    let profile = b.read_u32(3)? as u8;
    if profile > 2 { return Err(invalid("invalid AV1 profile")); }
    let still_picture = b.read_bit()?;
    let reduced = b.read_bit()?;
    if reduced && !still_picture { return Err(invalid("invalid AV1 reduced still header")); }

    let mut decoder_model_info_present = false;
    let mut equal_picture_interval = false;
    let mut buffer_removal_delay_length = 0u8;
    let mut frame_presentation_delay_length = 0u8;
    let mut operating_points = Vec::new();
    if reduced {
        b.skip(5)?;
    } else {
        let mut buffer_delay_length = 0u8;
        if b.read_bit()? {
            b.skip(64)?;
            equal_picture_interval = b.read_bit()?;
            if equal_picture_interval { let _ = b.read_uvlc()?; }
            decoder_model_info_present = b.read_bit()?;
            if decoder_model_info_present {
                buffer_delay_length = b.read_u32(5)? as u8 + 1;
                b.skip(32)?;
                buffer_removal_delay_length = b.read_u32(5)? as u8 + 1;
                frame_presentation_delay_length = b.read_u32(5)? as u8 + 1;
            }
        }
        let display_model_info_present = b.read_bit()?;
        let op_count = b.read_u32(5)? as usize + 1;
        operating_points.reserve(op_count);
        for _ in 0..op_count {
            let idc = b.read_u32(12)? as u16;
            let level = b.read_u32(5)? as u8;
            if level > 7 { b.skip(1)?; }
            let op_decoder_model = if decoder_model_info_present { b.read_bit()? } else { false };
            if op_decoder_model {
                b.skip(usize::from(buffer_delay_length) * 2 + 1)?;
            }
            if display_model_info_present && b.read_bit()? { b.skip(4)?; }
            operating_points.push((idc, op_decoder_model));
        }
    }

    let width_bits = b.read_u32(4)? as u8 + 1;
    let height_bits = b.read_u32(4)? as u8 + 1;
    let max_width = b.read_u32(width_bits)? + 1;
    let max_height = b.read_u32(height_bits)? + 1;

    let (frame_id_numbers_present, delta_frame_id_bits, frame_id_bits) = if !reduced && b.read_bit()? {
        let delta = b.read_u32(4)? as u8 + 2;
        let id_bits = b.read_u32(3)? as u8 + delta + 1;
        (true, delta, id_bits)
    } else {
        (false, 0, 0)
    };
    b.skip(3)?;
    let (order_hint, order_hint_bits, screen_content_tools, force_integer_mv) = if reduced {
        (false, 0, AdaptiveBool::Adaptive, AdaptiveBool::Adaptive)
    } else {
        b.skip(4)?;
        let order_hint = b.read_bit()?;
        if order_hint { b.skip(2)?; }
        let sct = if b.read_bit()? {
            AdaptiveBool::Adaptive
        } else if b.read_bit()? {
            AdaptiveBool::On
        } else {
            AdaptiveBool::Off
        };
        let fimv = if sct != AdaptiveBool::Off {
            if b.read_bit()? {
                AdaptiveBool::Adaptive
            } else if b.read_bit()? {
                AdaptiveBool::On
            } else {
                AdaptiveBool::Off
            }
        } else {
            AdaptiveBool::Adaptive
        };
        let oh_bits = if order_hint { b.read_u32(3)? as u8 + 1 } else { 0 };
        (order_hint, oh_bits, sct, fimv)
    };
    b.skip(3)?;
    let mut hbd = u8::from(b.read_bit()?);
    if profile == 2 && hbd != 0 { hbd += u8::from(b.read_bit()?); }
    let monochrome = if profile != 1 { b.read_bit()? } else { false };

    Ok(SeqHdr {
        reduced,
        decoder_model_info_present,
        equal_picture_interval,
        buffer_removal_delay_length,
        frame_presentation_delay_length,
        operating_points,
        width_bits,
        height_bits,
        max_width,
        max_height,
        frame_id_numbers_present,
        delta_frame_id_bits,
        frame_id_bits,
        order_hint,
        order_hint_bits,
        screen_content_tools,
        force_integer_mv,
        high_bit_depth: hbd != 0,
        monochrome,
    })
}

/// Checks an AV1 frame header's `frame_size_override` dimensions: `dav1d` reads `width_bits` /
/// `height_bits` without clamping against the sequence header's `max_width` / `max_height`.
fn check_frame_hdr(payload: &[u8], seq: &SeqHdr, temporal_id: u8, spatial_id: u8, bpp: u64, limits: ImageLimits) -> Result<(), ImageError> {
    if seq.reduced { return Ok(()); }
    let mut b = Bits::new(payload);
    if b.read_bit()? { return Ok(()); }
    let frame_type = b.read_u32(2)? as u8;
    let show_frame = b.read_bit()?;
    if show_frame {
        if seq.decoder_model_info_present && !seq.equal_picture_interval {
            b.skip(usize::from(seq.frame_presentation_delay_length))?;
        }
    } else {
        b.skip(1)?;
    }
    let error_resilient = (frame_type == 0 && show_frame) || frame_type == 3 || b.read_bit()?;
    b.skip(1)?;
    let allow_screen_content = match seq.screen_content_tools {
        AdaptiveBool::Adaptive => b.read_bit()?,
        AdaptiveBool::On => true,
        AdaptiveBool::Off => false,
    };
    if allow_screen_content && seq.force_integer_mv == AdaptiveBool::Adaptive { b.skip(1)?; }
    if seq.frame_id_numbers_present { b.skip(usize::from(seq.frame_id_bits))?; }
    let frame_size_override = if frame_type == 3 { true } else { b.read_bit()? };
    if !frame_size_override { return Ok(()); }

    if seq.order_hint { b.skip(usize::from(seq.order_hint_bits))?; }
    let is_inter_or_switch = frame_type == 1 || frame_type == 3;
    if !error_resilient && is_inter_or_switch { b.skip(3)?; }
    if seq.decoder_model_info_present && b.read_bit()? {
        for &(idc, param_present) in &seq.operating_points {
            if param_present && (idc == 0 || (((idc >> temporal_id) & 1 != 0) && ((idc >> (spatial_id + 8)) & 1 != 0))) {
                b.skip(usize::from(seq.buffer_removal_delay_length))?;
            }
        }
    }
    if !is_inter_or_switch {
        let refresh = if frame_type == 0 && show_frame { 0xff } else { b.read_u32(8)? as u8 };
        if refresh != 0xff && error_resilient && seq.order_hint {
            b.skip(8 * usize::from(seq.order_hint_bits))?;
        }
    } else {
        if frame_type != 3 { b.skip(8)?; }
        if error_resilient && seq.order_hint { b.skip(8 * usize::from(seq.order_hint_bits))?; }
        let short_signaling = seq.order_hint && b.read_bit()?;
        if short_signaling { b.skip(6)?; }
        for _ in 0..7 {
            if !short_signaling { b.skip(3)?; }
            if seq.frame_id_numbers_present { b.skip(usize::from(seq.delta_frame_id_bits))?; }
        }
        if !error_resilient {
            for _ in 0..7 {
                if b.read_bit()? { return Ok(()); }
            }
        }
    }
    let w = b.read_u32(seq.width_bits)? + 1;
    let h = b.read_u32(seq.height_bits)? + 1;
    check_dimensions(w, h, bpp, limits)
}

struct Bits<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self { Self { bytes, bit_pos: 0 } }

    fn read_bit(&mut self) -> Result<bool, ImageError> {
        let byte = *self.bytes.get(self.bit_pos / 8).ok_or_else(|| invalid("truncated AV1 header"))?;
        let bit = (byte >> (7 - (self.bit_pos % 8))) & 1 != 0;
        self.bit_pos += 1;
        Ok(bit)
    }

    fn read_u32(&mut self, n: u8) -> Result<u32, ImageError> {
        let mut v = 0u32;
        for _ in 0..n { v = (v << 1) | u32::from(self.read_bit()?); }
        Ok(v)
    }

    fn skip(&mut self, n: usize) -> Result<(), ImageError> {
        let next = self.bit_pos.checked_add(n).ok_or_else(|| invalid("truncated AV1 header"))?;
        if next > self.bytes.len().saturating_mul(8) { return Err(invalid("truncated AV1 header")); }
        self.bit_pos = next;
        Ok(())
    }

    fn read_uvlc(&mut self) -> Result<u32, ImageError> {
        let mut zeros = 0u8;
        while !self.read_bit()? {
            zeros += 1;
            if zeros >= 32 { return Err(invalid("invalid AV1 uvlc")); }
        }
        let val = self.read_u32(zeros)?;
        Ok(val + ((1u32 << zeros) - 1))
    }
}

fn read_leb128(data: &mut &[u8]) -> Result<usize, ImageError> {
    let mut val = 0u64;
    for i in 0..8u32 {
        let b = read_u8(data)?;
        val |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            if val > u64::from(u32::MAX) { return Err(invalid("AV1 OBU size overflow")); }
            return usize::try_from(val).map_err(|_| invalid("AV1 OBU size overflow"));
        }
    }
    Err(invalid("unterminated AV1 LEB128"))
}
