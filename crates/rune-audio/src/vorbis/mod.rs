//! Pure-Rust, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` Xiph Vorbis I audio decoder.
//!
//! Implements Vorbis I identification, comment, and setup header parsing, canonical Huffman
//! codebooks with VQ lookup types 1 and 2, Floor 1 piecewise-linear dB curve synthesis, Residue
//! formats 0, 1, and 2, polar channel coupling, Vorbis slope windowing, `O(N log N)` inverse
//! MDCT, and overlap-add synthesis.
//!
//! Decoded PCM is emitted as interleaved `f32` samples in Vorbis I §4.3.9 channel order
//! (for example, 5.1 is `FL, FC, FR, RL, RR, LFE`), unclamped so callers preserve transient
//! headroom, with non-finite values sanitized to `0.0`.

#![forbid(unsafe_code)]

pub(super) mod bits;
pub(super) mod codebook;
pub(super) mod floor;
pub(super) mod mdct;
pub(super) mod residue;
pub(super) mod tables;

use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

use crate::error::AudioError;

use self::bits::{BitReader, advance_checked, alloc_zeroed, ilog, read_u32_le, reserve_exact};
use self::codebook::Codebook;
use self::floor::{Floor1, MAX_FLOOR1_VALUES};
use self::mdct::{Imdct, apply_window, build_window_slope, overlap_add_and_save};
use self::residue::{Residue, ResidueScratch, inverse_couple};

/// Maximum audio channels accepted by [`VorbisDecoder`] (mono through 7.1 surround).
pub const MAX_CHANNELS: u8 = 8;
/// Maximum number of codebooks permitted in a Vorbis I setup header.
pub const MAX_CODEBOOKS: usize = 256;
/// Maximum number of entries permitted in a single codebook.
pub const MAX_CODEBOOK_ENTRIES: usize = 65_536;
/// Maximum number of VQ multiplicands permitted in a single lookup-type-2 codebook.
pub const MAX_CODEBOOK_MULTIPLICANDS: usize = 262_144;

const MAX_TOTAL_CODEBOOK_ENTRIES: usize = 1_048_576;
const MAX_TOTAL_MULTIPLICANDS: usize = 2_097_152;
const IDENT_HEADER_LEN: usize = 30;
const MIN_BLOCKSIZE_EXP: u8 = 6;
const MAX_BLOCKSIZE_EXP: u8 = 13;

/// Error returned while configuring or decoding a Vorbis I stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VorbisError {
    /// Header or audio packet ended before a required field finished.
    UnexpectedEof,
    /// Header packet did not begin with the expected `vorbis` packet signature.
    InvalidSignature,
    /// Identification, comment, or setup header was malformed or failed its framing bit.
    InvalidHeader,
    /// Setup codebook sync, Huffman tree, or VQ lookup definition was invalid.
    InvalidCodebook,
    /// Audio packet was empty, non-audio, had an invalid mode, or held corrupt entropy data.
    InvalidPacket,
    /// Stream used an unsupported version, Floor 0, residue type, mapping, or transform.
    Unsupported,
    /// Stream exceeded [`VorbisDecoder`] channel, codebook-entry, or VQ-multiplicand limits.
    LimitExceeded,
    /// Fallible allocation failed while preparing decoder buffers or output capacity.
    OutOfMemory,
}

impl fmt::Display for VorbisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            Self::UnexpectedEof => "unexpected end of Vorbis data",
            Self::InvalidSignature => "invalid Vorbis header signature",
            Self::InvalidHeader => "malformed Vorbis header",
            Self::InvalidCodebook => "invalid Vorbis codebook",
            Self::InvalidPacket => "invalid Vorbis audio packet",
            Self::Unsupported => "unsupported Vorbis feature or version",
            Self::LimitExceeded => "Vorbis stream exceeds decoder resource limit",
            Self::OutOfMemory => "out of memory while decoding Vorbis stream",
        })
    }
}

impl core::error::Error for VorbisError {}

#[derive(Clone, Debug)]
struct Mapping {
    submaps: usize,
    coupling: Vec<(u8, u8)>,
    mux: [u8; MAX_CHANNELS as usize],
    submap_floors: [u8; 16],
    submap_residues: [u8; 16],
}

#[derive(Clone, Copy, Debug)]
struct Mode {
    blockflag: bool,
    mapping: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlapState {
    Empty,
    Primed { block_size: usize },
}

struct ByteBudget {
    used: usize,
    max: usize,
    exceeded: bool,
    needed: Option<usize>,
}

impl ByteBudget {
    #[inline]
    const fn new(max: usize) -> Self {
        Self {
            used: 0,
            max,
            exceeded: false,
            needed: None,
        }
    }

    #[inline]
    fn charge(&mut self, bytes: usize) -> Result<(), VorbisError> {
        let Some(next) = self.used.checked_add(bytes) else {
            self.exceeded = true;
            self.needed = None;
            return Err(VorbisError::LimitExceeded);
        };
        if next > self.max {
            self.exceeded = true;
            self.needed = Some(next);
            return Err(VorbisError::LimitExceeded);
        }
        self.used = next;
        Ok(())
    }

    #[inline]
    fn charge_count<T>(&mut self, count: usize) -> Result<(), VorbisError> {
        let Some(bytes) = count.checked_mul(size_of::<T>()) else {
            self.exceeded = true;
            self.needed = None;
            return Err(VorbisError::LimitExceeded);
        };
        self.charge(bytes)
    }

    #[inline]
    fn release(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
    }
}

#[derive(Clone, Copy, Debug)]
struct ResidueMeta {
    is_format2: bool,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: u8,
}

impl ResidueMeta {
    #[inline]
    fn scratch_lens(self, ch: usize, half_block: usize) -> (usize, usize) {
        let (max_n, plan_ch, interleaved) = if self.is_format2 {
            let total = half_block.saturating_mul(ch);
            (total, 1, total)
        } else {
            (half_block, ch, 0)
        };
        let n_to_read = self.end.min(max_n).saturating_sub(self.begin.min(max_n));
        let partitions = n_to_read / self.partition_size;
        (interleaved, plan_ch.saturating_mul(partitions))
    }
}

struct Setup {
    codebooks: Vec<Codebook>,
    floors: Vec<Floor1>,
    residues: Vec<Residue>,
    residue_meta: Vec<ResidueMeta>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
}

/// Stateful packet-at-a-time Vorbis I decoder (Vorbis I §4).
#[derive(Clone, Debug)]
pub struct VorbisDecoder {
    channels: u8,
    sample_rate: u32,
    blocksize_0: u16,
    blocksize_1: u16,
    codebooks: Vec<Codebook>,
    floors: Vec<Floor1>,
    residues: Vec<Residue>,
    residue_meta: Vec<ResidueMeta>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
    imdct_short: Imdct,
    imdct_long: Option<Imdct>,
    window_short: Vec<f32>,
    window_long: Option<Vec<f32>>,
    overlap: OverlapState,
    prev_right: Vec<f32>,
    spectrum: Vec<f32>,
    time: Vec<f32>,
    floor_y: Vec<[u32; MAX_FLOOR1_VALUES]>,
    residue_scratch: ResidueScratch,
    fixed_bytes: usize,
    max_bytes: usize,
}

impl VorbisDecoder {
    /// Parses the identification, comment, and setup headers and preallocates decode buffers.
    pub fn from_headers(ident: &[u8], comment: &[u8], setup: &[u8]) -> Result<Self, VorbisError> {
        let mut budget = ByteBudget::new(usize::MAX);
        Self::from_headers_inner(ident, comment, setup, &mut budget)
    }

    /// Parses the identification, comment, and setup headers while keeping cumulative heap
    /// allocations within `max_bytes`.
    pub(crate) fn from_headers_with_limit(
        ident: &[u8],
        comment: &[u8],
        setup: &[u8],
        max_bytes: usize,
    ) -> Result<Self, AudioError> {
        let mut budget = ByteBudget::new(max_bytes);
        Self::from_headers_inner(ident, comment, setup, &mut budget).map_err(|err| {
            if budget.exceeded {
                AudioError::MemoryLimitExceeded {
                    needed: budget.needed,
                    max: max_bytes,
                }
            } else {
                match err {
                    VorbisError::UnexpectedEof => AudioError::UnexpectedEof,
                    VorbisError::InvalidSignature => AudioError::InvalidSignature,
                    VorbisError::InvalidHeader | VorbisError::InvalidCodebook => {
                        AudioError::InvalidHeader
                    }
                    VorbisError::InvalidPacket => AudioError::InvalidData,
                    VorbisError::Unsupported => AudioError::UnsupportedFormat,
                    VorbisError::LimitExceeded => AudioError::MemoryLimitExceeded {
                        needed: None,
                        max: max_bytes,
                    },
                    VorbisError::OutOfMemory => AudioError::OutOfMemory,
                }
            }
        })
    }

    fn from_headers_inner(
        ident: &[u8],
        comment: &[u8],
        setup: &[u8],
        budget: &mut ByteBudget,
    ) -> Result<Self, VorbisError> {
        let (channels, sample_rate, blocksize_0, blocksize_1) = parse_ident(ident)?;
        parse_comment(comment)?;

        let bs0 = usize::from(blocksize_0);
        let bs1 = usize::from(blocksize_1);
        let ch = usize::from(channels);
        let max_half = bs1 / 2;

        budget.charge(Imdct::heap_bytes(bs0))?;
        budget.charge_count::<f32>(bs0 / 2)?;
        if bs1 != bs0 {
            budget.charge(Imdct::heap_bytes(bs1))?;
            budget.charge_count::<f32>(max_half)?;
        }
        let half_slots = ch.checked_mul(max_half).ok_or(VorbisError::LimitExceeded)?;
        let time_slots = ch.checked_mul(bs1).ok_or(VorbisError::LimitExceeded)?;
        budget.charge_count::<f32>(half_slots)?;
        budget.charge_count::<f32>(half_slots)?;
        budget.charge_count::<f32>(time_slots)?;
        budget.charge_count::<[u32; MAX_FLOOR1_VALUES]>(ch)?;

        let parsed = parse_setup(setup, channels, budget)?;

        let imdct_short = Imdct::new(bs0)?;
        let window_short = build_window_slope(bs0 / 2)?;
        let (imdct_long, window_long) = if bs1 == bs0 {
            (None, None)
        } else {
            (Some(Imdct::new(bs1)?), Some(build_window_slope(max_half)?))
        };

        Ok(Self {
            channels,
            sample_rate,
            blocksize_0,
            blocksize_1,
            codebooks: parsed.codebooks,
            floors: parsed.floors,
            residues: parsed.residues,
            residue_meta: parsed.residue_meta,
            mappings: parsed.mappings,
            modes: parsed.modes,
            imdct_short,
            imdct_long,
            window_short,
            window_long,
            overlap: OverlapState::Empty,
            prev_right: alloc_zeroed(half_slots, 0.0)?,
            spectrum: alloc_zeroed(half_slots, 0.0)?,
            time: alloc_zeroed(time_slots, 0.0)?,
            floor_y: alloc_zeroed(ch, [0u32; MAX_FLOOR1_VALUES])?,
            residue_scratch: ResidueScratch::default(),
            fixed_bytes: budget.used,
            max_bytes: budget.max,
        })
    }

    /// Returns the heap bytes reserved by this decoder's tables, plans, and scratch buffers.
    #[inline]
    pub(crate) fn scratch_bytes(&self) -> usize {
        let res_bytes = self
            .residue_scratch
            .interleaved
            .capacity()
            .saturating_mul(size_of::<f32>())
            .saturating_add(self.residue_scratch.classifications.capacity());
        self.fixed_bytes.saturating_add(res_bytes)
    }

    /// Updates the total byte budget enforced before growing `ResidueScratch` during decoding.
    #[inline]
    pub(crate) fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
    }

    /// Returns the stream sample rate in hertz.
    #[inline]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the stream channel count (`1..=MAX_CHANNELS`).
    #[inline]
    pub const fn channels(&self) -> u8 {
        self.channels
    }

    /// Returns the short-window block size in samples (`64..=8192`).
    #[inline]
    pub const fn blocksize_0(&self) -> u16 {
        self.blocksize_0
    }

    /// Returns the long-window block size in samples (`blocksize_0..=8192`).
    #[inline]
    pub const fn blocksize_1(&self) -> u16 {
        self.blocksize_1
    }

    /// Clears the overlap-add history (for example after seeking in a container).
    pub fn reset(&mut self) {
        self.overlap = OverlapState::Empty;
        self.prev_right.fill(0.0);
    }

    /// Decodes one Vorbis I audio packet and appends interleaved `f32` PCM samples to `out`.
    ///
    /// Returns the number of decoded PCM frames (samples per channel) appended; `out` grows by
    /// `frames * usize::from(self.channels())`. The first packet after construction or
    /// [`Self::reset`] primes the overlap-add buffer and returns `0`. On error, `out` and the
    /// overlap-add state are left unchanged.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, VorbisError> {
        let mut reader = BitReader::new(packet, 0);
        if reader.read_bit_or_eof() != Some(false) {
            return Err(VorbisError::InvalidPacket);
        }
        let mode_bits = ilog((self.modes.len() as i32) - 1);
        let mode_idx = reader
            .read_bits(mode_bits)
            .map_err(|_| VorbisError::InvalidPacket)? as usize;
        let mode = *self.modes.get(mode_idx).ok_or(VorbisError::InvalidPacket)?;
        let (prev_flag, next_flag) = if mode.blockflag {
            (
                reader.read_bit().map_err(|_| VorbisError::InvalidPacket)?,
                reader.read_bit().map_err(|_| VorbisError::InvalidPacket)?,
            )
        } else {
            (false, false)
        };

        let ch = usize::from(self.channels);
        let bs0 = usize::from(self.blocksize_0);
        let bs1 = usize::from(self.blocksize_1);
        let n = if mode.blockflag { bs1 } else { bs0 };
        let n2 = n / 2;
        let max_half = bs1 / 2;
        let mapping = &self.mappings[usize::from(mode.mapping)];

        let mut floor_nonzero = [false; MAX_CHANNELS as usize];
        let mut no_residue = [true; MAX_CHANNELS as usize];
        for c in 0..ch {
            let floor =
                &self.floors[usize::from(mapping.submap_floors[usize::from(mapping.mux[c])])];
            let active = floor.decode_packet(&mut reader, &self.codebooks, &mut self.floor_y[c])?;
            floor_nonzero[c] = active;
            no_residue[c] = !active;
            self.spectrum[c * max_half..c * max_half + n2].fill(0.0);
        }
        for &(mag, ang) in &mapping.coupling {
            let (m, a) = (usize::from(mag), usize::from(ang));
            if !no_residue[m] || !no_residue[a] {
                no_residue[m] = false;
                no_residue[a] = false;
            }
        }

        for s in 0..mapping.submaps {
            let mut sub_chs = [0usize; MAX_CHANNELS as usize];
            let mut dnd = [false; MAX_CHANNELS as usize];
            let mut count = 0usize;
            for c in 0..ch {
                if usize::from(mapping.mux[c]) == s {
                    sub_chs[count] = c;
                    dnd[count] = no_residue[c];
                    count += 1;
                }
            }
            let res_idx = usize::from(mapping.submap_residues[s]);
            if count > 0 && dnd[..count].iter().any(|&skip| !skip) {
                let (need_inter, need_class) = self.residue_meta[res_idx].scratch_lens(count, n2);
                let cap_inter = self
                    .residue_scratch
                    .interleaved
                    .capacity()
                    .max(need_inter);
                let cap_class = self
                    .residue_scratch
                    .classifications
                    .capacity()
                    .max(need_class);
                let projected = cap_inter
                    .checked_mul(size_of::<f32>())
                    .and_then(|b| b.checked_add(cap_class))
                    .and_then(|b| b.checked_add(self.fixed_bytes))
                    .ok_or(VorbisError::LimitExceeded)?;
                if projected > self.max_bytes {
                    return Err(VorbisError::LimitExceeded);
                }
            }
            let residue = &self.residues[res_idx];
            residue.decode(
                &mut reader,
                &self.codebooks,
                &sub_chs[..count],
                &dnd[..count],
                n2,
                max_half,
                &mut self.spectrum,
                &mut self.residue_scratch,
            )?;
        }

        inverse_couple(&mapping.coupling, n2, max_half, &mut self.spectrum);

        for c in 0..ch {
            let row = c * max_half;
            if floor_nonzero[c] {
                let fl_idx = mapping.submap_floors[usize::from(mapping.mux[c])];
                self.floors[usize::from(fl_idx)]
                    .synthesize_and_mul(&self.floor_y[c], &mut self.spectrum[row..row + n2]);
            } else {
                // Zero unused channels that were populated via polar coupling (Vorbis I §4.3.6).
                self.spectrum[row..row + n2].fill(0.0);
            }
        }

        // Reserve output before mutating overlap-add state so failures leave state untouched.
        let out_frames = match self.overlap {
            OverlapState::Empty => 0,
            OverlapState::Primed { block_size } => (block_size + n) / 4,
        };
        let out_samples = out_frames.checked_mul(ch).ok_or(VorbisError::OutOfMemory)?;
        reserve_exact(out, out_samples)?;

        self.synthesize_time(mode.blockflag, prev_flag, next_flag, n);
        let prev_n = match self.overlap {
            OverlapState::Empty => None,
            OverlapState::Primed { block_size } => Some(block_size),
        };
        overlap_add_and_save(
            &mut self.prev_right,
            prev_n,
            &self.time,
            n,
            ch,
            max_half,
            bs1,
            out,
        );
        self.overlap = OverlapState::Primed { block_size: n };
        Ok(out_frames)
    }

    fn synthesize_time(&mut self, long: bool, prev_flag: bool, next_flag: bool, n: usize) {
        let ch = usize::from(self.channels);
        let bs0 = usize::from(self.blocksize_0);
        let bs1 = usize::from(self.blocksize_1);
        let n2 = n / 2;
        let max_half = bs1 / 2;
        let imdct = if long {
            self.imdct_long.as_mut().unwrap_or(&mut self.imdct_short)
        } else {
            &mut self.imdct_short
        };
        let win_long = self.window_long.as_deref();
        for c in 0..ch {
            let t = &mut self.time[c * bs1..c * bs1 + n];
            imdct.transform(&self.spectrum[c * max_half..c * max_half + n2], t);
            apply_window(
                t,
                long,
                prev_flag,
                next_flag,
                bs0,
                &self.window_short,
                win_long,
            );
        }
    }
}

fn parse_ident(ident: &[u8]) -> Result<(u8, u32, u16, u16), VorbisError> {
    if ident.len() != IDENT_HEADER_LEN {
        return Err(VorbisError::InvalidHeader);
    }
    if !ident.starts_with(b"\x01vorbis") {
        return Err(VorbisError::InvalidSignature);
    }
    if u32::from_le_bytes([ident[7], ident[8], ident[9], ident[10]]) != 0 {
        return Err(VorbisError::Unsupported);
    }
    let channels = ident[11];
    if channels == 0 {
        return Err(VorbisError::InvalidHeader);
    }
    if channels > MAX_CHANNELS {
        return Err(VorbisError::LimitExceeded);
    }
    let sample_rate = u32::from_le_bytes([ident[12], ident[13], ident[14], ident[15]]);
    let bs0_exp = ident[28] & 0x0f;
    let bs1_exp = ident[28] >> 4;
    let valid_exp = MIN_BLOCKSIZE_EXP..=MAX_BLOCKSIZE_EXP;
    if sample_rate == 0
        || !valid_exp.contains(&bs0_exp)
        || !valid_exp.contains(&bs1_exp)
        || bs0_exp > bs1_exp
        || (ident[29] & 1) == 0
    {
        return Err(VorbisError::InvalidHeader);
    }
    Ok((channels, sample_rate, 1u16 << bs0_exp, 1u16 << bs1_exp))
}

fn parse_comment(comment: &[u8]) -> Result<(), VorbisError> {
    if comment.len() < 7 {
        return Err(VorbisError::UnexpectedEof);
    }
    if !comment.starts_with(b"\x03vorbis") {
        return Err(VorbisError::InvalidSignature);
    }
    let mut pos = 7usize;
    let vendor_len = read_u32_le(comment, &mut pos)?;
    pos = advance_checked(pos, vendor_len, comment.len())?;
    let user_count = read_u32_le(comment, &mut pos)?;
    if user_count > (comment.len() - pos) / 4 {
        return Err(VorbisError::UnexpectedEof);
    }
    for _ in 0..user_count {
        let len = read_u32_le(comment, &mut pos)?;
        pos = advance_checked(pos, len, comment.len())?;
    }
    let framing = *comment.get(pos).ok_or(VorbisError::UnexpectedEof)?;
    if (framing & 1) == 0 {
        return Err(VorbisError::InvalidHeader);
    }
    Ok(())
}

fn peek_residue_meta(mut reader: BitReader<'_>) -> Result<ResidueMeta, VorbisError> {
    let kind = reader.read_bits(16)?;
    if kind > 2 {
        return Err(VorbisError::Unsupported);
    }
    let begin = reader.read_bits(24)? as usize;
    let end = reader.read_bits(24)? as usize;
    if end < begin {
        return Err(VorbisError::InvalidHeader);
    }
    let partition_size = (reader.read_bits(24)? as usize) + 1;
    let classifications = (reader.read_bits(6)? as u8) + 1;
    Ok(ResidueMeta {
        is_format2: kind == 2,
        begin,
        end,
        partition_size,
        classifications,
    })
}

fn parse_setup(setup: &[u8], channels: u8, budget: &mut ByteBudget) -> Result<Setup, VorbisError> {
    if setup.len() < 7 {
        return Err(VorbisError::UnexpectedEof);
    }
    if !setup.starts_with(b"\x05vorbis") {
        return Err(VorbisError::InvalidSignature);
    }
    let mut reader = BitReader::new(setup, 7);

    let cb_count = (reader.read_bits(8)? as usize) + 1;
    if cb_count > MAX_CODEBOOKS {
        return Err(VorbisError::LimitExceeded);
    }
    let (mut rem_entries, mut rem_mults) = (MAX_TOTAL_CODEBOOK_ENTRIES, MAX_TOTAL_MULTIPLICANDS);
    budget.charge_count::<Codebook>(cb_count)?;
    let mut codebooks = Vec::new();
    reserve_exact(&mut codebooks, cb_count)?;
    for _ in 0..cb_count {
        codebooks.push(Codebook::parse(
            &mut reader,
            &mut rem_entries,
            &mut rem_mults,
            budget,
        )?);
    }

    let time_count = (reader.read_bits(6)? as usize) + 1;
    for _ in 0..time_count {
        if reader.read_bits(16)? != 0 {
            return Err(VorbisError::Unsupported);
        }
    }

    let floor_count = (reader.read_bits(6)? as usize) + 1;
    budget.charge_count::<Floor1>(floor_count)?;
    let mut floors = Vec::new();
    reserve_exact(&mut floors, floor_count)?;
    for _ in 0..floor_count {
        if reader.read_bits(16)? != 1 {
            return Err(VorbisError::Unsupported);
        }
        floors.push(Floor1::parse(&mut reader, codebooks.len())?);
    }

    let res_count = (reader.read_bits(6)? as usize) + 1;
    budget.charge_count::<Residue>(res_count)?;
    budget.charge_count::<ResidueMeta>(res_count)?;
    let mut residues = Vec::new();
    reserve_exact(&mut residues, res_count)?;
    let mut residue_meta = Vec::new();
    reserve_exact(&mut residue_meta, res_count)?;
    for _ in 0..res_count {
        let meta = peek_residue_meta(reader)?;
        budget.charge_count::<[Option<u8>; 8]>(usize::from(meta.classifications))?;
        residues.push(Residue::parse(&mut reader, &codebooks)?);
        residue_meta.push(meta);
    }

    let map_count = (reader.read_bits(6)? as usize) + 1;
    budget.charge_count::<Mapping>(map_count)?;
    let mut mappings = Vec::new();
    reserve_exact(&mut mappings, map_count)?;
    for _ in 0..map_count {
        mappings.push(parse_mapping(
            &mut reader,
            channels,
            floors.len(),
            residues.len(),
            budget,
        )?);
    }

    let mode_count = (reader.read_bits(6)? as usize) + 1;
    budget.charge_count::<Mode>(mode_count)?;
    let mut modes = Vec::new();
    reserve_exact(&mut modes, mode_count)?;
    for _ in 0..mode_count {
        let blockflag = reader.read_bit()?;
        if reader.read_bits(16)? != 0 || reader.read_bits(16)? != 0 {
            return Err(VorbisError::Unsupported);
        }
        let mapping = reader.read_bits(8)? as usize;
        if mapping >= mappings.len() {
            return Err(VorbisError::InvalidHeader);
        }
        modes.push(Mode {
            blockflag,
            mapping: mapping as u8,
        });
    }
    if !reader.read_bit()? {
        return Err(VorbisError::InvalidHeader);
    }
    Ok(Setup {
        codebooks,
        floors,
        residues,
        residue_meta,
        mappings,
        modes,
    })
}

fn parse_mapping(
    reader: &mut BitReader<'_>,
    channels: u8,
    floor_count: usize,
    residue_count: usize,
    budget: &mut ByteBudget,
) -> Result<Mapping, VorbisError> {
    if reader.read_bits(16)? != 0 {
        return Err(VorbisError::Unsupported);
    }
    let submaps = if reader.read_bit()? {
        (reader.read_bits(4)? as usize) + 1
    } else {
        1
    };
    let ch = usize::from(channels);
    let ch_bits = ilog(i32::from(channels) - 1);
    let mut coupling = Vec::new();
    if reader.read_bit()? {
        let steps = (reader.read_bits(8)? as usize) + 1;
        budget.charge_count::<(u8, u8)>(steps)?;
        reserve_exact(&mut coupling, steps)?;
        for _ in 0..steps {
            let mag = reader.read_bits(ch_bits)? as usize;
            let ang = reader.read_bits(ch_bits)? as usize;
            if mag == ang || mag >= ch || ang >= ch {
                return Err(VorbisError::InvalidHeader);
            }
            coupling.push((mag as u8, ang as u8));
        }
    }
    if reader.read_bits(2)? != 0 {
        return Err(VorbisError::InvalidHeader);
    }
    let mut mux = [0u8; MAX_CHANNELS as usize];
    if submaps > 1 {
        for slot in &mut mux[..ch] {
            let m = reader.read_bits(4)? as usize;
            if m >= submaps {
                return Err(VorbisError::InvalidHeader);
            }
            *slot = m as u8;
        }
    }
    let mut submap_floors = [0u8; 16];
    let mut submap_residues = [0u8; 16];
    for s in 0..submaps {
        let _time = reader.read_bits(8)?;
        let fl = reader.read_bits(8)? as usize;
        let rs = reader.read_bits(8)? as usize;
        if fl >= floor_count || rs >= residue_count {
            return Err(VorbisError::InvalidHeader);
        }
        submap_floors[s] = fl as u8;
        submap_residues[s] = rs as u8;
    }
    Ok(Mapping {
        submaps,
        coupling,
        mux,
        submap_floors,
        submap_residues,
    })
}
