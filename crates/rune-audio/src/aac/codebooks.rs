//! ISO/IEC 14496-3 AAC-LC Huffman codebooks, scalefactor bands, and dequantization tables.
//!
//! Each Huffman entry packs `((bit_len as u32) << 20) | codeword` so all 12 normative tables
//! (spectral codebooks 1–11 and scalefactor codebook 12) remain compact and are expanded once
//! into a single flat binary trie using fallible allocation.

use alloc::vec::Vec;
use core::mem::size_of;
#[cfg(feature = "std")]
use std::sync::OnceLock;

use super::imdct::{exp2_quarter_f32, pow43_f32};
use super::{AacError, BitReader, reserve_exact};

/// Number of Huffman codebooks (spectral 1..=11 at indices 0..11, scalefactor at index 11).
pub const NUM_CODEBOOKS: usize = 12;
/// Index of the scalefactor Huffman tree inside [`Codebooks`].
pub(super) const SCF_TREE_IDX: usize = 11;
/// Size of the precomputed `x^(4/3)` inverse-quantization lookup table (`0..8192`).
const POW43_LEN: usize = 8192;
/// Zero-codebook selector (all spectral lines zero).
pub(super) const ZERO_HCB: u8 = 0;
/// Reserved codebook selector (invalid in AAC-LC bitstreams).
pub(super) const RESERVED_HCB: u8 = 12;
/// Perceptual noise substitution codebook selector.
pub(super) const NOISE_HCB: u8 = 13;
/// Out-of-phase intensity stereo codebook selector.
pub(super) const INTENSITY_HCB2: u8 = 14;
/// In-phase intensity stereo codebook selector.
pub(super) const INTENSITY_HCB: u8 = 15;

/// Standard MPEG-4 sampling frequencies indexed by `samplingFrequencyIndex` (`0..=12`).
pub const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Scalefactor-band offset boundaries and TNS band caps for a sampling-rate tier
/// (ISO/IEC 14496-3 Tables 4.66–4.77 and 4.156).
#[derive(Clone, Copy, Debug)]
pub(super) struct SubbandInfo {
    min_rate: u32,
    pub(super) long_bands: &'static [u16],
    pub(super) short_bands: &'static [u16],
    pub(super) tns_max_long: usize,
    pub(super) tns_max_short: usize,
}

#[rustfmt::skip]
const SWB_96K_LONG: [u16; 42] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 108, 120, 132,
    144, 156, 172, 188, 212, 240, 276, 320, 384, 448, 512, 576, 640, 704, 768, 832, 896, 960, 1024,
];
#[rustfmt::skip]
const SWB_64K_LONG: [u16; 48] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 100, 112, 124, 140,
    156, 172, 192, 216, 240, 268, 304, 344, 384, 424, 464, 504, 544, 584, 624, 664, 704, 744, 784,
    824, 864, 904, 944, 984, 1024,
];
#[rustfmt::skip]
const SWB_64K_SHORT: [u16; 13] = [0, 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 92, 128];
#[rustfmt::skip]
const SWB_48K_LONG: [u16; 50] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 88, 96, 108, 120, 132, 144, 160,
    176, 196, 216, 240, 264, 292, 320, 352, 384, 416, 448, 480, 512, 544, 576, 608, 640, 672, 704,
    736, 768, 800, 832, 864, 896, 928, 1024,
];
#[rustfmt::skip]
const SWB_48K_SHORT: [u16; 15] = [0, 4, 8, 12, 16, 20, 28, 36, 44, 56, 68, 80, 96, 112, 128];
#[rustfmt::skip]
const SWB_32K_LONG: [u16; 52] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 80, 88, 96, 108, 120, 132, 144, 160,
    176, 196, 216, 240, 264, 292, 320, 352, 384, 416, 448, 480, 512, 544, 576, 608, 640, 672, 704,
    736, 768, 800, 832, 864, 896, 928, 960, 992, 1024,
];
#[rustfmt::skip]
const SWB_24K_LONG: [u16; 48] = [
    0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 52, 60, 68, 76, 84, 92, 100, 108, 116, 124, 136,
    148, 160, 172, 188, 204, 220, 240, 260, 284, 308, 336, 364, 396, 432, 468, 508, 552, 600, 652,
    704, 768, 832, 896, 960, 1024,
];
#[rustfmt::skip]
const SWB_24K_SHORT: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 64, 76, 92, 108, 128];
#[rustfmt::skip]
const SWB_16K_LONG: [u16; 44] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 100, 112, 124, 136, 148, 160, 172, 184, 196, 212,
    228, 244, 260, 280, 300, 320, 344, 368, 396, 424, 456, 492, 532, 572, 616, 664, 716, 772, 832,
    896, 960, 1024,
];
#[rustfmt::skip]
const SWB_16K_SHORT: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 60, 72, 88, 108, 128];
#[rustfmt::skip]
const SWB_8K_LONG: [u16; 41] = [
    0, 12, 24, 36, 48, 60, 72, 84, 96, 108, 120, 132, 144, 156, 172, 188, 204, 220, 236, 252, 268,
    288, 308, 328, 348, 372, 396, 420, 448, 476, 508, 544, 580, 620, 664, 712, 764, 820, 880, 944,
    1024,
];
#[rustfmt::skip]
const SWB_8K_SHORT: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 60, 72, 88, 108, 128];

#[rustfmt::skip]
static SUBBAND_TIERS: [SubbandInfo; 12] = [
    SubbandInfo { min_rate: 92_017, long_bands: &SWB_96K_LONG, short_bands: &SWB_64K_SHORT, tns_max_long: 31, tns_max_short: 9 },
    SubbandInfo { min_rate: 75_132, long_bands: &SWB_96K_LONG, short_bands: &SWB_64K_SHORT, tns_max_long: 31, tns_max_short: 9 },
    SubbandInfo { min_rate: 55_426, long_bands: &SWB_64K_LONG, short_bands: &SWB_64K_SHORT, tns_max_long: 34, tns_max_short: 10 },
    SubbandInfo { min_rate: 46_009, long_bands: &SWB_48K_LONG, short_bands: &SWB_48K_SHORT, tns_max_long: 40, tns_max_short: 14 },
    SubbandInfo { min_rate: 37_566, long_bands: &SWB_48K_LONG, short_bands: &SWB_48K_SHORT, tns_max_long: 42, tns_max_short: 14 },
    SubbandInfo { min_rate: 27_713, long_bands: &SWB_32K_LONG, short_bands: &SWB_48K_SHORT, tns_max_long: 51, tns_max_short: 14 },
    SubbandInfo { min_rate: 23_004, long_bands: &SWB_24K_LONG, short_bands: &SWB_24K_SHORT, tns_max_long: 46, tns_max_short: 14 },
    SubbandInfo { min_rate: 18_783, long_bands: &SWB_24K_LONG, short_bands: &SWB_24K_SHORT, tns_max_long: 46, tns_max_short: 14 },
    SubbandInfo { min_rate: 13_856, long_bands: &SWB_16K_LONG, short_bands: &SWB_16K_SHORT, tns_max_long: 42, tns_max_short: 14 },
    SubbandInfo { min_rate: 11_502, long_bands: &SWB_16K_LONG, short_bands: &SWB_16K_SHORT, tns_max_long: 42, tns_max_short: 14 },
    SubbandInfo { min_rate: 9_391,  long_bands: &SWB_16K_LONG, short_bands: &SWB_16K_SHORT, tns_max_long: 42, tns_max_short: 14 },
    SubbandInfo { min_rate: 0,      long_bands: &SWB_8K_LONG,  short_bands: &SWB_8K_SHORT,  tns_max_long: 39, tns_max_short: 14 },
];

/// Returns the scalefactor-band descriptor for `sample_rate` (ISO/IEC 14496-3 Table 4.65).
pub(super) fn subband_info(sample_rate: u32) -> SubbandInfo {
    for tier in &SUBBAND_TIERS {
        if sample_rate >= tier.min_rate {
            return *tier;
        }
    }
    SUBBAND_TIERS[SUBBAND_TIERS.len() - 1]
}

const RAW_TABLES: [&[u32]; NUM_CODEBOOKS] = [
    &SPEC_CB_1,
    &SPEC_CB_2,
    &SPEC_CB_3,
    &SPEC_CB_4,
    &SPEC_CB_5,
    &SPEC_CB_6,
    &SPEC_CB_7,
    &SPEC_CB_8,
    &SPEC_CB_9,
    &SPEC_CB_10,
    &SPEC_CB_11,
    &SCF_CB,
];

/// Returns the packed `(bit_len << 20) | codeword` slice for tree index `0..12`.
#[allow(dead_code)] // Used by #[path] integration tests.
pub const fn packed_table(tree_idx: usize) -> &'static [u32] {
    RAW_TABLES[tree_idx]
}

#[derive(Clone, Debug)]
struct CodebooksInner {
    /// Internal trie nodes: non-negative entries are child node offsets from the tree root;
    /// negative entries encode leaf symbol `!entry as u16`.
    nodes: Vec<[i16; 2]>,
    roots: [usize; NUM_CODEBOOKS],
    pow43: Vec<f32>,
    /// `2^(0.25 * (i - 156))` for `i` in `0..256`, folding the `2^-14` PCM normalization factor
    /// (paired with `1 / N` IMDCT scaling for total `1 / 32768` normalization to `[-1.0, 1.0]`).
    normal_scf: [f32; 256],
    /// `2^(0.25 * (155 - i))` for intensity-stereo positions in `-155..=100` biased by `+155`.
    intensity_scf: [f32; 256],
}

impl CodebooksInner {
    fn build() -> Result<Self, AacError> {
        let mut total_nodes = 0usize;
        for table in &RAW_TABLES {
            total_nodes = total_nodes
                .checked_add(table.len().saturating_sub(1))
                .ok_or(AacError::OutOfMemory)?;
        }
        let mut nodes = Vec::new();
        reserve_exact(&mut nodes, total_nodes)?;
        let mut roots = [0usize; NUM_CODEBOOKS];
        for (idx, table) in RAW_TABLES.iter().enumerate() {
            roots[idx] = nodes.len();
            insert_tree(&mut nodes, table)?;
        }

        let mut pow43 = Vec::new();
        reserve_exact(&mut pow43, POW43_LEN)?;
        for i in 0..POW43_LEN {
            pow43.push(pow43_f32(i as u32));
        }

        let mut normal_scf = [0.0f32; 256];
        let mut intensity_scf = [0.0f32; 256];
        for i in 0..256usize {
            normal_scf[i] = exp2_quarter_f32((i as i32) - 156);
            intensity_scf[i] = exp2_quarter_f32(155 - (i as i32));
        }

        Ok(Self {
            nodes,
            roots,
            pow43,
            normal_scf,
            intensity_scf,
        })
    }
}

#[cfg(feature = "std")]
fn load_codebooks() -> Result<&'static CodebooksInner, AacError> {
    static SHARED: OnceLock<CodebooksInner> = OnceLock::new();
    if let Some(inner) = SHARED.get() {
        return Ok(inner);
    }
    let built = CodebooksInner::build()?;
    Ok(SHARED.get_or_init(|| built))
}

#[cfg(not(feature = "std"))]
fn load_codebooks() -> Result<CodebooksInner, AacError> {
    CodebooksInner::build()
}

/// Flat Huffman binary-trie forest and inverse-quantization lookup tables for AAC-LC.
///
/// With the `std` feature enabled, all instances share one lazily initialized table set.
#[derive(Clone, Debug)]
pub struct Codebooks {
    #[cfg(feature = "std")]
    inner: &'static CodebooksInner,
    #[cfg(not(feature = "std"))]
    inner: CodebooksInner,
}

impl Codebooks {
    /// Returns the fixed heap bytes allocated by [`Self::build`].
    ///
    /// Kept unchanged when `std` shares the tables so `DecodeLimits::max_bytes` checks stay exact.
    #[inline]
    pub(super) const fn heap_bytes() -> usize {
        let mut total_nodes = 0usize;
        let mut i = 0;
        while i < NUM_CODEBOOKS {
            total_nodes += RAW_TABLES[i].len().saturating_sub(1);
            i += 1;
        }
        total_nodes
            .saturating_mul(size_of::<[i16; 2]>())
            .saturating_add(POW43_LEN.saturating_mul(size_of::<f32>()))
    }

    /// Builds all 12 Huffman tries and precomputed dequantization tables with fallible allocation.
    pub fn build() -> Result<Self, AacError> {
        Ok(Self {
            inner: load_codebooks()?,
        })
    }

    /// Decodes one Huffman symbol from tree `tree_idx` (`0..11` spectral, `11` scalefactor).
    #[inline]
    pub fn decode_symbol(&self, tree_idx: usize, br: &mut BitReader<'_>) -> Result<u16, AacError> {
        let root = self.inner.roots[tree_idx];
        let mut rel = 0usize;
        loop {
            let bit = usize::from(br.read_bit()?);
            let next = self.inner.nodes[root + rel][bit];
            if next < 0 {
                return Ok((!next) as u16);
            }
            rel = next as usize;
        }
    }

    /// Returns the inverse-quantized signed value `sign(q) * |q|^(4/3)`.
    #[inline]
    pub(super) fn dequant(&self, q: i16) -> f32 {
        if q == 0 {
            return 0.0;
        }
        let mag = usize::from(q.unsigned_abs());
        let val = if mag < self.inner.pow43.len() {
            self.inner.pow43[mag]
        } else {
            pow43_f32(mag as u32)
        };
        if q < 0 { -val } else { val }
    }

    /// Returns the normalized scalefactor gain for biased index `idx` (`0..256`).
    #[inline]
    pub(super) fn normal_scale(&self, idx: usize) -> f32 {
        self.inner.normal_scf[idx]
    }

    /// Returns the intensity-stereo gain for biased index `idx` (`0..256`).
    #[inline]
    pub(super) fn intensity_scale(&self, idx: usize) -> f32 {
        self.inner.intensity_scf[idx]
    }
}

fn insert_tree(nodes: &mut Vec<[i16; 2]>, packed: &[u32]) -> Result<(), AacError> {
    let base = nodes.len();
    nodes.push([0, 0]);
    for (sym, &entry) in packed.iter().enumerate() {
        let len = entry >> 20;
        let code = entry & 0x000f_ffff;
        if len == 0 || len > 19 {
            return Err(AacError::InvalidData);
        }
        let mut rel = 0usize;
        for shift in (1..len).rev() {
            let bit = ((code >> shift) & 1) as usize;
            let child = nodes[base + rel][bit];
            if child == 0 {
                let next_rel =
                    i16::try_from(nodes.len() - base).map_err(|_| AacError::InvalidData)?;
                nodes[base + rel][bit] = next_rel;
                nodes.push([0, 0]);
                rel = next_rel as usize;
            } else if child > 0 {
                rel = child as usize;
            } else {
                return Err(AacError::InvalidData);
            }
        }
        let last_bit = (code & 1) as usize;
        if nodes[base + rel][last_bit] != 0 {
            return Err(AacError::InvalidData);
        }
        let sym_i16 = i16::try_from(sym).map_err(|_| AacError::InvalidData)?;
        nodes[base + rel][last_bit] = !sym_i16;
    }
    Ok(())
}
#[rustfmt::skip]
static SPEC_CB_1: [u32; 81] = [
    0x0b007f8, 0x09001f1, 0x0b007fd, 0x0a003f5, 0x0700068, 0x0a003f0, 0x0b007f7, 0x09001ec, 0x0b007f5,
    0x0a003f1, 0x0700072, 0x0a003f4, 0x0700074, 0x0500011, 0x0700076, 0x09001eb, 0x070006c, 0x0a003f6,
    0x0b007fc, 0x09001e1, 0x0b007f1, 0x09001f0, 0x0700061, 0x09001f6, 0x0b007f2, 0x09001ea, 0x0b007fb,
    0x09001f2, 0x0700069, 0x09001ed, 0x0700077, 0x0500017, 0x070006f, 0x09001e6, 0x0700064, 0x09001e5,
    0x0700067, 0x0500015, 0x0700062, 0x0500012, 0x0100000, 0x0500014, 0x0700065, 0x0500016, 0x070006d,
    0x09001e9, 0x0700063, 0x09001e4, 0x070006b, 0x0500013, 0x0700071, 0x09001e3, 0x0700070, 0x09001f3,
    0x0b007fe, 0x09001e7, 0x0b007f3, 0x09001ef, 0x0700060, 0x09001ee, 0x0b007f0, 0x09001e2, 0x0b007fa,
    0x0a003f3, 0x070006a, 0x09001e8, 0x0700075, 0x0500010, 0x0700073, 0x09001f4, 0x070006e, 0x0a003f7,
    0x0b007f6, 0x09001e0, 0x0b007f9, 0x0a003f2, 0x0700066, 0x09001f5, 0x0b007ff, 0x09001f7, 0x0b007f4,
];

#[rustfmt::skip]
static SPEC_CB_2: [u32; 81] = [
    0x09001f3, 0x070006f, 0x09001fd, 0x08000eb, 0x0600023, 0x08000ea, 0x09001f7, 0x08000e8, 0x09001fa,
    0x08000f2, 0x060002d, 0x0700070, 0x0600020, 0x0500006, 0x060002b, 0x070006e, 0x0600028, 0x08000e9,
    0x09001f9, 0x0700066, 0x08000f8, 0x08000e7, 0x060001b, 0x08000f1, 0x09001f4, 0x070006b, 0x09001f5,
    0x08000ec, 0x060002a, 0x070006c, 0x060002c, 0x050000a, 0x0600027, 0x0700067, 0x060001a, 0x08000f5,
    0x0600024, 0x0500008, 0x060001f, 0x0500009, 0x0300000, 0x0500007, 0x060001d, 0x050000b, 0x0600030,
    0x08000ef, 0x060001c, 0x0700064, 0x060001e, 0x050000c, 0x0600029, 0x08000f3, 0x060002f, 0x08000f0,
    0x09001fc, 0x0700071, 0x09001f2, 0x08000f4, 0x0600021, 0x08000e6, 0x08000f7, 0x0700068, 0x09001f8,
    0x08000ee, 0x0600022, 0x0700065, 0x0600031, 0x0400002, 0x0600026, 0x08000ed, 0x0600025, 0x070006a,
    0x09001fb, 0x0700072, 0x09001fe, 0x0700069, 0x060002e, 0x08000f6, 0x09001ff, 0x070006d, 0x09001f6,
];

#[rustfmt::skip]
static SPEC_CB_3: [u32; 81] = [
    0x0100000, 0x0400009, 0x08000ef, 0x040000b, 0x0500019, 0x08000f0, 0x09001eb, 0x09001e6, 0x0a003f2,
    0x040000a, 0x0600035, 0x09001ef, 0x0600034, 0x0600037, 0x09001e9, 0x09001ed, 0x09001e7, 0x0a003f3,
    0x09001ee, 0x0a003ed, 0x0d01ffa, 0x09001ec, 0x09001f2, 0x0b007f9, 0x0b007f8, 0x0a003f8, 0x0c00ff8,
    0x0400008, 0x0600038, 0x0a003f6, 0x0600036, 0x0700075, 0x0a003f1, 0x0a003eb, 0x0a003ec, 0x0c00ff4,
    0x0500018, 0x0700076, 0x0b007f4, 0x0600039, 0x0700074, 0x0a003ef, 0x09001f3, 0x09001f4, 0x0b007f6,
    0x09001e8, 0x0a003ea, 0x0d01ffc, 0x08000f2, 0x09001f1, 0x0c00ffb, 0x0a003f5, 0x0b007f3, 0x0c00ffc,
    0x08000ee, 0x0a003f7, 0x0f07ffe, 0x09001f0, 0x0b007f5, 0x0f07ffd, 0x0d01ffb, 0x0e03ffa, 0x100ffff,
    0x08000f1, 0x0a003f0, 0x0e03ffc, 0x09001ea, 0x0a003ee, 0x0e03ffb, 0x0c00ff6, 0x0c00ffa, 0x0f07ffc,
    0x0b007f2, 0x0c00ff5, 0x100fffe, 0x0a003f4, 0x0b007f7, 0x0f07ffb, 0x0c00ff7, 0x0c00ff9, 0x0f07ffa,
];

#[rustfmt::skip]
static SPEC_CB_4: [u32; 81] = [
    0x0400007, 0x0500016, 0x08000f6, 0x0500018, 0x0400008, 0x08000ef, 0x09001ef, 0x08000f3, 0x0b007f8,
    0x0500019, 0x0500017, 0x08000ed, 0x0500015, 0x0400001, 0x08000e2, 0x08000f0, 0x0700070, 0x0a003f0,
    0x09001ee, 0x08000f1, 0x0b007fa, 0x08000ee, 0x08000e4, 0x0a003f2, 0x0b007f6, 0x0a003ef, 0x0b007fd,
    0x0400005, 0x0500014, 0x08000f2, 0x0400009, 0x0400004, 0x08000e5, 0x08000f4, 0x08000e8, 0x0a003f4,
    0x0400006, 0x0400002, 0x08000e7, 0x0400003, 0x0400000, 0x070006b, 0x08000e3, 0x0700069, 0x09001f3,
    0x08000eb, 0x08000e6, 0x0a003f6, 0x070006e, 0x070006a, 0x09001f4, 0x0a003ec, 0x09001f0, 0x0a003f9,
    0x08000f5, 0x08000ec, 0x0b007fb, 0x08000ea, 0x070006f, 0x0a003f7, 0x0b007f9, 0x0a003f3, 0x0c00fff,
    0x08000e9, 0x070006d, 0x0a003f8, 0x070006c, 0x0700068, 0x09001f5, 0x0a003ee, 0x09001f2, 0x0b007f4,
    0x0b007f7, 0x0a003f1, 0x0c00ffe, 0x0a003ed, 0x09001f1, 0x0b007f5, 0x0b007fe, 0x0a003f5, 0x0b007fc,
];

#[rustfmt::skip]
static SPEC_CB_5: [u32; 81] = [
    0x0d01fff, 0x0c00ff7, 0x0b007f4, 0x0b007e8, 0x0a003f1, 0x0b007ee, 0x0b007f9, 0x0c00ff8, 0x0d01ffd,
    0x0c00ffd, 0x0b007f1, 0x0a003e8, 0x09001e8, 0x08000f0, 0x09001ec, 0x0a003ee, 0x0b007f2, 0x0c00ffa,
    0x0c00ff4, 0x0a003ef, 0x09001f2, 0x08000e8, 0x0700070, 0x08000ec, 0x09001f0, 0x0a003ea, 0x0b007f3,
    0x0b007eb, 0x09001eb, 0x08000ea, 0x050001a, 0x0400008, 0x0500019, 0x08000ee, 0x09001ef, 0x0b007ed,
    0x0a003f0, 0x08000f2, 0x0700073, 0x040000b, 0x0100000, 0x040000a, 0x0700071, 0x08000f3, 0x0b007e9,
    0x0b007ef, 0x09001ee, 0x08000ef, 0x0500018, 0x0400009, 0x050001b, 0x08000eb, 0x09001e9, 0x0b007ec,
    0x0b007f6, 0x0a003eb, 0x09001f3, 0x08000ed, 0x0700072, 0x08000e9, 0x09001f1, 0x0a003ed, 0x0b007f7,
    0x0c00ff6, 0x0b007f0, 0x0a003e9, 0x09001ed, 0x08000f1, 0x09001ea, 0x0a003ec, 0x0b007f8, 0x0c00ff9,
    0x0d01ffc, 0x0c00ffc, 0x0c00ff5, 0x0b007ea, 0x0a003f3, 0x0a003f2, 0x0b007f5, 0x0c00ffb, 0x0d01ffe,
];

#[rustfmt::skip]
static SPEC_CB_6: [u32; 81] = [
    0x0b007fe, 0x0a003fd, 0x09001f1, 0x09001eb, 0x09001f4, 0x09001ea, 0x09001f0, 0x0a003fc, 0x0b007fd,
    0x0a003f6, 0x09001e5, 0x08000ea, 0x070006c, 0x0700071, 0x0700068, 0x08000f0, 0x09001e6, 0x0a003f7,
    0x09001f3, 0x08000ef, 0x0600032, 0x0600027, 0x0600028, 0x0600026, 0x0600031, 0x08000eb, 0x09001f7,
    0x09001e8, 0x070006f, 0x060002e, 0x0400008, 0x0400004, 0x0400006, 0x0600029, 0x070006b, 0x09001ee,
    0x09001ef, 0x0700072, 0x060002d, 0x0400002, 0x0400000, 0x0400003, 0x060002f, 0x0700073, 0x09001fa,
    0x09001e7, 0x070006e, 0x060002b, 0x0400007, 0x0400001, 0x0400005, 0x060002c, 0x070006d, 0x09001ec,
    0x09001f9, 0x08000ee, 0x0600030, 0x0600024, 0x060002a, 0x0600025, 0x0600033, 0x08000ec, 0x09001f2,
    0x0a003f8, 0x09001e4, 0x08000ed, 0x070006a, 0x0700070, 0x0700069, 0x0700074, 0x08000f1, 0x0a003fa,
    0x0b007ff, 0x0a003f9, 0x09001f6, 0x09001ed, 0x09001f8, 0x09001e9, 0x09001f5, 0x0a003fb, 0x0b007fc,
];

#[rustfmt::skip]
static SPEC_CB_7: [u32; 64] = [
    0x0100000, 0x0300005, 0x0600037, 0x0700074, 0x08000f2, 0x09001eb, 0x0a003ed, 0x0b007f7, 0x0300004,
    0x040000c, 0x0600035, 0x0700071, 0x08000ec, 0x08000ee, 0x09001ee, 0x09001f5, 0x0600036, 0x0600034,
    0x0700072, 0x08000ea, 0x08000f1, 0x09001e9, 0x09001f3, 0x0a003f5, 0x0700073, 0x0700070, 0x08000eb,
    0x08000f0, 0x09001f1, 0x09001f0, 0x0a003ec, 0x0a003fa, 0x08000f3, 0x08000ed, 0x09001e8, 0x09001ef,
    0x0a003ef, 0x0a003f1, 0x0a003f9, 0x0b007fb, 0x09001ed, 0x08000ef, 0x09001ea, 0x09001f2, 0x0a003f3,
    0x0a003f8, 0x0b007f9, 0x0b007fc, 0x0a003ee, 0x09001ec, 0x09001f4, 0x0a003f4, 0x0a003f7, 0x0b007f8,
    0x0c00ffd, 0x0c00ffe, 0x0b007f6, 0x0a003f0, 0x0a003f2, 0x0a003f6, 0x0b007fa, 0x0b007fd, 0x0c00ffc,
    0x0c00fff,
];

#[rustfmt::skip]
static SPEC_CB_8: [u32; 64] = [
    0x050000e, 0x0400005, 0x0500010, 0x0600030, 0x070006f, 0x08000f1, 0x09001fa, 0x0a003fe, 0x0400003,
    0x0300000, 0x0400004, 0x0500012, 0x060002c, 0x070006a, 0x0700075, 0x08000f8, 0x050000f, 0x0400002,
    0x0400006, 0x0500014, 0x060002e, 0x0700069, 0x0700072, 0x08000f5, 0x060002f, 0x0500011, 0x0500013,
    0x060002a, 0x0600032, 0x070006c, 0x08000ec, 0x08000fa, 0x0700071, 0x060002b, 0x060002d, 0x0600031,
    0x070006d, 0x0700070, 0x08000f2, 0x09001f9, 0x08000ef, 0x0700068, 0x0600033, 0x070006b, 0x070006e,
    0x08000ee, 0x08000f9, 0x0a003fc, 0x09001f8, 0x0700074, 0x0700073, 0x08000ed, 0x08000f0, 0x08000f6,
    0x09001f6, 0x09001fd, 0x0a003fd, 0x08000f3, 0x08000f4, 0x08000f7, 0x09001f7, 0x09001fb, 0x09001fc,
    0x0a003ff,
];

#[rustfmt::skip]
static SPEC_CB_9: [u32; 169] = [
    0x0100000, 0x0300005, 0x0600037, 0x08000e7, 0x09001de, 0x0a003ce, 0x0a003d9, 0x0b007c8, 0x0b007cd,
    0x0c00fc8, 0x0c00fdd, 0x0d01fe4, 0x0d01fec, 0x0300004, 0x040000c, 0x0600035, 0x0700072, 0x08000ea,
    0x08000ed, 0x09001e2, 0x0a003d1, 0x0a003d3, 0x0a003e0, 0x0b007d8, 0x0c00fcf, 0x0c00fd5, 0x0600036,
    0x0600034, 0x0700071, 0x08000e8, 0x08000ec, 0x09001e1, 0x0a003cf, 0x0a003dd, 0x0a003db, 0x0b007d0,
    0x0c00fc7, 0x0c00fd4, 0x0c00fe4, 0x08000e6, 0x0700070, 0x08000e9, 0x09001dd, 0x09001e3, 0x0a003d2,
    0x0a003dc, 0x0b007cc, 0x0b007ca, 0x0b007de, 0x0c00fd8, 0x0c00fea, 0x0d01fdb, 0x09001df, 0x08000eb,
    0x09001dc, 0x09001e6, 0x0a003d5, 0x0a003de, 0x0b007cb, 0x0b007dd, 0x0b007dc, 0x0c00fcd, 0x0c00fe2,
    0x0c00fe7, 0x0d01fe1, 0x0a003d0, 0x09001e0, 0x09001e4, 0x0a003d6, 0x0b007c5, 0x0b007d1, 0x0b007db,
    0x0c00fd2, 0x0b007e0, 0x0c00fd9, 0x0c00feb, 0x0d01fe3, 0x0d01fe9, 0x0b007c4, 0x09001e5, 0x0a003d7,
    0x0b007c6, 0x0b007cf, 0x0b007da, 0x0c00fcb, 0x0c00fda, 0x0c00fe3, 0x0c00fe9, 0x0d01fe6, 0x0d01ff3,
    0x0d01ff7, 0x0b007d3, 0x0a003d8, 0x0a003e1, 0x0b007d4, 0x0b007d9, 0x0c00fd3, 0x0c00fde, 0x0d01fdd,
    0x0d01fd9, 0x0d01fe2, 0x0d01fea, 0x0d01ff1, 0x0d01ff6, 0x0b007d2, 0x0a003d4, 0x0a003da, 0x0b007c7,
    0x0b007d7, 0x0b007e2, 0x0c00fce, 0x0c00fdb, 0x0d01fd8, 0x0d01fee, 0x0e03ff0, 0x0d01ff4, 0x0e03ff2,
    0x0b007e1, 0x0a003df, 0x0b007c9, 0x0b007d6, 0x0c00fca, 0x0c00fd0, 0x0c00fe5, 0x0c00fe6, 0x0d01feb,
    0x0d01fef, 0x0e03ff3, 0x0e03ff4, 0x0e03ff5, 0x0c00fe0, 0x0b007ce, 0x0b007d5, 0x0c00fc6, 0x0c00fd1,
    0x0c00fe1, 0x0d01fe0, 0x0d01fe8, 0x0d01ff0, 0x0e03ff1, 0x0e03ff8, 0x0e03ff6, 0x0f07ffc, 0x0c00fe8,
    0x0b007df, 0x0c00fc9, 0x0c00fd7, 0x0c00fdc, 0x0d01fdc, 0x0d01fdf, 0x0d01fed, 0x0d01ff5, 0x0e03ff9,
    0x0e03ffb, 0x0f07ffd, 0x0f07ffe, 0x0d01fe7, 0x0c00fcc, 0x0c00fd6, 0x0c00fdf, 0x0d01fde, 0x0d01fda,
    0x0d01fe5, 0x0d01ff2, 0x0e03ffa, 0x0e03ff7, 0x0e03ffc, 0x0e03ffd, 0x0f07fff,
];

#[rustfmt::skip]
static SPEC_CB_10: [u32; 169] = [
    0x0600022, 0x0500008, 0x060001d, 0x0600026, 0x070005f, 0x08000d3, 0x09001cf, 0x0a003d0, 0x0a003d7,
    0x0a003ed, 0x0b007f0, 0x0b007f6, 0x0c00ffd, 0x0500007, 0x0400000, 0x0400001, 0x0500009, 0x0600020,
    0x0700054, 0x0700060, 0x08000d5, 0x08000dc, 0x09001d4, 0x0a003cd, 0x0a003de, 0x0b007e7, 0x060001c,
    0x0400002, 0x0500006, 0x050000c, 0x060001e, 0x0600028, 0x070005b, 0x08000cd, 0x08000d9, 0x09001ce,
    0x09001dc, 0x0a003d9, 0x0a003f1, 0x0600025, 0x050000b, 0x050000a, 0x050000d, 0x0600024, 0x0700057,
    0x0700061, 0x08000cc, 0x08000dd, 0x09001cc, 0x09001de, 0x0a003d3, 0x0a003e7, 0x070005d, 0x0600021,
    0x060001f, 0x0600023, 0x0600027, 0x0700059, 0x0700064, 0x08000d8, 0x08000df, 0x09001d2, 0x09001e2,
    0x0a003dd, 0x0a003ee, 0x08000d1, 0x0700055, 0x0600029, 0x0700056, 0x0700058, 0x0700062, 0x08000ce,
    0x08000e0, 0x08000e2, 0x09001da, 0x0a003d4, 0x0a003e3, 0x0b007eb, 0x09001c9, 0x070005e, 0x070005a,
    0x070005c, 0x0700063, 0x08000ca, 0x08000da, 0x09001c7, 0x09001ca, 0x09001e0, 0x0a003db, 0x0a003e8,
    0x0b007ec, 0x09001e3, 0x08000d2, 0x08000cb, 0x08000d0, 0x08000d7, 0x08000db, 0x09001c6, 0x09001d5,
    0x09001d8, 0x0a003ca, 0x0a003da, 0x0b007ea, 0x0b007f1, 0x09001e1, 0x08000d4, 0x08000cf, 0x08000d6,
    0x08000de, 0x08000e1, 0x09001d0, 0x09001d6, 0x0a003d1, 0x0a003d5, 0x0a003f2, 0x0b007ee, 0x0b007fb,
    0x0a003e9, 0x09001cd, 0x09001c8, 0x09001cb, 0x09001d1, 0x09001d7, 0x09001df, 0x0a003cf, 0x0a003e0,
    0x0a003ef, 0x0b007e6, 0x0b007f8, 0x0c00ffa, 0x0a003eb, 0x09001dd, 0x09001d3, 0x09001d9, 0x09001db,
    0x0a003d2, 0x0a003cc, 0x0a003dc, 0x0a003ea, 0x0b007ed, 0x0b007f3, 0x0b007f9, 0x0c00ff9, 0x0b007f2,
    0x0a003ce, 0x09001e4, 0x0a003cb, 0x0a003d8, 0x0a003d6, 0x0a003e2, 0x0a003e5, 0x0b007e8, 0x0b007f4,
    0x0b007f5, 0x0b007f7, 0x0c00ffb, 0x0b007fa, 0x0a003ec, 0x0a003df, 0x0a003e1, 0x0a003e4, 0x0a003e6,
    0x0a003f0, 0x0b007e9, 0x0b007ef, 0x0c00ff8, 0x0c00ffe, 0x0c00ffc, 0x0c00fff,
];

#[rustfmt::skip]
static SPEC_CB_11: [u32; 289] = [
    0x0400000, 0x0500006, 0x0600019, 0x070003d, 0x080009c, 0x08000c6, 0x09001a7, 0x0a00390, 0x0a003c2,
    0x0a003df, 0x0b007e6, 0x0b007f3, 0x0c00ffb, 0x0b007ec, 0x0c00ffa, 0x0c00ffe, 0x0a0038e, 0x0500005,
    0x0400001, 0x0500008, 0x0600014, 0x0700037, 0x0700042, 0x0800092, 0x08000af, 0x0900191, 0x09001a5,
    0x09001b5, 0x0a0039e, 0x0a003c0, 0x0a003a2, 0x0a003cd, 0x0b007d6, 0x08000ae, 0x0600017, 0x0500007,
    0x0500009, 0x0600018, 0x0700039, 0x0700040, 0x080008e, 0x08000a3, 0x08000b8, 0x0900199, 0x09001ac,
    0x09001c1, 0x0a003b1, 0x0a00396, 0x0a003be, 0x0a003ca, 0x080009d, 0x070003c, 0x0600015, 0x0600016,
    0x060001a, 0x070003b, 0x0700044, 0x0800091, 0x08000a5, 0x08000be, 0x0900196, 0x09001ae, 0x09001b9,
    0x0a003a1, 0x0a00391, 0x0a003a5, 0x0a003d5, 0x0800094, 0x080009a, 0x0700036, 0x0700038, 0x070003a,
    0x0700041, 0x080008c, 0x080009b, 0x08000b0, 0x08000c3, 0x090019e, 0x09001ab, 0x09001bc, 0x0a0039f,
    0x0a0038f, 0x0a003a9, 0x0a003cf, 0x0800093, 0x08000bf, 0x070003e, 0x070003f, 0x0700043, 0x0700045,
    0x080009e, 0x08000a7, 0x08000b9, 0x0900194, 0x09001a2, 0x09001ba, 0x09001c3, 0x0a003a6, 0x0a003a7,
    0x0a003bb, 0x0a003d4, 0x080009f, 0x09001a0, 0x080008f, 0x080008d, 0x0800090, 0x0800098, 0x08000a6,
    0x08000b6, 0x08000c4, 0x090019f, 0x09001af, 0x09001bf, 0x0a00399, 0x0a003bf, 0x0a003b4, 0x0a003c9,
    0x0a003e7, 0x08000a8, 0x09001b6, 0x08000ab, 0x08000a4, 0x08000aa, 0x08000b2, 0x08000c2, 0x08000c5,
    0x0900198, 0x09001a4, 0x09001b8, 0x0a0038c, 0x0a003a4, 0x0a003c4, 0x0a003c6, 0x0a003dd, 0x0a003e8,
    0x08000ad, 0x0a003af, 0x0900192, 0x08000bd, 0x08000bc, 0x090018e, 0x0900197, 0x090019a, 0x09001a3,
    0x09001b1, 0x0a0038d, 0x0a00398, 0x0a003b7, 0x0a003d3, 0x0a003d1, 0x0a003db, 0x0b007dd, 0x08000b4,
    0x0a003de, 0x09001a9, 0x090019b, 0x090019c, 0x09001a1, 0x09001aa, 0x09001ad, 0x09001b3, 0x0a0038b,
    0x0a003b2, 0x0a003b8, 0x0a003ce, 0x0a003e1, 0x0a003e0, 0x0b007d2, 0x0b007e5, 0x08000b7, 0x0b007e3,
    0x09001bb, 0x09001a8, 0x09001a6, 0x09001b0, 0x09001b2, 0x09001b7, 0x0a0039b, 0x0a0039a, 0x0a003ba,
    0x0a003b5, 0x0a003d6, 0x0b007d7, 0x0a003e4, 0x0b007d8, 0x0b007ea, 0x08000ba, 0x0b007e8, 0x0a003a0,
    0x09001bd, 0x09001b4, 0x0a0038a, 0x09001c4, 0x0a00392, 0x0a003aa, 0x0a003b0, 0x0a003bc, 0x0a003d7,
    0x0b007d4, 0x0b007dc, 0x0b007db, 0x0b007d5, 0x0b007f0, 0x08000c1, 0x0b007fb, 0x0a003c8, 0x0a003a3,
    0x0a00395, 0x0a0039d, 0x0a003ac, 0x0a003ae, 0x0a003c5, 0x0a003d8, 0x0a003e2, 0x0a003e6, 0x0b007e4,
    0x0b007e7, 0x0b007e0, 0x0b007e9, 0x0b007f7, 0x0900190, 0x0b007f2, 0x0a00393, 0x09001be, 0x09001c0,
    0x0a00394, 0x0a00397, 0x0a003ad, 0x0a003c3, 0x0a003c1, 0x0a003d2, 0x0b007da, 0x0b007d9, 0x0b007df,
    0x0b007eb, 0x0b007f4, 0x0b007fa, 0x0900195, 0x0b007f8, 0x0a003bd, 0x0a0039c, 0x0a003ab, 0x0a003a8,
    0x0a003b3, 0x0a003b9, 0x0a003d0, 0x0a003e3, 0x0a003e5, 0x0b007e2, 0x0b007de, 0x0b007ed, 0x0b007f1,
    0x0b007f9, 0x0b007fc, 0x0900193, 0x0c00ffd, 0x0a003dc, 0x0a003b6, 0x0a003c7, 0x0a003cc, 0x0a003cb,
    0x0a003d9, 0x0a003da, 0x0b007d3, 0x0b007e1, 0x0b007ee, 0x0b007ef, 0x0b007f5, 0x0b007f6, 0x0c00ffc,
    0x0c00fff, 0x090019d, 0x09001c2, 0x08000b5, 0x08000a1, 0x0800096, 0x0800097, 0x0800095, 0x0800099,
    0x08000a0, 0x08000a2, 0x08000ac, 0x08000a9, 0x08000b1, 0x08000b3, 0x08000bb, 0x08000c0, 0x090018f,
    0x0500004,
];

#[rustfmt::skip]
static SCF_CB: [u32; 121] = [
    0x123ffe8, 0x123ffe6, 0x123ffe7, 0x123ffe5, 0x137fff5, 0x137fff1, 0x137ffed, 0x137fff6, 0x137ffee,
    0x137ffef, 0x137fff0, 0x137fffc, 0x137fffd, 0x137ffff, 0x137fffe, 0x137fff7, 0x137fff8, 0x137fffb,
    0x137fff9, 0x123ffe4, 0x137fffa, 0x123ffe3, 0x111ffef, 0x111fff0, 0x100fff5, 0x111ffee, 0x100fff2,
    0x100fff3, 0x100fff4, 0x100fff1, 0x0f07ff6, 0x0f07ff7, 0x0e03ff9, 0x0e03ff5, 0x0e03ff7, 0x0e03ff3,
    0x0e03ff6, 0x0e03ff2, 0x0d01ff7, 0x0d01ff5, 0x0c00ff9, 0x0c00ff7, 0x0c00ff6, 0x0b007f9, 0x0c00ff4,
    0x0b007f8, 0x0a003f9, 0x0a003f7, 0x0a003f5, 0x09001f8, 0x09001f7, 0x08000fa, 0x08000f8, 0x08000f6,
    0x0700079, 0x060003a, 0x0600038, 0x050001a, 0x040000b, 0x0300004, 0x0100000, 0x040000a, 0x040000c,
    0x050001b, 0x0600039, 0x060003b, 0x0700078, 0x070007a, 0x08000f7, 0x08000f9, 0x09001f6, 0x09001f9,
    0x0a003f4, 0x0a003f6, 0x0a003f8, 0x0b007f5, 0x0b007f4, 0x0b007f6, 0x0b007f7, 0x0c00ff5, 0x0c00ff8,
    0x0d01ff4, 0x0d01ff6, 0x0d01ff8, 0x0e03ff8, 0x0e03ff4, 0x100fff0, 0x0f07ff4, 0x100fff6, 0x0f07ff5,
    0x123ffe2, 0x137ffd9, 0x137ffda, 0x137ffdb, 0x137ffdc, 0x137ffdd, 0x137ffde, 0x137ffd8, 0x137ffd2,
    0x137ffd3, 0x137ffd4, 0x137ffd5, 0x137ffd6, 0x137fff2, 0x137ffdf, 0x137ffe7, 0x137ffe8, 0x137ffe9,
    0x137ffea, 0x137ffeb, 0x137ffe6, 0x137ffe0, 0x137ffe1, 0x137ffe2, 0x137ffe3, 0x137ffe4, 0x137ffe5,
    0x137ffd7, 0x137ffec, 0x137fff4, 0x137fff3,
];

#[cfg(test)]
mod tests {
    #[cfg(feature = "std")]
    #[test]
    fn build_and_clone_share_cached_tables() {
        let first = super::Codebooks::build().expect("first codebooks");
        let second = super::Codebooks::build().expect("second codebooks");
        let cloned = first.clone();
        assert!(core::ptr::eq(first.inner, second.inner));
        assert!(core::ptr::eq(first.inner, cloned.inner));
    }
}
