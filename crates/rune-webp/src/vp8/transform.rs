//! RFC 6386 Section 14 dequantization tables and exact integer inverse WHT / 4x4 DCT.

const C1: i32 = 20091; // floor(65536 * (sqrt(2) * cos(pi / 8) - 1))
const C2: i32 = 35468; // floor(65536 * (sqrt(2) * sin(pi / 8)))

/// RFC 6386 Section 14.1 DC dequantization lookup table.
#[rustfmt::skip]
const DC_QLOOKUP: [i32; 128] = [
    4,5,6,7,8,9,10,10,11,12,13,14,15,16,17,17,
    18,19,20,20,21,21,22,22,23,23,24,25,25,26,27,28,
    29,30,31,32,33,34,35,36,37,37,38,39,40,41,42,43,
    44,45,46,46,47,48,49,50,51,52,53,54,55,56,57,58,
    59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,
    75,76,76,77,78,79,80,81,82,83,84,85,86,87,88,89,
    91,93,95,96,98,100,101,102,104,106,108,110,112,114,116,118,
    122,124,126,128,130,132,134,136,138,140,143,145,148,151,154,157,
];

/// RFC 6386 Section 14.1 AC dequantization lookup table.
#[rustfmt::skip]
const AC_QLOOKUP: [i32; 128] = [
    4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,
    20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,
    36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,
    52,53,54,55,56,57,58,60,62,64,66,68,70,72,74,76,
    78,80,82,84,86,88,90,92,94,96,98,100,102,104,106,108,
    110,112,114,116,119,122,125,128,131,134,137,140,143,146,149,152,
    155,158,161,164,167,170,173,177,181,185,189,193,197,201,205,209,
    213,217,221,225,229,234,239,245,249,254,259,264,269,274,279,284,
];

/// Per-segment dequantization factors (RFC 6386 Section 14.1).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QuantFactors {
    pub(crate) y_dc: i32,
    pub(crate) y_ac: i32,
    pub(crate) y2_dc: i32,
    pub(crate) y2_ac: i32,
    pub(crate) uv_dc: i32,
    pub(crate) uv_ac: i32,
}

impl QuantFactors {
    #[inline]
    pub(crate) fn from_indices(
        base_q: i32,
        y_dc_delta: i32,
        y2_dc_delta: i32,
        y2_ac_delta: i32,
        uv_dc_delta: i32,
        uv_ac_delta: i32,
    ) -> Self {
        let dc = |q: i32| DC_QLOOKUP[q.clamp(0, 127) as usize];
        let ac = |q: i32| AC_QLOOKUP[q.clamp(0, 127) as usize];
        Self {
            y_dc: dc(base_q + y_dc_delta),
            y_ac: ac(base_q),
            y2_dc: dc(base_q + y2_dc_delta) * 2,
            y2_ac: ((ac(base_q + y2_ac_delta) * 155) / 100).max(8),
            uv_dc: dc(base_q + uv_dc_delta).min(132),
            uv_ac: ac(base_q + uv_ac_delta),
        }
    }
}

/// Exact integer 4x4 inverse Walsh-Hadamard transform for the Y2 block (RFC 6386 Section 14.4).
pub(crate) fn inverse_wht4x4(input: &[i16; 16]) -> [i16; 16] {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let i0 = i32::from(input[i]);
        let i4 = i32::from(input[i + 4]);
        let i8 = i32::from(input[i + 8]);
        let i12 = i32::from(input[i + 12]);
        let a1 = i0 + i12;
        let b1 = i4 + i8;
        let c1 = i4 - i8;
        let d1 = i0 - i12;
        tmp[i] = a1 + b1;
        tmp[i + 4] = c1 + d1;
        tmp[i + 8] = a1 - b1;
        tmp[i + 12] = d1 - c1;
    }
    let mut out = [0i16; 16];
    for r in 0..4 {
        let base = r * 4;
        let a1 = tmp[base] + tmp[base + 3];
        let b1 = tmp[base + 1] + tmp[base + 2];
        let c1 = tmp[base + 1] - tmp[base + 2];
        let d1 = tmp[base] - tmp[base + 3];
        out[base] = ((a1 + b1 + 3) >> 3) as i16;
        out[base + 1] = ((c1 + d1 + 3) >> 3) as i16;
        out[base + 2] = ((a1 - b1 + 3) >> 3) as i16;
        out[base + 3] = ((d1 - c1 + 3) >> 3) as i16;
    }
    out
}

/// DC-only 4x4 inverse DCT residual add-and-clamp fast path.
#[inline]
pub(crate) fn idct4x4_add_dc(dc: i16, dst: &mut [u8], offset: usize, stride: usize) {
    if dc == 0 {
        return;
    }
    let delta = (i32::from(dc) + 4) >> 3;
    for r in 0..4 {
        let row = offset + r * stride;
        for c in 0..4 {
            dst[row + c] = (i32::from(dst[row + c]) + delta).clamp(0, 255) as u8;
        }
    }
}

/// Exact integer 4x4 inverse DCT residual add-and-clamp (RFC 6386 Section 14.3).
pub(crate) fn idct4x4_add(input: &[i16; 16], dst: &mut [u8], offset: usize, stride: usize) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let i0 = i32::from(input[i]);
        let i4 = i32::from(input[i + 4]);
        let i8 = i32::from(input[i + 8]);
        let i12 = i32::from(input[i + 12]);
        let a1 = i0 + i8;
        let b1 = i0 - i8;
        let c1 = ((i4 * C2) >> 16) - (i12 + ((i12 * C1) >> 16));
        let d1 = (i4 + ((i4 * C1) >> 16)) + ((i12 * C2) >> 16);
        tmp[i] = a1 + d1;
        tmp[i + 4] = b1 + c1;
        tmp[i + 8] = b1 - c1;
        tmp[i + 12] = a1 - d1;
    }
    let c1_64 = i64::from(C1);
    let c2_64 = i64::from(C2);
    for r in 0..4 {
        let base = r * 4;
        let t0 = i64::from(tmp[base]);
        let t1 = i64::from(tmp[base + 1]);
        let t2 = i64::from(tmp[base + 2]);
        let t3 = i64::from(tmp[base + 3]);
        let a1 = t0 + t2;
        let b1 = t0 - t2;
        let c1 = ((t1 * c2_64) >> 16) - (t3 + ((t3 * c1_64) >> 16));
        let d1 = (t1 + ((t1 * c1_64) >> 16)) + ((t3 * c2_64) >> 16);
        let row = offset + r * stride;
        dst[row] = (i64::from(dst[row]) + ((a1 + d1 + 4) >> 3)).clamp(0, 255) as u8;
        dst[row + 1] = (i64::from(dst[row + 1]) + ((b1 + c1 + 4) >> 3)).clamp(0, 255) as u8;
        dst[row + 2] = (i64::from(dst[row + 2]) + ((b1 - c1 + 4) >> 3)).clamp(0, 255) as u8;
        dst[row + 3] = (i64::from(dst[row + 3]) + ((a1 - d1 + 4) >> 3)).clamp(0, 255) as u8;
    }
}

/// Limited-range ITU-R BT.601 YUV420 to `RGB8` (`N = 3`) or opaque `RGBA8` (`N = 4`).
pub(crate) fn yuv420_to_rgb<const N: usize>(
    width: usize,
    height: usize,
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    y_stride: usize,
    uv_stride: usize,
    dst: &mut [u8],
) {
    for y in 0..height {
        let y_row = (y + 1) * y_stride + 1;
        let uv_row = ((y >> 1) + 1) * uv_stride + 1;
        let out_row = y * width * N;
        for x in 0..width {
            let luma = (i32::from(y_plane[y_row + x]) - 16) * 19077;
            let u = i32::from(u_plane[uv_row + (x >> 1)]) - 128;
            let v = i32::from(v_plane[uv_row + (x >> 1)]) - 128;
            let r = ((luma + 26149 * v + 8192) >> 14).clamp(0, 255) as u8;
            let g = ((luma - 6419 * u - 13320 * v + 8192) >> 14).clamp(0, 255) as u8;
            let b = ((luma + 33050 * u + 8192) >> 14).clamp(0, 255) as u8;
            let o = out_row + x * N;
            dst[o] = r;
            dst[o + 1] = g;
            dst[o + 2] = b;
            if N == 4 {
                dst[o + 3] = 255;
            }
        }
    }
}
