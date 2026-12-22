//! Hoisted planar channel gather helpers mapping decoded OpenEXR scanline or tile planes into
//! interleaved RGBA (`f32` / `u16`) and RGB (`f32`) output spans.
//!
//! All `Option`, `PixelType`, and channel-offset checks are resolved once per span outside the `x`
//! loop, and `parse_chlist` guarantees `x_sampling == 1` and `y_sampling == 1` for every channel.

use alloc::vec::Vec;

use crate::decode::{ChannelPlan, ColorMapping};
use crate::f16::{F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use crate::types::PixelType;

#[inline(always)]
fn load_f16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

#[inline(always)]
fn load_f32(bytes: &[u8]) -> f32 {
    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline(always)]
fn load_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline(always)]
fn plane_slice(line: &[u8], plan: ChannelPlan, start_x: usize, count: usize) -> &[u8] {
    let elem = plan.pixel_type.byte_size();
    let start = plan.byte_offset + start_x * elem;
    &line[start..start + count * elem]
}

fn scatter_channel_f32<const STRIDE: usize>(
    dst: &mut [f32],
    lane: usize,
    line: &[u8],
    plan: Option<ChannelPlan>,
    start_x: usize,
    default: f32,
) {
    let Some(plan) = plan else {
        for px in dst.chunks_exact_mut(STRIDE) {
            px[lane] = default;
        }
        return;
    };
    let src = plane_slice(line, plan, start_x, dst.len() / STRIDE);
    match plan.pixel_type {
        PixelType::Half => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(2)) {
                px[lane] = f16_to_f32(load_f16(c));
            }
        }
        PixelType::Float => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(4)) {
                px[lane] = load_f32(c);
            }
        }
        PixelType::Uint => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(4)) {
                px[lane] = load_u32(c) as f32;
            }
        }
    }
}

fn scatter_luma_f32<const STRIDE: usize>(
    dst: &mut [f32],
    line: &[u8],
    y: ChannelPlan,
    start_x: usize,
) {
    let src = plane_slice(line, y, start_x, dst.len() / STRIDE);
    match y.pixel_type {
        PixelType::Half => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(2)) {
                let v = f16_to_f32(load_f16(c));
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
        }
        PixelType::Float => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(4)) {
                let v = load_f32(c);
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
        }
        PixelType::Uint => {
            for (px, c) in dst.chunks_exact_mut(STRIDE).zip(src.chunks_exact(4)) {
                let v = load_u32(c) as f32;
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
        }
    }
}

fn scatter_channel_f16(
    dst: &mut [u16],
    lane: usize,
    line: &[u8],
    plan: Option<ChannelPlan>,
    start_x: usize,
    default: u16,
) {
    let Some(plan) = plan else {
        for px in dst.chunks_exact_mut(4) {
            px[lane] = default;
        }
        return;
    };
    let src = plane_slice(line, plan, start_x, dst.len() / 4);
    match plan.pixel_type {
        PixelType::Half => {
            for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                px[lane] = load_f16(c);
            }
        }
        PixelType::Float => {
            for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                px[lane] = f32_to_f16(load_f32(c));
            }
        }
        PixelType::Uint => {
            for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                px[lane] = f32_to_f16(load_u32(c) as f32);
            }
        }
    }
}

/// Gathers `dst.len() / 4` pixels starting at `start_x` in `line` into interleaved RGBA `f32`.
pub(crate) fn write_rgba_f32(dst: &mut [f32], line: &[u8], mapping: ColorMapping, start_x: usize) {
    let count = dst.len() / 4;
    match mapping {
        ColorMapping::Rgba { r, g, b, a } => match (r, g, b, a) {
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(ap @ ChannelPlan { pixel_type: PixelType::Half, .. }),
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                let als = plane_slice(line, ap, start_x, count);
                for ((((px, rc), gc), bc), ac) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(2))
                    .zip(gs.chunks_exact(2))
                    .zip(bs.chunks_exact(2))
                    .zip(als.chunks_exact(2))
                {
                    px[0] = f16_to_f32(load_f16(rc));
                    px[1] = f16_to_f32(load_f16(gc));
                    px[2] = f16_to_f32(load_f16(bc));
                    px[3] = f16_to_f32(load_f16(ac));
                }
            }
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                None,
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                for (((px, rc), gc), bc) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(2))
                    .zip(gs.chunks_exact(2))
                    .zip(bs.chunks_exact(2))
                {
                    px[0] = f16_to_f32(load_f16(rc));
                    px[1] = f16_to_f32(load_f16(gc));
                    px[2] = f16_to_f32(load_f16(bc));
                    px[3] = 1.0;
                }
            }
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(ap @ ChannelPlan { pixel_type: PixelType::Float, .. }),
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                let als = plane_slice(line, ap, start_x, count);
                for ((((px, rc), gc), bc), ac) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(4))
                    .zip(gs.chunks_exact(4))
                    .zip(bs.chunks_exact(4))
                    .zip(als.chunks_exact(4))
                {
                    px[0] = load_f32(rc);
                    px[1] = load_f32(gc);
                    px[2] = load_f32(bc);
                    px[3] = load_f32(ac);
                }
            }
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                None,
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                for (((px, rc), gc), bc) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(4))
                    .zip(gs.chunks_exact(4))
                    .zip(bs.chunks_exact(4))
                {
                    px[0] = load_f32(rc);
                    px[1] = load_f32(gc);
                    px[2] = load_f32(bc);
                    px[3] = 1.0;
                }
            }
            _ => {
                scatter_channel_f32::<4>(dst, 0, line, r, start_x, 0.0);
                scatter_channel_f32::<4>(dst, 1, line, g, start_x, 0.0);
                scatter_channel_f32::<4>(dst, 2, line, b, start_x, 0.0);
                scatter_channel_f32::<4>(dst, 3, line, a, start_x, 1.0);
            }
        },
        ColorMapping::Luma { y, a } => {
            scatter_luma_f32::<4>(dst, line, y, start_x);
            scatter_channel_f32::<4>(dst, 3, line, a, start_x, 1.0);
        }
    }
}

/// Gathers `dst.len() / 3` pixels starting at `start_x` in `line` into interleaved RGB `f32`.
pub(crate) fn write_rgb_f32(dst: &mut [f32], line: &[u8], mapping: ColorMapping, start_x: usize) {
    let count = dst.len() / 3;
    match mapping {
        ColorMapping::Rgba { r, g, b, .. } => match (r, g, b) {
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                for (((px, rc), gc), bc) in dst
                    .chunks_exact_mut(3)
                    .zip(rs.chunks_exact(2))
                    .zip(gs.chunks_exact(2))
                    .zip(bs.chunks_exact(2))
                {
                    px[0] = f16_to_f32(load_f16(rc));
                    px[1] = f16_to_f32(load_f16(gc));
                    px[2] = f16_to_f32(load_f16(bc));
                }
            }
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Float, .. }),
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                for (((px, rc), gc), bc) in dst
                    .chunks_exact_mut(3)
                    .zip(rs.chunks_exact(4))
                    .zip(gs.chunks_exact(4))
                    .zip(bs.chunks_exact(4))
                {
                    px[0] = load_f32(rc);
                    px[1] = load_f32(gc);
                    px[2] = load_f32(bc);
                }
            }
            _ => {
                scatter_channel_f32::<3>(dst, 0, line, r, start_x, 0.0);
                scatter_channel_f32::<3>(dst, 1, line, g, start_x, 0.0);
                scatter_channel_f32::<3>(dst, 2, line, b, start_x, 0.0);
            }
        },
        ColorMapping::Luma { y, .. } => {
            scatter_luma_f32::<3>(dst, line, y, start_x);
        }
    }
}

/// Gathers `dst.len() / 4` pixels starting at `start_x` in `line` into interleaved RGBA `f16` bits.
pub(crate) fn write_rgba_f16(dst: &mut [u16], line: &[u8], mapping: ColorMapping, start_x: usize) {
    let count = dst.len() / 4;
    match mapping {
        ColorMapping::Rgba { r, g, b, a } => match (r, g, b, a) {
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(ap @ ChannelPlan { pixel_type: PixelType::Half, .. }),
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                let als = plane_slice(line, ap, start_x, count);
                for ((((px, rc), gc), bc), ac) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(2))
                    .zip(gs.chunks_exact(2))
                    .zip(bs.chunks_exact(2))
                    .zip(als.chunks_exact(2))
                {
                    px[0] = load_f16(rc);
                    px[1] = load_f16(gc);
                    px[2] = load_f16(bc);
                    px[3] = load_f16(ac);
                }
            }
            (
                Some(rp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(gp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                Some(bp @ ChannelPlan { pixel_type: PixelType::Half, .. }),
                None,
            ) => {
                let rs = plane_slice(line, rp, start_x, count);
                let gs = plane_slice(line, gp, start_x, count);
                let bs = plane_slice(line, bp, start_x, count);
                for (((px, rc), gc), bc) in dst
                    .chunks_exact_mut(4)
                    .zip(rs.chunks_exact(2))
                    .zip(gs.chunks_exact(2))
                    .zip(bs.chunks_exact(2))
                {
                    px[0] = load_f16(rc);
                    px[1] = load_f16(gc);
                    px[2] = load_f16(bc);
                    px[3] = F16_ONE;
                }
            }
            _ => {
                scatter_channel_f16(dst, 0, line, r, start_x, F16_ZERO);
                scatter_channel_f16(dst, 1, line, g, start_x, F16_ZERO);
                scatter_channel_f16(dst, 2, line, b, start_x, F16_ZERO);
                scatter_channel_f16(dst, 3, line, a, start_x, F16_ONE);
            }
        },
        ColorMapping::Luma { y, a } => {
            let src = plane_slice(line, y, start_x, count);
            match y.pixel_type {
                PixelType::Half => {
                    for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                        let v = load_f16(c);
                        px[0] = v;
                        px[1] = v;
                        px[2] = v;
                    }
                }
                PixelType::Float => {
                    for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        let v = f32_to_f16(load_f32(c));
                        px[0] = v;
                        px[1] = v;
                        px[2] = v;
                    }
                }
                PixelType::Uint => {
                    for (px, c) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        let v = f32_to_f16(load_u32(c) as f32);
                        px[0] = v;
                        px[1] = v;
                        px[2] = v;
                    }
                }
            }
            scatter_channel_f16(dst, 3, line, a, start_x, F16_ONE);
        }
    }
}

/// Pixels gathered per L1-resident stack tile when streaming directly into an output `Vec`.
const TILE_PIXELS: usize = 256;

/// Streams `count` pixels starting at `start_x` in `line` into `dst` as interleaved RGBA `f32`
/// through a `4 KiB` L1-resident stack tile, avoiding a full-row pre-zero pass on `dst`.
///
/// Caller must reserve at least `count * 4` spare elements in `dst` to prevent reallocation.
pub(crate) fn append_rgba_f32(
    dst: &mut Vec<f32>,
    line: &[u8],
    mapping: ColorMapping,
    start_x: usize,
    count: usize,
) {
    if count == 0 {
        return;
    }
    debug_assert!(count.checked_mul(4).is_some_and(|n| dst.capacity() - dst.len() >= n));
    let mut tile = [0.0f32; TILE_PIXELS * 4];
    let mut done = 0usize;
    while done < count {
        let chunk = (count - done).min(TILE_PIXELS);
        let buf = &mut tile[..chunk * 4];
        write_rgba_f32(buf, line, mapping, start_x + done);
        dst.extend_from_slice(buf);
        done += chunk;
    }
}

/// Streams `count` pixels starting at `start_x` in `line` into `dst` as interleaved RGB `f32`
/// through a `3 KiB` L1-resident stack tile, avoiding a full-row pre-zero pass on `dst`.
///
/// Caller must reserve at least `count * 3` spare elements in `dst` to prevent reallocation.
pub(crate) fn append_rgb_f32(
    dst: &mut Vec<f32>,
    line: &[u8],
    mapping: ColorMapping,
    start_x: usize,
    count: usize,
) {
    if count == 0 {
        return;
    }
    debug_assert!(count.checked_mul(3).is_some_and(|n| dst.capacity() - dst.len() >= n));
    let mut tile = [0.0f32; TILE_PIXELS * 3];
    let mut done = 0usize;
    while done < count {
        let chunk = (count - done).min(TILE_PIXELS);
        let buf = &mut tile[..chunk * 3];
        write_rgb_f32(buf, line, mapping, start_x + done);
        dst.extend_from_slice(buf);
        done += chunk;
    }
}

/// Streams `count` pixels starting at `start_x` in `line` into `dst` as interleaved RGBA `f16`
/// bits through a `2 KiB` L1-resident stack tile, avoiding a full-row pre-zero pass on `dst`.
///
/// Caller must reserve at least `count * 4` spare elements in `dst` to prevent reallocation.
pub(crate) fn append_rgba_f16(
    dst: &mut Vec<u16>,
    line: &[u8],
    mapping: ColorMapping,
    start_x: usize,
    count: usize,
) {
    if count == 0 {
        return;
    }
    debug_assert!(count.checked_mul(4).is_some_and(|n| dst.capacity() - dst.len() >= n));
    let mut tile = [F16_ZERO; TILE_PIXELS * 4];
    let mut done = 0usize;
    while done < count {
        let chunk = (count - done).min(TILE_PIXELS);
        let buf = &mut tile[..chunk * 4];
        write_rgba_f16(buf, line, mapping, start_x + done);
        dst.extend_from_slice(buf);
        done += chunk;
    }
}
