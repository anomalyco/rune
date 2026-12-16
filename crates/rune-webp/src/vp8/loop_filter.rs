//! RFC 6386 Section 15 normal and simple in-loop deblocking filters (keyframes).

/// Loop-filter header parameters parsed from VP8 partition 0.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LoopFilterHeader {
    pub(crate) simple: bool,
    pub(crate) level: u8,
    pub(crate) sharpness: u8,
    pub(crate) delta_enabled: bool,
    pub(crate) ref_deltas: [i8; 4],
    pub(crate) mode_deltas: [i8; 4],
}

/// Packed per-macroblock loop-filter metadata (`level` in `0..=63`, bit 6 = `filter_inner`).
#[inline]
pub(crate) const fn pack_mb_lf(level: u8, filter_inner: bool) -> u8 {
    (level & 0x3f) | ((filter_inner as u8) << 6)
}

#[inline]
const fn clamp_i8(v: i32) -> i32 {
    if v < -128 {
        -128
    } else if v > 127 {
        127
    } else {
        v
    }
}

#[inline]
const fn s2u(v: i32) -> u8 {
    (clamp_i8(v) + 128) as u8
}

#[inline]
const fn u2s(v: u8) -> i32 {
    (v as i32) - 128
}

#[inline]
fn common_adjust(use_outer_taps: bool, p1: u8, p0: &mut u8, q0: &mut u8, q1: u8) -> i32 {
    let sp1 = u2s(p1);
    let sp0 = u2s(*p0);
    let sq0 = u2s(*q0);
    let sq1 = u2s(q1);
    let outer = if use_outer_taps { clamp_i8(sp1 - sq1) } else { 0 };
    let a = clamp_i8(outer + 3 * (sq0 - sp0));
    let b = clamp_i8(a + 3) >> 3;
    let a = clamp_i8(a + 4) >> 3;
    *q0 = s2u(sq0 - a);
    *p0 = s2u(sp0 + b);
    a
}

#[inline]
fn filter_yes(il: i32, el: i32, p3: i32, p2: i32, p1: i32, p0: i32, q0: i32, q1: i32, q2: i32, q3: i32) -> bool {
    (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= el
        && (p3 - p2).abs() <= il
        && (p2 - p1).abs() <= il
        && (p1 - p0).abs() <= il
        && (q3 - q2).abs() <= il
        && (q2 - q1).abs() <= il
        && (q1 - q0).abs() <= il
}

#[inline]
fn filter_mb_segment(plane: &mut [u8], base: usize, step: usize, il: i32, el: i32, hev_t: i32) {
    let i_p3 = base - 4 * step;
    let i_p2 = base - 3 * step;
    let i_p1 = base - 2 * step;
    let i_p0 = base - step;
    let i_q0 = base;
    let i_q1 = base + step;
    let i_q2 = base + 2 * step;
    let i_q3 = base + 3 * step;

    let p3 = u2s(plane[i_p3]);
    let p2 = u2s(plane[i_p2]);
    let p1 = u2s(plane[i_p1]);
    let p0 = u2s(plane[i_p0]);
    let q0 = u2s(plane[i_q0]);
    let q1 = u2s(plane[i_q1]);
    let q2 = u2s(plane[i_q2]);
    let q3 = u2s(plane[i_q3]);

    if !filter_yes(il, el, p3, p2, p1, p0, q0, q1, q2, q3) {
        return;
    }
    if (p1 - p0).abs() > hev_t || (q1 - q0).abs() > hev_t {
        let mut up0 = plane[i_p0];
        let mut uq0 = plane[i_q0];
        common_adjust(true, plane[i_p1], &mut up0, &mut uq0, plane[i_q1]);
        plane[i_p0] = up0;
        plane[i_q0] = uq0;
    } else {
        let w = clamp_i8(clamp_i8(p1 - q1) + 3 * (q0 - p0));
        let a0 = clamp_i8((27 * w + 63) >> 7);
        let a1 = clamp_i8((18 * w + 63) >> 7);
        let a2 = clamp_i8((9 * w + 63) >> 7);
        plane[i_q0] = s2u(q0 - a0);
        plane[i_p0] = s2u(p0 + a0);
        plane[i_q1] = s2u(q1 - a1);
        plane[i_p1] = s2u(p1 + a1);
        plane[i_q2] = s2u(q2 - a2);
        plane[i_p2] = s2u(p2 + a2);
    }
}

#[inline]
fn filter_sb_segment(plane: &mut [u8], base: usize, step: usize, il: i32, el: i32, hev_t: i32) {
    let i_p3 = base - 4 * step;
    let i_p2 = base - 3 * step;
    let i_p1 = base - 2 * step;
    let i_p0 = base - step;
    let i_q0 = base;
    let i_q1 = base + step;
    let i_q2 = base + 2 * step;
    let i_q3 = base + 3 * step;

    let p3 = u2s(plane[i_p3]);
    let p2 = u2s(plane[i_p2]);
    let p1 = u2s(plane[i_p1]);
    let p0 = u2s(plane[i_p0]);
    let q0 = u2s(plane[i_q0]);
    let q1 = u2s(plane[i_q1]);
    let q2 = u2s(plane[i_q2]);
    let q3 = u2s(plane[i_q3]);

    if !filter_yes(il, el, p3, p2, p1, p0, q0, q1, q2, q3) {
        return;
    }
    let hv = (p1 - p0).abs() > hev_t || (q1 - q0).abs() > hev_t;
    let mut up0 = plane[i_p0];
    let mut uq0 = plane[i_q0];
    let a = (common_adjust(hv, plane[i_p1], &mut up0, &mut uq0, plane[i_q1]) + 1) >> 1;
    plane[i_p0] = up0;
    plane[i_q0] = uq0;
    if !hv {
        plane[i_q1] = s2u(q1 - a);
        plane[i_p1] = s2u(p1 + a);
    }
}

#[inline]
fn filter_simple_segment(plane: &mut [u8], base: usize, step: usize, limit: i32) {
    let i_p1 = base - 2 * step;
    let i_p0 = base - step;
    let i_q0 = base;
    let i_q1 = base + step;
    let p0 = i32::from(plane[i_p0]);
    let q0 = i32::from(plane[i_q0]);
    let p1 = i32::from(plane[i_p1]);
    let q1 = i32::from(plane[i_q1]);
    if (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= limit {
        let mut up0 = plane[i_p0];
        let mut uq0 = plane[i_q0];
        common_adjust(true, plane[i_p1], &mut up0, &mut uq0, plane[i_q1]);
        plane[i_p0] = up0;
        plane[i_q0] = uq0;
    }
}

/// Applies the RFC 6386 keyframe loop filter in place across the reconstructed Y, U, and V planes.
pub(crate) fn apply_loop_filter(
    hdr: &LoopFilterHeader,
    mb_lf: &[u8],
    mb_w: usize,
    mb_h: usize,
    y_plane: &mut [u8],
    y_stride: usize,
    u_plane: &mut [u8],
    v_plane: &mut [u8],
    uv_stride: usize,
) {
    let sharp = i32::from(hdr.sharpness);
    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            let packed = mb_lf[mb_y * mb_w + mb_x];
            let lvl = i32::from(packed & 0x3f);
            if lvl == 0 {
                continue;
            }
            let filter_inner = (packed & 0x40) != 0;
            let mut il = lvl;
            if sharp > 0 {
                il >>= if sharp > 4 { 2 } else { 1 };
                il = il.min(9 - sharp);
            }
            il = il.max(1);
            let mb_lim = (lvl + 2) * 2 + il;
            let b_lim = lvl * 2 + il;

            let y_off = (mb_y * 16 + 1) * y_stride + (mb_x * 16 + 1);
            if hdr.simple {
                if mb_x > 0 {
                    for i in 0..16 {
                        filter_simple_segment(y_plane, y_off + i * y_stride, 1, mb_lim);
                    }
                }
                if filter_inner {
                    for edge in [4, 8, 12] {
                        for i in 0..16 {
                            filter_simple_segment(y_plane, y_off + edge + i * y_stride, 1, b_lim);
                        }
                    }
                }
                if mb_y > 0 {
                    for i in 0..16 {
                        filter_simple_segment(y_plane, y_off + i, y_stride, mb_lim);
                    }
                }
                if filter_inner {
                    for edge in [4, 8, 12] {
                        for i in 0..16 {
                            filter_simple_segment(y_plane, y_off + edge * y_stride + i, y_stride, b_lim);
                        }
                    }
                }
                continue;
            }

            let hev_t = if lvl >= 40 { 2 } else if lvl >= 15 { 1 } else { 0 };
            let uv_off = (mb_y * 8 + 1) * uv_stride + (mb_x * 8 + 1);

            if mb_x > 0 {
                for i in 0..16 {
                    filter_mb_segment(y_plane, y_off + i * y_stride, 1, il, mb_lim, hev_t);
                }
                for i in 0..8 {
                    filter_mb_segment(u_plane, uv_off + i * uv_stride, 1, il, mb_lim, hev_t);
                    filter_mb_segment(v_plane, uv_off + i * uv_stride, 1, il, mb_lim, hev_t);
                }
            }
            if filter_inner {
                for edge in [4, 8, 12] {
                    for i in 0..16 {
                        filter_sb_segment(y_plane, y_off + edge + i * y_stride, 1, il, b_lim, hev_t);
                    }
                }
                for i in 0..8 {
                    filter_sb_segment(u_plane, uv_off + 4 + i * uv_stride, 1, il, b_lim, hev_t);
                    filter_sb_segment(v_plane, uv_off + 4 + i * uv_stride, 1, il, b_lim, hev_t);
                }
            }
            if mb_y > 0 {
                for i in 0..16 {
                    filter_mb_segment(y_plane, y_off + i, y_stride, il, mb_lim, hev_t);
                }
                for i in 0..8 {
                    filter_mb_segment(u_plane, uv_off + i, uv_stride, il, mb_lim, hev_t);
                    filter_mb_segment(v_plane, uv_off + i, uv_stride, il, mb_lim, hev_t);
                }
            }
            if filter_inner {
                for edge in [4, 8, 12] {
                    for i in 0..16 {
                        filter_sb_segment(y_plane, y_off + edge * y_stride + i, y_stride, il, b_lim, hev_t);
                    }
                }
                for i in 0..8 {
                    filter_sb_segment(u_plane, uv_off + 4 * uv_stride + i, uv_stride, il, b_lim, hev_t);
                    filter_sb_segment(v_plane, uv_off + 4 * uv_stride + i, uv_stride, il, b_lim, hev_t);
                }
            }
        }
    }
}