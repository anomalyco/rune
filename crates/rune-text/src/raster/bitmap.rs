//! Embedded bitmap glyphs (`sbix`, `CBDT`/`CBLC`, `EBDT`/`EBLC`) decoded through `rune_font`.
//!
//! `sbix` (Apple Color Emoji) and `CBDT` (Noto Color Emoji) carry PNG-encoded or 32-bit BGRA
//! strikes, and `EBDT` carries 1/2/4/8-bit alpha strikes. With the `png` feature enabled, PNG
//! strikes decode through `rune-image` and scale to the requested pixel size; without `png`, PNG
//! strikes return `None` so minimal builds link no Rust PNG codec.

use rune_font::{
    BitmapData, BitmapFormat, BitmapOrigin as Origin, FontRef, GlyphId, MaskData, SelectedBitmap,
    name_id, select_bitmap_glyph,
};
use rune_svg::Placement;

/// Maximum bitmap glyph dimension (px) returned after scaling.
const MAX_DIM: u32 = 1024;

/// Horizontal ink bounds `(x_min, x_max)` in px for an embedded colour bitmap glyph
/// (`sbix` or `CBDT`), reading only header dimensions without decoding pixels.
///
/// Temporary DEP-6 Wave 2 signature bridge for `crate::layout::symbol_spacing` (ported in parallel
/// PR 8); delegates directly to [`color_bounds_x_font`] and switches to `&rune_font::FontRef<'_>`
/// in PR 10 once `symbol_spacing` cuts over.
#[allow(dead_code)] // Removed once PR 10 drops skrifa.
pub(crate) fn color_bounds_x(font: &skrifa::FontRef<'_>, glyph: u32, size: f32) -> Option<(f32, f32)> {
    let font = FontRef::from_index(font.data().as_bytes(), font.ttc_index().unwrap_or(0)).ok()?;
    color_bounds_x_font(&font, glyph, size)
}

#[allow(dead_code)] // Removed once PR 10 drops skrifa.
fn color_bounds_x_font(font: &FontRef<'_>, glyph: u32, size: f32) -> Option<(f32, f32)> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let gid = GlyphId::new(u16::try_from(glyph).ok()?);
    let bitmap = [BitmapFormat::Sbix, BitmapFormat::Cbdt]
        .into_iter()
        .find_map(|fmt| select_bitmap_glyph(font, fmt, Some(size), gid))?;
    if bitmap.ppem_x <= 0.0 {
        return None;
    }
    let src_w = match &bitmap.data {
        BitmapData::Png(bytes) if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" => {
            u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]])
        }
        BitmapData::Bgra(_) => bitmap.width,
        _ => return None,
    };
    if src_w == 0 {
        return None;
    }
    let scale_x = size / bitmap.ppem_x;
    let left = match bitmap.placement_origin {
        Origin::TopLeft => bitmap.inner_bearing_x * scale_x,
        Origin::BottomLeft => {
            let upem = font.head().ok().map(|h| h.units_per_em).unwrap_or(0);
            let outer_x = if upem > 0 { bitmap.bearing_x * bitmap.ppem_x / upem as f32 } else { 0.0 };
            (outer_x + bitmap.inner_bearing_x) * scale_x
        }
    };
    Some((left, left + src_w as f32 * scale_x))
}

/// Colour bitmap image (`sbix` or `CBDT`) of `glyph` scaled to `size` px, wrapped in
/// `Pixels` with its placement (`top` = rows above the baseline).
pub(crate) fn rasterize_color(
    font: &FontRef<'_>,
    glyph: u32,
    size: f32,
) -> Option<(rune_image::pixels::Pixels, Placement)> {
    let (rgba, at) = rasterize_color_rgba(font, glyph, size)?;
    let pixels = rune_image::pixels::Pixels::new();
    pixels.set(at.width, at.height, rgba);
    Some((pixels, at))
}

/// Colour bitmap RGBA8 bytes (`sbix` or `CBDT`) of `glyph` scaled to `size` px.
pub(crate) fn rasterize_color_rgba(
    font: &FontRef<'_>,
    glyph: u32,
    size: f32,
) -> Option<(Vec<u8>, Placement)> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let gid = GlyphId::new(u16::try_from(glyph).ok()?);
    let bitmap = [BitmapFormat::Sbix, BitmapFormat::Cbdt]
        .into_iter()
        .find_map(|fmt| select_bitmap_glyph(font, fmt, Some(size), gid))?;
    if bitmap.ppem_x <= 0.0 || bitmap.ppem_y <= 0.0 {
        return None;
    }
    let (src_w, src_h, rgba) = match &bitmap.data {
        BitmapData::Png(bytes) => decode_png(bytes)?,
        BitmapData::Bgra(bytes) => decode_bgra(bytes, bitmap.width, bitmap.height)?,
        BitmapData::Mask(_) => return None,
    };
    let (scale_x, scale_y) = (size / bitmap.ppem_x, size / bitmap.ppem_y);
    let (left, top) = placement_origin(font, &bitmap, src_h, scale_x, scale_y);
    let (dst_w, dst_h) = scaled_dims(src_w, src_h, scale_x, scale_y)?;
    let rgba = if (dst_w, dst_h) == (src_w, src_h) {
        rgba
    } else if dst_w <= src_w && dst_h <= src_h {
        rune_image::downsample_rgba(src_w, src_h, &rgba, dst_w, dst_h).ok()?
    } else {
        bilinear_rgba(src_w, src_h, &rgba, dst_w, dst_h)
    };
    Some((rgba, Placement { left, top, width: dst_w, height: dst_h }))
}

/// Alpha bitmap mask (`EBDT` or masked `CBDT`) of `glyph` scaled to `size` px.
pub(crate) fn rasterize_alpha(
    font: &FontRef<'_>,
    glyph: u32,
    size: f32,
) -> Option<(Vec<u8>, Placement)> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let gid = GlyphId::new(u16::try_from(glyph).ok()?);
    let bitmap = [BitmapFormat::Ebdt, BitmapFormat::Cbdt]
        .into_iter()
        .find_map(|fmt| select_bitmap_glyph(font, fmt, Some(size), gid))?;
    if bitmap.ppem_x <= 0.0 || bitmap.ppem_y <= 0.0 || bitmap.width == 0 || bitmap.height == 0 {
        return None;
    }
    let BitmapData::Mask(mask) = &bitmap.data else {
        return None;
    };
    let (src_w, src_h) = (bitmap.width, bitmap.height);
    let alpha = decode_mask(mask, src_w, src_h)?;
    let (scale_x, scale_y) = (size / bitmap.ppem_x, size / bitmap.ppem_y);
    let (left, top) = placement_origin(font, &bitmap, src_h, scale_x, scale_y);
    let (dst_w, dst_h) = scaled_dims(src_w, src_h, scale_x, scale_y)?;
    let alpha = if (dst_w, dst_h) == (src_w, src_h) {
        alpha
    } else {
        bilinear_alpha(src_w, src_h, &alpha, dst_w, dst_h)
    };
    Some((alpha, Placement { left, top, width: dst_w, height: dst_h }))
}

#[cfg(feature = "png")]
fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    rune_image::png_rgba_bytes_srgb(bytes)
}

#[cfg(not(feature = "png"))]
fn decode_png(_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    None
}

fn decode_bgra(bytes: &[u8], w: u32, h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bytes.len() < need || w == 0 || h == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(need);
    for px in bytes[..need].as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    Some((w, h, out))
}

fn decode_mask(mask: &MaskData<'_>, w: u32, h: u32) -> Option<Vec<u8>> {
    let (wu, hu) = (w as usize, h as usize);
    let len = wu.checked_mul(hu)?;
    let src = mask.data;
    let mut out = vec![0u8; len];
    if mask.is_packed {
        match mask.bpp {
            1 => {
                if src.len() * 8 < len { return None; }
                for (i, dst) in out.iter_mut().enumerate() {
                    *dst = ((src[i >> 3] >> (7 - (i & 7))) & 1) * 255;
                }
            }
            2 => {
                if src.len() * 4 < len { return None; }
                for (i, dst) in out.iter_mut().enumerate() {
                    *dst = ((src[i >> 2] >> (6 - ((i & 3) * 2))) & 3) * 85;
                }
            }
            4 => {
                if src.len() * 2 < len { return None; }
                for (i, dst) in out.iter_mut().enumerate() {
                    *dst = ((src[i >> 1] >> (4 - ((i & 1) * 4))) & 0xF) * 17;
                }
            }
            8 => {
                if src.len() < len { return None; }
                out.copy_from_slice(&src[..len]);
            }
            _ => return None,
        }
    } else {
        let row_bytes = (wu.checked_mul(mask.bpp as usize)?).div_ceil(8);
        let total_src = row_bytes.checked_mul(hu)?;
        if src.len() < total_src {
            return None;
        }
        match mask.bpp {
            1 if len > 0 => {
                for (srow, drow) in
                    src[..total_src].chunks_exact(row_bytes).zip(out.chunks_exact_mut(wu))
                {
                    for (x, dst) in drow.iter_mut().enumerate() {
                        *dst = ((srow[x >> 3] >> (7 - (x & 7))) & 1) * 255;
                    }
                }
            }
            2 if len > 0 => {
                for (srow, drow) in
                    src[..total_src].chunks_exact(row_bytes).zip(out.chunks_exact_mut(wu))
                {
                    for (x, dst) in drow.iter_mut().enumerate() {
                        *dst = ((srow[x >> 2] >> (6 - ((x & 3) * 2))) & 3) * 85;
                    }
                }
            }
            4 if len > 0 => {
                for (srow, drow) in
                    src[..total_src].chunks_exact(row_bytes).zip(out.chunks_exact_mut(wu))
                {
                    for (x, dst) in drow.iter_mut().enumerate() {
                        *dst = ((srow[x >> 1] >> (4 - ((x & 1) * 4))) & 0xF) * 17;
                    }
                }
            }
            8 => out.copy_from_slice(&src[..len]),
            1 | 2 | 4 => {}
            _ => return None,
        }
    }
    Some(out)
}

fn placement_origin(
    font: &FontRef<'_>,
    bitmap: &SelectedBitmap<'_>,
    src_h: u32,
    scale_x: f32,
    scale_y: f32,
) -> (i32, i32) {
    match bitmap.placement_origin {
        Origin::TopLeft => (
            (bitmap.inner_bearing_x * scale_x) as i32,
            (bitmap.inner_bearing_y * scale_y) as i32,
        ),
        Origin::BottomLeft => {
            let upem = font.head().ok().map(|h| h.units_per_em).unwrap_or(0);
            let outer_x = if upem > 0 { bitmap.bearing_x * bitmap.ppem_x / upem as f32 } else { 0.0 };
            let outer_y = if upem > 0 { bitmap.bearing_y * bitmap.ppem_y / upem as f32 } else { 0.0 };
            let mut bottom = outer_y + bitmap.inner_bearing_y;
            if bottom == 0.0 && upem > 0 && is_apple_color_emoji(font) {
                bottom = (-100.0 * bitmap.ppem_y / upem as f32).round();
            }
            let left = outer_x + bitmap.inner_bearing_x;
            let top = bottom + src_h as f32;
            ((left * scale_x) as i32, (top * scale_y) as i32)
        }
    }
}

fn is_apple_color_emoji(font: &FontRef<'_>) -> bool {
    font.name().ok().is_some_and(|name| {
        name.localized_strings(name_id::FAMILY)
            .any(|s| s.chars().eq("Apple Color Emoji".chars()))
    })
}

fn scaled_dims(src_w: u32, src_h: u32, scale_x: f32, scale_y: f32) -> Option<(u32, u32)> {
    let w = if (scale_x - 1.0).abs() < 1e-6 { src_w } else { (src_w as f32 * scale_x) as u32 };
    let h = if (scale_y - 1.0).abs() < 1e-6 { src_h } else { (src_h as f32 * scale_y) as u32 };
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return None;
    }
    Some((w, h))
}

fn bilinear_rgba(sw: u32, sh: u32, src: &[u8], dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let (sw_u, sh_u, dw_u) = (sw as usize, sh as usize, dw as usize);
    for y in 0..dh as usize {
        let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh_u - 1);
        let wy = fy - y0 as f32;
        for x in 0..dw_u {
            let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw_u - 1);
            let wx = fx - x0 as f32;
            let p00 = (y0 * sw_u + x0) * 4;
            let p10 = (y0 * sw_u + x1) * 4;
            let p01 = (y1 * sw_u + x0) * 4;
            let p11 = (y1 * sw_u + x1) * 4;
            let dst = (y * dw_u + x) * 4;
            for c in 0..4 {
                let top = src[p00 + c] as f32 * (1.0 - wx) + src[p10 + c] as f32 * wx;
                let bot = src[p01 + c] as f32 * (1.0 - wx) + src[p11 + c] as f32 * wx;
                out[dst + c] = ((top * (1.0 - wy) + bot * wy).clamp(0.0, 255.0) + 0.5) as u8;
            }
        }
    }
    out
}

fn bilinear_alpha(sw: u32, sh: u32, src: &[u8], dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw as usize) * (dh as usize)];
    let (sw_u, sh_u, dw_u) = (sw as usize, sh as usize, dw as usize);
    for y in 0..dh as usize {
        let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh_u - 1);
        let wy = fy - y0 as f32;
        for x in 0..dw_u {
            let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw_u - 1);
            let wx = fx - x0 as f32;
            let top = src[y0 * sw_u + x0] as f32 * (1.0 - wx) + src[y0 * sw_u + x1] as f32 * wx;
            let bot = src[y1 * sw_u + x0] as f32 * (1.0 - wx) + src[y1 * sw_u + x1] as f32 * wx;
            out[y * dw_u + x] = ((top * (1.0 - wy) + bot * wy).clamp(0.0, 255.0) + 0.5) as u8;
        }
    }
    out
}

#[cfg(test)]
#[path = "bitmap_tests.rs"]
mod tests;
