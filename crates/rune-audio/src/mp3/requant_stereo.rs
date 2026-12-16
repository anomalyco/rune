//! Scalefactor decoding, scalefactor band tables, pure-`core` `x^(4/3)` and quarter-power-of-two
//! requantization, and joint stereo (mid-side and MPEG-1 / MPEG-2 / MPEG-2.5 intensity stereo).

use core::f32::consts::FRAC_1_SQRT_2;
use core::f64::consts::SQRT_2;

use super::header::{ChannelMode, FrameHeader};
use super::huffman::BitReader;
use super::{BlockType, FrameData, Granule, GranuleChannel, Mp3Error};

const INV_IS_POS_MPEG1: u8 = 7;
const INV_IS_POS_MPEG2: u8 = 31;
/// `floor(2/3 * (1023 << 52))` for initial IEEE-754 `f64` cube-root seed.
const CBRT_BIAS: u64 = 0x2AA0_0000_0000_0000;

/// `2^(k / 4)` for `k = 0..4`.
const POW2_QUARTER_FRAC: [f64; 4] = [1.0, 1.189207115002721, SQRT_2, 1.681792830507429];

/// ISO/IEC 11172-3 Table B.4 `(slen1, slen2)` scalefactor bit widths for MPEG-1.
const SLEN_MPEG1: [(u32, u32); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (3, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
    (4, 2),
    (4, 3),
];

/// ISO/IEC 13818-3 `nr_of_sfb_block` counts indexed by `[partition][block_kind]`.
const NSFB_MPEG2: [[[usize; 4]; 3]; 6] = [
    [[7, 7, 7, 0], [12, 12, 12, 0], [6, 15, 12, 0]],
    [[6, 6, 6, 3], [12, 9, 9, 6], [6, 12, 9, 6]],
    [[8, 8, 5, 0], [15, 12, 9, 0], [6, 18, 9, 0]],
    [[6, 5, 5, 5], [9, 9, 9, 9], [6, 9, 9, 9]],
    [[6, 5, 7, 3], [9, 9, 12, 6], [6, 9, 12, 6]],
    [[11, 10, 0, 0], [18, 18, 0, 0], [15, 18, 0, 0]],
];

/// ISO/IEC 11172-3 Table B.6 pre-emphasis offsets for long scalefactor bands.
const PRETAB: [u8; 22] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
];

/// Long-block scalefactor band boundaries indexed by `sample_rate_idx` (0..9).
pub(super) const SFB_LONG: [[usize; 23]; 9] = [
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 52, 62, 74, 90, 110, 134, 162, 196, 238, 288, 342,
        418, 576,
    ],
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 42, 50, 60, 72, 88, 106, 128, 156, 190, 230, 276, 330,
        384, 576,
    ],
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 54, 66, 82, 102, 126, 156, 194, 240, 296, 364, 448,
        550, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 114, 136, 162, 194, 232, 278, 332, 394, 464,
        540, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    [
        0, 12, 24, 36, 48, 60, 72, 88, 108, 132, 160, 192, 232, 280, 336, 400, 476, 566, 568, 570,
        572, 574, 576,
    ],
];

/// Per-window short scalefactor band widths (13 bands × 3 interleaved windows = 39 entries).
const SFB_SHORT_WIDTHS: [[usize; 13]; 9] = [
    [4, 4, 4, 4, 6, 8, 10, 12, 14, 18, 22, 30, 56],
    [4, 4, 4, 4, 6, 6, 10, 12, 14, 16, 20, 26, 66],
    [4, 4, 4, 4, 6, 8, 12, 16, 20, 26, 34, 42, 12],
    [4, 4, 4, 6, 6, 8, 10, 14, 18, 26, 32, 42, 18],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 32, 44, 12],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18],
    [8, 8, 8, 12, 16, 20, 24, 28, 36, 2, 2, 2, 26],
];

/// Number of leading long bands in a mixed block (preceding sample 36) per `sample_rate_idx`.
pub(super) const SFB_MIXED_SWITCH: [usize; 9] = [8, 8, 8, 6, 6, 6, 6, 6, 3];

const MIXED_SHORT_8K: [usize; 12] = [4, 8, 12, 16, 20, 24, 28, 36, 2, 2, 2, 26];

/// MPEG-1 intensity stereo `(k_l, k_r)` ratios for `is_pos = 0..7` (ISO/IEC 11172-3 §2.4.3.4.9.3).
const IS_RATIOS_MPEG1: [(f32, f32); 7] = [
    (0.0, 1.0),
    (0.21132487, 0.7886751),
    (0.36602542, 0.6339746),
    (0.5, 0.5),
    (0.6339746, 0.36602542),
    (0.7886751, 0.21132487),
    (1.0, 0.0),
];

/// Reads MPEG-1 scalefactors (copying bands from granule 0 when `scfsi` is set) and returns the
/// number of bits consumed.
pub(super) fn read_scalefactors_mpeg1(
    bs: &mut BitReader<'_>,
    gr: usize,
    ch: usize,
    frame: &mut FrameData,
) -> Result<u32, Mp3Error> {
    let channel = &mut frame.granules[gr].channels[ch];
    let (slen1, slen2) = SLEN_MPEG1[usize::from(channel.scalefac_compress)];
    let mut bits_read = 0u32;

    if let BlockType::Short { is_mixed } = channel.block_type {
        let first_len = if is_mixed { 17 } else { 18 };
        if slen1 > 0 {
            for sf in &mut channel.scalefacs[..first_len] {
                *sf = bs.read_bits(slen1).map_err(|_| Mp3Error::InvalidData)? as u8;
            }
            bits_read += slen1 * (first_len as u32);
        }
        if slen2 > 0 {
            for sf in &mut channel.scalefacs[first_len..first_len + 18] {
                *sf = bs.read_bits(slen2).map_err(|_| Mp3Error::InvalidData)? as u8;
            }
            bits_read += slen2 * 18;
        }
        return Ok(bits_read);
    }

    const BANDS: [(usize, usize); 4] = [(0, 6), (6, 11), (11, 16), (16, 21)];
    for (idx, &(start, end)) in BANDS.iter().enumerate() {
        let slen = if idx < 2 { slen1 } else { slen2 };
        if gr > 0 && frame.scfsi[ch][idx] {
            let [g0, g1] = &mut frame.granules;
            g1.channels[ch].scalefacs[start..end]
                .copy_from_slice(&g0.channels[ch].scalefacs[start..end]);
        } else if slen > 0 {
            for sf in &mut frame.granules[gr].channels[ch].scalefacs[start..end] {
                *sf = bs.read_bits(slen).map_err(|_| Mp3Error::InvalidData)? as u8;
            }
            bits_read += slen * ((end - start) as u32);
        }
    }
    Ok(bits_read)
}

/// Reads MPEG-2/2.5 scalefactors (using the intensity-stereo partition when `is_intensity_right`
/// is true) and returns the number of bits consumed.
pub(super) fn read_scalefactors_mpeg2(
    bs: &mut BitReader<'_>,
    is_intensity_right: bool,
    ch: &mut GranuleChannel,
) -> Result<u32, Mp3Error> {
    let block_kind = match ch.block_type {
        BlockType::Short { is_mixed: true } => 2,
        BlockType::Short { is_mixed: false } => 1,
        BlockType::Long | BlockType::Start | BlockType::End => 0,
    };
    let (slens, nsfb) = if is_intensity_right {
        let sfc = u32::from(ch.scalefac_compress >> 1);
        match sfc {
            0..=179 => (
                [sfc / 36, (sfc % 36) / 6, sfc % 6, 0],
                &NSFB_MPEG2[0][block_kind],
            ),
            180..=243 => {
                let x = sfc - 180;
                (
                    [(x % 64) >> 4, (x % 16) >> 2, x % 4, 0],
                    &NSFB_MPEG2[1][block_kind],
                )
            }
            _ => {
                let x = sfc - 244;
                ([x / 3, x % 3, 0, 0], &NSFB_MPEG2[2][block_kind])
            }
        }
    } else {
        let sfc = u32::from(ch.scalefac_compress);
        ch.preflag = sfc >= 500;
        match sfc {
            0..=399 => (
                [(sfc >> 4) / 5, (sfc >> 4) % 5, (sfc % 16) >> 2, sfc % 4],
                &NSFB_MPEG2[3][block_kind],
            ),
            400..=499 => {
                let x = sfc - 400;
                (
                    [(x >> 2) / 5, (x >> 2) % 5, x % 4, 0],
                    &NSFB_MPEG2[4][block_kind],
                )
            }
            _ => {
                let x = sfc - 500;
                ([x / 3, x % 3, 0, 0], &NSFB_MPEG2[5][block_kind])
            }
        }
    };

    let mut bits_read = 0u32;
    let mut start = 0usize;
    for (&slen, &count) in slens.iter().zip(nsfb.iter()) {
        if slen > 0 {
            for sf in &mut ch.scalefacs[start..start + count] {
                *sf = bs.read_bits(slen).map_err(|_| Mp3Error::InvalidData)? as u8;
            }
            bits_read += slen * (count as u32);
        }
        start += count;
    }
    Ok(bits_read)
}

/// Expands the short-block or mixed-block scalefactor band boundary table for `sr_idx`.
pub(super) fn short_or_mixed_bands(sr_idx: usize, is_mixed: bool) -> ([usize; 40], usize) {
    let mut out = [0usize; 40];
    if !is_mixed {
        let mut cur = 0usize;
        let mut len = 1usize;
        for &w in &SFB_SHORT_WIDTHS[sr_idx] {
            for _ in 0..3 {
                cur += w;
                out[len] = cur;
                len += 1;
            }
        }
        return (out, len);
    }

    let sw = SFB_MIXED_SWITCH[sr_idx];
    let mut len = 0usize;
    for i in 0..sw {
        out[len] = SFB_LONG[sr_idx][i];
        len += 1;
    }
    let mut cur = 36usize;
    out[len] = cur;
    len += 1;
    let widths: &[usize] = if sr_idx == 8 {
        &MIXED_SHORT_8K
    } else {
        &SFB_SHORT_WIDTHS[sr_idx][3..]
    };
    for &w in widths {
        for _ in 0..3 {
            cur += w;
            out[len] = cur;
            len += 1;
        }
    }
    (out, len)
}

/// Computes `x^(4/3)` in pure `core` via an IEEE-754 cube-root seed and four Halley iterations in
/// `f64`. Bit-exact in `f32` across all Layer III Huffman magnitudes `0..=8206`.
#[inline]
pub(super) fn pow43(x: u16) -> f32 {
    if x <= 1 {
        return f32::from(x);
    }
    let xf = f64::from(x);
    let mut y = f64::from_bits(xf.to_bits() / 3 + CBRT_BIAS);
    for _ in 0..4 {
        let y3 = y * y * y;
        y = y * (y3 + 2.0 * xf) / (2.0 * y3 + xf);
    }
    (xf * y) as f32
}

#[inline]
fn pow2_quarter(quarter: i32) -> f64 {
    if quarter < -4088 {
        return 0.0;
    }
    if quarter > 4092 {
        return f64::INFINITY;
    }
    let whole = quarter.div_euclid(4);
    let rem = quarter.rem_euclid(4) as usize;
    let exp_bits = ((whole + 1023) as u64) << 52;
    f64::from_bits(exp_bits) * POW2_QUARTER_FRAC[rem]
}

#[inline]
fn is_ratios_mpeg2(scale_bit: u16, pos: u8) -> (f32, f32) {
    let step = if (scale_bit & 1) != 0 { -2 } else { -1 };
    let p = i32::from(pos);
    if (pos & 1) != 0 {
        (pow2_quarter(step * ((p + 1) >> 1)) as f32, 1.0)
    } else {
        (1.0, pow2_quarter(step * (p >> 1)) as f32)
    }
}

fn requantize_long(channel: &GranuleChannel, bands: &[usize], buf: &mut [f32; 576]) {
    let a = i32::from(channel.global_gain) - 210;
    let shift = if channel.scalefac_scale { 2 } else { 1 };
    let n_bands = bands.len().saturating_sub(1);
    for i in 0..n_bands {
        let start = bands[i];
        if start >= channel.rzero {
            break;
        }
        let end = bands[i + 1].min(channel.rzero);
        let pre = if channel.preflag && i < PRETAB.len() {
            PRETAB[i]
        } else {
            0
        };
        let b = (i32::from(channel.scalefacs[i]) + i32::from(pre)) << shift;
        let gain = pow2_quarter(a - b) as f32;
        for sample in &mut buf[start..end] {
            *sample *= gain;
        }
    }
}

fn requantize_short(
    channel: &GranuleChannel,
    bands: &[usize],
    sf_offset: usize,
    buf: &mut [f32; 576],
) {
    let base = i32::from(channel.global_gain) - 210;
    let a = [
        base - 8 * i32::from(channel.subblock_gain[0]),
        base - 8 * i32::from(channel.subblock_gain[1]),
        base - 8 * i32::from(channel.subblock_gain[2]),
    ];
    let shift = if channel.scalefac_scale { 2 } else { 1 };
    let n_bands = bands.len().saturating_sub(1);
    for i in 0..n_bands {
        let start = bands[i];
        if start >= channel.rzero {
            break;
        }
        let end = bands[i + 1].min(channel.rzero);
        let b = i32::from(channel.scalefacs[sf_offset + i]) << shift;
        let gain = pow2_quarter(a[i % 3] - b) as f32;
        for sample in &mut buf[start..end] {
            *sample *= gain;
        }
    }
}

/// Applies Layer III global gain, subblock gain, scalefactor, and pre-emphasis scaling to `buf`.
pub(super) fn requantize(header: &FrameHeader, channel: &GranuleChannel, buf: &mut [f32; 576]) {
    match channel.block_type {
        BlockType::Short { is_mixed: false } => {
            let (bands, len) = short_or_mixed_bands(header.sample_rate_idx, false);
            requantize_short(channel, &bands[..len], 0, buf);
        }
        BlockType::Short { is_mixed: true } => {
            let (bands, len) = short_or_mixed_bands(header.sample_rate_idx, true);
            let sw = SFB_MIXED_SWITCH[header.sample_rate_idx];
            // Include the boundary at `sw` so the final long band ending at sample 36 is scaled.
            requantize_long(channel, &bands[..sw + 1], buf);
            requantize_short(channel, &bands[sw..len], sw, buf);
        }
        BlockType::Long | BlockType::Start | BlockType::End => {
            requantize_long(channel, &SFB_LONG[header.sample_rate_idx], buf);
        }
    }
}

#[inline]
fn apply_mid_side(mid: &mut [f32], side: &mut [f32]) {
    for (m, s) in mid.iter_mut().zip(side.iter_mut()) {
        let left = (*m + *s) * FRAC_1_SQRT_2;
        let right = (*m - *s) * FRAC_1_SQRT_2;
        *m = left;
        *s = right;
    }
}

#[inline]
fn is_zero_slice(slice: &[f32]) -> bool {
    slice.iter().all(|&x| x == 0.0)
}

#[inline]
fn apply_intensity_band(
    is_mpeg1: bool,
    scale_bit: u16,
    is_pos: u8,
    mid_side: bool,
    ch0: &mut [f32],
    ch1: &mut [f32],
) {
    let inv = if is_mpeg1 {
        INV_IS_POS_MPEG1
    } else {
        INV_IS_POS_MPEG2
    };
    if is_pos < inv {
        let (kl, kr) = if is_mpeg1 {
            IS_RATIOS_MPEG1[usize::from(is_pos)]
        } else {
            is_ratios_mpeg2(scale_bit, is_pos)
        };
        for (l, r) in ch0.iter_mut().zip(ch1.iter_mut()) {
            let v = *l;
            *l = v * kl;
            *r = v * kr;
        }
    } else if mid_side {
        apply_mid_side(ch0, ch1);
    }
}

fn intensity_long(
    header: &FrameHeader,
    granule: &Granule,
    mid_side: bool,
    max_bound: usize,
    ch0: &mut [f32; 576],
    ch1: &mut [f32; 576],
) -> usize {
    let bands = &SFB_LONG[header.sample_rate_idx];
    let c1 = &granule.channels[1];
    let is_mpeg1 = header.is_mpeg1();
    let scale_bit = c1.scalefac_compress;
    let mut bound = max_bound;

    for bi in (0..22).rev() {
        let start = bands[bi];
        let end = bands[bi + 1];
        if start >= c1.rzero || is_zero_slice(&ch1[start..end]) {
            let sf_idx = if bi == 21 { 20 } else { bi };
            apply_intensity_band(
                is_mpeg1,
                scale_bit,
                c1.scalefacs[sf_idx],
                mid_side,
                &mut ch0[start..end],
                &mut ch1[start..end],
            );
            bound = start;
        } else {
            break;
        }
    }
    bound
}

fn intensity_short(
    header: &FrameHeader,
    granule: &Granule,
    is_mixed: bool,
    mid_side: bool,
    max_bound: usize,
    ch0: &mut [f32; 576],
    ch1: &mut [f32; 576],
) -> usize {
    let (bands, len) = short_or_mixed_bands(header.sample_rate_idx, is_mixed);
    let sw = if is_mixed {
        SFB_MIXED_SWITCH[header.sample_rate_idx]
    } else {
        0
    };
    let n_bands = len - 1;
    let n_short = n_bands - sw;
    let c1 = &granule.channels[1];
    let is_mpeg1 = header.is_mpeg1();
    let scale_bit = c1.scalefac_compress;

    let mut is_pos = [0u8; 39];
    is_pos[..n_bands - 3].copy_from_slice(&c1.scalefacs[..n_bands - 3]);
    let tail_src = [
        c1.scalefacs[n_bands - 6],
        c1.scalefacs[n_bands - 5],
        c1.scalefacs[n_bands - 4],
    ];
    is_pos[n_bands - 3..n_bands].copy_from_slice(&tail_src);

    let mut win_zero = [true; 3];
    let mut bound = max_bound;
    let mut found_all = false;
    let mut k = n_short;
    while k >= 3 {
        k -= 3;
        for w in (0..3).rev() {
            let bi = sw + k + w;
            let start = bands[bi];
            let end = bands[bi + 1];
            win_zero[w] = win_zero[w] && is_zero_slice(&ch1[start..end]);
            if win_zero[w] {
                apply_intensity_band(
                    is_mpeg1,
                    scale_bit,
                    is_pos[bi],
                    mid_side,
                    &mut ch0[start..end],
                    &mut ch1[start..end],
                );
            } else if mid_side {
                apply_mid_side(&mut ch0[start..end], &mut ch1[start..end]);
            }
        }
        bound = bands[sw + k];
        if !win_zero[0] && !win_zero[1] && !win_zero[2] {
            found_all = true;
            break;
        }
    }

    if !found_all && is_mixed {
        for bi in (0..sw).rev() {
            let start = bands[bi];
            let end = bands[bi + 1];
            if is_zero_slice(&ch1[start..end]) {
                apply_intensity_band(
                    is_mpeg1,
                    scale_bit,
                    is_pos[bi],
                    mid_side,
                    &mut ch0[start..end],
                    &mut ch1[start..end],
                );
                bound = start;
            } else {
                break;
            }
        }
    }
    bound
}

/// Applies joint stereo decoding (intensity stereo and/or mid-side stereo) to a stereo granule.
pub(super) fn process_stereo(
    header: &FrameHeader,
    granule: &mut Granule,
    samples: &mut [[f32; 576]; 2],
) -> Result<(), Mp3Error> {
    let ChannelMode::JointStereo {
        mid_side,
        intensity,
    } = header.channel_mode
    else {
        return Ok(());
    };
    if !mid_side && !intensity {
        return Ok(());
    }
    if granule.channels[0].block_type != granule.channels[1].block_type {
        return Err(Mp3Error::InvalidData);
    }

    let [ch0, ch1] = samples;
    let end = granule.channels[0].rzero.max(granule.channels[1].rzero);
    let is_bound = if intensity {
        match granule.channels[1].block_type {
            BlockType::Short { is_mixed } => {
                intensity_short(header, granule, is_mixed, mid_side, end, ch0, ch1)
            }
            BlockType::Long | BlockType::Start | BlockType::End => {
                intensity_long(header, granule, mid_side, end, ch0, ch1)
            }
        }
    } else {
        end
    };

    if mid_side && is_bound > 0 {
        let ms_end = is_bound.min(576);
        apply_mid_side(&mut ch0[..ms_end], &mut ch1[..ms_end]);
    }
    granule.channels[0].rzero = end;
    granule.channels[1].rzero = end;
    Ok(())
}
