//! Layer bounds computation, rectangular viewport clipping, and bilinear image compositing.

use crate::aaa::Scratch;
use crate::geom::Transform;

use crate::blit::mask::rasterize_path_mask_tight;
use crate::blit::pixmap::{Pixmap, mul255, scale_premul};
use crate::compile::FilterPlan;
use crate::compile::shapes::{concat_tf, invert_tf, map_pt, transform_rect_aabb};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::{PathBuf, PathBuilder};
use crate::xml::{PreserveAspectRatio, ViewBox, view_box_transform};

pub(super) fn compute_layer_rect(
    layer_bbox_root: Option<[f32; 4]>,
    root_tf: Transform,
    parent_origin: [i32; 2],
    parent_w: u32,
    parent_h: u32,
    filter: Option<&FilterPlan>,
    budget: &CompileBudget,
) -> Result<Option<[i32; 4]>, SvgError> {
    let wi = i32::try_from(parent_w)
        .map_err(|_| SvgError::new("SVG layer bounds are out of range"))?;
    let hi = i32::try_from(parent_h)
        .map_err(|_| SvgError::new("SVG layer bounds are out of range"))?;
    let max_l = parent_origin[0]
        .checked_sub(wi.checked_mul(2).ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let max_t = parent_origin[1]
        .checked_sub(hi.checked_mul(2).ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let max_r = max_l
        .checked_add(wi.checked_mul(5).ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let max_b = max_t
        .checked_add(hi.checked_mul(5).ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;

    let Some(root_b) = layer_bbox_root else {
        // Empty layer (or flood-only filter): allocate parent bounds if filtered, else skip.
        if filter.is_some() {
            return Ok(Some([
                parent_origin[0],
                parent_origin[1],
                parent_w as i32,
                parent_h as i32,
            ]));
        }
        return Ok(None);
    };
    let dev_b = transform_rect_aabb(root_tf, root_b);
    if !dev_b.iter().all(|v| v.is_finite()) {
        return Err(SvgError::new("SVG layer size is invalid"));
    }
    let bw = dev_b[2] - dev_b[0];
    let bh = dev_b[3] - dev_b[1];
    if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
        if filter.is_some() {
            return Ok(Some([
                parent_origin[0],
                parent_origin[1],
                parent_w as i32,
                parent_h as i32,
            ]));
        }
        return Ok(None);
    }

    // Match `rune-image`'s checked i32 layer-bound contract: non-filtered layers pad by 2 px
    // (rejecting saturating i32::MIN), filtered layers pad by 0 px (rejecting i32::MAX overflow).
    let pad: i32 = if filter.is_none() { 2 } else { 0 };
    let grow = u32::try_from(pad.checked_mul(2).ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?)
        .map_err(|_| SvgError::new("SVG layer bounds are out of range"))?;
    let x0 = (dev_b[0].floor() as i32)
        .checked_sub(pad)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let y0 = (dev_b[1].floor() as i32)
        .checked_sub(pad)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let rw = (bw.ceil() as u32)
        .max(1)
        .checked_add(grow)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let rh = (bh.ceil() as u32)
        .max(1)
        .checked_add(grow)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let rw_i = i32::try_from(rw).map_err(|_| SvgError::new("SVG layer bounds are out of range"))?;
    let rh_i = i32::try_from(rh).map_err(|_| SvgError::new("SVG layer bounds are out of range"))?;
    let x1 = x0
        .checked_add(rw_i)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
    let y1 = y0
        .checked_add(rh_i)
        .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;

    // Expand slightly for filter blur/offset margin within parent bounds.
    let (fx0, fy0, fx1, fy1) = if let Some(fp) = filter {
        if let Some(reg) = fp.region_user {
            let rb = transform_rect_aabb(concat_tf(root_tf, fp.owner_ctm), reg);
            if rb.iter().all(|v| v.is_finite()) {
                (
                    x0.min(rb[0].floor() as i32),
                    y0.min(rb[1].floor() as i32),
                    x1.max(rb[2].ceil() as i32),
                    y1.max(rb[3].ceil() as i32),
                )
            } else {
                (x0, y0, x1, y1)
            }
        } else {
            (x0.saturating_sub(16), y0.saturating_sub(16), x1.saturating_add(16), y1.saturating_add(16))
        }
    } else {
        (x0, y0, x1, y1)
    };

    // Clamp against expanded bounds `[-2W..3W, -2H..3H]` first (checks oversized layer cap),
    // then clip to parent surface `[parent_origin .. parent_origin + parent_size]` for actual alloc.
    let fl = fx0.max(max_l);
    let ft = fy0.max(max_t);
    let fr = fx1.min(max_r);
    let fb = fy1.min(max_b);
    if fl >= fr || ft >= fb {
        return Ok(None);
    }
    let f_w = (fr - fl) as u32;
    let f_h = (fb - ft) as u32;
    if f_w > budget.max_side || f_h > budget.max_side {
        return Err(SvgError::new("SVG layer exceeds maximum side"));
    }

    let cl = fl.max(parent_origin[0]);
    let ct = ft.max(parent_origin[1]);
    let cr = fr.min(parent_origin[0] + wi);
    let cb = fb.min(parent_origin[1] + hi);
    if cl >= cr || ct >= cb {
        return Ok(None);
    }
    Ok(Some([cl, ct, cr - cl, cb - ct]))
}

pub(super) fn apply_rect_clip(
    pm: &mut Pixmap,
    rect: [f32; 4],
    tf: Transform,
    scratch: &mut Scratch,
    mask_buf: &mut Vec<u8>,
    builder: &mut PathBuilder,
    dev_path: &mut PathBuf,
) {
    builder.clear();
    builder.move_to(rect[0], rect[1]);
    builder.line_to(rect[2], rect[1]);
    builder.line_to(rect[2], rect[3]);
    builder.line_to(rect[0], rect[3]);
    builder.close();
    if !builder.finish_into(dev_path) {
        return;
    }
    if !dev_path.transform_in_place(tf) {
        return;
    }
    let w = pm.width() as usize;
    let h = pm.height() as usize;
    let Some([x0, y0, x1, y1]) = rasterize_path_mask_tight(
        dev_path,
        crate::aaa::Rule::NonZero,
        w,
        h,
        false,
        scratch,
        mask_buf,
    ) else {
        pm.clear();
        mask_buf.clear();
        return;
    };
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let cw = x1 - x0;
    let row_bytes = w * 4;
    let data = pm.data_mut();
    if y0 > 0 {
        data[..y0 * row_bytes].fill(0);
    }
    for y in y0..y1 {
        let pm_row = y * row_bytes;
        if x0 > 0 {
            data[pm_row..pm_row + x0 * 4].fill(0);
        }
        let src_row = (y - y0) * cw;
        for (px, &m) in data[pm_row + x0 * 4..pm_row + x1 * 4]
            .chunks_exact_mut(4)
            .zip(&mask_buf[src_row..src_row + cw])
        {
            if m == 0 {
                px.copy_from_slice(&[0, 0, 0, 0]);
            } else if m < 255 {
                let k = u16::from(m);
                px[0] = mul255(px[0], k);
                px[1] = mul255(px[1], k);
                px[2] = mul255(px[2], k);
                px[3] = mul255(px[3], k);
            }
        }
        if x1 < w {
            data[pm_row + x1 * 4..pm_row + row_bytes].fill(0);
        }
    }
    if y1 < h {
        data[y1 * row_bytes..h * row_bytes].fill(0);
    }
    // Reset length in O(1) while keeping capacity so callers inspecting `mask_buf` observe no residue.
    mask_buf.clear();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_image(
    dst: &mut Pixmap,
    src: &Pixmap,
    dst_rect: [f32; 4],
    dev_ctm: Transform,
    opacity: f32,
    par: PreserveAspectRatio,
) {
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if op_u8 == 0 {
        return;
    }
    let [dx, dy, dw, dh] = dst_rect;
    if dw <= 0.0 || dh <= 0.0 {
        return;
    }
    let vb = ViewBox {
        x: 0.0,
        y: 0.0,
        w: src.width() as f32,
        h: src.height() as f32,
    };
    let fit = view_box_transform(vb, dx, dy, dw, dh, par);
    let img_to_dev = concat_tf(dev_ctm, fit);
    let Some(dev_to_img) = invert_tf(img_to_dev) else {
        return;
    };
    let Some(dev_to_local) = invert_tf(dev_ctm) else {
        return;
    };
    let bounds = transform_rect_aabb(dev_ctm, [dx, dy, dx + dw, dy + dh]);
    let x0 = (bounds[0].floor() as i32).max(0) as u32;
    let y0 = (bounds[1].floor() as i32).max(0) as u32;
    let x1 = (bounds[2].ceil() as i32).clamp(0, dst.width() as i32) as u32;
    let y1 = (bounds[3].ceil() as i32).clamp(0, dst.height() as i32) as u32;
    let sw = src.width() as f32;
    let sh = src.height() as f32;

    for y in y0..y1 {
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let (lx, ly) = map_pt(dev_to_local, px, py);
            if lx < dx || lx > dx + dw || ly < dy || ly > dy + dh {
                continue;
            }
            let (sx, sy) = map_pt(dev_to_img, px, py);
            if sx < 0.0 || sx > sw || sy < 0.0 || sy > sh {
                continue;
            }
            let sample = scale_premul(src.sample_bilinear(sx, sy), op_u8);
            dst.blend_pixel_over(x, y, sample);
        }
    }
}
