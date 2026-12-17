//! RFC 6716 Opus packet decoder combining SILK (0–8 kHz), CELT (0–20 kHz), and Hybrid modes.
//!
//! Pure `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, zero external dependencies. Outputs
//! interleaved 48 kHz `f32` PCM samples with RFC 7845 `output_gain` applied and non-finite values
//! sanitized to `0.0`.

#![forbid(unsafe_code)]

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::f64::consts::LOG2_10;
use core::mem::size_of;

use crate::error::{AudioError, try_reserve_exact};
use crate::ogg::{OpusHead, parse_opus_head};

use super::celt::math::exp2_f32;
use super::celt::tables::WINDOW120;
use super::celt::{CeltDecoder, HYBRID_START_BAND, NB_EBANDS};
use super::range::RangeDecoder;
use super::silk::{SilkBandwidth, SilkDecoder};
use super::toc::{Toc, parse_packet};
use super::{OpusBandwidth, OpusMode, SAMPLE_RATE_HZ};

const F2_5: usize = 120;
const F5: usize = 240;
const F10: usize = 480;
const F20: usize = 960;
const MAX_FRAME_48K: usize = 2_880;
const DEFAULT_FRAME_48K: usize = F20;

/// Stateful RFC 6716 Opus decoder supporting SILK, CELT, and Hybrid modes at 48 kHz.
///
/// Supports mono and stereo (channel mapping family `0`), multi-frame packets (TOC codes `0..=3`),
/// 0/1-byte DTX/PLC frames, mode transitions with 5 ms redundant CELT crossfading (RFC 6716
/// §4.5.1), RFC 7845 `OpusHead`, and ISO BMFF `dOps` headers.
#[derive(Clone, Debug)]
pub struct OpusDecoder {
    channels: u8,
    pre_skip: u16,
    skip_remaining: usize,
    output_gain: f32,
    silk: SilkDecoder,
    celt: CeltDecoder,
    prev_mode: Option<OpusMode>,
    prev_redundancy: bool,
    prev_frame_size: usize,
    last_frame_size: usize,
    pcm_buf: Box<[f32]>,
    celt_buf: Box<[f32]>,
    aux_buf: Box<[f32]>,
    trans_buf: Box<[f32]>,
}

impl OpusDecoder {
    /// Returns the fixed heap bytes allocated by [`Self::new`] for `channels` (`1..=2`),
    /// including `CeltDecoder`'s buffers and MDCT tables (`SilkDecoder` uses zero heap memory).
    #[inline]
    pub const fn scratch_bytes(channels: u8) -> usize {
        CeltDecoder::heap_bytes()
            + (MAX_FRAME_48K + F20 + F10 + F5) * (channels as usize) * size_of::<f32>()
    }

    /// Creates a 48 kHz mono or stereo Opus decoder with zero `pre_skip` and unity output gain.
    ///
    /// Returns [`AudioError::UnsupportedFormat`] if `sample_rate != 48_000` or `channels > 2`,
    /// and [`AudioError::InvalidHeader`] if `channels == 0`.
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self, AudioError> {
        if sample_rate != SAMPLE_RATE_HZ {
            return Err(AudioError::UnsupportedFormat);
        }
        if channels == 0 {
            return Err(AudioError::InvalidHeader);
        }
        if channels > 2 {
            return Err(AudioError::UnsupportedFormat);
        }
        let ch = usize::from(channels);
        let celt = CeltDecoder::new(ch)?;
        let pcm_buf = alloc_zeroed_box(MAX_FRAME_48K * ch)?;
        let celt_buf = alloc_zeroed_box(F20 * ch)?;
        let aux_buf = alloc_zeroed_box(F10 * ch)?;
        let trans_buf = alloc_zeroed_box(F5 * ch)?;
        Ok(Self {
            channels,
            pre_skip: 0,
            skip_remaining: 0,
            output_gain: 1.0,
            silk: SilkDecoder::new(ch),
            celt,
            prev_mode: None,
            prev_redundancy: false,
            prev_frame_size: 0,
            last_frame_size: DEFAULT_FRAME_48K,
            pcm_buf,
            celt_buf,
            aux_buf,
            trans_buf,
        })
    }

    /// Creates a decoder configured from a parsed RFC 7845 `OpusHead` (channel mapping family `0`).
    ///
    /// Applies `head.output_gain` and stores `head.pre_skip` for [`Self::decode_packet_with_skip`].
    pub fn from_head(head: OpusHead) -> Result<Self, AudioError> {
        if head.channels == 0 {
            return Err(AudioError::InvalidHeader);
        }
        if head.channel_mapping_family != 0 || head.channels > 2 {
            return Err(AudioError::UnsupportedFormat);
        }
        let mut dec = Self::new(SAMPLE_RATE_HZ, head.channels)?;
        dec.pre_skip = head.pre_skip;
        dec.skip_remaining = usize::from(head.pre_skip);
        dec.set_output_gain_db_q8(head.output_gain);
        Ok(dec)
    }

    /// Parses an RFC 7845 §5.1 `OpusHead` packet (Ogg BOS / Matroska `CodecPrivate`) and creates
    /// a decoder.
    pub fn from_opus_head(head: &[u8]) -> Result<Self, AudioError> {
        Self::from_head(parse_opus_head(head)?)
    }

    /// Parses an ISO BMFF `dOps` `OpusSpecificBox` payload (starting at the version byte, with
    /// big-endian `PreSkip`, `InputSampleRate`, and `OutputGain`) and creates a decoder.
    pub fn from_dops(dops: &[u8]) -> Result<Self, AudioError> {
        Self::from_head(parse_dops(dops)?)
    }

    /// Returns the output sample rate in hertz (`48_000`).
    #[inline]
    pub const fn sample_rate(&self) -> u32 {
        SAMPLE_RATE_HZ
    }

    /// Returns the configured interleaved output channel count (`1` or `2`).
    #[inline]
    pub const fn channels(&self) -> u8 {
        self.channels
    }

    /// Returns the header `pre_skip` in 48 kHz samples per channel (`0` for [`Self::new`]).
    #[inline]
    pub const fn pre_skip(&self) -> u16 {
        self.pre_skip
    }

    /// Returns how many leading `pre_skip` frames remain for [`Self::decode_packet_with_skip`].
    #[inline]
    pub const fn skip_remaining(&self) -> usize {
        self.skip_remaining
    }

    /// Sets the `pre_skip` count and resets [`Self::skip_remaining`] to match.
    #[inline]
    pub fn set_pre_skip(&mut self, pre_skip: u16) {
        self.pre_skip = pre_skip;
        self.skip_remaining = usize::from(pre_skip);
    }

    /// Returns the linear output gain multiplier applied to decoded samples.
    #[inline]
    pub const fn output_gain(&self) -> f32 {
        self.output_gain
    }

    /// Sets the linear output gain from an RFC 7845 Q7.8 dB value (`10^(gain_q8 / (20 * 256))`).
    #[inline]
    pub fn set_output_gain_db_q8(&mut self, gain_q8: i16) {
        self.output_gain = if gain_q8 == 0 {
            1.0
        } else {
            let exp2_arg = (f64::from(gain_q8) * LOG2_10 / 5_120.0) as f32;
            exp2_f32(exp2_arg)
        };
    }

    /// Returns the frame duration in 48 kHz samples per channel from the most recently decoded
    /// packet (defaults to `960`, i.e. 20 ms).
    #[inline]
    pub const fn last_frame_size(&self) -> usize {
        self.last_frame_size
    }

    /// Resets SILK, CELT, mode-transition state, and restores `skip_remaining` to `pre_skip`.
    pub fn reset(&mut self) {
        self.silk.reset();
        self.celt.reset();
        self.prev_mode = None;
        self.prev_redundancy = false;
        self.prev_frame_size = 0;
        self.last_frame_size = DEFAULT_FRAME_48K;
        self.skip_remaining = usize::from(self.pre_skip);
    }

    /// Decodes one complete Opus packet (or runs PLC for [`Self::last_frame_size`] when `packet`
    /// is empty) without discarding `pre_skip`, appending interleaved 48 kHz `f32` samples to
    /// `out`.
    ///
    /// Returns the number of decoded frames per channel appended. On error, `out` is unchanged.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, AudioError> {
        self.decode_packet_inner(packet, false, out)
            .map(|(written, _)| written)
    }

    /// Decodes one complete Opus packet (or runs PLC when `packet` is empty), discarding up to
    /// [`Self::skip_remaining`] leading frames before appending interleaved 48 kHz `f32` samples
    /// to `out`.
    ///
    /// Returns `(written_frames, skipped_frames)` per channel. On error, `out` and
    /// `skip_remaining` are unchanged.
    pub fn decode_packet_with_skip(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<(usize, usize), AudioError> {
        self.decode_packet_inner(packet, true, out)
    }

    /// Synthesizes `frame_samples` concealed 48 kHz frames per channel (must be `120`, `240`,
    /// `480`, `960`, `1_920`, or `2_880`) and appends interleaved `f32` samples to `out`.
    pub fn decode_plc(
        &mut self,
        frame_samples: usize,
        out: &mut Vec<f32>,
    ) -> Result<usize, AudioError> {
        if !matches!(frame_samples, F2_5 | F5 | F10 | F20 | 1_920 | MAX_FRAME_48K) {
            return Err(AudioError::InvalidHeader);
        }
        let ch = usize::from(self.channels);
        try_reserve_exact(out, frame_samples * ch)?;
        self.synthesize_plc(frame_samples)?;
        let (written, _) = append_pcm(
            &self.pcm_buf[..frame_samples * ch],
            ch,
            self.output_gain,
            0,
            out,
        );
        Ok(written)
    }

    fn decode_packet_inner(
        &mut self,
        packet: &[u8],
        apply_skip: bool,
        out: &mut Vec<f32>,
    ) -> Result<(usize, usize), AudioError> {
        let ch = usize::from(self.channels);
        if packet.is_empty() {
            let frames = self.last_frame_size;
            let skip = if apply_skip { self.skip_remaining } else { 0 };
            try_reserve_exact(out, frames.saturating_sub(skip) * ch)?;
            self.synthesize_plc(frames)?;
            let (written, skipped) = append_pcm(
                &self.pcm_buf[..frames * ch],
                ch,
                self.output_gain,
                skip,
                out,
            );
            if apply_skip {
                self.skip_remaining -= skipped;
            }
            return Ok((written, skipped));
        }

        let parsed = parse_packet(packet)?;
        let total_frames = usize::from(parsed.total_samples_48k());
        let initial_skip = if apply_skip { self.skip_remaining } else { 0 };
        let max_write = total_frames.saturating_sub(initial_skip);
        try_reserve_exact(out, max_write * ch)?;

        let frame_size = usize::from(parsed.toc.frame_size.samples_48k());
        let start_len = out.len();
        let mut remaining_skip = initial_skip;
        let mut total_written = 0usize;
        let mut total_skipped = 0usize;

        for &frame in parsed.frames() {
            if let Err(err) = self.decode_frame(parsed.toc, frame) {
                out.truncate(start_len);
                return Err(err);
            }
            let (written, skipped) = append_pcm(
                &self.pcm_buf[..frame_size * ch],
                ch,
                self.output_gain,
                remaining_skip,
                out,
            );
            remaining_skip -= skipped;
            total_written += written;
            total_skipped += skipped;
        }

        if apply_skip {
            self.skip_remaining = remaining_skip;
        }
        self.last_frame_size = frame_size;
        Ok((total_written, total_skipped))
    }

    fn synthesize_plc(&mut self, frame_samples: usize) -> Result<(), AudioError> {
        let ch = usize::from(self.channels);
        let total = frame_samples * ch;
        let Some(prev) = self.prev_mode else {
            self.pcm_buf[..total].fill(0.0);
            return Ok(());
        };
        let plc_mode = if self.prev_redundancy && frame_samples <= F20 {
            OpusMode::Celt
        } else {
            prev
        };
        match plc_mode {
            OpusMode::Silk => silk_plc_into(
                &mut self.silk,
                &mut self.aux_buf,
                ch,
                frame_samples,
                &mut self.pcm_buf[..total],
            ),
            OpusMode::Celt => celt_plc_into(
                &mut self.celt,
                ch,
                frame_samples,
                &mut self.pcm_buf[..total],
            ),
            OpusMode::Hybrid => {
                silk_plc_into(
                    &mut self.silk,
                    &mut self.aux_buf,
                    ch,
                    frame_samples,
                    &mut self.pcm_buf[..total],
                )?;
                add_celt_plc(
                    &mut self.celt,
                    &mut self.celt_buf,
                    ch,
                    frame_samples,
                    &mut self.pcm_buf[..total],
                )
            }
        }
    }

    fn decode_frame(&mut self, toc: Toc, frame: &[u8]) -> Result<(), AudioError> {
        let ch = usize::from(self.channels);
        let frame_size = usize::from(toc.frame_size.samples_48k());
        if frame.len() <= 1 {
            return self.synthesize_plc(frame_size);
        }

        let total = frame_size * ch;
        let mode = toc.mode;
        let mut len = frame.len();
        let mut rd = RangeDecoder::new(frame);
        let mut transition = matches!(
            self.prev_mode,
            Some(prev)
                if (mode == OpusMode::Celt && prev != OpusMode::Celt && !self.prev_redundancy)
                    || (mode != OpusMode::Celt && prev == OpusMode::Celt)
        );
        let trans_len = F5.min(frame_size);

        if transition && mode == OpusMode::Celt {
            silk_plc_into(
                &mut self.silk,
                &mut self.aux_buf,
                ch,
                trans_len,
                &mut self.trans_buf[..trans_len * ch],
            )?;
            if self.prev_mode == Some(OpusMode::Hybrid) {
                add_celt_plc(
                    &mut self.celt,
                    &mut self.celt_buf,
                    ch,
                    trans_len,
                    &mut self.trans_buf[..trans_len * ch],
                )?;
            }
        }

        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut redundancy_bytes = 0usize;

        if mode != OpusMode::Celt {
            if self.prev_mode == Some(OpusMode::Celt) {
                // RFC 6716 §4.5.2: reset SILK predictor and resampler state after CELT.
                self.silk.reset();
            }
            let bw = silk_bandwidth(toc.bandwidth);
            let frame_ms = (frame_size / 48) as u8;
            let hybrid = mode == OpusMode::Hybrid;
            let _written = self.silk.decode_frame(
                &mut rd,
                bw,
                frame_ms,
                toc.stereo,
                hybrid,
                &mut self.pcm_buf[..total],
            )?;
            // RFC 6716 §4.5.1: optional 5 ms redundant CELT frame at the tail of the packet.
            let total_bits = (len * 8) as i32;
            let extra = if hybrid { 20 } else { 0 };
            if rd.tell().saturating_add(17 + extra) <= total_bits {
                redundancy = if hybrid {
                    rd.dec_bit_logp(12) != 0
                } else {
                    true
                };
                if redundancy {
                    celt_to_silk = rd.dec_bit_logp(1) != 0;
                    let red_bytes = if hybrid {
                        (rd.dec_uint(256) as usize) + 2
                    } else {
                        let used = ((rd.tell().max(0) + 7) >> 3) as usize;
                        len.saturating_sub(used)
                    };
                    let Some(new_len) = len.checked_sub(red_bytes) else {
                        return Err(AudioError::InvalidData);
                    };
                    if ((new_len * 8) as i32) < rd.tell() {
                        return Err(AudioError::InvalidData);
                    }
                    len = new_len;
                    redundancy_bytes = red_bytes;
                    rd.shrink_storage(red_bytes);
                }
            }
        }

        let start_band = if mode == OpusMode::Celt {
            0
        } else {
            HYBRID_START_BAND
        };
        if redundancy {
            transition = false;
        }
        if transition && mode != OpusMode::Celt {
            let _written = self
                .celt
                .decode_plc(trans_len, &mut self.trans_buf[..trans_len * ch])?;
        }

        let end_band = celt_end_band(toc.bandwidth);
        if redundancy && celt_to_silk {
            let mut red_rd = RangeDecoder::new(&frame[len..len + redundancy_bytes]);
            let _written = self.celt.decode_frame(
                &mut red_rd,
                0,
                end_band,
                F5,
                toc.stereo,
                &mut self.aux_buf[..F5 * ch],
            )?;
            self.celt.reset();
        }

        if mode != OpusMode::Silk {
            if let Some(prev) = self.prev_mode
                && mode != prev
                && !self.prev_redundancy
            {
                self.celt.reset();
            }
            if mode == OpusMode::Hybrid {
                let _written = self.celt.decode_frame(
                    &mut rd,
                    start_band,
                    end_band,
                    frame_size,
                    toc.stereo,
                    &mut self.celt_buf[..total],
                )?;
                for (dst, &src) in self.pcm_buf[..total]
                    .iter_mut()
                    .zip(&self.celt_buf[..total])
                {
                    *dst += src;
                }
            } else {
                let _written = self.celt.decode_frame(
                    &mut rd,
                    0,
                    end_band,
                    frame_size,
                    toc.stereo,
                    &mut self.pcm_buf[..total],
                )?;
            }
        } else if self.prev_mode == Some(OpusMode::Hybrid)
            && !(redundancy && celt_to_silk && self.prev_frame_size == F5)
        {
            // Drain CELT's 2.5 ms overlap-add tail when stepping down from Hybrid to SILK.
            const SILENCE: [u8; 2] = [0xFF, 0xFF];
            let mut sil_rd = RangeDecoder::new(&SILENCE);
            let _written = self.celt.decode_frame(
                &mut sil_rd,
                0,
                NB_EBANDS,
                F2_5,
                toc.stereo,
                &mut self.celt_buf[..F2_5 * ch],
            )?;
            for (dst, &src) in self.pcm_buf[..F2_5 * ch]
                .iter_mut()
                .zip(&self.celt_buf[..F2_5 * ch])
            {
                *dst += src;
            }
        }

        if redundancy && !celt_to_silk {
            self.celt.reset();
            let mut red_rd = RangeDecoder::new(&frame[len..len + redundancy_bytes]);
            let _written = self.celt.decode_frame(
                &mut red_rd,
                0,
                end_band,
                F5,
                toc.stereo,
                &mut self.aux_buf[..F5 * ch],
            )?;
            let tail = (frame_size - F2_5) * ch;
            smooth_fade_into(
                &mut self.pcm_buf[tail..total],
                &self.aux_buf[F2_5 * ch..F5 * ch],
                ch,
            );
        }
        if redundancy && celt_to_silk {
            self.pcm_buf[..F2_5 * ch].copy_from_slice(&self.aux_buf[..F2_5 * ch]);
            smooth_fade_from(
                &self.aux_buf[F2_5 * ch..F5 * ch],
                &mut self.pcm_buf[F2_5 * ch..F5 * ch],
                ch,
            );
        }
        if transition {
            if frame_size >= F5 {
                self.pcm_buf[..F2_5 * ch].copy_from_slice(&self.trans_buf[..F2_5 * ch]);
                smooth_fade_from(
                    &self.trans_buf[F2_5 * ch..F5 * ch],
                    &mut self.pcm_buf[F2_5 * ch..F5 * ch],
                    ch,
                );
            } else {
                smooth_fade_from(
                    &self.trans_buf[..F2_5 * ch],
                    &mut self.pcm_buf[..F2_5 * ch],
                    ch,
                );
            }
        }

        self.prev_mode = Some(mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
        self.prev_frame_size = frame_size;
        Ok(())
    }
}

/// Parses an ISO BMFF `dOps` `OpusSpecificBox` payload (starting at the version byte, with
/// big-endian `PreSkip`, `InputSampleRate`, and `OutputGain`) into an [`OpusHead`].
pub fn parse_dops(dops: &[u8]) -> Result<OpusHead, AudioError> {
    if dops.len() < 11 {
        return Err(AudioError::InvalidHeader);
    }
    if dops[0] != 0 {
        return Err(AudioError::UnsupportedFormat);
    }
    let channels = dops[1];
    let channel_mapping_family = dops[10];
    if channels == 0 {
        return Err(AudioError::InvalidHeader);
    }
    if channel_mapping_family == 0 {
        if channels > 2 {
            return Err(AudioError::InvalidHeader);
        }
    } else if dops.len() < 13 + usize::from(channels) {
        return Err(AudioError::InvalidHeader);
    } else {
        return Err(AudioError::UnsupportedFormat);
    }
    Ok(OpusHead {
        version: 1,
        channels,
        pre_skip: u16::from_be_bytes([dops[2], dops[3]]),
        input_sample_rate: u32::from_be_bytes([dops[4], dops[5], dops[6], dops[7]]),
        output_gain: i16::from_be_bytes([dops[8], dops[9]]),
        channel_mapping_family,
    })
}

#[inline]
const fn silk_bandwidth(bw: OpusBandwidth) -> SilkBandwidth {
    match bw {
        OpusBandwidth::Narrowband => SilkBandwidth::Nb,
        OpusBandwidth::Mediumband => SilkBandwidth::Mb,
        OpusBandwidth::Wideband | OpusBandwidth::SuperWideband | OpusBandwidth::Fullband => {
            SilkBandwidth::Wb
        }
    }
}

#[inline]
const fn celt_end_band(bw: OpusBandwidth) -> usize {
    match bw {
        OpusBandwidth::Narrowband => 13,
        OpusBandwidth::Mediumband | OpusBandwidth::Wideband => 17,
        OpusBandwidth::SuperWideband => 19,
        OpusBandwidth::Fullband => 21,
    }
}

fn silk_plc_into(
    silk: &mut SilkDecoder,
    aux: &mut [f32],
    ch: usize,
    frame_samples: usize,
    dst: &mut [f32],
) -> Result<(), AudioError> {
    if frame_samples >= F10 {
        let _written = silk.decode_plc((frame_samples / 48) as u8, dst)?;
    } else {
        let _written = silk.decode_plc(10, &mut aux[..F10 * ch])?;
        dst[..frame_samples * ch].copy_from_slice(&aux[..frame_samples * ch]);
    }
    Ok(())
}

fn celt_plc_into(
    celt: &mut CeltDecoder,
    ch: usize,
    frame_samples: usize,
    dst: &mut [f32],
) -> Result<(), AudioError> {
    if frame_samples <= F20 {
        let _written = celt.decode_plc(frame_samples, dst)?;
        return Ok(());
    }
    let step = F20 * ch;
    let mut off = 0usize;
    while off < frame_samples * ch {
        let _written = celt.decode_plc(F20, &mut dst[off..off + step])?;
        off += step;
    }
    Ok(())
}

fn add_celt_plc(
    celt: &mut CeltDecoder,
    celt_buf: &mut [f32],
    ch: usize,
    frame_samples: usize,
    dst: &mut [f32],
) -> Result<(), AudioError> {
    let mut off = 0usize;
    let mut rem = frame_samples;
    while rem > 0 {
        let chunk = rem.min(F20);
        let count = chunk * ch;
        let _written = celt.decode_plc(chunk, &mut celt_buf[..count])?;
        for (d, &s) in dst[off..off + count].iter_mut().zip(&celt_buf[..count]) {
            *d += s;
        }
        off += count;
        rem -= chunk;
    }
    Ok(())
}

/// Crossfades `dst` (fading out) into `fade_in` (fading in) over 120 samples (`WINDOW120^2`).
#[inline]
fn smooth_fade_into(dst: &mut [f32], fade_in: &[f32], ch: usize) {
    for (i, &w) in WINDOW120.iter().enumerate() {
        let f = w * w;
        let omf = 1.0 - f;
        for c in 0..ch {
            let idx = i * ch + c;
            dst[idx] = omf * dst[idx] + f * fade_in[idx];
        }
    }
}

/// Crossfades `fade_out` (fading out) into `dst` (fading in) over 120 samples (`WINDOW120^2`).
#[inline]
fn smooth_fade_from(fade_out: &[f32], dst: &mut [f32], ch: usize) {
    for (i, &w) in WINDOW120.iter().enumerate() {
        let f = w * w;
        let omf = 1.0 - f;
        for c in 0..ch {
            let idx = i * ch + c;
            dst[idx] = omf * fade_out[idx] + f * dst[idx];
        }
    }
}

fn append_pcm(
    src: &[f32],
    ch: usize,
    gain: f32,
    skip_frames: usize,
    out: &mut Vec<f32>,
) -> (usize, usize) {
    let total_frames = src.len() / ch;
    let dropped = skip_frames.min(total_frames);
    let active = &src[dropped * ch..];
    if gain == 1.0 {
        out.extend(active.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
    } else {
        out.extend(active.iter().map(|&s| {
            let v = s * gain;
            if v.is_finite() { v } else { 0.0 }
        }));
    }
    (total_frames - dropped, dropped)
}

fn alloc_zeroed_box(len: usize) -> Result<Box<[f32]>, AudioError> {
    let mut vec = Vec::new();
    try_reserve_exact(&mut vec, len)?;
    vec.resize(len, 0.0);
    Ok(vec.into_boxed_slice())
}
