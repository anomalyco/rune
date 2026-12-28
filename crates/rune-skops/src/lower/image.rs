//! Shader rasterization, image placement, and nine-patch / lattice subdivision helpers.

use rune_image::pixels::{ImageAtlas, Pixels};
use rune_paint::{
    ColorFilter, Instance, KIND_IMAGE, PaintShader, ShaderImage, ShaderSampling, pack_fade,
    premul_to_straight_rgba, shader_consts,
};

use super::geom::{apply_clip_radii, placed_image_flags};
use crate::matrix::{Matrix, is_empty_ltrb, ltrb_to_xywh};
use crate::paint::ImageData;

const EMPTY_TEXEL: [u8; 4] = [0, 0, 0, 0];

/// Maximum single-axis dimension when rasterizing a [`PaintShader`] into a temporary atlas image.
const MAX_SHADER_RASTER_DIM: u32 = 4096;

/// Builds a [`ShaderImage`] slice index-aligned with `images`.
pub(super) fn borrow_shader_images(images: &[ImageData]) -> Vec<ShaderImage<'_>> {
    let fallback = ShaderImage::new(1, 1, &EMPTY_TEXEL);
    images
        .iter()
        .filter_map(|img| img.as_shader_image().or(fallback))
        .collect()
}

/// Rasterizes `shader` (in local coordinates transformed by `ctm`) over integer device-pixel
/// rectangle `bounds = [x0, y0, x1, y1]`, applying `alpha` and optional `color_filter`, and returns
/// a straight-alpha sRGB [`Pixels`] ready for [`ImageAtlas::place`].
pub(super) fn rasterize_shader_pixels(
    shader: &PaintShader,
    ctm: Matrix,
    alpha: f32,
    color_filter: Option<&ColorFilter>,
    bounds: [i32; 4],
    pic_images: &[ImageData],
    srgb_blend: bool,
) -> Option<Pixels> {
    let w = (bounds[2] - bounds[0]).max(0) as u32;
    let h = (bounds[3] - bounds[1]).max(0) as u32;
    if w == 0 || h == 0 || w > MAX_SHADER_RASTER_DIM || h > MAX_SHADER_RASTER_DIM {
        return None;
    }
    let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut buf = vec![0u8; len];
    let shader_images = borrow_shader_images(pic_images);
    let wrapped;
    let active = if ctm.is_identity() {
        shader
    } else {
        wrapped = PaintShader::WithLocalMatrix {
            shader: Box::new(shader.clone()),
            matrix: ctm.as_local_matrix(),
        };
        &wrapped
    };
    active.rasterize_rgba_premul(
        w,
        h,
        [bounds[0] as f32, bounds[1] as f32],
        &shader_images,
        srgb_blend,
        &mut buf,
    );
    let a = if alpha.is_finite() { alpha.clamp(0.0, 1.0) } else { 0.0 };
    if a < 1.0 - 1e-5 || color_filter.is_some() {
        for px in buf.chunks_exact_mut(4) {
            let mut c = [
                f32::from(px[0]) / 255.0 * a,
                f32::from(px[1]) / 255.0 * a,
                f32::from(px[2]) / 255.0 * a,
                f32::from(px[3]) / 255.0 * a,
            ];
            if let Some(cf) = color_filter {
                c = cf.apply_premul(c, srgb_blend);
            }
            px[0] = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
            px[3] = (c[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    premul_to_straight_rgba(&mut buf, false, !srgb_blend);
    Some(Pixels::from_rgba(w, h, buf))
}

/// Places `pixels` into `atlas` and emits a `KIND_IMAGE` instance covering `dst_ltrb`.
pub(super) fn emit_placed_pixels(
    out: &mut Vec<Instance>,
    atlas: &mut ImageAtlas,
    pixels: &Pixels,
    src_norm: Option<([f32; 2], [f32; 2])>,
    dst_ltrb: [f32; 4],
    radii: [f32; 4],
    alpha: f32,
    sampling: ShaderSampling,
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) -> bool {
    if is_empty_ltrb(dst_ltrb) || is_empty_ltrb(clip) {
        return false;
    }
    let rect = ltrb_to_xywh(dst_ltrb);
    let Some(placed) = atlas.place(pixels, [rect[2], rect[3]]) else {
        return false;
    };
    let mut flags = placed_image_flags(&placed);
    if sampling == ShaderSampling::Nearest {
        flags |= shader_consts::IMAGE_FLAG_NEAREST;
    }
    let [x, y, iw, ih] = placed.rect.map(|v| v as f32);
    let (border, wrap_param, uv) = match src_norm {
        None => ([0.0; 4], 1.0, [x, y, iw, ih]),
        Some((crop, span)) => {
            let cx = crop[0] * iw;
            let cy = crop[1] * ih;
            if (cx - cx.round()).abs() > 1e-4 || (cy - cy.round()).abs() > 1e-4 {
                let bw = rect[2] / span[0];
                let bh = rect[3] / span[1];
                let bx = rect[0] - crop[0] * bw;
                let by = rect[1] - crop[1] * bh;
                if bw > 0.0 && bh > 0.0 && [bx, by, bw, bh].iter().all(|v| v.is_finite()) {
                    (
                        [bx, by, bw, bh],
                        shader_consts::IMAGE_WRAP_EXTEND as f32,
                        [x, y, iw, ih],
                    )
                } else {
                    ([0.0; 4], 1.0, [x + cx.round(), y + cy.round(), span[0] * iw, span[1] * ih])
                }
            } else {
                ([0.0; 4], 1.0, [x + cx.round(), y + cy.round(), span[0] * iw, span[1] * ih])
            }
        }
    };
    let mut inst = Instance {
        rect,
        radii,
        fill: [0.0, 0.0, 0.0, alpha.clamp(0.0, 1.0)],
        border,
        params: [placed.page as f32, KIND_IMAGE, flags as f32, wrap_param],
        uv,
        clip,
        fade: pack_fade([0.0; 4], clip, clip),
    };
    apply_clip_radii(&mut inst, clip_radii);
    out.push(inst);
    true
}

/// One 1D interval produced by [`compute_lattice_bands`].
#[derive(Clone, Copy, Debug)]
pub(super) struct LatticeBand {
    pub src: [f32; 2],
    pub dst: [f32; 2],
    /// Original `0..=divs.len()` band index (for indexing `rect_types` and `colors`).
    pub index: usize,
}

/// Splits `[src_lo, src_hi]` along `divs` into alternating fixed (even) and scalable (odd) bands
/// mapped onto `[dst_lo, dst_hi]`, matching `SkLatticeIter`.
pub(super) fn compute_lattice_bands(
    divs: &[i32],
    src_lo: i32,
    src_hi: i32,
    dst_lo: f32,
    dst_hi: f32,
) -> Vec<LatticeBand> {
    if src_hi <= src_lo || !dst_lo.is_finite() || !dst_hi.is_finite() || dst_hi <= dst_lo {
        return Vec::new();
    }
    let mut edges = Vec::with_capacity(divs.len() + 2);
    edges.push(src_lo);
    let mut prev = src_lo;
    for &d in divs {
        let clamped = d.clamp(prev, src_hi);
        edges.push(clamped);
        prev = clamped;
    }
    edges.push(src_hi);

    let mut fixed_sum = 0.0_f32;
    let mut stretch_sum = 0.0_f32;
    for i in 0..edges.len() - 1 {
        let len = (edges[i + 1] - edges[i]).max(0) as f32;
        if i % 2 == 0 {
            fixed_sum += len;
        } else {
            stretch_sum += len;
        }
    }
    let dst_len = dst_hi - dst_lo;
    let (fixed_scale, stretch_scale) = if fixed_sum >= dst_len && fixed_sum > 0.0 {
        (dst_len / fixed_sum, 0.0)
    } else if stretch_sum > 0.0 {
        (1.0, (dst_len - fixed_sum) / stretch_sum)
    } else if fixed_sum > 0.0 {
        (dst_len / fixed_sum, 0.0)
    } else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(edges.len() - 1);
    let mut cur = dst_lo;
    for i in 0..edges.len() - 1 {
        let s0 = edges[i] as f32;
        let s1 = edges[i + 1] as f32;
        let slen = (s1 - s0).max(0.0);
        if slen <= 0.0 {
            continue;
        }
        let dlen = slen * if i % 2 == 0 { fixed_scale } else { stretch_scale };
        let next = (cur + dlen).min(dst_hi);
        if next > cur {
            out.push(LatticeBand { src: [s0, s1], dst: [cur, next], index: i });
        }
        cur = next;
    }
    out
}
