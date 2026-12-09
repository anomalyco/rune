//! Pure-Rust NV12/P010/BGRA/Rgba16Float to upright sRGB RGBA8 conversion for video thumbnails.
//!
//! Colour equations (8-bit NV12 and 10-bit left-aligned P010 limited/full range,
//! BT.601/BT.709/BT.2020 NCL matrix, sRGB/BT.709/Linear/PQ/HLG transfer, sRGB/Display P3/BT.2020
//! gamut) match `native_surface::nv12_reference` / `p010_reference` (with PQ and HLG tone-mapped
//! to SDR via ITU-R BT.2390 at `DEFAULT_HDR_PEAK_NITS`, matching `video.wgsl` on SDR targets).

use crate::native_surface::{
    ByteFrame, ColorGamut, DEFAULT_HDR_PEAK_NITS, Format, Orient, Transfer, gamut_to_linear_srgb,
    hlg_to_linear_edr_rgb, matrix_kr_kb, tone_map_bt2390,
};
use std::sync::LazyLock;

const LUT_STEPS: usize = 4096;

/// Precomputed BT.709 optical transfer -> sRGB 8-bit encoding LUT (matches `video.wgsl`).
static BT709_TO_SRGB: LazyLock<[u8; LUT_STEPS + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let x = i as f32 / LUT_STEPS as f32;
        let linear = crate::native_surface::linear(x, Transfer::Bt709);
        let srgb = rune_core::color::srgb_encode(linear.clamp(0.0, 1.0));
        (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
    })
});

#[inline]
fn f16_to_f32(h: u16) -> f32 {
    let h = u32::from(h);
    let sign = (h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let bits = if exp == 0 {
        sign | (mant as f32 * (1.0 / 16_777_216.0)).to_bits()
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13) | if mant != 0 { 0x0040_0000 } else { 0 }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[inline]
fn encode_channel(v: f32, transfer: Transfer, lut: &[u8; LUT_STEPS + 1]) -> u8 {
    let x = v.clamp(0.0, 1.0);
    match transfer {
        Transfer::Srgb => (x * 255.0).round() as u8,
        Transfer::Bt709 => lut[(x * LUT_STEPS as f32).round() as usize],
        Transfer::Linear => (rune_core::color::srgb_encode(x).clamp(0.0, 1.0) * 255.0).round() as u8,
        Transfer::Pq | Transfer::Hlg => {
            let lin = crate::native_surface::linear(x, transfer);
            let mapped = tone_map_bt2390([lin; 3], DEFAULT_HDR_PEAK_NITS, 1.0)[0];
            (rune_core::color::srgb_encode(mapped.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8
        }
    }
}

#[inline]
fn encode_rgb(rgb: [f32; 3], transfer: Transfer, gamut: ColorGamut, lut: &[u8; LUT_STEPS + 1]) -> [u8; 3] {
    if matches!(transfer, Transfer::Pq | Transfer::Hlg) {
        let clamped = rgb.map(|c| c.clamp(0.0, 1.0));
        let lin = match transfer {
            Transfer::Pq => clamped.map(|c| crate::native_surface::linear(c, Transfer::Pq)),
            Transfer::Hlg => hlg_to_linear_edr_rgb(clamped, gamut),
            _ => unreachable!(),
        };
        let mapped = tone_map_bt2390(lin, DEFAULT_HDR_PEAK_NITS, 1.0);
        let srgb_lin = gamut_to_linear_srgb(mapped, gamut);
        return srgb_lin
            .map(|c| (rune_core::color::srgb_encode(c.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    if gamut == ColorGamut::Srgb {
        return [
            encode_channel(rgb[0], transfer, lut),
            encode_channel(rgb[1], transfer, lut),
            encode_channel(rgb[2], transfer, lut),
        ];
    }
    let lin = if transfer == Transfer::Linear {
        rgb
    } else {
        rgb.map(|c| crate::native_surface::linear(c.clamp(0.0, 1.0), transfer))
    };
    let srgb_lin = gamut_to_linear_srgb(lin, gamut);
    srgb_lin.map(|c| (rune_core::color::srgb_encode(c.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8)
}

#[inline]
fn source_coord(orient: Orient, bw: usize, bh: usize, x: usize, y: usize) -> (usize, usize) {
    let [m0, m1, m2, m3] = orient.0;
    let sx = match (m0, m1) {
        (1, 0) => x,
        (-1, 0) => bw - 1 - x,
        (0, 1) => y,
        (0, -1) => bw - 1 - y,
        _ => x.min(bw - 1),
    };
    let sy = match (m2, m3) {
        (1, 0) => x,
        (-1, 0) => bh - 1 - x,
        (0, 1) => y,
        (0, -1) => bh - 1 - y,
        _ => y.min(bh - 1),
    };
    (sx, sy)
}

/// Converts `frame` (NV12/P010 limited/full, BGRA, or Rgba16Float) into upright opaque sRGB RGBA8,
/// applying `orient` (quarter-turns and flips) in one pass.
pub(crate) fn byte_frame_to_rgba(frame: &ByteFrame, orient: Orient) -> Result<(u32, u32, Vec<u8>), String> {
    if frame.width == 0 || frame.height == 0 {
        return Err("decoded an empty frame".into());
    }
    let bw = frame.width as usize;
    let bh = frame.height as usize;
    let [uw_u32, uh_u32] = orient.upright([frame.width, frame.height]);
    let (uw, uh) = (uw_u32 as usize, uh_u32 as usize);
    let transfer = frame.color.transfer;
    let gamut = frame.color.gamut;
    let lut = &*BT709_TO_SRGB;

    match frame.format {
        Format::Nv12Video | Format::Nv12Full => {
            let luma = &frame.planes[0];
            let chroma = &frame.planes[1];
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w * 2;
            if luma.len() < bw.saturating_mul(bh) || chroma.len() < chroma_stride.saturating_mul(chroma_h) {
                return Err("decoded NV12 buffer is truncated".into());
            }
            let limited = frame.format == Format::Nv12Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);

            let mut out = vec![0u8; uw * uh * 4];
            for y in 0..uh {
                let row_off = y * uw * 4;
                for x in 0..uw {
                    let (sx, sy) = source_coord(orient, bw, bh, x, y);
                    let mut yv = luma[sy * bw + sx] as f32 / 255.0;
                    let ci = (sy / 2) * chroma_stride + (sx / 2) * 2;
                    let mut cb = chroma[ci] as f32 / 255.0 - 128.0 / 255.0;
                    let mut cr = chroma[ci + 1] as f32 / 255.0 - 128.0 / 255.0;
                    if limited {
                        yv = (yv - 16.0 / 255.0) * (255.0 / 219.0);
                        cb *= 255.0 / 224.0;
                        cr *= 255.0 / 224.0;
                    }
                    let r = yv + r_cr * cr;
                    let b = yv + b_cb * cb;
                    let g = (yv - kr * r - kb * b) / kg;
                    let rgb = encode_rgb([r, g, b], transfer, gamut, lut);
                    let dst = row_off + x * 4;
                    out[dst..dst + 3].copy_from_slice(&rgb);
                    out[dst + 3] = 255;
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::P010Video | Format::P010Full => {
            let luma = &frame.planes[0];
            let chroma = &frame.planes[1];
            let luma_stride = bw.saturating_mul(2);
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w.saturating_mul(4);
            if luma.len() < luma_stride.saturating_mul(bh) || chroma.len() < chroma_stride.saturating_mul(chroma_h) {
                return Err("decoded P010 buffer is truncated".into());
            }
            let limited = frame.format == Format::P010Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);

            let mut out = vec![0u8; uw * uh * 4];
            for y in 0..uh {
                let row_off = y * uw * 4;
                for x in 0..uw {
                    let (sx, sy) = source_coord(orient, bw, bh, x, y);
                    let yi = sy * luma_stride + sx * 2;
                    let y_raw = u16::from_le_bytes([luma[yi], luma[yi + 1]]) as f32;
                    let ci = (sy / 2) * chroma_stride + (sx / 2) * 4;
                    let cb_raw = u16::from_le_bytes([chroma[ci], chroma[ci + 1]]) as f32;
                    let cr_raw = u16::from_le_bytes([chroma[ci + 2], chroma[ci + 3]]) as f32;
                    let (yv, cb, cr) = if limited {
                        ((y_raw - 4096.0) / 56_064.0, (cb_raw - 32_768.0) / 57_344.0, (cr_raw - 32_768.0) / 57_344.0)
                    } else {
                        (y_raw / 65_472.0, (cb_raw - 32_768.0) / 65_472.0, (cr_raw - 32_768.0) / 65_472.0)
                    };
                    let r = yv + r_cr * cr;
                    let b = yv + b_cb * cb;
                    let g = (yv - kr * r - kb * b) / kg;
                    let rgb = encode_rgb([r, g, b], transfer, gamut, lut);
                    let dst = row_off + x * 4;
                    out[dst..dst + 3].copy_from_slice(&rgb);
                    out[dst + 3] = 255;
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::Bgra => {
            let src = &frame.planes[0];
            if src.len() < bw.saturating_mul(bh).saturating_mul(4) {
                return Err("decoded BGRA buffer is truncated".into());
            }
            let mut out = vec![0u8; uw * uh * 4];
            for y in 0..uh {
                let row_off = y * uw * 4;
                for x in 0..uw {
                    let (sx, sy) = source_coord(orient, bw, bh, x, y);
                    let si = (sy * bw + sx) * 4;
                    let dst = row_off + x * 4;
                    if transfer == Transfer::Srgb && gamut == ColorGamut::Srgb {
                        out[dst] = src[si + 2];
                        out[dst + 1] = src[si + 1];
                        out[dst + 2] = src[si];
                        out[dst + 3] = 255;
                    } else {
                        let rgb = encode_rgb(
                            [src[si + 2] as f32 / 255.0, src[si + 1] as f32 / 255.0, src[si] as f32 / 255.0],
                            transfer,
                            gamut,
                            lut,
                        );
                        out[dst..dst + 3].copy_from_slice(&rgb);
                        out[dst + 3] = 255;
                    }
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::Rgba16Float => {
            let src = &frame.planes[0];
            if src.len() < bw.saturating_mul(bh).saturating_mul(8) {
                return Err("decoded Rgba16Float buffer is truncated".into());
            }
            let mut out = vec![0u8; uw * uh * 4];
            for y in 0..uh {
                let row_off = y * uw * 4;
                for x in 0..uw {
                    let (sx, sy) = source_coord(orient, bw, bh, x, y);
                    let si = (sy * bw + sx) * 8;
                    let dst = row_off + x * 4;
                    let r = f16_to_f32(u16::from_le_bytes([src[si], src[si + 1]]));
                    let g = f16_to_f32(u16::from_le_bytes([src[si + 2], src[si + 3]]));
                    let b = f16_to_f32(u16::from_le_bytes([src[si + 4], src[si + 5]]));
                    let rgb = encode_rgb([r, g, b], transfer, gamut, lut);
                    out[dst..dst + 3].copy_from_slice(&rgb);
                    out[dst + 3] = 255;
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
    }
}
