//! Pure-Rust, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` RFC 6716 §4.3 float-only Opus CELT
//! decoder.
//!
//! Supports CELT-only (`start_band = 0`) and Hybrid (`start_band = 17`) decoding across all
//! standard bandwidths (`end_band` up to `21`), frame sizes (`120`, `240`, `480`, `960` samples
//! at 48 kHz; `LM = 0..=3`), and mono/stereo channel layouts (including mono-to-stereo duplication
//! and stereo-to-mono downmixing).

#![forbid(unsafe_code)]

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::error::Error;
use core::fmt;
use core::mem::size_of;

use super::range::{BITRES, RangeDecoder};

mod bands;
pub(super) mod cwrs_vq;
mod folding;
pub(super) mod math;
pub(super) mod mdct;
mod plc;
mod quant_bands;
pub(super) mod rate;
mod synth;
pub(super) mod tables;

use self::bands::{DecodeBandsParams, unquant_all_bands};
use self::folding::anti_collapse;
use self::mdct::{MDCT_HEAP_BYTES, MdctPlan};
use self::plc::decode_lost_noise;
use self::quant_bands::{unquant_coarse_energy, unquant_energy_finalise, unquant_fine_energy};
use self::rate::{clt_compute_allocation, init_caps};
use self::synth::{
    MEM_STRIDE, PostfilterState, apply_plc_energy_safety, celt_synthesis, comb_filter,
    decode_postfilter, deemphasis, shift_decode_mem, tf_decode,
};
use self::tables::{
    COMBFILTER_MINPERIOD, E_BANDS, MAX_LM, SHORT_MDCT_SIZE, SPREAD_ICDF, SPREAD_NORMAL, TRIM_ICDF,
};

/// Internal CELT sample rate in hertz (48 kHz).
pub const SAMPLE_RATE_HZ: u32 = 48_000;
/// Maximum audio channels supported by a single CELT decoder stream (mono or stereo).
pub const MAX_CHANNELS: usize = 2;
/// Number of pseudo-critical energy bands in the standard 48 kHz CELT mode (RFC 6716 §4.3).
pub const NB_EBANDS: usize = 21;
/// First CELT band decoded in Opus Hybrid mode (8 kHz crossover).
pub const HYBRID_START_BAND: usize = 17;
/// MDCT overlap-add length in 48 kHz samples (2.5 ms).
pub const OVERLAP: usize = 120;
/// Maximum CELT frame size in 48 kHz samples per channel (20 ms).
pub const MAX_FRAME_SIZE: usize = 960;
/// Per-channel synthesis history buffer length excluding the trailing overlap tail.
pub const DECODE_BUFFER_SIZE: usize = 2_048;

const MAX_FRAME_BYTES: usize = 1_275;
const NORM_BUF_LEN: usize = 2 * (1 << MAX_LM) * E_BANDS[NB_EBANDS - 1];

/// Error returned when creating or running a [`CeltDecoder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CeltError {
    /// Channel count must be `1` (mono) or `2` (stereo).
    InvalidChannels,
    /// Frame size must be `120`, `240`, `480`, or `960` samples per channel at 48 kHz.
    InvalidFrameSize,
    /// Band range must satisfy `start_band in {0, 17}` and `start_band < end_band <= 21`.
    InvalidBandRange,
    /// Encoded frame payload exceeds the RFC 6716 1,275-byte single-frame limit.
    FrameTooLarge,
    /// Caller output buffer holds fewer than `frame_size * channels` interleaved samples.
    OutputTooSmall,
    /// Internal decoder buffer allocation failed.
    OutOfMemory,
    /// Range decoder consumed past the end of the supplied frame payload.
    BitReaderOverrun,
}

impl fmt::Display for CeltError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::InvalidChannels => "CELT channel count must be 1 or 2",
            Self::InvalidFrameSize => "CELT frame size must be 120, 240, 480, or 960 samples",
            Self::InvalidBandRange => {
                "CELT band range must start at 0 or 17 with start < end <= 21"
            }
            Self::FrameTooLarge => "CELT frame payload exceeds 1275-byte maximum",
            Self::OutputTooSmall => "CELT output buffer is smaller than frame_size * channels",
            Self::OutOfMemory => "CELT decoder buffer allocation failed",
            Self::BitReaderOverrun => "CELT range decoder overran frame payload",
        })
    }
}

impl Error for CeltError {}

/// Stateful RFC 6716 §4.3 float-only Opus CELT decoder at 48 kHz.
#[derive(Clone, Debug)]
pub struct CeltDecoder {
    channels: usize,
    mdct: MdctPlan,
    rng: u32,
    had_error: bool,
    loss_duration: u32,
    last_start_band: usize,
    last_end_band: usize,
    postfilter: PostfilterState,
    postfilter_old: PostfilterState,
    preemph_mem: [f32; MAX_CHANNELS],
    decode_mem: Box<[f32]>,
    norm_buf: Box<[f32]>,
    x_buf: Box<[f32]>,
    old_band_e: [f32; 2 * NB_EBANDS],
    old_log_e: [f32; 2 * NB_EBANDS],
    old_log_e2: [f32; 2 * NB_EBANDS],
    background_log_e: [f32; 2 * NB_EBANDS],
}

impl CeltDecoder {
    /// Returns the fixed heap bytes allocated by [`Self::new`] (channel-independent).
    #[inline]
    pub const fn heap_bytes() -> usize {
        MDCT_HEAP_BYTES
            + (MAX_CHANNELS * MEM_STRIDE + NORM_BUF_LEN + MAX_CHANNELS * MAX_FRAME_SIZE)
                * size_of::<f32>()
    }

    /// Creates a new 48 kHz CELT decoder for `channels` (`1` or `2`).
    pub fn new(channels: usize) -> Result<Self, CeltError> {
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(CeltError::InvalidChannels);
        }
        let mdct = MdctPlan::new()?;
        let decode_mem = alloc_zeroed_box(MAX_CHANNELS * MEM_STRIDE)?;
        let norm_buf = alloc_zeroed_box(NORM_BUF_LEN)?;
        let x_buf = alloc_zeroed_box(MAX_CHANNELS * MAX_FRAME_SIZE)?;
        let mut dec = Self {
            channels,
            mdct,
            rng: 0,
            had_error: false,
            loss_duration: 0,
            last_start_band: 0,
            last_end_band: 0,
            postfilter: PostfilterState::default(),
            postfilter_old: PostfilterState::default(),
            preemph_mem: [0.0; MAX_CHANNELS],
            decode_mem,
            norm_buf,
            x_buf,
            old_band_e: [0.0; 2 * NB_EBANDS],
            old_log_e: [-28.0; 2 * NB_EBANDS],
            old_log_e2: [-28.0; 2 * NB_EBANDS],
            background_log_e: [0.0; 2 * NB_EBANDS],
        };
        dec.reset();
        Ok(dec)
    }

    /// Returns the output channel count configured at construction (`1` or `2`).
    #[inline]
    pub const fn channels(&self) -> usize {
        self.channels
    }

    /// Returns the final range-coder state (`rng`) recorded after the last decoded frame.
    #[inline]
    pub const fn last_range(&self) -> u32 {
        self.rng
    }

    /// Returns `true` if the most recent frame latched a range-decoder tail error.
    #[inline]
    pub const fn had_range_error(&self) -> bool {
        self.had_error
    }

    /// Resets all prediction, postfilter, overlap, de-emphasis, and PLC state (`OPUS_RESET_STATE`).
    pub fn reset(&mut self) {
        self.rng = 0;
        self.had_error = false;
        self.loss_duration = 0;
        self.last_start_band = 0;
        self.last_end_band = 0;
        self.postfilter = PostfilterState::default();
        self.postfilter_old = PostfilterState::default();
        self.preemph_mem = [0.0; MAX_CHANNELS];
        self.decode_mem.fill(0.0);
        self.norm_buf.fill(0.0);
        self.x_buf.fill(0.0);
        self.old_band_e.fill(0.0);
        self.old_log_e.fill(-28.0);
        self.old_log_e2.fill(-28.0);
        self.background_log_e.fill(0.0);
    }

    /// Decodes one CELT frame (or the CELT upper-band portion of a Hybrid frame when
    /// `start_band == 17`) from `rd` into interleaved `out_48k` (`f32` scaled to `[-1.0, 1.0]`).
    ///
    /// Payloads of 0 or 1 bytes invoke packet-loss concealment matching RFC 6716 / libopus.
    /// Returns the number of samples per channel written (`frame_size`).
    pub fn decode_frame(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        start_band: usize,
        end_band: usize,
        frame_size: usize,
        stereo: bool,
        out_48k: &mut [f32],
    ) -> Result<usize, CeltError> {
        let lm = frame_size_to_lm(frame_size)?;
        if (start_band != 0 && start_band != HYBRID_START_BAND)
            || start_band >= end_band
            || end_band > NB_EBANDS
        {
            return Err(CeltError::InvalidBandRange);
        }
        let len = rd.storage();
        if len > MAX_FRAME_BYTES {
            return Err(CeltError::FrameTooLarge);
        }
        if out_48k.len() < frame_size * self.channels {
            return Err(CeltError::OutputTooSmall);
        }
        if len <= 1 {
            return self.decode_plc(frame_size, out_48k);
        }
        self.last_start_band = start_band;
        self.last_end_band = end_band;

        let c_coded = if stereo { 2 } else { 1 };
        let c_out = self.channels;
        let m = 1usize << lm;

        if c_coded == 1 {
            for i in 0..NB_EBANDS {
                self.old_band_e[i] = self.old_band_e[i].max(self.old_band_e[NB_EBANDS + i]);
            }
        }

        let total_bits = (len * 8) as i32;
        let mut tell = rd.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            rd.dec_bit_logp(15) != 0
        } else {
            false
        };

        let mut pf_next = PostfilterState::default();
        let mut is_transient = false;

        if silence {
            // Advance tell() to total_bits without modifying rng (matching libopus celt_decoder.c).
            let mut skip = total_bits - rd.tell();
            while skip > 0 {
                let chunk = skip.min(25) as u32;
                let _discard = rd.dec_bits(chunk);
                skip -= chunk as i32;
            }
            shift_decode_mem(&mut self.decode_mem, c_out, frame_size);
            self.old_band_e[..c_coded * NB_EBANDS].fill(-28.0);
            celt_synthesis(
                &self.mdct,
                &self.x_buf[..c_coded * frame_size],
                &mut self.decode_mem,
                &self.old_band_e,
                start_band,
                end_band,
                c_coded,
                c_out,
                false,
                lm,
                true,
            );
        } else {
            if start_band == 0 && tell + 16 <= total_bits {
                if rd.dec_bit_logp(1) != 0 {
                    pf_next = decode_postfilter(rd, total_bits);
                }
                tell = rd.tell();
            }
            if lm > 0 && tell + 3 <= total_bits {
                is_transient = rd.dec_bit_logp(3) != 0;
                tell = rd.tell();
            }
            let intra_ener = if tell + 3 <= total_bits {
                rd.dec_bit_logp(3) != 0
            } else {
                false
            };
            if !intra_ener && self.loss_duration != 0 {
                apply_plc_energy_safety(
                    &mut self.old_band_e,
                    &self.old_log_e,
                    &self.old_log_e2,
                    start_band,
                    end_band,
                    lm,
                    self.loss_duration,
                );
            }

            unquant_coarse_energy(
                start_band,
                end_band,
                &mut self.old_band_e,
                intra_ener,
                rd,
                c_coded,
                lm,
            );

            let mut tf_res = [0i32; NB_EBANDS];
            tf_decode(start_band, end_band, is_transient, &mut tf_res, lm, rd);

            tell = rd.tell();
            let spread = if tell + 4 <= total_bits {
                rd.dec_icdf(&SPREAD_ICDF, 5)
            } else {
                SPREAD_NORMAL
            };

            let mut cap = [0i32; NB_EBANDS];
            init_caps(&mut cap, lm, c_coded);

            let mut offsets = [0i32; NB_EBANDS];
            let mut dynalloc_logp = 6u32;
            let mut rem_total = total_bits << BITRES;
            let mut tell_frac = rd.tell_frac() as i32;
            for i in start_band..end_band {
                let width = ((c_coded * (E_BANDS[i + 1] - E_BANDS[i])) << lm) as i32;
                let quanta = (width << BITRES).min((6 << BITRES).max(width));
                let mut loop_logp = dynalloc_logp;
                let mut boost = 0i32;
                while tell_frac + ((loop_logp as i32) << BITRES) < rem_total && boost < cap[i] {
                    let flag = rd.dec_bit_logp(loop_logp);
                    tell_frac = rd.tell_frac() as i32;
                    if flag == 0 {
                        break;
                    }
                    boost += quanta;
                    rem_total -= quanta;
                    loop_logp = 1;
                }
                offsets[i] = boost;
                if boost > 0 {
                    dynalloc_logp = (dynalloc_logp - 1).max(2);
                }
            }

            let alloc_trim = if tell_frac + (6 << BITRES) <= rem_total {
                rd.dec_icdf(&TRIM_ICDF, 7) as i32
            } else {
                5
            };

            let mut bits = (total_bits << BITRES) - rd.tell_frac() as i32 - 1;
            let anti_collapse_rsv =
                if is_transient && lm >= 2 && bits >= (((lm + 2) as i32) << BITRES) {
                    1i32 << BITRES
                } else {
                    0
                };
            bits -= anti_collapse_rsv;

            let mut pulses = [0i32; NB_EBANDS];
            let mut fine_quant = [0i32; NB_EBANDS];
            let mut fine_priority = [0u8; NB_EBANDS];
            let alloc = clt_compute_allocation(
                start_band,
                end_band,
                &offsets,
                &cap,
                alloc_trim,
                bits,
                &mut pulses,
                &mut fine_quant,
                &mut fine_priority,
                c_coded,
                lm,
                rd,
            );

            unquant_fine_energy(
                start_band,
                end_band,
                &mut self.old_band_e,
                &fine_quant,
                rd,
                c_coded,
            );

            shift_decode_mem(&mut self.decode_mem, c_out, frame_size);

            let mut collapse_masks = [0u8; 2 * NB_EBANDS];
            let band_params = DecodeBandsParams {
                start: start_band,
                end: end_band,
                pulses: &pulses,
                short_blocks: is_transient,
                spread,
                dual_stereo: alloc.dual_stereo,
                intensity: alloc.intensity,
                tf_res: &tf_res,
                total_bits: (total_bits << BITRES) - anti_collapse_rsv,
                balance: alloc.balance,
                lm,
                coded_bands: alloc.coded_bands,
                disable_inv: c_out == 1,
                channels: c_coded,
            };
            unquant_all_bands(
                &band_params,
                &mut self.x_buf[..MAX_CHANNELS * frame_size],
                &mut self.norm_buf,
                &mut collapse_masks,
                rd,
                &mut self.rng,
            );

            let anti_collapse_on = if anti_collapse_rsv > 0 {
                rd.dec_bits(1) != 0
            } else {
                false
            };

            unquant_energy_finalise(
                start_band,
                end_band,
                &mut self.old_band_e,
                &fine_quant,
                &fine_priority,
                total_bits - rd.tell(),
                rd,
                c_coded,
            );

            if anti_collapse_on {
                anti_collapse(
                    &mut self.x_buf[..MAX_CHANNELS * frame_size],
                    &collapse_masks,
                    lm,
                    c_coded,
                    frame_size,
                    start_band,
                    end_band,
                    &self.old_band_e,
                    &self.old_log_e,
                    &self.old_log_e2,
                    &pulses,
                    self.rng,
                );
            }

            celt_synthesis(
                &self.mdct,
                &self.x_buf[..MAX_CHANNELS * frame_size],
                &mut self.decode_mem,
                &self.old_band_e,
                start_band,
                end_band,
                c_coded,
                c_out,
                is_transient,
                lm,
                false,
            );
        }

        self.postfilter.period = self.postfilter.period.max(COMBFILTER_MINPERIOD);
        self.postfilter_old.period = self.postfilter_old.period.max(COMBFILTER_MINPERIOD);
        let out_start = DECODE_BUFFER_SIZE - frame_size;
        for c in 0..c_out {
            let mem = &mut self.decode_mem[c * MEM_STRIDE..(c + 1) * MEM_STRIDE];
            comb_filter(
                mem,
                out_start,
                SHORT_MDCT_SIZE,
                self.postfilter_old,
                self.postfilter,
            );
            if lm != 0 {
                comb_filter(
                    mem,
                    out_start + SHORT_MDCT_SIZE,
                    frame_size - SHORT_MDCT_SIZE,
                    self.postfilter,
                    pf_next,
                );
            }
        }
        self.postfilter_old = self.postfilter;
        self.postfilter = pf_next;
        if lm != 0 {
            self.postfilter_old = self.postfilter;
        }

        if c_coded == 1 {
            self.old_band_e.copy_within(0..NB_EBANDS, NB_EBANDS);
        }
        if !is_transient {
            self.old_log_e2 = self.old_log_e;
            self.old_log_e = self.old_band_e;
        } else {
            for (dst, &src) in self.old_log_e.iter_mut().zip(self.old_band_e.iter()) {
                *dst = dst.min(src);
            }
        }

        let max_bg_inc = ((self.loss_duration + m as u32).min(160) as f32) * 0.001;
        for (bg, &cur) in self.background_log_e.iter_mut().zip(self.old_band_e.iter()) {
            *bg = (*bg + max_bg_inc).min(cur);
        }
        for c in 0..2 {
            let base = c * NB_EBANDS;
            for i in 0..start_band {
                self.old_band_e[base + i] = 0.0;
                self.old_log_e[base + i] = -28.0;
                self.old_log_e2[base + i] = -28.0;
            }
            for i in end_band..NB_EBANDS {
                self.old_band_e[base + i] = 0.0;
                self.old_log_e[base + i] = -28.0;
                self.old_log_e2[base + i] = -28.0;
            }
        }

        self.rng = rd.range();
        deemphasis(
            &self.decode_mem,
            &mut self.preemph_mem,
            out_48k,
            frame_size,
            c_out,
        );
        self.loss_duration = 0;
        self.had_error = rd.error();
        if !silence && rd.tell() > total_bits {
            return Err(CeltError::BitReaderOverrun);
        }
        Ok(frame_size)
    }

    /// Generates one concealed 48 kHz CELT frame of `frame_size` samples per channel using
    /// decaying noise-based packet-loss concealment (or silence before any frame is decoded).
    pub fn decode_plc(
        &mut self,
        frame_size: usize,
        out_48k: &mut [f32],
    ) -> Result<usize, CeltError> {
        let lm = frame_size_to_lm(frame_size)?;
        if out_48k.len() < frame_size * self.channels {
            return Err(CeltError::OutputTooSmall);
        }
        decode_lost_noise(
            &self.mdct,
            &mut self.decode_mem,
            &mut self.old_band_e,
            &self.background_log_e,
            &mut self.rng,
            self.channels,
            self.last_start_band,
            self.last_end_band,
            lm,
            self.loss_duration,
        );
        deemphasis(
            &self.decode_mem,
            &mut self.preemph_mem,
            out_48k,
            frame_size,
            self.channels,
        );
        self.loss_duration = (self.loss_duration + (1u32 << lm)).min(10_000);
        self.had_error = false;
        Ok(frame_size)
    }
}

fn alloc_zeroed_box(len: usize) -> Result<Box<[f32]>, CeltError> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(len)
        .map_err(|_| CeltError::OutOfMemory)?;
    vec.resize(len, 0.0);
    Ok(vec.into_boxed_slice())
}

#[inline]
const fn frame_size_to_lm(frame_size: usize) -> Result<usize, CeltError> {
    match frame_size {
        120 => Ok(0),
        240 => Ok(1),
        480 => Ok(2),
        960 => Ok(3),
        _ => Err(CeltError::InvalidFrameSize),
    }
}
