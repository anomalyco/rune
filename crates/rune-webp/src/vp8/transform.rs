//! RFC 6386 Section 14 dequantization tables and exact integer inverse WHT / 4x4 DCT.

use alloc::vec::Vec;

const C1: i32 = 20091; // floor(65536 * (sqrt(2) * cos(pi / 8) - 1))
const C2: i32 = 35468; // floor(65536 * (sqrt(2) * sin(pi / 8)))

/// RFC 6386 Section 14.1 DC dequantization lookup table.
#[rustfmt::skip]
static DC_QLOOKUP: [i32; 128] = [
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
static AC_QLOOKUP: [i32; 128] = [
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

/// Stack-buffered row capacity for [`yuv420_to_rgb_vec`] (4 KiB per row; fits up to 1,024 `RGBA8`
/// or 1,365 `RGB8` pixels for paired `2x2` chroma sharing without extra heap allocations).
const YUV_STACK_ROW_BYTES: usize = 4096;
/// Fixed-point bias combining `8192` rounding and the `-16 * 19077` limited-range luma offset.
const YUV_BIAS: i32 = 8192 - 16 * 19077;

#[inline]
fn chroma_deltas(u: u8, v: u8) -> (i32, i32, i32) {
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    (YUV_BIAS + 26149 * v, YUV_BIAS - 6419 * u - 13320 * v, YUV_BIAS + 33050 * u)
}

#[inline]
fn write_yuv_pixel<const N: usize, const KEEP_ALPHA: bool>(
    out: &mut [u8],
    y: u8,
    r_v: i32,
    g_uv: i32,
    b_u: i32,
) {
    let luma = i32::from(y) * 19077;
    out[0] = ((luma + r_v) >> 14).clamp(0, 255) as u8;
    out[1] = ((luma + g_uv) >> 14).clamp(0, 255) as u8;
    out[2] = ((luma + b_u) >> 14).clamp(0, 255) as u8;
    if N == 4 && !KEEP_ALPHA {
        out[3] = 255;
    }
}

#[inline]
fn convert_yuv_row_pair<const N: usize, const KEEP_ALPHA: bool>(
    y0: &[u8],
    y1: &[u8],
    u_row: &[u8],
    v_row: &[u8],
    out0: &mut [u8],
    out1: &mut [u8],
) {
    let width = y0.len();
    let pair_cols = width >> 1;
    let pair_stride = N * 2;
    for ((((y0p, y1p), &u), &v), (o0, o1)) in y0
        .chunks_exact(2)
        .zip(y1.chunks_exact(2))
        .zip(u_row[..pair_cols].iter())
        .zip(v_row[..pair_cols].iter())
        .zip(out0.chunks_exact_mut(pair_stride).zip(out1.chunks_exact_mut(pair_stride)))
    {
        let (r_v, g_uv, b_u) = chroma_deltas(u, v);
        let (o0_l, o0_r) = o0.split_at_mut(N);
        let (o1_l, o1_r) = o1.split_at_mut(N);
        write_yuv_pixel::<N, KEEP_ALPHA>(o0_l, y0p[0], r_v, g_uv, b_u);
        write_yuv_pixel::<N, KEEP_ALPHA>(o0_r, y0p[1], r_v, g_uv, b_u);
        write_yuv_pixel::<N, KEEP_ALPHA>(o1_l, y1p[0], r_v, g_uv, b_u);
        write_yuv_pixel::<N, KEEP_ALPHA>(o1_r, y1p[1], r_v, g_uv, b_u);
    }
    if (width & 1) != 0 {
        let x = width - 1;
        let (r_v, g_uv, b_u) = chroma_deltas(u_row[pair_cols], v_row[pair_cols]);
        write_yuv_pixel::<N, KEEP_ALPHA>(&mut out0[x * N..], y0[x], r_v, g_uv, b_u);
        write_yuv_pixel::<N, KEEP_ALPHA>(&mut out1[x * N..], y1[x], r_v, g_uv, b_u);
    }
}

#[inline]
fn convert_yuv_row<const N: usize, const KEEP_ALPHA: bool>(
    y0: &[u8],
    u_row: &[u8],
    v_row: &[u8],
    out0: &mut [u8],
) {
    let width = y0.len();
    let pair_cols = width >> 1;
    let pair_stride = N * 2;
    for (((y0p, &u), &v), o0) in y0
        .chunks_exact(2)
        .zip(u_row[..pair_cols].iter())
        .zip(v_row[..pair_cols].iter())
        .zip(out0.chunks_exact_mut(pair_stride))
    {
        let (r_v, g_uv, b_u) = chroma_deltas(u, v);
        let (o0_l, o0_r) = o0.split_at_mut(N);
        write_yuv_pixel::<N, KEEP_ALPHA>(o0_l, y0p[0], r_v, g_uv, b_u);
        write_yuv_pixel::<N, KEEP_ALPHA>(o0_r, y0p[1], r_v, g_uv, b_u);
    }
    if (width & 1) != 0 {
        let x = width - 1;
        let (r_v, g_uv, b_u) = chroma_deltas(u_row[pair_cols], v_row[pair_cols]);
        write_yuv_pixel::<N, KEEP_ALPHA>(&mut out0[x * N..], y0[x], r_v, g_uv, b_u);
    }
}

#[inline]
fn push_yuv_row<const N: usize>(
    y_row: &[u8],
    u_row: &[u8],
    v_row: &[u8],
    scratch: &mut [u8; YUV_STACK_ROW_BYTES],
    dst: &mut Vec<u8>,
) {
    // Keep chunk pixel count even so every chunk starts on a chroma sample boundary.
    let chunk_pixels = (YUV_STACK_ROW_BYTES / N) & !1;
    for (idx, yc) in y_row.chunks(chunk_pixels).enumerate() {
        let uv_off = (idx * chunk_pixels) >> 1;
        let uv_len = yc.len().div_ceil(2);
        let out_len = yc.len() * N;
        convert_yuv_row::<N, false>(
            yc,
            &u_row[uv_off..uv_off + uv_len],
            &v_row[uv_off..uv_off + uv_len],
            &mut scratch[..out_len],
        );
        dst.extend_from_slice(&scratch[..out_len]);
    }
}

/// Borrowed padded YUV420 planes with a 1-pixel top/left prediction border (RFC 6386).
pub(crate) struct YuvPlanes<'a> {
    pub(crate) y: &'a [u8],
    pub(crate) u: &'a [u8],
    pub(crate) v: &'a [u8],
    pub(crate) y_stride: usize,
    pub(crate) uv_stride: usize,
}

/// Limited-range ITU-R BT.601 YUV420 to `RGB8` (`N = 3`) or `RGBA8` (`N = 4`).
///
/// When `KEEP_ALPHA` is `true` (and `N == 4`), leaves `dst[i * 4 + 3]` untouched so callers can
/// decode `ALPH` into the alpha lane in place before writing RGB; otherwise writes `255`.
/// Hoists chroma loads and fixed-point multiplies once per `2x2` pixel quad, matching
/// single-pixel rounding and clamping identically on even and odd dimensions.
pub(crate) fn yuv420_to_rgb_with_alpha<const N: usize, const KEEP_ALPHA: bool>(
    width: usize,
    height: usize,
    planes: YuvPlanes<'_>,
    dst: &mut [u8],
) {
    if width == 0 || height == 0 {
        return;
    }
    let row_bytes = width * N;
    let uv_width = width.div_ceil(2);
    let pair_rows = height >> 1;
    for py in 0..pair_rows {
        let y = py * 2;
        let y0 = &planes.y[(y + 1) * planes.y_stride + 1..][..width];
        let y1 = &planes.y[(y + 2) * planes.y_stride + 1..][..width];
        let uv_start = (py + 1) * planes.uv_stride + 1;
        let u_row = &planes.u[uv_start..uv_start + uv_width];
        let v_row = &planes.v[uv_start..uv_start + uv_width];
        let (out0, out1) =
            dst[y * row_bytes..y * row_bytes + row_bytes * 2].split_at_mut(row_bytes);
        convert_yuv_row_pair::<N, KEEP_ALPHA>(y0, y1, u_row, v_row, out0, out1);
    }
    if (height & 1) != 0 {
        let y = height - 1;
        let y0 = &planes.y[(y + 1) * planes.y_stride + 1..][..width];
        let uv_start = (pair_rows + 1) * planes.uv_stride + 1;
        let u_row = &planes.u[uv_start..uv_start + uv_width];
        let v_row = &planes.v[uv_start..uv_start + uv_width];
        let out0 = &mut dst[y * row_bytes..y * row_bytes + row_bytes];
        convert_yuv_row::<N, KEEP_ALPHA>(y0, u_row, v_row, out0);
    }
}

/// Limited-range ITU-R BT.601 YUV420 to `RGB8` (`N = 3`) or opaque `RGBA8` (`N = 4`).
#[inline]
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
    yuv420_to_rgb_with_alpha::<N, false>(
        width,
        height,
        YuvPlanes { y: y_plane, u: u_plane, v: v_plane, y_stride, uv_stride },
        dst,
    );
}

/// Appends converted limited-range BT.601 YUV420 pixels into a pre-reserved `dst` without
/// pre-zeroing the heap allocation.
pub(crate) fn yuv420_to_rgb_vec<const N: usize>(
    width: usize,
    height: usize,
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    y_stride: usize,
    uv_stride: usize,
    dst: &mut Vec<u8>,
) {
    if width == 0 || height == 0 {
        return;
    }
    let row_bytes = width * N;
    let uv_width = width.div_ceil(2);
    let pair_rows = height >> 1;
    let mut row0 = [0u8; YUV_STACK_ROW_BYTES];
    if row_bytes <= YUV_STACK_ROW_BYTES && pair_rows > 0 {
        let mut row1 = [0u8; YUV_STACK_ROW_BYTES];
        for py in 0..pair_rows {
            let y = py * 2;
            let y0 = &y_plane[(y + 1) * y_stride + 1..][..width];
            let y1 = &y_plane[(y + 2) * y_stride + 1..][..width];
            let uv_start = (py + 1) * uv_stride + 1;
            let u_row = &u_plane[uv_start..uv_start + uv_width];
            let v_row = &v_plane[uv_start..uv_start + uv_width];
            convert_yuv_row_pair::<N, false>(
                y0,
                y1,
                u_row,
                v_row,
                &mut row0[..row_bytes],
                &mut row1[..row_bytes],
            );
            dst.extend_from_slice(&row0[..row_bytes]);
            dst.extend_from_slice(&row1[..row_bytes]);
        }
    } else {
        for py in 0..pair_rows {
            let y = py * 2;
            let y0 = &y_plane[(y + 1) * y_stride + 1..][..width];
            let y1 = &y_plane[(y + 2) * y_stride + 1..][..width];
            let uv_start = (py + 1) * uv_stride + 1;
            let u_row = &u_plane[uv_start..uv_start + uv_width];
            let v_row = &v_plane[uv_start..uv_start + uv_width];
            push_yuv_row::<N>(y0, u_row, v_row, &mut row0, dst);
            push_yuv_row::<N>(y1, u_row, v_row, &mut row0, dst);
        }
    }
    if (height & 1) != 0 {
        let y = height - 1;
        let y0 = &y_plane[(y + 1) * y_stride + 1..][..width];
        let uv_start = (pair_rows + 1) * uv_stride + 1;
        let u_row = &u_plane[uv_start..uv_start + uv_width];
        let v_row = &v_plane[uv_start..uv_start + uv_width];
        push_yuv_row::<N>(y0, u_row, v_row, &mut row0, dst);
    }
}
