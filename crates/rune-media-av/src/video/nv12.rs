//! Pure-Rust NV12/P010/BGRA/Rgba16Float to upright sRGB RGBA8 conversion for video thumbnails.
//!
//! Colour equations (8-bit NV12 and 10-bit left-aligned P010 limited/full range,
//! BT.601/BT.709/BT.2020 NCL matrix, sRGB/BT.709/Linear/PQ/HLG transfer, sRGB/Display P3/BT.2020
//! gamut) match `native_surface::nv12_reference` / `p010_reference` (with PQ and HLG tone-mapped
//! to SDR via ITU-R BT.2390 at `DEFAULT_HDR_PEAK_NITS`, matching `video.wgsl` on SDR targets).

use crate::native_surface::{
    ByteFrame, ColorGamut, DEFAULT_HDR_PEAK_NITS, Format, Orient, Transfer, gamut_to_linear_srgb,
    hlg_to_linear_edr_rgb, matrix_kr_kb, tone_map_bt2390, validate_orient,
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
    sanitize_f16_decoded(f32::from_bits(bits))
}

#[inline]
fn clamp_unit(v: f32) -> f32 {
    if v.is_nan() || v <= 0.0 { 0.0 } else { v.min(1.0) }
}

#[inline]
fn sanitize_f16_decoded(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-65_504.0, 65_504.0) }
}

#[inline]
fn encode_channel(v: f32, transfer: Transfer, lut: &[u8; LUT_STEPS + 1]) -> u8 {
    let x = clamp_unit(v);
    match transfer {
        Transfer::Srgb => (x * 255.0).round() as u8,
        Transfer::Bt709 => lut[((x * LUT_STEPS as f32).round() as usize).min(LUT_STEPS)],
        Transfer::Linear => (clamp_unit(rune_core::color::srgb_encode(x)) * 255.0).round() as u8,
        Transfer::Pq | Transfer::Hlg => {
            let lin = crate::native_surface::linear(x, transfer);
            let mapped = tone_map_bt2390([lin; 3], DEFAULT_HDR_PEAK_NITS, 1.0)[0];
            (clamp_unit(rune_core::color::srgb_encode(clamp_unit(mapped))) * 255.0).round() as u8
        }
    }
}

#[inline]
fn encode_rgb(rgb: [f32; 3], transfer: Transfer, gamut: ColorGamut, lut: &[u8; LUT_STEPS + 1]) -> [u8; 3] {
    if matches!(transfer, Transfer::Pq | Transfer::Hlg) {
        let clamped = rgb.map(clamp_unit);
        let lin = match transfer {
            Transfer::Pq => clamped.map(|c| crate::native_surface::linear(c, Transfer::Pq)),
            Transfer::Hlg => hlg_to_linear_edr_rgb(clamped, gamut),
            _ => unreachable!(),
        };
        let mapped = tone_map_bt2390(lin, DEFAULT_HDR_PEAK_NITS, 1.0);
        let srgb_lin = gamut_to_linear_srgb(mapped, gamut);
        return srgb_lin
            .map(|c| (clamp_unit(rune_core::color::srgb_encode(clamp_unit(c))) * 255.0).round() as u8);
    }
    if gamut == ColorGamut::Srgb {
        return [
            encode_channel(rgb[0], transfer, lut),
            encode_channel(rgb[1], transfer, lut),
            encode_channel(rgb[2], transfer, lut),
        ];
    }
    let lin = if transfer == Transfer::Linear {
        rgb.map(sanitize_f16_decoded)
    } else {
        rgb.map(|c| crate::native_surface::linear(clamp_unit(c), transfer))
    };
    let srgb_lin = gamut_to_linear_srgb(lin, gamut);
    srgb_lin.map(|c| (clamp_unit(rune_core::color::srgb_encode(clamp_unit(c))) * 255.0).round() as u8)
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
    (sx.min(bw - 1), sy.min(bh - 1))
}

fn alloc_rgba_out(uw: usize, uh: usize) -> Result<Vec<u8>, String> {
    let len = uw
        .checked_mul(uh)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "decoded RGBA frame dimensions overflow".to_string())?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| "decoded RGBA frame allocation failed".to_string())?;
    out.resize(len, 0);
    Ok(out)
}

/// Converts `frame` (NV12/P010 limited/full, BGRA, or Rgba16Float) into upright opaque sRGB RGBA8,
/// applying `orient` (quarter-turns and flips) in one pass.
pub(crate) fn byte_frame_to_rgba(frame: &ByteFrame, orient: Orient) -> Result<(u32, u32, Vec<u8>), String> {
    validate_orient(orient)?;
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
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w.saturating_mul(2);
            let (Some(luma), Some(chroma)) = (
                frame.planes[0].get(..bw.saturating_mul(bh)),
                frame.planes[1].get(..chroma_stride.saturating_mul(chroma_h)),
            ) else {
                return Err("decoded NV12 buffer is truncated".into());
            };
            let limited = frame.format == Format::Nv12Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);
            let decode_chroma = |cb_u8: u8, cr_u8: u8| -> (f32, f32) {
                let mut cb = cb_u8 as f32 / 255.0 - 128.0 / 255.0;
                let mut cr = cr_u8 as f32 / 255.0 - 128.0 / 255.0;
                if limited {
                    cb *= 255.0 / 224.0;
                    cr *= 255.0 / 224.0;
                }
                (cb, cr)
            };
            let encode_ycbcr = |y_u8: u8, cb: f32, cr: f32| -> [u8; 4] {
                let mut yv = y_u8 as f32 / 255.0;
                if limited {
                    yv = (yv - 16.0 / 255.0) * (255.0 / 219.0);
                }
                let r = yv + r_cr * cr;
                let b = yv + b_cb * cb;
                let g = (yv - kr * r - kb * b) / kg;
                let [er, eg, eb] = encode_rgb([r, g, b], transfer, gamut, lut);
                [er, eg, eb, 255]
            };

            let chroma_pairs = chroma.as_chunks::<2>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                for (y, (luma_row, out_row)) in luma
                    .chunks_exact(bw)
                    .zip(out.chunks_exact_mut(bw * 4))
                    .enumerate()
                {
                    let chroma_row = &chroma_pairs[(y / 2) * chroma_w..(y / 2 + 1) * chroma_w];
                    for ((dst_pair, y_pair), &[cb_u8, cr_u8]) in out_row
                        .as_chunks_mut::<4>()
                        .0
                        .chunks_mut(2)
                        .zip(luma_row.chunks(2))
                        .zip(chroma_row)
                    {
                        let (cb, cr) = decode_chroma(cb_u8, cr_u8);
                        for (dst_px, &y_u8) in dst_pair.iter_mut().zip(y_pair) {
                            *dst_px = encode_ycbcr(y_u8, cb, cr);
                        }
                    }
                }
            } else {
                for (y, out_row) in out.chunks_exact_mut(uw * 4).enumerate() {
                    for (x, dst_px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (sx, sy) = source_coord(orient, bw, bh, x, y);
                        let [cb_u8, cr_u8] = chroma_pairs[(sy / 2) * chroma_w + (sx / 2)];
                        let (cb, cr) = decode_chroma(cb_u8, cr_u8);
                        *dst_px = encode_ycbcr(luma[sy * bw + sx], cb, cr);
                    }
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::P010Video | Format::P010Full => {
            let luma_stride = bw.saturating_mul(2);
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w.saturating_mul(4);
            let (Some(luma), Some(chroma)) = (
                frame.planes[0].get(..luma_stride.saturating_mul(bh)),
                frame.planes[1].get(..chroma_stride.saturating_mul(chroma_h)),
            ) else {
                return Err("decoded P010 buffer is truncated".into());
            };
            let limited = frame.format == Format::P010Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);
            let decode_chroma = |cb_bytes: [u8; 2], cr_bytes: [u8; 2]| -> (f32, f32) {
                let cb_raw = u16::from_le_bytes(cb_bytes) as f32;
                let cr_raw = u16::from_le_bytes(cr_bytes) as f32;
                if limited {
                    (
                        (cb_raw - 32_768.0) / 57_344.0,
                        (cr_raw - 32_768.0) / 57_344.0,
                    )
                } else {
                    (
                        (cb_raw - 32_768.0) / 65_472.0,
                        (cr_raw - 32_768.0) / 65_472.0,
                    )
                }
            };
            let encode_ycbcr = |y_bytes: [u8; 2], cb: f32, cr: f32| -> [u8; 4] {
                let y_raw = u16::from_le_bytes(y_bytes) as f32;
                let yv = if limited {
                    (y_raw - 4096.0) / 56_064.0
                } else {
                    y_raw / 65_472.0
                };
                let r = yv + r_cr * cr;
                let b = yv + b_cb * cb;
                let g = (yv - kr * r - kb * b) / kg;
                let [er, eg, eb] = encode_rgb([r, g, b], transfer, gamut, lut);
                [er, eg, eb, 255]
            };

            let luma_words = luma.as_chunks::<2>().0;
            let chroma_quads = chroma.as_chunks::<4>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                for (y, (luma_row, out_row)) in luma_words
                    .chunks_exact(bw)
                    .zip(out.chunks_exact_mut(bw * 4))
                    .enumerate()
                {
                    let chroma_row = &chroma_quads[(y / 2) * chroma_w..(y / 2 + 1) * chroma_w];
                    for ((dst_pair, y_pair), &[cb0, cb1, cr0, cr1]) in out_row
                        .as_chunks_mut::<4>()
                        .0
                        .chunks_mut(2)
                        .zip(luma_row.chunks(2))
                        .zip(chroma_row)
                    {
                        let (cb, cr) = decode_chroma([cb0, cb1], [cr0, cr1]);
                        for (dst_px, &y_bytes) in dst_pair.iter_mut().zip(y_pair) {
                            *dst_px = encode_ycbcr(y_bytes, cb, cr);
                        }
                    }
                }
            } else {
                for (y, out_row) in out.chunks_exact_mut(uw * 4).enumerate() {
                    for (x, dst_px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (sx, sy) = source_coord(orient, bw, bh, x, y);
                        let [cb0, cb1, cr0, cr1] = chroma_quads[(sy / 2) * chroma_w + (sx / 2)];
                        let (cb, cr) = decode_chroma([cb0, cb1], [cr0, cr1]);
                        *dst_px = encode_ycbcr(luma_words[sy * bw + sx], cb, cr);
                    }
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::Bgra | Format::Bgrx | Format::Rgbx => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(4)) else {
                return Err(match frame.format {
                    Format::Rgbx => "decoded RGBX buffer is truncated",
                    Format::Bgrx => "decoded BGRX buffer is truncated",
                    _ => "decoded BGRA buffer is truncated",
                }
                .into());
            };
            let is_bgr = !matches!(frame.format, Format::Rgbx);
            let unpack = |[c0, c1, c2, _]: [u8; 4]| if is_bgr { [c2, c1, c0] } else { [c0, c1, c2] };
            let src_px = src.as_chunks::<4>().0;
            let is_srgb = transfer == Transfer::Srgb && gamut == ColorGamut::Srgb;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP && is_srgb {
                for (dst_px, &px) in out.as_chunks_mut::<4>().0.iter_mut().zip(src_px) {
                    let [r, g, b] = unpack(px);
                    *dst_px = [r, g, b, 255];
                }
            } else if orient == Orient::UP {
                for (dst_px, &px) in out.as_chunks_mut::<4>().0.iter_mut().zip(src_px) {
                    let [r, g, b] = unpack(px);
                    let [er, eg, eb] = encode_rgb(
                        [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0],
                        transfer,
                        gamut,
                        lut,
                    );
                    *dst_px = [er, eg, eb, 255];
                }
            } else if is_srgb {
                for (y, out_row) in out.chunks_exact_mut(uw * 4).enumerate() {
                    for (x, dst_px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (sx, sy) = source_coord(orient, bw, bh, x, y);
                        let [r, g, b] = unpack(src_px[sy * bw + sx]);
                        *dst_px = [r, g, b, 255];
                    }
                }
            } else {
                for (y, out_row) in out.chunks_exact_mut(uw * 4).enumerate() {
                    for (x, dst_px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (sx, sy) = source_coord(orient, bw, bh, x, y);
                        let [r, g, b] = unpack(src_px[sy * bw + sx]);
                        let [er, eg, eb] = encode_rgb(
                            [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0],
                            transfer,
                            gamut,
                            lut,
                        );
                        *dst_px = [er, eg, eb, 255];
                    }
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
        Format::Rgba16Float => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(8)) else {
                return Err("decoded Rgba16Float buffer is truncated".into());
            };
            let src_px = src.as_chunks::<8>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                for (dst_px, &[r0, r1, g0, g1, b0, b1, _, _]) in
                    out.as_chunks_mut::<4>().0.iter_mut().zip(src_px)
                {
                    let r = f16_to_f32(u16::from_le_bytes([r0, r1]));
                    let g = f16_to_f32(u16::from_le_bytes([g0, g1]));
                    let b = f16_to_f32(u16::from_le_bytes([b0, b1]));
                    let [er, eg, eb] = encode_rgb([r, g, b], transfer, gamut, lut);
                    *dst_px = [er, eg, eb, 255];
                }
            } else {
                for (y, out_row) in out.chunks_exact_mut(uw * 4).enumerate() {
                    for (x, dst_px) in out_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (sx, sy) = source_coord(orient, bw, bh, x, y);
                        let [r0, r1, g0, g1, b0, b1, _, _] = src_px[sy * bw + sx];
                        let r = f16_to_f32(u16::from_le_bytes([r0, r1]));
                        let g = f16_to_f32(u16::from_le_bytes([g0, g1]));
                        let b = f16_to_f32(u16::from_le_bytes([b0, b1]));
                        let [er, eg, eb] = encode_rgb([r, g, b], transfer, gamut, lut);
                        *dst_px = [er, eg, eb, 255];
                    }
                }
            }
            Ok((uw_u32, uh_u32, out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_surface::{ColorInfo, Matrix, PQ_PEAK_NITS, pq_inv_eotf};

    #[test]
    fn upright_fast_paths_match_oriented_paths_across_formats_and_odd_sizes() {
        // Verify upright `Orient::UP` fast paths equal `FLIP_H` applied twice across all formats.
        let flip_h_rgba = |w: u32, h: u32, rgba: &[u8]| -> Vec<u8> {
            let (wu, hu) = (w as usize, h as usize);
            let mut out = vec![0u8; wu * hu * 4];
            for y in 0..hu {
                for x in 0..wu {
                    let s = (y * wu + (wu - 1 - x)) * 4;
                    let d = (y * wu + x) * 4;
                    out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
                }
            }
            out
        };

        // 1. Odd-sized NV12 (3x3) in BT.709 transfer.
        let nv12 = ByteFrame {
            width: 3,
            height: 3,
            format: Format::Nv12Video,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Bt709,
                gamut: ColorGamut::Srgb,
            },
            planes: [
                vec![20, 80, 140, 50, 110, 190, 90, 160, 230],
                vec![90, 150, 110, 170, 130, 120, 140, 100],
            ],
        };
        let (_, _, up_nv12) = byte_frame_to_rgba(&nv12, Orient::UP).unwrap();
        let (_, _, fh_nv12) = byte_frame_to_rgba(&nv12, Orient::FLIP_H).unwrap();
        assert_eq!(up_nv12, flip_h_rgba(3, 3, &fh_nv12));

        // 2. Odd-sized P010 (3x3).
        let p010 = ByteFrame {
            width: 3,
            height: 3,
            format: Format::P010Video,
            color: ColorInfo::default(),
            planes: [
                (0..9u16)
                    .flat_map(|i| ((64 + i * 96) << 6).to_le_bytes())
                    .collect(),
                (0..8u16)
                    .flat_map(|i| ((400 + i * 40) << 6).to_le_bytes())
                    .collect(),
            ],
        };
        let (_, _, up_p010) = byte_frame_to_rgba(&p010, Orient::UP).unwrap();
        let (_, _, fh_p010) = byte_frame_to_rgba(&p010, Orient::FLIP_H).unwrap();
        assert_eq!(up_p010, flip_h_rgba(3, 3, &fh_p010));

        // 3. BGRA (sRGB fast swizzle + BT.709 transfer).
        for transfer in [Transfer::Srgb, Transfer::Bt709] {
            let bgra = ByteFrame {
                width: 3,
                height: 2,
                format: Format::Bgra,
                color: ColorInfo {
                    matrix: Matrix::Bt709,
                    transfer,
                    gamut: ColorGamut::Srgb,
                },
                planes: [(0..24u8).map(|i| i.wrapping_mul(37)).collect(), Vec::new()],
            };
            let (_, _, up) = byte_frame_to_rgba(&bgra, Orient::UP).unwrap();
            let (_, _, fh) = byte_frame_to_rgba(&bgra, Orient::FLIP_H).unwrap();
            assert_eq!(up, flip_h_rgba(3, 2, &fh));
        }

        // 4. Rgba16Float (3x2).
        let f16_frame = ByteFrame {
            width: 3,
            height: 2,
            format: Format::Rgba16Float,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Linear,
                gamut: ColorGamut::Srgb,
            },
            planes: [
                (0..24u16)
                    .flat_map(|i| (0x3400u16 + i * 64).to_le_bytes())
                    .collect(),
                Vec::new(),
            ],
        };
        let (_, _, up_f16) = byte_frame_to_rgba(&f16_frame, Orient::UP).unwrap();
        let (_, _, fh_f16) = byte_frame_to_rgba(&f16_frame, Orient::FLIP_H).unwrap();
        assert_eq!(up_f16, flip_h_rgba(3, 2, &fh_f16));
    }

    #[test]
    fn rejects_invalid_orient_and_overflowing_rgba_dimensions() {
        let valid_frame = ByteFrame {
            width: 2,
            height: 2,
            format: Format::Nv12Video,
            color: ColorInfo::default(),
            planes: [vec![128; 4], vec![128; 2]],
        };
        for invalid in [Orient([0, 0, 0, 0]), Orient([1, 1, 0, 1]), Orient([2, 0, 0, 1])] {
            assert!(
                byte_frame_to_rgba(&valid_frame, invalid).is_err(),
                "expected invalid orient {invalid:?} to be rejected",
            );
        }

        assert_eq!(alloc_rgba_out(2, 3).expect("2x3 RGBA").len(), 24);
        assert!(alloc_rgba_out(usize::MAX / 2, 4).is_err());
        assert!(alloc_rgba_out(usize::MAX, 1).is_err());
        assert!(alloc_rgba_out(usize::MAX / 4 + 1, 1).is_err());
    }

    #[test]
    fn tone_map_bt2390_and_rgba16f_handle_inf_and_nan_without_black_inversion() {
        const POS_INF: u16 = 0x7c00;
        const NEG_INF: u16 = 0xfc00;
        const QNAN: u16 = 0x7e00;
        const ONE: u16 = 0x3c00;
        const ZERO: u16 = 0x0000;

        let pixels = [
            [POS_INF, POS_INF, POS_INF, ONE],
            [QNAN, QNAN, QNAN, ONE],
            [NEG_INF, NEG_INF, NEG_INF, ONE],
            [POS_INF, ZERO, QNAN, ONE],
        ];
        let payload: Vec<u8> = pixels
            .iter()
            .flatten()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let expected = [
            255, 255, 255, 255,
            0, 0, 0, 255,
            0, 0, 0, 255,
            255, 0, 0, 255,
        ];

        for (transfer, gamut) in [
            (Transfer::Linear, ColorGamut::Srgb),
            (Transfer::Linear, ColorGamut::DisplayP3),
            (Transfer::Linear, ColorGamut::Bt2020),
            (Transfer::Pq, ColorGamut::Bt2020),
            (Transfer::Hlg, ColorGamut::Bt2020),
            (Transfer::Srgb, ColorGamut::Srgb),
            (Transfer::Bt709, ColorGamut::Srgb),
        ] {
            let frame = ByteFrame {
                width: 4,
                height: 1,
                format: Format::Rgba16Float,
                color: ColorInfo { matrix: Matrix::Bt2020, transfer, gamut },
                planes: [payload.clone(), Vec::new()],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba, expected, "transfer={transfer:?} gamut={gamut:?}");
        }

        // Verify the oriented path also sanitizes decoded float16 channels.
        let p3_frame = ByteFrame {
            width: 4,
            height: 1,
            format: Format::Rgba16Float,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Linear,
                gamut: ColorGamut::DisplayP3,
            },
            planes: [payload, Vec::new()],
        };
        let (_, _, flipped) = byte_frame_to_rgba(&p3_frame, Orient::FLIP_H).unwrap();
        assert_eq!(&flipped[0..4], &[255, 0, 0, 255]);
        assert_eq!(&flipped[12..16], &[255, 255, 255, 255]);

        // Direct `encode_rgb` and `encode_channel` handle non-finite `f32` values cleanly.
        let lut = &*BT709_TO_SRGB;
        assert_eq!(encode_rgb([f32::INFINITY; 3], Transfer::Linear, ColorGamut::DisplayP3, lut), [255, 255, 255]);
        assert_eq!(encode_rgb([f32::INFINITY; 3], Transfer::Linear, ColorGamut::Bt2020, lut), [255, 255, 255]);
        assert_eq!(encode_channel(f32::NAN, Transfer::Srgb, lut), 0);
        assert_eq!(encode_channel(f32::INFINITY, Transfer::Srgb, lut), 255);
    }

    #[test]
    fn pq_and_hlg_p010_thumbnails_tone_map_monotonically_to_sdr() {
        let pack = |words: &[u16]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let pq_color =
            ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
        let mut prev = 0u8;
        for nits in [0.0f32, 100.0, 203.0, 1000.0] {
            let code10 = (64.0 + pq_inv_eotf(nits / PQ_PEAK_NITS) * 876.0).round() as u16;
            let frame = ByteFrame {
                width: 2,
                height: 2,
                format: Format::P010Video,
                color: pq_color,
                planes: [pack(&[code10 << 6; 4]), pack(&[512 << 6, 512 << 6])],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba[3], 255);
            assert!(rgba[0] >= prev, "PQ thumbnail non-monotonic at {nits}: {} < {prev}", rgba[0]);
            if nits == 0.0 {
                assert_eq!(rgba[0], 0);
            } else if nits == 1000.0 {
                assert_eq!(rgba[0], 255);
            } else {
                assert!(
                    rgba[0] > prev && rgba[0] < 255,
                    "PQ {nits} nit clipped prematurely: {}",
                    rgba[0]
                );
            }
            prev = rgba[0];
        }

        let hlg_color = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Hlg,
            gamut: ColorGamut::Bt2020,
        };
        let mut prev_hlg = 0u8;
        for code10 in [64u16, 502, 721, 940] {
            let frame = ByteFrame {
                width: 2,
                height: 2,
                format: Format::P010Video,
                color: hlg_color,
                planes: [pack(&[code10 << 6; 4]), pack(&[512 << 6, 512 << 6])],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert!(
                rgba[0] >= prev_hlg,
                "HLG thumbnail non-monotonic at {code10}: {} < {prev_hlg}",
                rgba[0]
            );
            prev_hlg = rgba[0];
        }
        assert_eq!(prev_hlg, 255);
    }

    #[test]
    fn rgba16f_pos_inf_1x1_wide_gamut_converts_to_white() {
        let pos_inf = 0x7c00_u16;
        let one = 0x3c00_u16;
        let payload: Vec<u8> = [pos_inf, pos_inf, pos_inf, one]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        for gamut in [ColorGamut::DisplayP3, ColorGamut::Bt2020] {
            let frame = ByteFrame {
                width: 1,
                height: 1,
                format: Format::Rgba16Float,
                color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Linear, gamut },
                planes: [payload.clone(), Vec::new()],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba, [255, 255, 255, 255], "gamut={gamut:?}");
        }
    }

    #[test]
    fn rgbx_and_bgrx_convert_to_opaque_rgba_ignoring_x_byte() {
        let rgbx = ByteFrame {
            width: 2,
            height: 1,
            format: Format::Rgbx,
            color: ColorInfo::default(),
            planes: [vec![255, 10, 20, 0x00, 30, 40, 250, 0x42], Vec::new()],
        };
        assert_eq!(
            byte_frame_to_rgba(&rgbx, Orient::UP).unwrap(),
            (2, 1, vec![255, 10, 20, 255, 30, 40, 250, 255])
        );

        let bgrx = ByteFrame {
            width: 2,
            height: 1,
            format: Format::Bgrx,
            color: ColorInfo::default(),
            planes: [vec![20, 10, 255, 0x00, 250, 40, 30, 0x42], Vec::new()],
        };
        assert_eq!(
            byte_frame_to_rgba(&bgrx, Orient::UP).unwrap(),
            (2, 1, vec![255, 10, 20, 255, 30, 40, 250, 255])
        );
    }
}
