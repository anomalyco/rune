//! Zero-dependency, `#![no_std]`, `#![forbid(unsafe_code)]` RFC 6716 §4.2 Opus SILK decoder and
//! delay-compensated 48 kHz resampler.
//!
//! Supports narrowband (8 kHz), mediumband (12 kHz), and wideband (16 kHz) SILK frames of 10, 20,
//! 40, and 60 ms (as well as Hybrid wideband 10 and 20 ms frames), mono and mid-side stereo with
//! seamless channel/bandwidth switching, VAD/LBRR flag parsing and LBRR recovery, conditional
//! coding, Comfort Noise Generation (CNG), and Packet Loss Concealment (PLC).
//!
//! Decoded PCM is resampled to 48 kHz using the RFC 6716 decoder delay-compensated IIR/FIR path
//! (`0`, `4`, or `7` input-sample delay for 8, 12, or 16 kHz) so Hybrid 0–8 kHz SILK output
//! time-aligns directly with CELT, and scaled by `1.0 / 32_768.0` into `f32`.

#![forbid(unsafe_code)]

mod decode;
mod math;
mod nlsf_lpc;
mod plc;
mod pulses;
mod resample;
mod stereo;
mod tables;

use core::error::Error;
use core::fmt;

use super::range::RangeDecoder;

use self::decode::{decode_indices, decode_single_frame};
use self::math::{
    ChannelState, CodingMode, DecodeKind, MAX_FRAME_LEN, OUTPUT_RATE_KHZ, SAMPLE_SCALE_F32,
    StereoState, TYPE_NO_VOICE_ACTIVITY, TYPE_VOICED,
};
use self::pulses::decode_pulses;
use self::stereo::{decode_mid_only, decode_pred, ms_to_lr};
use self::tables::LBRR_FLAGS_ICDF_PTRS;

/// Maximum 48 kHz samples emitted per single 20 ms SILK internal frame (`20 * 48 = 960`).
const MAX_SUBPACKET_48K: usize = 20 * OUTPUT_RATE_KHZ;

/// Internal SILK audio bandwidth (RFC 6716 Table 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SilkBandwidth {
    /// Narrowband (4 kHz bandpass, 8 kHz internal sample rate).
    Nb,
    /// Mediumband (6 kHz bandpass, 12 kHz internal sample rate).
    Mb,
    /// Wideband (8 kHz bandpass, 16 kHz internal sample rate; also used by Hybrid SWB/FB).
    Wb,
}

impl SilkBandwidth {
    /// Returns the internal SILK sample rate in hertz (`8_000`, `12_000`, or `16_000`).
    #[inline]
    pub const fn sample_rate_hz(self) -> u32 {
        match self {
            Self::Nb => 8_000,
            Self::Mb => 12_000,
            Self::Wb => 16_000,
        }
    }

    #[inline]
    const fn sample_rate_khz(self) -> usize {
        match self {
            Self::Nb => 8,
            Self::Mb => 12,
            Self::Wb => 16,
        }
    }
}

/// Header flags parsed from the most recently decoded SILK payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SilkFrameInfo {
    /// `true` if any channel reported voice activity in any internal frame of the packet.
    pub vad: bool,
    /// `true` if any channel signaled embedded low-bitrate redundancy (LBRR) data.
    pub lbrr: bool,
}

/// Error returned when configuring or decoding a SILK frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SilkError {
    /// Decoder was constructed with an output channel count outside `1..=2`.
    InvalidChannels,
    /// Frame duration is not one of the SILK-valid sizes `10`, `20`, `40`, or `60` ms.
    InvalidFrameDuration,
    /// Hybrid mode requires [`SilkBandwidth::Wb`] and a frame duration of `10` or `20` ms.
    InvalidHybridConfig,
    /// Caller-supplied output slice is shorter than `frame_ms * 48 * channels`.
    BufferTooSmall,
}

impl fmt::Display for SilkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::InvalidChannels => "silk output channel count must be 1 or 2",
            Self::InvalidFrameDuration => "silk frame duration must be 10, 20, 40, or 60 ms",
            Self::InvalidHybridConfig => {
                "silk hybrid mode requires wideband (16 kHz) and 10 or 20 ms frame duration"
            }
            Self::BufferTooSmall => "silk output buffer is too small for the requested frame",
        })
    }
}

impl Error for SilkError {}

/// Stateful RFC 6716 §4.2 Opus SILK decoder emitting interleaved 48 kHz `f32` PCM.
///
/// All internal buffers are fixed-size (zero heap allocations).
#[derive(Clone, Debug)]
pub struct SilkDecoder {
    channels_api: usize,
    channels_internal: usize,
    initialized: bool,
    prev_decode_only_mid: bool,
    prev_pitch_lag: i32,
    last_info: SilkFrameInfo,
    stereo: StereoState,
    channel_state: [ChannelState; 2],
}

impl SilkDecoder {
    /// Creates a new SILK decoder configured to output `channels` (`1` or `2`) interleaved 48 kHz
    /// `f32` channels. Passing a channel count outside `1..=2` causes decode calls to return
    /// [`SilkError::InvalidChannels`].
    pub const fn new(channels: usize) -> Self {
        Self {
            channels_api: channels,
            channels_internal: 0,
            initialized: false,
            prev_decode_only_mid: false,
            prev_pitch_lag: 0,
            last_info: SilkFrameInfo {
                vad: false,
                lbrr: false,
            },
            stereo: StereoState {
                pred_prev_q13: [0; 2],
                s_mid: [0; 2],
                s_side: [0; 2],
            },
            channel_state: [ChannelState::new(), ChannelState::new()],
        }
    }

    /// Returns the configured interleaved output channel count.
    #[inline]
    pub const fn channels(&self) -> usize {
        self.channels_api
    }

    /// Returns VAD/LBRR flags from the most recently decoded packet.
    #[inline]
    pub const fn last_frame_info(&self) -> SilkFrameInfo {
        self.last_info
    }

    /// Returns the last voiced channel-0 pitch lag scaled to 48 kHz samples, or `0` if unvoiced.
    #[inline]
    pub const fn prev_pitch_lag(&self) -> i32 {
        self.prev_pitch_lag
    }

    /// Resets all per-channel and stereo decoding state (including RFC 8251 §3 stereo memory).
    pub fn reset(&mut self) {
        self.channels_internal = 0;
        self.initialized = false;
        self.prev_decode_only_mid = false;
        self.prev_pitch_lag = 0;
        self.last_info = SilkFrameInfo::default();
        self.stereo = StereoState::default();
        self.channel_state = [ChannelState::new(), ChannelState::new()];
    }

    /// Decodes one Opus frame's SILK payload (10, 20, 40, or 60 ms; 10 or 20 ms WB for Hybrid)
    /// from `rd` into `out_48k` as interleaved 48 kHz `f32` samples.
    ///
    /// Returns the number of decoded samples **per channel** (`frame_ms * 48`). On return in
    /// Hybrid mode, `rd` is positioned directly after the SILK payload so the caller can read the
    /// optional redundancy flag and CELT high-band layer. Payloads of `<= 1` byte are treated as
    /// DTX/lost frames and delegated to [`Self::decode_plc`], matching RFC 6716 / libopus.
    pub fn decode_frame(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        bw: SilkBandwidth,
        frame_ms: u8,
        stereo: bool,
        hybrid: bool,
        out_48k: &mut [f32],
    ) -> Result<usize, SilkError> {
        self.decode_packet(
            rd,
            bw,
            frame_ms,
            stereo,
            hybrid,
            DecodeKind::Normal,
            out_48k,
        )
    }

    /// Decodes embedded LBRR (in-band forward error correction) data from `rd` when present in a
    /// subsequent packet, falling back to PLC for internal frames without LBRR.
    ///
    /// Returns the number of decoded samples **per channel** (`frame_ms * 48`).
    pub fn decode_lbrr(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        bw: SilkBandwidth,
        frame_ms: u8,
        stereo: bool,
        hybrid: bool,
        out_48k: &mut [f32],
    ) -> Result<usize, SilkError> {
        self.decode_packet(rd, bw, frame_ms, stereo, hybrid, DecodeKind::Lbrr, out_48k)
    }

    /// Synthesizes a `frame_ms`-millisecond concealed frame using PLC + CNG (or silence if no
    /// valid frame has been decoded since construction or [`Self::reset`]).
    ///
    /// Returns the number of generated samples **per channel** (`frame_ms * 48`).
    pub fn decode_plc(&mut self, frame_ms: u8, out_48k: &mut [f32]) -> Result<usize, SilkError> {
        let (n_frames, nb_subfr, samples_per_ch) =
            validate_common(self.channels_api, frame_ms, out_48k)?;
        let total = samples_per_ch * self.channels_api;
        if !self.initialized {
            out_48k[..total].fill(0.0);
            self.last_info = SilkFrameInfo::default();
            return Ok(samples_per_ch);
        }

        let fs_khz = self.channel_state[0].fs_khz;
        let ch_int = self.channels_internal.max(1);
        let mut dummy_rd = RangeDecoder::new(&[]);
        self.run_subpackets(
            &mut dummy_rd,
            fs_khz,
            ch_int,
            n_frames,
            nb_subfr,
            DecodeKind::PacketLost,
            out_48k,
        );
        self.last_info = SilkFrameInfo::default();
        Ok(samples_per_ch)
    }

    fn decode_packet(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        bw: SilkBandwidth,
        frame_ms: u8,
        stereo: bool,
        hybrid: bool,
        kind: DecodeKind,
        out_48k: &mut [f32],
    ) -> Result<usize, SilkError> {
        let (n_frames, nb_subfr, samples_per_ch) =
            validate_common(self.channels_api, frame_ms, out_48k)?;
        if hybrid && (bw != SilkBandwidth::Wb || !matches!(frame_ms, 10 | 20)) {
            return Err(SilkError::InvalidHybridConfig);
        }
        if rd.storage() <= 1 {
            return self.decode_plc(frame_ms, out_48k);
        }

        let fs_khz = bw.sample_rate_khz();
        let ch_int = if stereo { 2 } else { 1 };
        self.run_subpackets(rd, fs_khz, ch_int, n_frames, nb_subfr, kind, out_48k);
        self.initialized = true;
        Ok(samples_per_ch)
    }

    fn run_subpackets(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        fs_khz: usize,
        ch_int: usize,
        n_frames: usize,
        nb_subfr: usize,
        kind: DecodeKind,
        out_48k: &mut [f32],
    ) {
        let ch_api = self.channels_api;
        for ch in &mut self.channel_state[..ch_int] {
            ch.n_frames_decoded = 0;
        }

        let mut offset_per_ch = 0usize;
        for frame_slot in 0..n_frames {
            let written = self.decode_step(
                rd,
                fs_khz,
                ch_int,
                n_frames,
                nb_subfr,
                kind,
                frame_slot == 0,
                &mut out_48k[offset_per_ch * ch_api..],
            );
            offset_per_ch += written;
        }
    }

    fn decode_step(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        fs_khz: usize,
        ch_int: usize,
        n_frames: usize,
        nb_subfr: usize,
        kind: DecodeKind,
        first_in_packet: bool,
        out_48k: &mut [f32],
    ) -> usize {
        let ch_api = self.channels_api;
        let prev_ch_int = self.channels_internal;
        let mut decode_only_mid = false;
        let mut ms_pred_q13 = [0i32; 2];

        if ch_int > prev_ch_int {
            self.channel_state[1] = ChannelState::new();
        }
        let stereo_to_mono =
            ch_int == 1 && prev_ch_int == 2 && fs_khz == self.channel_state[0].fs_khz;

        if first_in_packet {
            for ch in &mut self.channel_state[..ch_int] {
                ch.nb_subfr = nb_subfr;
                ch.configure_fs(fs_khz);
            }
        }

        if ch_api == 2 && ch_int == 2 && prev_ch_int <= 1 {
            self.stereo.pred_prev_q13.fill(0);
            self.stereo.s_side.fill(0);
            self.channel_state[1].resampler = self.channel_state[0].resampler.clone();
        }
        self.channels_internal = ch_int;

        if kind != DecodeKind::PacketLost && first_in_packet {
            self.parse_packet_flags(
                rd,
                ch_int,
                n_frames,
                kind,
                &mut ms_pred_q13,
                &mut decode_only_mid,
            );
        }

        let cur_idx = self.channel_state[0].n_frames_decoded;
        if ch_int == 2 {
            let read_stereo = kind == DecodeKind::Normal
                || (kind == DecodeKind::Lbrr && self.channel_state[0].lbrr_flags[cur_idx]);
            if read_stereo {
                decode_pred(rd, &mut ms_pred_q13);
                let side_inactive = (kind == DecodeKind::Normal
                    && !self.channel_state[1].vad_flags[cur_idx])
                    || (kind == DecodeKind::Lbrr && !self.channel_state[1].lbrr_flags[cur_idx]);
                decode_only_mid = side_inactive && decode_mid_only(rd);
            } else {
                ms_pred_q13 = [
                    i32::from(self.stereo.pred_prev_q13[0]),
                    i32::from(self.stereo.pred_prev_q13[1]),
                ];
            }
        }

        if ch_int == 2 && !decode_only_mid && self.prev_decode_only_mid {
            let side = &mut self.channel_state[1];
            side.out_buf.fill(0);
            side.s_lpc_q14_buf.fill(0);
            side.lag_prev = 100;
            side.last_gain_index = 10;
            side.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            side.first_frame_after_reset = true;
        }

        let has_side = if kind == DecodeKind::Normal {
            !decode_only_mid
        } else {
            !self.prev_decode_only_mid
                || (ch_int == 2
                    && kind == DecodeKind::Lbrr
                    && self.channel_state[1].lbrr_flags[cur_idx])
        };

        let frame_len = self.channel_state[0].frame_len;
        let mut pcm_int = [[0i16; MAX_FRAME_LEN + 2]; 2];
        for (n, buf) in pcm_int.iter_mut().take(ch_int).enumerate() {
            if n == 0 || has_side {
                let coding = if cur_idx == 0 {
                    CodingMode::Independent
                } else if kind == DecodeKind::Lbrr {
                    if self.channel_state[n].lbrr_flags[cur_idx - 1] {
                        CodingMode::Conditional
                    } else {
                        CodingMode::Independent
                    }
                } else if n > 0 && self.prev_decode_only_mid {
                    CodingMode::IndependentNoLtpScaling
                } else {
                    CodingMode::Conditional
                };
                decode_single_frame(&mut self.channel_state[n], rd, &mut buf[2..], kind, coding);
            } else {
                buf[2..2 + frame_len].fill(0);
            }
            self.channel_state[n].n_frames_decoded += 1;
        }

        if ch_api == 2 && ch_int == 2 {
            let (left, right) = pcm_int.split_at_mut(1);
            ms_to_lr(
                &mut self.stereo,
                &mut left[0],
                &mut right[0],
                &ms_pred_q13,
                fs_khz,
                frame_len,
            );
        } else {
            pcm_int[0][..2].copy_from_slice(&self.stereo.s_mid);
            self.stereo
                .s_mid
                .copy_from_slice(&pcm_int[0][frame_len..frame_len + 2]);
        }

        let n_out = frame_len * OUTPUT_RATE_KHZ / fs_khz;
        let mut resampled = [0i16; MAX_SUBPACKET_48K];
        let active_out = ch_api.min(ch_int);
        for (n, src) in pcm_int.iter().take(active_out).enumerate() {
            self.channel_state[n]
                .resampler
                .process(&mut resampled[..n_out], &src[1..1 + frame_len]);
            if ch_api == 2 {
                for (i, &s) in resampled[..n_out].iter().enumerate() {
                    out_48k[n + 2 * i] = f32::from(s) * SAMPLE_SCALE_F32;
                }
            } else {
                for (dst, &s) in out_48k[..n_out].iter_mut().zip(&resampled[..n_out]) {
                    *dst = f32::from(s) * SAMPLE_SCALE_F32;
                }
            }
        }

        if ch_api == 2 && ch_int == 1 {
            if stereo_to_mono {
                self.channel_state[1]
                    .resampler
                    .process(&mut resampled[..n_out], &pcm_int[0][1..1 + frame_len]);
                for (i, &s) in resampled[..n_out].iter().enumerate() {
                    out_48k[1 + 2 * i] = f32::from(s) * SAMPLE_SCALE_F32;
                }
            } else {
                for i in 0..n_out {
                    out_48k[1 + 2 * i] = out_48k[2 * i];
                }
            }
        }

        let ch0 = &self.channel_state[0];
        self.prev_pitch_lag = if ch0.prev_signal_type == TYPE_VOICED {
            ch0.lag_prev * (OUTPUT_RATE_KHZ / ch0.fs_khz) as i32
        } else {
            0
        };

        if kind == DecodeKind::PacketLost {
            for ch in &mut self.channel_state[..ch_int] {
                ch.last_gain_index = 10;
            }
        } else {
            self.prev_decode_only_mid = decode_only_mid;
        }
        n_out
    }

    fn parse_packet_flags(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        ch_int: usize,
        n_frames: usize,
        kind: DecodeKind,
        ms_pred_q13: &mut [i32; 2],
        decode_only_mid: &mut bool,
    ) {
        let mut any_vad = false;
        let mut any_lbrr = false;
        for ch in &mut self.channel_state[..ch_int] {
            for flag in &mut ch.vad_flags[..n_frames] {
                *flag = rd.dec_bit_logp(1) != 0;
                any_vad |= *flag;
            }
            ch.lbrr_flag = rd.dec_bit_logp(1) != 0;
            any_lbrr |= ch.lbrr_flag;
        }
        self.last_info = SilkFrameInfo {
            vad: any_vad,
            lbrr: any_lbrr,
        };

        for ch in &mut self.channel_state[..ch_int] {
            ch.lbrr_flags.fill(false);
            if ch.lbrr_flag {
                if n_frames == 1 {
                    ch.lbrr_flags[0] = true;
                } else {
                    let sym = rd.dec_icdf(LBRR_FLAGS_ICDF_PTRS[n_frames - 2], 8) + 1;
                    for (i, flag) in ch.lbrr_flags.iter_mut().take(n_frames).enumerate() {
                        *flag = ((sym >> i) & 1) != 0;
                    }
                }
            }
        }

        if kind == DecodeKind::Normal {
            // Skip embedded LBRR frames before reading the primary payload (RFC 6716 §4.2.4).
            let mut scratch_pulses = [0i32; MAX_FRAME_LEN];
            for i in 0..n_frames {
                for n in 0..ch_int {
                    if self.channel_state[n].lbrr_flags[i] {
                        if ch_int == 2 && n == 0 {
                            decode_pred(rd, ms_pred_q13);
                            if !self.channel_state[1].lbrr_flags[i] {
                                *decode_only_mid = decode_mid_only(rd);
                            }
                        }
                        let coding = if i > 0 && self.channel_state[n].lbrr_flags[i - 1] {
                            CodingMode::Conditional
                        } else {
                            CodingMode::Independent
                        };
                        decode_indices(&mut self.channel_state[n], rd, i, true, coding);
                        let ch = &self.channel_state[n];
                        decode_pulses(
                            rd,
                            &mut scratch_pulses,
                            ch.indices.signal_type,
                            ch.indices.quant_offset_type,
                            ch.frame_len,
                        );
                    }
                }
            }
        }
    }
}

#[inline]
fn validate_common(
    channels_api: usize,
    frame_ms: u8,
    out_48k: &[f32],
) -> Result<(usize, usize, usize), SilkError> {
    if channels_api != 1 && channels_api != 2 {
        return Err(SilkError::InvalidChannels);
    }
    let (n_frames, nb_subfr) = match frame_ms {
        10 => (1, 2),
        20 => (1, 4),
        40 => (2, 4),
        60 => (3, 4),
        _ => return Err(SilkError::InvalidFrameDuration),
    };
    let samples_per_ch = usize::from(frame_ms) * OUTPUT_RATE_KHZ;
    if out_48k.len() < samples_per_ch * channels_api {
        return Err(SilkError::BufferTooSmall);
    }
    Ok((n_frames, nb_subfr, samples_per_ch))
}
