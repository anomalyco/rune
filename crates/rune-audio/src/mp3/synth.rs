//! Short-block reordering, alias reduction, hybrid IMDCT (36-point and 12-point) with overlap-add,
//! frequency inversion, and the 32-band polyphase synthesis filterbank.

use core::f32::consts::FRAC_1_SQRT_2;

use super::header::FrameHeader;
use super::requant_stereo::{SFB_MIXED_SWITCH, short_or_mixed_bands};
use super::{BlockType, GranuleChannel};

/// `cos(pi * k / 72)` for `k = 0..=36`.
const COS_PI_72: [f32; 37] = [
    1.0,
    0.99904823,
    0.9961947,
    0.9914449,
    0.9848077,
    0.976296,
    0.9659258,
    0.95371693,
    0.9396926,
    0.9238795,
    0.9063078,
    0.8870108,
    0.8660254,
    0.8433914,
    0.81915206,
    0.7933533,
    0.76604444,
    0.7372773,
    FRAC_1_SQRT_2,
    0.6755902,
    0.64278764,
    0.6087614,
    0.57357645,
    0.53729963,
    0.5,
    0.4617486,
    0.42261827,
    0.38268343,
    0.34202015,
    0.3007058,
    0.25881904,
    0.21643962,
    0.17364818,
    0.13052619,
    0.087155744,
    0.043619387,
    0.0,
];

/// `0.5 / cos(pi * (2 * k + 1) / (2 * N))` twiddles for the 5-stage Byeong Gi Lee 32-point DCT-II
/// (the 2-point base stage uses `core::f64::consts::FRAC_1_SQRT_2`).
const DCT32_SEC: [f64; 16] = [
    0.5006029982351963, 0.5054709598975436, 0.5154473099226246, 0.5310425910897841,
    0.5531038960344445, 0.5829349682061339, 0.6225041230356648, 0.6748083414550057,
    0.7445362710022986, 0.8393496454155268, 0.9725682378619608, 1.1694399334328847,
    1.4841646163141662, 2.057781009953411, 3.407608418468719, 10.190008123548033,
];
const DCT16_SEC: [f64; 8] = [
    0.5024192861881557, 0.5224986149396889, 0.5669440348163577, 0.6468217833599901,
    0.7881546234512502, 1.060677685990347, 1.7224470982383342, 5.101148618689155,
];
const DCT8_SEC: [f64; 4] = [
    0.5097955791041592, 0.6013448869350453, 0.8999762231364156, 2.5629154477415055,
];
const DCT4_SEC: [f64; 2] = [0.541196100146197, 1.3065629648763764];

/// `sin(pi * (2 * i + 1) / 72)` for `i = 0..18`, used at compile time to build the secant-fused
/// 36-point IMDCT windows (`cos(pi * (2 * n + 1) / 72) == SIN_ODD_72[17 - n]`).
const SIN_ODD_72: [f64; 18] = [
    0.043619387365336, 0.13052619222005157, 0.21643961393810288, 0.3007057995042731,
    0.3826834323650898, 0.46174861323503386, 0.5372996083468239, 0.6087614290087205,
    0.6755902076156602, 0.737277336810124, 0.7933533402912352, 0.8433914458128856,
    0.8870108331782217, 0.9238795325112867, 0.9537169507482269, 0.9762960071199334,
    0.9914448613738104, 0.9990482215818578,
];

/// `0.5 / cos(pi * (2 * n + 1) / 36)` for `n = 0..9` (odd-branch post-scale in 36-point IMDCT).
const SEC36: [f64; 9] = [
    0.5019099187716737, 0.5176380902050415, 0.5516889594812459, 0.610387294380728,
    core::f64::consts::FRAC_1_SQRT_2, 0.8717233978105489, 1.1831007915762493, 1.931851652578135,
    5.73685662283493,
];

/// Constants for the 10-multiply 9-point DCT-III kernel (`dct3_9`).
const DCT9_S3_2: f64 = 0.8660254037844386;
const DCT9_C2: f64 = 0.766044443118978;
const DCT9_C2_MINUS_C4: f64 = 0.5923962654520476;
const DCT9_C1_PLUS_C2: f64 = 1.7057370639048863;
const DCT9_C1_18: f64 = 0.984807753012208;
const DCT9_C5_18: f64 = 0.6427876096865394;
const DCT9_C7_18: f64 = 0.3420201433256688;

/// ISO/IEC 11172-3 Table B.9 alias-reduction cosine coefficients `cs[i] = 1 / sqrt(1 + c[i]^2)`.
const AA_CS: [f32; 8] = [
    0.8574929, 0.881742, 0.94962865, 0.9833146, 0.9955178, 0.9991606, 0.9998992, 0.99999315,
];

/// ISO/IEC 11172-3 Table B.9 alias-reduction sine coefficients `ca[i] = c[i] / sqrt(1 + c[i]^2)`.
const AA_CA: [f32; 8] = [
    -0.51449573,
    -0.47173196,
    -0.31337744,
    -0.1819132,
    -0.09457419,
    -0.040965583,
    -0.014198569,
    -0.0036999746,
];

/// First half (`0..=256`) of the ISO/IEC 11172-3 Table B.3 synthesis window scaled by `65536`
/// (with the 64-entry alternating sign removed; symmetric around index `256`).
const WINDOW_HALF_Q16: [i32; 257] = [
    0, -1, -1, -1, -1, -1, -1, -2, -2, -2, -2, -3, -3, -4, -4, -5, -5, -6, -7, -7, -8, -9, -10,
    -11, -13, -14, -16, -17, -19, -21, -24, -26, -29, -31, -35, -38, -41, -45, -49, -53, -58, -63,
    -68, -73, -79, -85, -91, -97, -104, -111, -117, -125, -132, -139, -147, -154, -161, -169, -176,
    -183, -190, -196, -202, -208, -213, -218, -222, -225, -227, -228, -228, -227, -224, -221, -215,
    -208, -200, -189, -177, -163, -146, -127, -106, -83, -57, -29, 2, 36, 72, 111, 153, 197, 244,
    294, 347, 401, 459, 519, 581, 645, 711, 779, 848, 919, 991, 1064, 1137, 1210, 1283, 1356, 1428,
    1498, 1567, 1634, 1698, 1759, 1817, 1870, 1919, 1962, 2001, 2032, 2057, 2075, 2085, 2087, 2080,
    2063, 2037, 2000, 1952, 1893, 1822, 1739, 1644, 1535, 1414, 1280, 1131, 970, 794, 605, 402,
    185, -45, -288, -545, -814, -1095, -1388, -1692, -2006, -2330, -2663, -3004, -3351, -3705,
    -4063, -4425, -4788, -5153, -5517, -5879, -6237, -6589, -6935, -7271, -7597, -7910, -8209,
    -8491, -8755, -8998, -9219, -9416, -9585, -9727, -9838, -9916, -9959, -9966, -9935, -9863,
    -9750, -9592, -9389, -9139, -8840, -8492, -8092, -7640, -7134, -6574, -5959, -5288, -4561,
    -3776, -2935, -2037, -1082, -70, 998, 2122, 3300, 4533, 5818, 7154, 8540, 9975, 11455, 12980,
    14548, 16155, 17799, 19478, 21189, 22929, 24694, 26482, 28289, 30112, 31947, 33791, 35640,
    37489, 39336, 41176, 43006, 44821, 46617, 48390, 50137, 51853, 53534, 55178, 56778, 58333,
    59838, 61289, 62684, 64019, 65290, 66494, 67629, 68692, 69679, 70590, 71420, 72169, 72835,
    73415, 73908, 74313, 74630, 74856, 74992, 75038,
];

static WINDOW_D: [f32; 512] = build_window_d();
static WIN_LONG_SEC: [f64; 36] = bake_imdct36_window(build_win_long());
static WIN_START_SEC: [f64; 36] = bake_imdct36_window(build_win_start());
const WIN_SHORT: [f32; 12] = build_win_short();
static WIN_STOP_SEC: [f64; 36] = bake_imdct36_window(build_win_stop());

#[inline]
const fn cos_pi_72(m: i32) -> f32 {
    let mut k = m.rem_euclid(144) as usize;
    if k > 72 {
        k = 144 - k;
    }
    if k > 36 {
        -COS_PI_72[72 - k]
    } else {
        COS_PI_72[k]
    }
}

const fn build_window_d() -> [f32; 512] {
    let mut out = [0.0f32; 512];
    let mut i = 0usize;
    while i < 512 {
        let idx = if i <= 256 { i } else { 512 - i };
        let sign = if ((i >> 6) & 1) != 0 { -1.0 } else { 1.0 };
        out[i] = (WINDOW_HALF_Q16[idx] as f32) * sign * (1.0 / 65_536.0);
        i += 1;
    }
    out
}

const fn build_win_long() -> [f64; 36] {
    let mut w = [0.0; 36];
    let mut i = 0usize;
    while i < 18 {
        let s = SIN_ODD_72[i];
        w[i] = s;
        w[35 - i] = s;
        i += 1;
    }
    w
}

const fn build_win_short() -> [f32; 12] {
    let mut w = [0.0f32; 12];
    let mut i = 0usize;
    while i < 12 {
        w[i] = cos_pi_72(36 - 3 * (2 * (i as i32) + 1));
        i += 1;
    }
    w
}

const fn build_win_start() -> [f64; 36] {
    let mut w = [0.0; 36];
    let mut i = 0usize;
    while i < 18 {
        w[i] = SIN_ODD_72[i];
        i += 1;
    }
    while i < 24 {
        w[i] = 1.0;
        i += 1;
    }
    let mut j = 0usize;
    while j < 6 {
        w[24 + j] = SIN_ODD_72[16 - 3 * j];
        j += 1;
    }
    w
}

const fn build_win_stop() -> [f64; 36] {
    let mut w = [0.0; 36];
    let mut j = 0usize;
    while j < 6 {
        w[6 + j] = SIN_ODD_72[3 * j + 1];
        j += 1;
    }
    let mut i = 12usize;
    while i < 18 {
        w[i] = 1.0;
        i += 1;
    }
    while i < 36 {
        w[i] = SIN_ODD_72[35 - i];
        i += 1;
    }
    w
}

/// Fuses the `0.5 / cos(pi * (2 * n + 1) / 72)` DCT-IV post-scale into a 36-point IMDCT window.
const fn bake_imdct36_window(mut w: [f64; 36]) -> [f64; 36] {
    let mut n = 0usize;
    while n < 9 {
        let sec_hi = 0.5 / SIN_ODD_72[n];
        let sec_lo = 0.5 / SIN_ODD_72[17 - n];
        w[8 - n] *= sec_hi;
        w[9 + n] *= sec_hi;
        w[26 - n] *= sec_lo;
        w[27 + n] *= sec_lo;
        n += 1;
    }
    w
}

/// Per-channel FIFO state for the 32-band polyphase synthesis filterbank.
#[derive(Clone, Debug)]
pub(super) struct PolyphaseState {
    v: [[f32; 64]; 16],
    front: usize,
}

impl PolyphaseState {
    pub(super) const fn new() -> Self {
        Self {
            v: [[0.0; 64]; 16],
            front: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.v = [[0.0; 64]; 16];
        self.front = 0;
    }
}

/// Interleaves the three short windows within each short scalefactor band into subband order
/// (starting at sample 36 for mixed blocks, or 72 at 8 kHz; IMDCT still splits at sample 36).
pub(super) fn reorder(header: &FrameHeader, channel: &mut GranuleChannel, buf: &mut [f32; 576]) {
    let BlockType::Short { is_mixed } = channel.block_type else {
        return;
    };
    let (all_bands, len) = short_or_mixed_bands(header.sample_rate_idx, is_mixed);
    let sw = if is_mixed {
        SFB_MIXED_SWITCH[header.sample_rate_idx]
    } else {
        0
    };
    let bands = &all_bands[sw..len];
    let mut tmp = [0.0f32; 576];
    let start = bands[0];
    let mut dst = start;
    let mut k = 0usize;
    while k + 3 < bands.len() {
        let s0 = bands[k];
        let s1 = bands[k + 1];
        let s2 = bands[k + 2];
        if s0 >= channel.rzero {
            break;
        }
        let width = s1 - s0;
        for j in 0..width {
            tmp[dst] = buf[s0 + j];
            tmp[dst + 1] = buf[s1 + j];
            tmp[dst + 2] = buf[s2 + j];
            dst += 3;
        }
        k += 3;
    }
    buf[start..dst].copy_from_slice(&tmp[start..dst]);
    channel.rzero = channel.rzero.max(dst);
}

/// Applies the 8-butterfly alias-reduction filter between adjacent long subbands.
pub(super) fn antialias(channel: &mut GranuleChannel, samples: &mut [f32; 576]) {
    let sb_limit = match channel.block_type {
        BlockType::Short { is_mixed: false } => return,
        BlockType::Short { is_mixed: true } => 2,
        BlockType::Long | BlockType::Start | BlockType::End => 32,
    };
    let sb_rzero = channel.rzero / 18;
    let aa_end = 18 * sb_limit.min(sb_rzero + 2).min(32);
    // Preserve `rzero` past subband 1 in mixed blocks so short subbands 2..32 are not dropped.
    channel.rzero = channel.rzero.max(aa_end);
    for sb in (18..aa_end).step_by(18) {
        for i in 0..8 {
            let li = sb - 1 - i;
            let ui = sb + i;
            let lo = samples[li];
            let hi = samples[ui];
            samples[li] = lo * AA_CS[i] - hi * AA_CA[i];
            samples[ui] = hi * AA_CS[i] + lo * AA_CA[i];
        }
    }
}

/// Computes the 9-point unnormalized DCT-III `c[n] = sum_m a[m] * cos(pi * (2n + 1) * m / 18)`
/// in 10 multiplies (2 of which are `0.5 *`) and 37 adds/subs via even/odd symmetry around `n = 4`
/// and the zero-sum identities `cos(pi/9) = cos(2pi/9) + cos(4pi/9)` and
/// `cos(pi/18) = cos(5pi/18) + cos(7pi/18)`.
#[inline]
fn dct3_9(a: [f64; 9]) -> [f64; 9] {
    let t_e = a[0] + 0.5 * a[6];
    let pe1 = a[0] - a[6] + 0.5 * (a[2] - a[4] - a[8]);
    let m0 = a[2] + a[4];
    let m1 = a[2] + a[8];
    let t1 = DCT9_C2 * (m0 + m1);
    let r0 = t1 - DCT9_C2_MINUS_C4 * m1;
    let r2 = t1 - DCT9_C1_PLUS_C2 * m0;
    let pe0 = t_e + r0;
    let pe2 = t_e + r2;
    let pe3 = t_e - (r0 + r2);

    let s3 = DCT9_S3_2 * a[3];
    let po1 = DCT9_S3_2 * (a[1] - a[5] - a[7]);
    let n0 = a[1] + a[5];
    let n1 = a[1] + a[7];
    let u1 = DCT9_C5_18 * (a[5] - a[7]);
    let q0 = u1 + DCT9_C1_18 * n1;
    let q3 = u1 + DCT9_C7_18 * n0;
    let q2 = q0 - q3;
    let po0 = q0 + s3;
    let po2 = q2 - s3;
    let po3 = q3 - s3;

    [
        pe0 + po0,
        pe1 + po1,
        pe2 + po2,
        pe3 + po3,
        a[0] - a[2] + a[4] - a[6] + a[8],
        pe3 - po3,
        pe2 - po2,
        pe1 - po1,
        pe0 - po0,
    ]
}

/// Computes the windowed 36-point IMDCT with overlap-add by folding the 18-point DCT-IV core into
/// two 9-point DCT-IIIs in `f64` (29 core multiplies vs. 324; `0.5 / cos(pi * (2n + 1) / 72)` is
/// pre-baked into `win_sec`).
fn imdct36_window(sub: &mut [f32], win_sec: &[f64; 36], overlap: &mut [f32; 18]) {
    let sub = &mut sub[..18];
    let mut u = [0.0f64; 18];
    let mut prev = f64::from(sub[0]);
    u[0] = prev;
    for k in 1..18 {
        let cur = f64::from(sub[k]);
        u[k] = prev + cur;
        prev = cur;
    }
    let e = dct3_9([u[0], u[2], u[4], u[6], u[8], u[10], u[12], u[14], u[16]]);
    let w = dct3_9([
        u[1],
        u[1] + u[3],
        u[3] + u[5],
        u[5] + u[7],
        u[7] + u[9],
        u[9] + u[11],
        u[11] + u[13],
        u[13] + u[15],
        u[15] + u[17],
    ]);
    for n in 0..9 {
        let en = e[n];
        let on = w[n] * SEC36[n];
        let zm = en - on;
        // `0.0 - x` preserves `+0.0` bits (never `-0.0`) when a subband is silent.
        let zn = 0.0 - (en + on);
        let lo = 8 - n;
        let hi = 9 + n;
        sub[lo] = (f64::from(overlap[lo]) + zm * win_sec[lo]) as f32;
        sub[hi] = (f64::from(overlap[hi]) - zm * win_sec[hi]) as f32;
        overlap[lo] = (zn * win_sec[26 - n]) as f32;
        overlap[hi] = (zn * win_sec[27 + n]) as f32;
    }
}

fn imdct12_window(sub: &mut [f32], overlap: &mut [f32; 18]) {
    let mut tmp = [0.0f32; 36];
    for w in 0..3 {
        let mut y = [0.0f32; 12];
        for i in 0..6 {
            let p = i + 3;
            let f = 3 * ((2 * p + 7) as i32);
            let mut sum = 0.0f32;
            for k in 0..6 {
                sum += sub[3 * k + w] * cos_pi_72(f * (2 * (k as i32) + 1));
            }
            y[p] = sum;
        }
        for j in 0..3 {
            y[2 - j] = -y[3 + j];
            y[9 + j] = y[8 - j];
        }
        for i in 0..12 {
            tmp[6 + 6 * w + i] += y[i] * WIN_SHORT[i];
        }
    }
    for i in 0..18 {
        sub[i] = tmp[i] + overlap[i];
        overlap[i] = tmp[i + 18];
    }
}

/// Runs IMDCT, windowing, overlap-add, and odd-subband odd-sample frequency inversion.
pub(super) fn hybrid_synthesis(
    channel: &GranuleChannel,
    overlap: &mut [[f32; 18]; 32],
    samples: &mut [f32; 576],
) {
    let sb_limit = channel.rzero.div_ceil(18).min(32);
    let sb_split = match channel.block_type {
        BlockType::Short { is_mixed: false } => 0,
        BlockType::Short { is_mixed: true } => 2,
        BlockType::Long | BlockType::Start | BlockType::End => 32,
    };
    let long_win = match channel.block_type {
        BlockType::Start => &WIN_START_SEC,
        BlockType::End => &WIN_STOP_SEC,
        BlockType::Long | BlockType::Short { .. } => &WIN_LONG_SEC,
    };

    for (sb, ov) in overlap.iter_mut().enumerate() {
        let sub = &mut samples[sb * 18..sb * 18 + 18];
        if sb >= sb_limit {
            sub.copy_from_slice(ov);
            ov.fill(0.0);
        } else if sb < sb_split {
            imdct36_window(sub, long_win, ov);
        } else {
            imdct12_window(sub, ov);
        }
    }

    for sb in (1..32).step_by(2) {
        let base = sb * 18;
        for i in (1..18).step_by(2) {
            samples[base + i] = -samples[base + i];
        }
    }
}

#[inline]
fn dct_split<const N: usize, const H: usize>(x: &[f64; N], sec: &[f64; H]) -> ([f64; H], [f64; H]) {
    let mut even = [0.0; H];
    let mut odd = [0.0; H];
    for k in 0..H {
        let a = x[k];
        let b = x[N - 1 - k];
        even[k] = a + b;
        odd[k] = (a - b) * sec[k];
    }
    (even, odd)
}

#[inline]
fn dct_merge<const N: usize, const H: usize>(e: &[f64; H], o: &[f64; H]) -> [f64; N] {
    let mut out = [0.0; N];
    for m in 0..H {
        out[2 * m] = e[m];
        out[2 * m + 1] = if m + 1 < H { o[m] + o[m + 1] } else { o[m] };
    }
    out
}

#[inline]
fn dct2(x: &[f64; 2]) -> [f64; 2] {
    [x[0] + x[1], (x[0] - x[1]) * core::f64::consts::FRAC_1_SQRT_2]
}

#[inline]
fn dct4(x: &[f64; 4]) -> [f64; 4] {
    let (u, v) = dct_split(x, &DCT4_SEC);
    dct_merge(&dct2(&u), &dct2(&v))
}

#[inline]
fn dct8(x: &[f64; 8]) -> [f64; 8] {
    let (u, v) = dct_split(x, &DCT8_SEC);
    dct_merge(&dct4(&u), &dct4(&v))
}

#[inline]
fn dct16(x: &[f64; 16]) -> [f64; 16] {
    let (u, v) = dct_split(x, &DCT16_SEC);
    dct_merge(&dct8(&u), &dct8(&v))
}

/// Computes `d[i] = sum_k s[k] * cos(pi * i * (2k + 1) / 64)` via a 5-stage Byeong Gi Lee DCT-II
/// butterfly in `f64` (80 multiplies, 209 adds/subs vs. 1,024 multiplies).
fn dct32(s: &[f64; 32]) -> [f32; 32] {
    let (u, v) = dct_split(s, &DCT32_SEC);
    let d: [f64; 32] = dct_merge(&dct16(&u), &dct16(&v));
    let mut out = [0.0f32; 32];
    for i in 0..32 {
        out[i] = d[i] as f32;
    }
    out
}

/// Transforms 32 subbands × 18 time-domain samples into 576 PCM samples using the 32-band
/// polyphase synthesis filterbank (Konstantinides 32-point DCT-II mapping + ISO Table B.3 window).
pub(super) fn polyphase_synthesis(
    state: &mut PolyphaseState,
    subbands: &[f32; 576],
    pcm: &mut [f32; 576],
) {
    for b in 0..18 {
        let mut s = [0.0f64; 32];
        for k in 0..32 {
            s[k] = f64::from(subbands[k * 18 + b]);
        }
        let d = dct32(&s);

        let v = &mut state.v[state.front];
        for i in 1..16 {
            v[i] = d[16 + i];
            v[32 - i] = -d[16 + i];
            v[48 - i] = -d[i];
            v[48 + i] = -d[i];
        }
        v[0] = d[16];
        v[16] = 0.0;
        v[32] = -d[16];
        v[48] = -d[0];

        let out_slice = &mut pcm[b * 32..b * 32 + 32];
        out_slice.fill(0.0);
        for j in 0..8 {
            let v0 = &state.v[(state.front + 2 * j) & 15][..32];
            let v1 = &state.v[(state.front + 2 * j + 1) & 15][32..64];
            let wk = j * 64;
            for i in 0..32 {
                out_slice[i] += v0[i] * WINDOW_D[wk + i] + v1[i] * WINDOW_D[wk + 32 + i];
            }
        }
        state.front = (state.front + 15) & 15;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FRAC_1_SQRT_2, PolyphaseState, WIN_LONG_SEC, WIN_START_SEC, WIN_STOP_SEC, build_win_long,
        build_win_start, build_win_stop, cos_pi_72, dct32, imdct36_window, polyphase_synthesis,
    };
    const REF_COS_64: [f32; 33] = [
        1.0, 0.99879545, 0.9951847, 0.9891765, 0.98078525, 0.97003126, 0.95694035, 0.94154406,
        0.9238795, 0.9039893, 0.8819213, 0.8577286, 0.8314696, 0.8032075, 0.77301043, 0.7409511,
        FRAC_1_SQRT_2, 0.671559, 0.6343933, 0.5956993, 0.55557024, 0.51410276, 0.47139674,
        0.42755508, 0.38268343, 0.33688986, 0.29028466, 0.24298018, 0.19509032, 0.14673047,
        0.09801714, 0.049067676, 0.0,
    ];
    fn next_unit(seed: &mut u32) -> f32 {
        let mut x = *seed;
        x ^= x << 13; x ^= x >> 17; x ^= x << 5;
        *seed = x;
        ((x >> 8) as f32) * (1.0 / 8_388_608.0) - 1.0
    }
    fn fill_case(buf: &mut [f32], case: usize, seed: &mut u32) {
        let n = buf.len();
        if case < n { buf[case] = 1.0; return; }
        if case == n { buf.fill(1.0); return; }
        if case == n + 1 {
            for (k, v) in buf.iter_mut().enumerate() { *v = if k & 1 == 0 { 1.0 } else { -1.0 }; }
            return;
        }
        for v in buf.iter_mut() { *v = next_unit(seed); }
    }
    #[test]
    fn dct32_matches_direct_reference_and_preserves_positive_zero() {
        let mut seed = 0x1234_5678u32;
        for case in 0..98usize {
            let (mut sf, mut s) = ([0.0f32; 32], [0.0f64; 32]);
            fill_case(&mut sf, case, &mut seed);
            for (dst, &v) in s.iter_mut().zip(&sf) { *dst = f64::from(v); }
            for (i, &g) in dct32(&s).iter().enumerate() {
                let mut want = 0.0f32;
                for (k, &sk) in sf.iter().enumerate() {
                    let mut m = (i * (2 * k + 1)) & 127; if m > 64 { m = 128 - m; }
                    want += sk * if m > 32 { -REF_COS_64[64 - m] } else { REF_COS_64[m] };
                }
                let d = g - want; assert!(d >= -4e-6 && d <= 4e-6, "dct32 {case}:{i} {d}");
            }
        }
        assert!(dct32(&[0.0; 32]).iter().all(|v| v.to_bits() == 0));
        let mut pcm = [0.0f32; 576];
        polyphase_synthesis(&mut PolyphaseState::new(), &[0.0; 576], &mut pcm);
        assert!(pcm.iter().all(|v| v.to_bits() == 0));
    }
    #[test]
    fn imdct36_matches_direct_reference_across_windows_and_zero() {
        let mut seed = 0x9E37_79B9u32;
        let ws = [build_win_long(), build_win_start(), build_win_stop()];
        for (raw, sec) in ws.into_iter().zip([&WIN_LONG_SEC, &WIN_START_SEC, &WIN_STOP_SEC]) {
            for case in 0..52usize {
                let (mut sub, mut ov) = ([0.0f32; 18], [0.0f32; 18]);
                fill_case(&mut sub, case, &mut seed);
                if case >= 20 { for v in &mut ov { *v = next_unit(&mut seed); } }
                let (orig, orig_ov, mut tmp) = (sub, ov, [0.0f32; 36]);
                imdct36_window(&mut sub, sec, &mut ov);
                for i in 0..18 {
                    let f = (2 * (i + 9) + 19) as i32;
                    for (k, &xk) in orig.iter().enumerate() {
                        tmp[i + 9] += xk * cos_pi_72(f * (2 * (k as i32) + 1));
                    }
                }
                for j in 0..9 { tmp[8 - j] = -tmp[9 + j]; tmp[27 + j] = tmp[26 - j]; }
                for i in 0..18 {
                    let ds = sub[i] - (tmp[i] * (raw[i] as f32) + orig_ov[i]);
                    let dov = ov[i] - tmp[i + 18] * (raw[i + 18] as f32);
                    assert!(ds >= -2e-6 && ds <= 2e-6 && dov >= -2e-6 && dov <= 2e-6);
                }
            }
            let (mut zs, mut zo) = ([0.0f32; 18], [0.0f32; 18]);
            imdct36_window(&mut zs, sec, &mut zo);
            assert!(zs.iter().chain(zo.iter()).all(|v| v.to_bits() == 0));
        }
    }
}
