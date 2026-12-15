//! Straight-alpha readback, linear-premul downsampling, and wide-gamut to sRGB conversion helpers.

use super::area;
use super::srgb::SRGB;
use crate::{ColorGamut, ImageError};

/// Linear-premultiplied mip bytes back to straight-alpha RGBA8 in the stored pixels' native
/// [`ColorGamut`] (sRGB or Display P3, both sharing the sRGB transfer curve) without gamut
/// conversion or Display P3 clipping.
///
/// Opaque pixels (`a == 255`) pass through unchanged, translucent pixels (`1..=254`) undo
/// linear-light premultiplication, and fully transparent pixels (`a == 0`) zero RGB.
pub(crate) fn straight_rgba_native(pixels: &[u8]) -> Vec<u8> {
    straight_rgba_for_gamut(pixels, ColorGamut::Srgb)
}

/// Linear-premultiplied mip bytes back to straight-alpha sRGB RGBA8, undoing `build_mip0`:
/// opaque sRGB pixels are unchanged, translucent ones un-premultiply in linear light, and
/// [`ColorGamut::DisplayP3`] pixels convert to clamped sRGB in linear light.
pub(crate) fn straight_rgba_for_gamut(pixels: &[u8], gamut: ColorGamut) -> Vec<u8> {
    let srgb = &*SRGB;
    let mut out = pixels.to_vec();
    match gamut {
        ColorGamut::Srgb => {
            for p in out.as_chunks_mut::<4>().0 {
                match p[3] {
                    255 => {}
                    0 => *p = [0; 4],
                    alpha => {
                        let a = alpha as f32 / 255.0;
                        for c in &mut p[..3] { *c = srgb.encode(srgb.decode[*c as usize] / a, 255); }
                    }
                }
            }
        }
        ColorGamut::DisplayP3 | ColorGamut::Bt2020 => {
            let to_srgb: fn([f32; 3]) -> [f32; 3] = if gamut == ColorGamut::Bt2020 {
                rune_core::color::linear_bt2020_to_srgb
            } else {
                rune_core::color::linear_p3_to_srgb
            };
            for p in out.as_chunks_mut::<4>().0 {
                match p[3] {
                    0 => *p = [0; 4],
                    alpha => {
                        let lin = if alpha == 255 {
                            [
                                srgb.decode[p[0] as usize],
                                srgb.decode[p[1] as usize],
                                srgb.decode[p[2] as usize],
                            ]
                        } else {
                            let inv_a = 255.0 / alpha as f32;
                            [
                                srgb.decode[p[0] as usize] * inv_a,
                                srgb.decode[p[1] as usize] * inv_a,
                                srgb.decode[p[2] as usize] * inv_a,
                            ]
                        };
                        let [sr, sg, sb] = to_srgb(lin);
                        p[0] = srgb.encode(sr, 255);
                        p[1] = srgb.encode(sg, 255);
                        p[2] = srgb.encode(sb, 255);
                    }
                }
            }
        }
    }
    out
}

/// Downsamples linear-premultiplied `Mip0` pixels `(w × h)` directly to straight-alpha sRGB
/// RGBA8 at `(nw × nh)` without allocating or un-premultiplying a full-resolution `straight` copy.
pub(crate) fn downsample_premul_to_srgb(
    w: u32,
    h: u32,
    pixels: &[u8],
    nw: u32,
    nh: u32,
    gamut: ColorGamut,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    if (nw, nh) == (w, h) {
        return Ok((w, h, straight_rgba_for_gamut(pixels, gamut)));
    }
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || nw == 0 || nh == 0 || nw > w || nh > h
        || w > crate::MAX_SIDE || h > crate::MAX_SIDE || expected != Some(pixels.len())
    {
        return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
    }
    let mut out = area::downsample_premul_rgba_alive(w, h, pixels, nw, nh, &|| true).expect("always alive")?;
    match gamut {
        ColorGamut::Srgb => {}
        ColorGamut::DisplayP3 => convert_straight_gamut_to_srgb(&mut out, rune_core::color::linear_p3_to_srgb),
        ColorGamut::Bt2020 => convert_straight_gamut_to_srgb(&mut out, rune_core::color::linear_bt2020_to_srgb),
    }
    Ok((nw, nh, out))
}

fn convert_straight_gamut_to_srgb(rgba: &mut [u8], to_srgb: fn([f32; 3]) -> [f32; 3]) {
    let srgb = &*SRGB;
    for p in rgba.as_chunks_mut::<4>().0 {
        let lin = [
            srgb.decode[p[0] as usize],
            srgb.decode[p[1] as usize],
            srgb.decode[p[2] as usize],
        ];
        let [sr, sg, sb] = to_srgb(lin);
        p[0] = srgb.encode(sr, 255);
        p[1] = srgb.encode(sg, 255);
        p[2] = srgb.encode(sb, 255);
    }
}

/// Converts straight-alpha Display P3 RGBA8 pixels in place to clamped sRGB RGBA8.
pub(crate) fn convert_straight_p3_to_srgb(rgba: &mut [u8]) {
    convert_straight_gamut_to_srgb(rgba, rune_core::color::linear_p3_to_srgb);
}

/// Converts straight-alpha BT.2020 RGBA8 pixels in place to clamped sRGB RGBA8.
pub(crate) fn convert_straight_bt2020_to_srgb(rgba: &mut [u8]) {
    convert_straight_gamut_to_srgb(rgba, rune_core::color::linear_bt2020_to_srgb);
}

#[cfg(feature = "png")]
fn convert_rgb_gamut_to_srgb(rgb: &mut [u8], to_srgb: fn([f32; 3]) -> [f32; 3]) {
    let srgb = &*SRGB;
    for p in rgb.as_chunks_mut::<3>().0 {
        let lin = [srgb.decode[p[0] as usize], srgb.decode[p[1] as usize], srgb.decode[p[2] as usize]];
        let [sr, sg, sb] = to_srgb(lin);
        p[0] = srgb.encode(sr, 255);
        p[1] = srgb.encode(sg, 255);
        p[2] = srgb.encode(sb, 255);
    }
}

#[cfg(feature = "png")]
pub(crate) fn convert_rgb_p3_to_srgb(rgb: &mut [u8]) {
    convert_rgb_gamut_to_srgb(rgb, rune_core::color::linear_p3_to_srgb);
}

#[cfg(feature = "png")]
pub(crate) fn convert_rgb_bt2020_to_srgb(rgb: &mut [u8]) {
    convert_rgb_gamut_to_srgb(rgb, rune_core::color::linear_bt2020_to_srgb);
}
