//! Per-glyph outline strokes and drop-shadow masks, rasterized into the alpha atlas via
//! `path_stroke`'s stroker and `rune_svg::aaa`'s analytic scan converter, with separable 1D
//! Gaussian blur for soft shadows.

use std::cell::{RefCell, RefMut};

use rune_font::{F2Dot14, FontRef, GlyphId, GlyphScratch, OutlineSink};
use rune_svg::aaa::{self, Rule};
use rune_svg::{Cap, Join, Transform};

use super::synthetic_bold;
use crate::atlas::fill::Residency;
use crate::atlas::place::{Face, GLIDE_PHASES, Placed, atlas_quad, place};
use crate::path_stroke::{PathBuf, PathBuilder, PathStroker, Stroke};
use crate::raster::coretext_match;
use super::RasterState;
use crate::{ATLAS_SIZE, Atlas, FontSmoothing, GlyphKey, GlyphQuad, Rasterized};

struct StrokerScratchGuard<'a>(RefMut<'a, PathStroker>);

impl Drop for StrokerScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_scratch();
        self.0.shrink_scratch(4096);
    }
}

rune_core::tls::thread_local! {
    static EFFECT_STROKER: RefCell<PathStroker> = RefCell::new(PathStroker::new());
}

/// Releases this thread's glyph-effect stroker scratch buffers on idle rest.
pub fn shrink_idle_scratch() {
    EFFECT_STROKER
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                *s = PathStroker::new();
            }
        })
        .ok();
}

/// Glyph key tag for a stroked outline mask (`GlyphEffect::Stroke`).
/// Disjoint from CoreGraphics (`0x00..=0x07`), Windfoil (`0x40..`), and DirectWrite (`0x80..`).
pub use rune_text_types::raster::GlyphEffect;

/// Maximum single-glyph mask dimension (px) rasterized for a stroke or blurred shadow so extreme
/// font sizes never exhaust an atlas page.
const MAX_EFFECT_DIM: u32 = 1024;
/// Maximum Gaussian blur standard deviation in device pixels (matching `El::blur` / 2x `32pt`).
const MAX_SIGMA_PX: f32 = 32.0;

struct SkiaPen {
    lean: f32,
    phase_x: f32,
    shift_y: f32,
    pb: PathBuilder,
    any: bool,
}

impl SkiaPen {
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        (x + y * self.lean + self.phase_x, -y + self.shift_y)
    }
}

impl OutlineSink for SkiaPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.any = true;
        let (x, y) = self.map(x, y);
        self.pb.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.any = true;
        let (x, y) = self.map(x, y);
        self.pb.line_to(x, y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.any = true;
        let (ax, ay) = self.map(cx0, cy0);
        let (bx, by) = self.map(x, y);
        self.pb.quad_to(ax, ay, bx, by);
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.any = true;
        let (ax, ay) = self.map(c0x, c0y);
        let (bx, by) = self.map(c1x, c1y);
        let (cx, cy) = self.map(x, y);
        self.pb.cubic_to(ax, ay, bx, by, cx, cy);
    }
    fn close(&mut self) {
        self.any = true;
        self.pb.close();
    }
}

/// Builds a Y-down `PathBuf` for `glyph` at `ppem` device px, shifted by
/// `(phase_x, shift_y)` and leaned by `skew` degrees.
#[allow(clippy::too_many_arguments)]
fn glyph_path(
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    skew: u8,
) -> Option<PathBuf> {
    let upem = font.head().ok()?.units_per_em;
    let location: Vec<F2Dot14> = coords.iter().map(|&c| F2Dot14::from_raw(c)).collect();
    let lean = if skew == 0 { 0.0 } else { (skew as f32).to_radians().tan() };
    let mut pen = SkiaPen { lean, phase_x, shift_y, pb: PathBuilder::new(), any: false };
    let mut scratch = GlyphScratch::new();
    font.outline_glyph_scaled(GlyphId::new(glyph), &location, ppem / f32::from(upem), &mut scratch, &mut pen).ok()?;
    if !pen.any {
        return None;
    }
    pen.pb.finish()
}

fn stroke_path(path: &PathBuf, stroke_width: f32) -> Option<PathBuf> {
    if !stroke_width.is_finite() || stroke_width <= 0.0 {
        return None;
    }
    let stroke = Stroke {
        width: stroke_width,
        miter_limit: 4.0,
        cap: Cap::Round,
        join: Join::Round,
    };
    let mut out = PathBuf::new();
    let ok = EFFECT_STROKER.with(|cell| {
        if let Ok(stroker) = cell.try_borrow_mut() {
            let mut guard = StrokerScratchGuard(stroker);
            guard.0.stroke_into(path, &stroke, 1.0, &mut out)
        } else {
            PathStroker::new().stroke_into(path, &stroke, 1.0, &mut out)
        }
    });
    ok.then_some(out)
}

/// Tight integer bounding box `(x0, y0, w, h)` with a 1-px AA margin around `path`, or `None`
/// when empty or larger than `MAX_EFFECT_DIM`.
fn mask_bounds(path: &PathBuf) -> Option<(i32, i32, u32, u32)> {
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
fn rasterize_path(path: &PathBuf) -> Option<(Vec<u8>, u32, u32, i32, i32)> {
    let (x0, y0, w, h) = mask_bounds(path)?;
    let mut shifted = path.clone();
    if !shifted.transform_in_place(Transform::translation(-x0 as f32, -y0 as f32)) {
        return None;
    }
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
    fill_path: &PathBuf,
    stroked_path: &PathBuf,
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
    let tx = Transform::translation(-x0 as f32, -y0 as f32);
    let mut fill_shifted = fill_path.clone();
    if !fill_shifted.transform_in_place(tx) {
        return None;
    }
    let mut stroke_shifted = stroked_path.clone();
    if !stroke_shifted.transform_in_place(tx) {
        return None;
    }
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
pub fn blur_alpha(src: &[u8], w: u32, h: u32, sigma: f32) -> Option<(Vec<u8>, u32, u32, u32)> {
    const MAX_RADIUS: usize = (MAX_SIGMA_PX as usize) * 3;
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
    let (wu, hu, bwu, bhu) = (w as usize, h as usize, bw as usize, bh as usize);
    let src = src.get(..wu * hu)?;
    let r = rad as usize;
    if r > MAX_RADIUS {
        return None;
    }
    let inv_two_s2 = -0.5 / (sigma * sigma);
    let mut kernel_buf = [0.0f32; MAX_RADIUS + 1];
    let kernel = &mut kernel_buf[..=r];
    let mut sum = 1.0f32;
    kernel[0] = 1.0f32;
    for (i, slot) in kernel[1..].iter_mut().enumerate() {
        let step = i + 1;
        let g = ((step * step) as f32 * inv_two_s2).exp();
        *slot = g;
        sum += 2.0 * g;
    }
    let inv_sum = 1.0 / sum;
    for k in kernel.iter_mut() {
        *k *= inv_sum;
    }
    let k_slice = &*kernel;
    let k_zero = k_slice[0];

    // Horizontal pass: `src` (wu × hu) -> `tmp` (bwu × hu), offset by `r` in x.
    let mut tmp = vec![0.0f32; bwu * hu];
    for (srow, drow) in src.chunks_exact(wu).zip(tmp.chunks_exact_mut(bwu)) {
        for (bx, dst) in drow.iter_mut().enumerate() {
            // `bx` corresponds to source x `sx = bx as isize - r as isize`.
            let sx = bx as isize - r as isize;
            let mut acc = if sx >= 0
                && let Some(&center) = srow.get(sx as usize)
            {
                center as f32 * k_zero
            } else {
                0.0
            };
            let lo = (sx - r as isize).clamp(0, wu as isize) as usize;
            let hi = (sx + r as isize + 1).clamp(lo as isize, wu as isize) as usize;
            for (x, &v) in srow[lo..hi].iter().enumerate() {
                let d = (lo + x) as isize - sx;
                if d != 0 {
                    acc += v as f32 * k_slice[d.unsigned_abs().min(r)];
                }
            }
            *dst = acc;
        }
    }

    // Vertical pass: `tmp` (bwu × hu) -> `dst` (bwu × bhu), offset by `r` in y.
    let mut dst = vec![0u8; bwu * bhu];
    let mut accum = vec![0.0f32; bwu];
    for (by, out_row) in dst.chunks_exact_mut(bwu).enumerate() {
        let sy = by as isize - r as isize;
        let lo = (sy - r as isize).clamp(0, hu as isize) as usize;
        let hi = (sy + r as isize + 1).clamp(lo as isize, hu as isize) as usize;
        if lo >= hi {
            continue;
        }
        // Reuse one row accumulator across all output rows for sequential cache-friendly SIMD FMA.
        accum.fill(0.0);
        for (offset, srow) in tmp[lo * bwu..hi * bwu].chunks_exact(bwu).enumerate() {
            let d = ((lo + offset) as isize - sy).unsigned_abs();
            let k = k_slice[d.min(r)];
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

/// Alpha fallback for bitmap, colour, or Apple `hvgl`-only glyphs when outline extraction returns `None`.
fn bitmap_or_color_alpha(
    color_faces: &mut crate::raster::color_glyph::ColorFaces,
    hvgl_faces: &mut crate::raster::apple_hvgl::Faces,
    face: &Face,
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u32,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    smooth: bool,
) -> Result<Option<(Vec<u8>, u32, u32, i32, i32)>, ()> {
    if let Some((rgba, at)) = crate::raster::colr::rasterize_rgba(font, glyph, ppem, coords)
        .or_else(|| crate::raster::bitmap::rasterize_color_rgba(font, glyph, ppem))
        .or_else(|| crate::raster::color_glyph::platform_rgba(color_faces, &face.font, font, glyph, ppem))
    {
        let (w, h) = (at.width, at.height);
        if w > 0 && h > 0 && w <= MAX_EFFECT_DIM && h <= MAX_EFFECT_DIM && rgba.len() == (w as usize) * (h as usize) * 4
        {
            let alpha: Vec<u8> = rgba.as_chunks::<4>().0.iter().map(|px| px[3]).collect();
            if alpha.iter().any(|&v| v != 0) {
                return Ok(Some((alpha, w, h, at.left, at.top)));
            }
        }
    }
    let (alpha, at) = if let Some(hit) = crate::raster::bitmap::rasterize_alpha(font, glyph, ppem) {
        hit
    } else if crate::raster::apple_hvgl::is_hvgl_only(font) {
        use crate::raster::apple_hvgl::{HvglRaster, Job, rasterize_alpha};
        match rasterize_alpha(
            hvgl_faces,
            &Job {
                blob: &face.font.data,
                index: face.font.index,
                font,
                coords,
                glyph,
                ppem,
                phase_x,
                shift_y,
                skew: face.skew,
                bold: face.bold,
                smooth,
            },
        ) {
            HvglRaster::Bitmap(data, placement) => (data, placement),
            HvglRaster::Empty => return Ok(None),
            HvglRaster::Failed => return Err(()),
        }
    } else {
        return Ok(None);
    };
    let (w, h) = (at.width, at.height);
    if w == 0
        || h == 0
        || w > MAX_EFFECT_DIM
        || h > MAX_EFFECT_DIM
        || alpha.len() != (w as usize) * (h as usize)
        || !alpha.iter().any(|&v| v != 0)
    {
        return Ok(None);
    }
    Ok(Some((alpha, w, h, at.left, at.top)))
}

impl RasterState {
    /// Rasterizes (once) and appends one stroked or shadowed glyph mask into `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_effect_glyph(
        &mut self,
        atlas: &mut Atlas,
        smoothing: FontSmoothing,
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
            let skia = self.direct_write(smoothing) || smoothing.look().is_some();
            place(at, font_size, self.glide, skia)
        };
        let key = GlyphKey::new(
            font.data.id(),
            font.index,
            glyph,
            font_size.to_bits(),
            face.coords_key,
            subpx,
            subpy,
            dilation,
            apple_tag,
            skew,
            face.bold,
        );
        if let Some(entry) = atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                atlas.touch_mask(a);
                out.push(atlas_quad(a, fx, fy, ink, byte));
                return Placed::Atlas(a, [subpx, subpy]);
            }
            return Placed::Empty([subpx, subpy]);
        }
        let Ok(font_ref) = FontRef::from_index(font.data.as_ref(), font.index) else {
            return Placed::Other;
        };
        let (phase_x, shift_y) = (subpx as f32 / coretext_match::PHASES, subpy as f32 / GLIDE_PHASES as f32);
        let mut fallback_failed = false;
        let raster = match effect {
            GlyphEffect::Stroke { width_px } => {
                let extra = if face.bold { synthetic_bold::stroke(font_size) } else { 0.0 };
                let stroke_w = 2.0 * width_px + extra;
                glyph_path(&font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew)
                    .and_then(|p| stroke_path(&p, stroke_w))
                    .and_then(|s| rasterize_path(&s))
            }
            GlyphEffect::Shadow { stroke_px, blur_px } => {
                let extra = if face.bold { synthetic_bold::stroke(font_size) } else { 0.0 };
                let stroke_w = if stroke_px > 0.0 { 2.0 * stroke_px + extra } else { extra };
                let base = glyph_path(&font_ref, coords, glyph as u16, font_size, phase_x, shift_y, skew)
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
                        let smooth = crate::raster::apple_hvgl::is_hvgl_only(&font_ref)
                            && (self.apple.resolve().dilate || smoothing == FontSmoothing::Windfoil);
                        match bitmap_or_color_alpha(
                            &mut self.color_faces,
                            &mut self.hvgl_faces,
                            face,
                            &font_ref,
                            coords,
                            glyph,
                            font_size,
                            phase_x,
                            shift_y,
                            smooth,
                        ) {
                            Ok(hit) => hit,
                            Err(()) => {
                                fallback_failed = true;
                                None
                            }
                        }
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
            Some((data, w, h, left, top)) => match atlas.put(w, h, &data, left, top) {
                Some(g) => Rasterized::Placed(g),
                None => Rasterized::Unplaced,
            },
            None if fallback_failed => Rasterized::Unplaced,
            None => Rasterized::Empty,
        };
        match placed {
            Rasterized::Placed(g) => {
                atlas.map.insert(key, Residency::Uploaded(g));
                out.push(atlas_quad(g, fx, fy, ink, byte));
                Placed::Atlas(g, [subpx, subpy])
            }
            Rasterized::Empty => {
                atlas.map.insert(key, Residency::Blank);
                Placed::Empty([subpx, subpy])
            }
            Rasterized::Unplaced => {
                rune_core::marks::text_missed();
                Placed::Other
            }
        }
    }

    /// Effect mask fallback for browser-drawn `platform_face` glyphs on `wasm32`.
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    #[allow(clippy::too_many_arguments)]
    pub fn push_platform_effect_glyph(
        &mut self,
        atlas: &mut Atlas,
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
            (fx, ((quarters - fx * 4.0) as u8).min(3))
        };
        let fy = at[1].round();
        let key = GlyphKey::new(
            face.font.data.id(),
            face.font.index,
            glyph & GlyphKey::MAX_GLYPH,
            size.to_bits(),
            u64::from(glyph >> 24),
            phase,
            0,
            dilation,
            apple_tag,
            0,
            false,
        );
        if let Some(entry) = atlas.map.get(&key) {
            if let Some(a) = entry.mask() {
                atlas.touch_mask(a);
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            return Placed::Other;
        }
        let Some(mut image) = crate::fonts::platform_face::image(glyph, size, f32::from(phase) / 4.0) else {
            atlas.map.insert(key, Residency::Blank);
            return Placed::Other;
        };
        let alpha = if image.color {
            image.data.as_chunks::<4>().0.iter().map(|px| px[3]).collect()
        } else {
            coretext_match::unbake_platform_mask_in_place(&mut image.data);
            image.data
        };
        let sigma = (blur_px * 0.5).min(MAX_SIGMA_PX);
        let mask = if sigma > 0.05 {
            blur_alpha(&alpha, image.w, image.h, sigma)
                .map(|(bdata, bw, bh, rad)| (bdata, bw, bh, image.left - rad as i32, image.top + rad as i32))
        } else {
            Some((alpha, image.w, image.h, image.left, image.top))
        };
        match mask.and_then(|(data, w, h, left, top)| atlas.put(w, h, &data, left, top)) {
            Some(a) => {
                atlas.map.insert(key, Residency::Uploaded(a));
                out.push(atlas_quad(a, fx, fy, ink, byte));
            }
            None => atlas.map.insert(key, Residency::Blank).map(|_| ()).unwrap_or(()),
        }
        Placed::Other
    }
}

#[cfg(test)]
mod blur_parity_tests {
    use super::*;

    fn blur_alpha_ref(src: &[u8], w: u32, h: u32, sigma: f32) -> (Vec<u8>, u32, u32, u32) {
        let sigma = sigma.min(MAX_SIGMA_PX);
        let rad = (3.0 * sigma).ceil().max(1.0) as u32;
        let (bw, bh) = (w + rad * 2, h + rad * 2);
        let r = rad as usize;
        let inv_two_s2 = -0.5 / (sigma * sigma);
        let mut kernel = vec![1.0f32];
        let mut sum = 1.0f32;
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
        let mut tmp = vec![0.0f32; bwu * hu];
        for y in 0..hu {
            let srow = &src[y * wu..(y + 1) * wu];
            let drow = &mut tmp[y * bwu..(y + 1) * bwu];
            for (bx, dst) in drow.iter_mut().enumerate() {
                let sx = bx as isize - r as isize;
                let mut acc = if sx >= 0 && (sx as usize) < wu { srow[sx as usize] as f32 * kernel[0] } else { 0.0 };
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
        let mut dst = vec![0u8; bwu * bhu];
        for by in 0..bhu {
            let sy = by as isize - r as isize;
            let lo = (sy - r as isize).max(0) as usize;
            let hi = (sy + r as isize + 1).min(hu as isize).max(0) as usize;
            let out_row = &mut dst[by * bwu..(by + 1) * bwu];
            if lo >= hi {
                continue;
            }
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
        (dst, bw, bh, rad)
    }

    #[test]
    fn blur_alpha_hoisted_accum_matches_reference_bit_for_bit() {
        for (w, h, sigma) in [(5u32, 3u32, 0.25f32), (7, 11, 1.75), (9, 4, 6.5)] {
            let src: Vec<u8> = (0..(w * h) as usize).map(|i| ((i * 73 + 19) % 256) as u8).collect();
            let got = blur_alpha(&src, w, h, sigma).expect("valid blur");
            let expected = blur_alpha_ref(&src, w, h, sigma);
            assert_eq!(got, expected);
        }
        assert!(blur_alpha(&[255u8; 3], 2, 2, 1.0).is_none());
    }
}
