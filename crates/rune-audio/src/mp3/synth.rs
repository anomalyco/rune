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

/// `cos(pi * k / 64)` for `k = 0..=32`.
const COS_PI_64: [f32; 33] = [
    1.0,
    0.99879545,
    0.9951847,
    0.9891765,
    0.98078525,
    0.97003126,
    0.95694035,
    0.94154406,
    0.9238795,
    0.9039893,
    0.8819213,
    0.8577286,
    0.8314696,
    0.8032075,
    0.77301043,
    0.7409511,
    FRAC_1_SQRT_2,
    0.671559,
    0.6343933,
    0.5956993,
    0.55557024,
    0.51410276,
    0.47139674,
    0.42755508,
    0.38268343,
    0.33688986,
    0.29028466,
    0.24298018,
    0.19509032,
    0.14673047,
    0.09801714,
    0.049067676,
    0.0,
];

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
const WIN_LONG: [f32; 36] = build_win_long();
static WIN_START: [f32; 36] = build_win_start();
const WIN_SHORT: [f32; 12] = build_win_short();
static WIN_STOP: [f32; 36] = build_win_stop();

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

#[inline]
const fn cos_pi_64(m: usize) -> f32 {
    let mut k = m & 127;
    if k > 64 {
        k = 128 - k;
    }
    if k > 32 {
        -COS_PI_64[64 - k]
    } else {
        COS_PI_64[k]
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

const fn build_win_long() -> [f32; 36] {
    let mut w = [0.0f32; 36];
    let mut i = 0usize;
    while i < 36 {
        w[i] = cos_pi_72(36 - (2 * (i as i32) + 1));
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

const fn build_win_start() -> [f32; 36] {
    let mut w = [0.0f32; 36];
    let mut i = 0usize;
    while i < 18 {
        w[i] = WIN_LONG[i];
        i += 1;
    }
    while i < 24 {
        w[i] = 1.0;
        i += 1;
    }
    while i < 30 {
        w[i] = cos_pi_72(36 - 3 * (2 * ((i - 18) as i32) + 1));
        i += 1;
    }
    w
}

const fn build_win_stop() -> [f32; 36] {
    let mut w = [0.0f32; 36];
    let mut i = 6usize;
    while i < 12 {
        w[i] = cos_pi_72(36 - 3 * (2 * ((i - 6) as i32) + 1));
        i += 1;
    }
    while i < 18 {
        w[i] = 1.0;
        i += 1;
    }
    while i < 36 {
        w[i] = WIN_LONG[i];
        i += 1;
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

fn imdct36_window(sub: &mut [f32], win: &[f32; 36], overlap: &mut [f32; 18]) {
    let mut tmp = [0.0f32; 36];
    for i in 0..18 {
        let p = i + 9;
        let f = (2 * p + 19) as i32;
        let mut sum = 0.0f32;
        for k in 0..18 {
            sum += sub[k] * cos_pi_72(f * (2 * (k as i32) + 1));
        }
        tmp[p] = sum;
    }
    for j in 0..9 {
        tmp[8 - j] = -tmp[9 + j];
        tmp[27 + j] = tmp[26 - j];
    }
    for i in 0..18 {
        sub[i] = tmp[i] * win[i] + overlap[i];
        overlap[i] = tmp[i + 18] * win[i + 18];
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
        BlockType::Start => &WIN_START,
        BlockType::End => &WIN_STOP,
        BlockType::Long | BlockType::Short { .. } => &WIN_LONG,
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

/// Transforms 32 subbands × 18 time-domain samples into 576 PCM samples using the 32-band
/// polyphase synthesis filterbank (Konstantinides 32-point DCT-II mapping + ISO Table B.3 window).
pub(super) fn polyphase_synthesis(
    state: &mut PolyphaseState,
    subbands: &[f32; 576],
    pcm: &mut [f32; 576],
) {
    for b in 0..18 {
        let mut s = [0.0f32; 32];
        for k in 0..32 {
            s[k] = subbands[k * 18 + b];
        }
        let mut d = [0.0f32; 32];
        for i in 0..32 {
            let mut sum = 0.0f32;
            for k in 0..32 {
                sum += s[k] * cos_pi_64(i * (2 * k + 1));
            }
            d[i] = sum;
        }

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
