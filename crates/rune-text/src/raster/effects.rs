//! Per-glyph outline strokes and drop-shadow masks, rasterized into the alpha atlas via
//! `tiny-skia-path`'s stroker and `icon::aaa`'s analytic scan converter, with separable 1D
//! Gaussian blur for soft shadows.

use swash::FontRef;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Command, PathData};

use super::synthetic_bold;
use crate::atlas::fill::Residency;
use crate::atlas::glyph_emit::{Face, GLIDE_PHASES, Placed, atlas_quad, place};
use crate::icon::aaa::{self, Rule};
use crate::raster::coretext_match;
use crate::{ATLAS_SIZE, GlyphKey, GlyphQuad, Rasterized, TextSystem};

/// Glyph key tag for a stroked outline mask (`GlyphEffect::Stroke`).
/// Disjoint from CoreGraphics (`0x00..=0x07`), Windfoil (`0x40..`), and DirectWrite (`0x80..`).
pub(crate) const STROKE_KEY: u8 = 0x20;
/// Glyph key tag for a drop-shadow mask (`GlyphEffect::Shadow`).
pub(crate) const SHADOW_KEY: u8 = 0x21;

/// Maximum single-glyph mask dimension (px) rasterized for a stroke or blurred shadow so extreme
/// font sizes never exhaust an atlas page.
const MAX_EFFECT_DIM: u32 = 1024;
/// Maximum Gaussian blur standard deviation in device pixels (matching `El::blur` / 2x `32pt`).
const MAX_SIGMA_PX: f32 = 32.0;

/// Per-glyph mask effect rasterized into the alpha atlas (`TextSystem::set_glyph_effect`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub enum GlyphEffect {
    /// Stroked glyph outline expanding `width_px` device pixels outward from the contour (centred
    /// stroke width `2.0 * width_px` with round joins and caps) so drawing it behind the fill
    /// yields a crisp `width_px` outline with no interior seam.
    Stroke { width_px: f32 },
    /// Glyph silhouette (unioned with `stroke_px` when positive), optionally blurred by CSS blur
    /// radius `blur_px` (`sigma = blur_px * 0.5`).
    Shadow { stroke_px: f32, blur_px: f32 },
}

impl GlyphEffect {
    pub(crate) fn key_bits(self) -> (u8, u32) {
        match self {
            GlyphEffect::Stroke { width_px } => {
                (STROKE_KEY, u32::from(quantize_px(width_px)) << 16)
            }
            GlyphEffect::Shadow { stroke_px, blur_px } => {
                let s = u32::from(quantize_px(stroke_px));
                let b = u32::from(quantize_px(blur_px));
                (SHADOW_KEY, (s << 16) | b)
            }
        }
    }
}

/// Quantizes a non-negative device-pixel radius/width to 1/16th px steps so sub-ulp float noise
/// hits the same atlas cache entry.
#[inline]
fn quantize_px(px: f32) -> u16 {
    if !px.is_finite() || px <= 0.0 {
        0
    } else {
        (px * 16.0).round().clamp(1.0, 65535.0) as u16
    }
}

/// Builds a Y-down `tiny_skia_path::Path` for `glyph` at `ppem` device px, shifted by
/// `(phase_x, shift_y)` and leaned by `skew` degrees.
#[allow(clippy::too_many_arguments)]
fn glyph_path(
    cx: &mut ScaleContext,
    font: FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    skew: u8,
) -> Option<tiny_skia_path::Path> {
    let mut scaler = cx
        .builder(font)
        .size(ppem)
        .hint(false)
        .normalized_coords(coords.iter().copied())
        .build();
    let outline = scaler.scale_outline(glyph)?;
    let lean = if skew == 0 { 0.0 } else { (skew as f32).to_radians().tan() };
    let map = |v: swash::zeno::Point| (v.x + v.y * lean + phase_x, -v.y + shift_y);
    let mut pb = tiny_skia_path::PathBuilder::new();
    let mut any = false;
    for cmd in outline.path().commands() {
        any = true;
        match cmd {
            Command::MoveTo(a) => {
                let (x, y) = map(a);
                pb.move_to(x, y);
            }
            Command::LineTo(a) => {
                let (x, y) = map(a);
                pb.line_to(x, y);
            }
            Command::QuadTo(a, b) => {
                let (ax, ay) = map(a);
                let (bx, by) = map(b);
                pb.quad_to(ax, ay, bx, by);
            }
            Command::CurveTo(a, b, c) => {
                let (ax, ay) = map(a);
                let (bx, by) = map(b);
                let (cx, cy) = map(c);
                pb.cubic_to(ax, ay, bx, by, cx, cy);
            }
            Command::Close => pb.close(),
        }
    }
    if !any {
        return None;
    }
    pb.finish()
}

fn stroke_path(path: &tiny_skia_path::Path, stroke_width: f32) -> Option<tiny_skia_path::Path> {
    if !stroke_width.is_finite() || stroke_width <= 0.0 {
        return None;
    }
    let stroke = tiny_skia_path::Stroke {
        width: stroke_width,
        miter_limit: 4.0,
        line_cap: tiny_skia_path::LineCap::Round,
        line_join: tiny_skia_path::LineJoin::Round,
        dash: None,
    };
    path.stroke(&stroke, 1.0)
}

/// Tight integer bounding box `(x0, y0, w, h)` with a 1-px AA margin around `path`, or `None`
/// when empty or larger than `MAX_EFFECT_DIM`.
fn mask_bounds(path: &tiny_skia_path::Path) -> Option<(i32, i32, u32, u32)> {
    let b = path.bounds();
    let (l, t, r, btm) = (b.left(), b.top(), b.right(), b.bottom());
    if !(l.is_finite() && t.is_finite() && r.is_finite() && btm.is_finite()) {
        return None;
    }
    let x0 = l.floor() as i32 - 1;
    let y0 = t.floor() as i32 - 1;
    let x1 = r.ceil() as i32 + 1;
    let y1 = btm.ceil() as i32 + 1;
    let w = u32::try_from(x1.checked_sub(x0)?).ok()?;
    let h = u32::try_from(y1.checked_sub(y0)?).ok()?;
    if w == 0 || h == 0 || w > MAX_EFFECT_DIM || h > MAX_EFFECT_DIM || w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
        return None;
    }
    Some((x0, y0, w, h))
}

/// Rasterizes `path` into a tight `w × h` alpha mask with placement `(left = x0, top = -y0)`.
fn rasterize_path(path: &tiny_skia_path::Path) -> Option<(Vec<u8>, u32, u32, i32, i32)> {
    let (x0, y0, w, h) = mask_bounds(path)?;
    let shifted = path.clone().transform(tiny_skia_path::Transform::from_translate(-x0 as f32, -y0 as f32))?;
    let mut out = vec![0u8; (w as usize) * (h as usize)];
    aaa::fill(&shifted, Rule::NonZero, w as usize, h as usize, &mut out);
    if !out.iter().any(|&v| v != 0) {
        return None;
    }
    Some((out, w, h, x0, -y0))
}

/// Rasterizes the pixel-wise union (`max`) of `primary` and `extra` into `primary`'s bounds
/// (assuming `primary` bounds cover or union with `extra`).
fn rasterize_union(
    fill_path: &tiny_skia_path::Path,
    stroked_path: &tiny_skia_path::Path,
) -> Option<(Vec<u8>, u32, u32, i32, i32)> {
    let fb = fill_path.bounds();
    let sb = stroked_path.bounds();
    let l = fb.left().min(sb.left());
    let t = fb.top().min(sb.top());
    let r = fb.right().max(sb.right());
    let btm = fb.bottom().max(sb.bottom());
    if !(l.is_finite() && t.is_finite() && r.is_finite() && btm.is_finite()) {
        return None;
    }
    let x0 = l.floor() as i32 - 1;
    let y0 = t.floor() as i32 - 1;
    let x1 = r.ceil() as i32 + 1;
    let y1 = btm.ceil() as i32 + 1;
    let w = u32::try_from(x1.checked_sub(x0)?).ok()?;
    let h = u32::try_from(y1.checked_sub(y0)?).ok()?;
    if w == 0 || h == 0 || w > MAX_EFFECT_DIM || h > MAX_EFFECT_DIM || w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
        return None;
    }
    let tx = tiny_skia_path::Transform::from_translate(-x0 as f32, -y0 as f32);
    let fill_shifted = fill_path.clone().transform(tx)?;
    let stroke_shifted = stroked_path.clone().transform(tx)?;
    let len = (w as usize) * (h as usize);
    let mut out = vec![0u8; len];
    let mut tmp = vec![0u8; len];
    aaa::fill(&stroke_shifted, Rule::NonZero, w as usize, h as usize, &mut out);
    aaa::fill(&fill_shifted, Rule::NonZero, w as usize, h as usize, &mut tmp);
    for (o, &f) in out.iter_mut().zip(&tmp) {
        *o = (*o).max(f);
    }
    if !out.iter().any(|&v| v != 0) {
        return None;
    }
    Some((out, w, h, x0, -y0))
}

/// Separable 1D Gaussian blur of a `w × h` alpha mask by standard deviation `sigma` (device px),
/// expanding the mask by `radius = ceil(3 * sigma)` on every side. Returns `(data, bw, bh, rad)`.
pub(crate) fn blur_alpha(src: &[u8], w: u32, h: u32, sigma: f32) -> Option<(Vec<u8>, u32, u32, u32)> {
    let sigma = sigma.min(MAX_SIGMA_PX);
    if !sigma.is_finite() || sigma <= 0.0 || w == 0 || h == 0 {
        return None;
    }
    let rad = (3.0 * sigma).ceil().max(1.0) as u32;
    let bw = w.checked_add(rad.checked_mul(2)?)?;
    let bh = h.checked_add(rad.checked_mul(2)?)?;
    if bw > MAX_EFFECT_DIM || bh > MAX_EFFECT_DIM || bw + 2 > ATLAS_SIZE || bh + 2 > ATLAS_SIZE {
        return None;
    }
    let r = rad as usize;
    let inv_two_s2 = -0.5 / (sigma * sigma);
    let mut kernel = Vec::with_capacity(r + 1);
    let mut sum = 1.0f32;
    kernel.push(1.0f32);
    for i in 1..=r {
        let g = ((i * i) as f32 * inv_two_s2).exp();
        kernel.push(g);
        sum += 2.0 * g;
    }
    let inv_sum = 1.0 / sum;
    for k in &mut kernel {
        *k *= inv_sum;
    }

    let (wu, hu, bwu, bhu) = (w as usize, h as usize, bw as usize, bh as usize);
    // Horizontal pass: `src` (wu × hu) -> `tmp` (bwu × hu), offset by `r` in x.
    let mut tmp = vec![0.0f32; bwu * hu];
    for y in 0..hu {
        let srow = &src[y * wu..(y + 1) * wu];
        let drow = &mut tmp[y * bwu..(y + 1) * bwu];
        for (bx, dst) in drow.iter_mut().enumerate() {
            // `bx` corresponds to source x `sx = bx as isize - r as isize`.
            let sx = bx as isize - r as isize;
            let mut acc = if sx >= 0 && (sx as usize) < wu {
                srow[sx as usize] as f32 * kernel[0]
            } else {
                0.0
            };
            let lo = (sx - r as isize).max(0) as usize;
            let hi = (sx + r as isize + 1).min(wu as isize).max(0) as usize;
            for (x, &v) in srow[lo..hi].iter().enumerate() {
                let d = (lo + x) as isize - sx;
                if d != 0 {
                    acc += v as f32 * kernel[d.unsigned_abs()];
                }
            }
            *dst = acc;
        }
    }

    // Vertical pass: `tmp` (bwu × hu) -> `dst` (bwu × bhu), offset by `r` in y.
    let mut dst = vec![0u8; bwu * bhu];
    for by in 0..bhu {
        let sy = by as isize - r as isize;
        let lo = (sy - r as isize).max(0) as usize;
        let hi = (sy + r as isize + 1).min(hu as isize).max(0) as usize;
        let out_row = &mut dst[by * bwu..(by + 1) * bwu];
        if lo >= hi {
            continue;
        }
        // Accumulate into row buffer once per source row for cache-friendly sequential access.
        let mut accum = vec![0.0f32; bwu];
        for y in lo..hi {
            let k = kernel[(y as isize - sy).unsigned_abs()];
            let srow = &tmp[y * bwu..(y + 1) * bwu];
            for (a, &v) in accum.iter_mut().zip(srow) {
                *a += v * k;
            }
        }
        for (o, &v) in out_row.iter_mut().zip(&accum) {
            *o = (v.clamp(0.0, 255.0) + 0.5) as u8;
        }
    }
    Some((dst, bw, bh, rad))
}

/// Alpha fallback for bitmap or colour glyphs (e.g. emoji) when `scale_outline` returns `None`.
fn bitmap_or_color_alpha(
    cx: &mut ScaleContext,
    font_data: &[u8],
    font_index: u32,
    font: FontRef<'_>,
    coords: &[i16],
    glyph: u32,
    ppem: f32,
) -> Option<(Vec<u8>, u32, u32, i32, i32)> {
    let mut scaler = cx
        .builder(font)
        .size(ppem)
        .hint(false)
        .normalized_coords(coords.iter().copied())
        .build();
    if scaler.has_color_outlines()
        && let Some((pixels, at)) = crate::raster::colr::rasterize(font_data, font_index, glyph, ppem, coords)
        && let Some((w, h, alpha)) = pixels.with_rgba(|w, h, rgba| {
            (w > 0 && h > 0 && rgba.len() == (w as usize) * (h as usize) * 4)
                .then(|| (w, h, rgba.chunks_exact(4).map(|px| px[3]).collect::<Vec<u8>>()))
        }).flatten()
        && alpha.iter().any(|&v| v != 0)
    {
        return Some((alpha, w, h, at.left, at.top));
    }
    let image = Render::new(&[
        Source::ColorOutline(0),
        Source::ColorBitmap(StrikeWith::BestFit),
        Source::Bitmap(StrikeWith::BestFit),
    ])
    .render(&mut scaler, glyph as u16)?;
    let (w, h) = (image.placement.width, image.placement.height);
    if w == 0 || h == 0 || w > MAX_EFFECT_DIM || h > MAX_EFFECT_DIM {
        return None;
    }
    let alpha = match image.content {
        Content::Mask if image.data.len() == (w as usize) * (h as usize) => image.data,
        Content::Color if image.data.len() == (w as usize) * (h as usize) * 4 => {
            image.data.chunks_exact(4).map(|px| px[3]).collect()
        }
        _ => return None,
    };
    if !alpha.iter().any(|&v| v != 0) {
        return None;
    }
    Some((alpha, w, h, image.placement.left, image.placement.top))
}

impl TextSystem {
    /// Rasterizes (once) and appends one stroked or shadowed glyph mask into `out`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_effect_glyph(
        &mut self,
        face: &Face,
        coords: &[i16],
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        effect: GlyphEffect,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        let (font, font_size, skew) = (&face.font, face.size * k, face.skew);
        let (apple_tag, dilation) = effect.key_bits();
        let soft_blur = matches!(effect, GlyphEffect::Shadow { blur_px, .. } if blur_px >= 2.0);
        let ([fx, fy], [subpx, subpy]) = if soft_blur {
            ([at[0].round(), at[1].round()], [0, 0])
        } else {
            let skia = self.direct_write() || self.smoothing.look().is_some();
            place(at, font_size, self.glide, skia)
        };
        let key = GlyphKey {
            font: font.data.id(),
            index: font.index,
            glyph,
            size: font_size.to_bits(),
            coords: face.coords_key,
            subpx,
            subpy,
            dilation,
            apple: apple_tag,
            skew,
            bold: face.bold,
        };
        if let Some(entry) = self.atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                self.atlas.touch(a.page, a.w * a.h);
                out.push(atlas_quad(a, fx, fy, ink, byte));
                return Placed::Atlas(a, [subpx, subpy]);
            }
            return Placed::Empty([subpx, subpy]);
        }
        let Some(font_ref) = FontRef::from_index(font.data.as_ref(), font.index as usize) else {
            return Placed::Other;
        };
        let (phase_x, shift_y) = (
            subpx as f32 / coretext_match::PHASES,
            subpy as f32 / GLIDE_PHASES as f32,
        );
        let raster = match effect {
            GlyphEffect::Stroke { width_px } => {
                let extra = if face.bold { synthetic_bold::stroke(font_size) } else { 0.0 };
                let stroke_w = 2.0 * width_px + extra;
                glyph_path(&mut self.scale_cx, font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew)
                    .and_then(|p| stroke_path(&p, stroke_w))
                    .and_then(|s| rasterize_path(&s))
            }
            GlyphEffect::Shadow { stroke_px, blur_px } => {
                let extra = if face.bold { synthetic_bold::stroke(font_size) } else { 0.0 };
                let stroke_w = if stroke_px > 0.0 { 2.0 * stroke_px + extra } else { extra };
                let base = glyph_path(&mut self.scale_cx, font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew)
                    .and_then(|p| {
                        if stroke_w > 0.0 {
                            stroke_path(&p, stroke_w)
                                .and_then(|s| rasterize_union(&p, &s))
                                .or_else(|| rasterize_path(&p))
                        } else {
                            rasterize_path(&p)
                        }
                    })
                    .or_else(|| {
                        bitmap_or_color_alpha(
                            &mut self.scale_cx,
                            font.data.as_ref(),
                            font.index,
                            font_ref,
                            coords,
                            glyph,
                            font_size,
                        )
                    });
                base.and_then(|(data, w, h, left, top)| {
                    let sigma = (blur_px * 0.5).min(MAX_SIGMA_PX);
                    if sigma > 0.05 {
                        blur_alpha(&data, w, h, sigma)
                            .map(|(bdata, bw, bh, rad)| (bdata, bw, bh, left - rad as i32, top + rad as i32))
                    } else {
                        Some((data, w, h, left, top))
                    }
                })
            }
        };
        let placed = match raster {
            Some((data, w, h, left, top)) => match self.atlas.put(w, h, &data, left, top) {
                Some(g) => Rasterized::Placed(g),
                None => Rasterized::Unplaced,
            },
            None => Rasterized::Empty,
        };
        match placed {
            Rasterized::Placed(g) => {
                self.atlas.map.insert(key, Residency::Uploaded(g));
                out.push(atlas_quad(g, fx, fy, ink, byte));
                Placed::Atlas(g, [subpx, subpy])
            }
            Rasterized::Empty => {
                self.atlas.map.insert(key, Residency::Blank);
                Placed::Empty([subpx, subpy])
            }
            Rasterized::Unplaced => {
                rune_core::marks::text_missed();
                Placed::Other
            }
        }
    }

    /// Effect mask fallback for browser-drawn `platform_face` glyphs on `wasm32`.
    #[cfg(target_arch = "wasm32")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_platform_effect_glyph(
        &mut self,
        face: &Face,
        glyph: u32,
        at: [f32; 2],
        k: f32,
        ink: u32,
        byte: u32,
        effect: GlyphEffect,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        let GlyphEffect::Shadow { blur_px, .. } = effect else {
            return Placed::Other;
        };
        let size = face.size * k;
        let (apple_tag, dilation) = effect.key_bits();
        let soft_blur = blur_px >= 2.0;
        let (fx, phase) = if soft_blur {
            (at[0].round(), 0u8)
        } else {
            let quarters = (at[0] * 4.0).round();
            let fx = (quarters / 4.0).floor();
            (fx, (quarters - fx * 4.0) as u8)
        };
        let fy = at[1].round();
        let key = GlyphKey {
            font: face.font.data.id(),
            index: face.font.index,
            glyph,
            size: size.to_bits(),
            coords: 0,
            subpx: phase,
            subpy: 0,
            dilation,
            apple: apple_tag,
            skew: 0,
            bold: false,
        };
        if let Some(entry) = self.atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                self.atlas.touch(a.page, a.w * a.h);
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            return Placed::Other;
        }
        let Some(image) = crate::fonts::platform_face::image(glyph, size, f32::from(phase) / 4.0) else {
            self.atlas.map.insert(key, Residency::Blank);
            return Placed::Other;
        };
        let alpha = if image.color {
            image.data.chunks_exact(4).map(|px| px[3]).collect()
        } else {
            image.data
        };
        let sigma = (blur_px * 0.5).min(MAX_SIGMA_PX);
        let mask = if sigma > 0.05 {
            blur_alpha(&alpha, image.w, image.h, sigma)
                .map(|(bdata, bw, bh, rad)| (bdata, bw, bh, image.left - rad as i32, image.top + rad as i32))
        } else {
            Some((alpha, image.w, image.h, image.left, image.top))
        };
        match mask.and_then(|(data, w, h, left, top)| self.atlas.put(w, h, &data, left, top)) {
            Some(a) => {
                self.atlas.map.insert(key, Residency::Uploaded(a));
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            None => self.atlas.map.insert(key, Residency::Blank).map(|_| ()).unwrap_or(()),
        }
        Placed::Other
    }
}

#[cfg(test)]
#[path = "effects_tests.rs"]
mod tests;
