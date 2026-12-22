//! Non-recursive path coverage rasterization (`aaa` + analytic fallback + `crispEdges`),
//! `<clipPath>` alpha masks, and `<mask>` luminance/alpha application.

use crate::aaa::{self, MAX_AAA_COORD, Mask, Rule, Scratch};
use crate::blit::pixmap::{Pixmap, mul255};
use crate::compile::ClipPlan;
use crate::compile::defs::{MaskType, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, transform_rect_aabb};
use crate::geom::{Fill, Format, Origin, Transform, Vector};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::PathBuf;
use crate::path_stroke::geom::transform_is_identity;

/// Ensures a scratch coverage buffer holds at least `len` bytes without re-zeroing its existing
/// prefix. Callers must overwrite `0..len` before reading (for example via
/// [`rasterize_path_mask_tight`]).
#[inline]
pub(crate) fn ensure_mask_len(buf: &mut Vec<u8>, len: usize) {
    if buf.len() < len {
        buf.resize(len, 0);
    }
}

/// Ensures a scratch coverage buffer holds at least `len` bytes without re-zeroing its existing
/// prefix. Callers must preserve the invariant that retained bytes are already zeroed.
#[cfg(test)]
#[inline]
pub(crate) fn ensure_zeroed_mask(buf: &mut Vec<u8>, len: usize) {
    ensure_mask_len(buf, len);
}

/// Zeroes only the `[x0, y0, x1, y1]` rectangle inside a row-major mask slice with row `stride`,
/// clamping safely against `stride` and `mask.len()`.
#[cfg(test)]
#[inline]
pub(crate) fn clear_mask_rect(mask: &mut [u8], stride: usize, rect: [u32; 4]) {
    if stride == 0 || mask.is_empty() || rect[3] <= rect[1] {
        return;
    }
    let x0 = (rect[0] as usize).min(stride);
    let x1 = (rect[2] as usize).min(stride);
    if x1 <= x0 {
        return;
    }
    for y in rect[1] as usize..rect[3] as usize {
        let Some(row) = y.checked_mul(stride) else {
            break;
        };
        let Some(start) = row.checked_add(x0) else {
            break;
        };
        if start >= mask.len() {
            break;
        }
        let end = row.saturating_add(x1).min(mask.len());
        mask[start..end].fill(0);
    }
}

fn clipped_mask_bounds(
    path: &PathBuf,
    w: usize,
    h: usize,
    crisp_edges: bool,
) -> Option<([usize; 4], bool)> {
    if w == 0 || h == 0 || path.verbs().is_empty() {
        return None;
    }
    let b = path.bounds();
    let x0_f = f64::from(b.left()).floor();
    let y0_f = f64::from(b.top()).floor();
    let x1_f = f64::from(b.right()).ceil();
    let y1_f = f64::from(b.bottom()).ceil();
    if !(x0_f.is_finite() && y0_f.is_finite() && x1_f.is_finite() && y1_f.is_finite()) {
        return None;
    }
    let max_x = f64::from(w.min(i32::MAX as usize) as u32);
    let max_y = f64::from(h.min(i32::MAX as usize) as u32);
    let x0 = x0_f.clamp(0.0, max_x) as usize;
    let y0 = y0_f.clamp(0.0, max_y) as usize;
    let x1 = x1_f.clamp(0.0, max_x) as usize;
    let y1 = y1_f.clamp(0.0, max_y) as usize;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let use_aaa = !crisp_edges
        && x1_f - x0_f <= 4096.0
        && y1_f - y0_f <= 4096.0
        && [b.left(), b.top(), b.right(), b.bottom()]
            .iter()
            .all(|v| v.abs() <= MAX_AAA_COORD)
        && path
            .points()
            .iter()
            .all(|p| p.x.abs() <= MAX_AAA_COORD && p.y.abs() <= MAX_AAA_COORD);
    Some(([x0, y0, x1, y1], use_aaa))
}

/// Rasterizes `path` (already in layer-local device pixels) into `out` (`w * h` bytes, assumed
/// zeroed on entry), returning the clipped dirty rectangle `[x0, y0, x1, y1]` when any region may
/// have been written. Pixels outside the returned rectangle are left untouched.
pub(crate) fn rasterize_path_mask_bounded(
    path: &PathBuf,
    rule: Rule,
    w: usize,
    h: usize,
    crisp_edges: bool,
    scratch: &mut Scratch,
    out: &mut [u8],
) -> Option<[u32; 4]> {
    let needed = w.checked_mul(h)?;
    if out.len() < needed {
        return None;
    }
    let ([x0, y0, x1, y1], use_aaa) = clipped_mask_bounds(path, w, h, crisp_edges)?;
    if use_aaa {
        return aaa::fill_bounded_with_scratch(path, rule, w, h, scratch, &mut out[..needed]);
    }
    let style = match rule {
        Rule::NonZero => Fill::NonZero,
        Rule::EvenOdd => Fill::EvenOdd,
    };
    let placed = Mask::from_path(path, scratch)
        .style(style)
        .format(Format::Alpha)
        .origin(Origin::TopLeft)
        .offset(Vector::new(-(x0 as f32), -(y0 as f32)))
        .size((x1 - x0) as u32, (y1 - y0) as u32)
        .crisp_edges(crisp_edges)
        .render_into(&mut out[y0 * w + x0..needed], Some(w));
    if placed.width > 0 && placed.height > 0 {
        Some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
    } else {
        None
    }
}

/// Rasterizes `path` (already in layer-local device pixels) into a tightly packed row-major mask
/// of size `(x1 - x0) * (y1 - y0)` at the start of `out`, growing `out` only when shorter than the
/// clipped rectangle. Does not require zeroed input bytes; when returning `Some([x0, y0, x1, y1])`,
/// every byte of `out[..(x1 - x0) * (y1 - y0)]` has been overwritten and trailing bytes are untouched.
pub(crate) fn rasterize_path_mask_tight(
    path: &PathBuf,
    rule: Rule,
    w: usize,
    h: usize,
    crisp_edges: bool,
    scratch: &mut Scratch,
    out: &mut Vec<u8>,
) -> Option<[u32; 4]> {
    if w.checked_mul(h).is_none() {
        return None;
    }
    let ([x0, y0, x1, y1], use_aaa) = clipped_mask_bounds(path, w, h, crisp_edges)?;
    if use_aaa {
        return aaa::fill_tight_with_scratch(path, rule, w, h, scratch, out);
    }
    let cw = x1 - x0;
    let ch = y1 - y0;
    let tight_len = cw.checked_mul(ch)?;
    ensure_mask_len(out, tight_len);
    let style = match rule {
        Rule::NonZero => Fill::NonZero,
        Rule::EvenOdd => Fill::EvenOdd,
    };
    let placed = Mask::from_path(path, scratch)
        .style(style)
        .format(Format::Alpha)
        .origin(Origin::TopLeft)
        .offset(Vector::new(-(x0 as f32), -(y0 as f32)))
        .size(cw as u32, ch as u32)
        .crisp_edges(crisp_edges)
        .render_into(&mut out[..tight_len], None);
    if placed.width > 0 && placed.height > 0 {
        Some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
    } else {
        None
    }
}

/// Evaluates a [`ClipPlan`] (including chained `parent_clip`s and per-shape `child_clip`s)
/// strictly iteratively, unioning siblings within each `<clipPath>` and intersecting nested clips.
///
/// Reuses `dev_path` for per-shape transforms and `tmp_mask` as a tight-bbox scratch buffer
/// (does not require zeroed bytes on entry and may leave non-zero bytes on exit).
pub(crate) fn apply_clip_plan<'a>(
    layer: &mut Pixmap,
    clip: &'a ClipPlan,
    layer_tf: Transform,
    scratch: &mut Scratch,
    dev_path: &mut PathBuf,
    tmp_mask: &mut Vec<u8>,
    budget: &mut CompileBudget,
) -> Result<(), SvgError> {
    enum EvalTarget {
        Root,
        ChildShapeIntersect,
        ParentClipIntersect,
    }
    struct ClipEvalFrame<'a> {
        clip: &'a ClipPlan,
        base_tf: Transform,
        level_mask: Vec<u8>,
        next_shape: usize,
        pending_shape_mask: Option<Vec<u8>>,
        parent_done: bool,
        target: EvalTarget,
    }

    let w = layer.width() as usize;
    let h = layer.height() as usize;
    let Some(total) = w.checked_mul(h) else {
        return Ok(());
    };
    let mask_bytes = (w as u64).saturating_mul(h as u64);

    let alloc_mask = |budget: &mut CompileBudget| -> Result<Vec<u8>, SvgError> {
        budget.charge_bytes(mask_bytes)?;
        Ok(vec![0u8; total])
    };
    let make_eval = |c: &'a ClipPlan,
                     target: EvalTarget,
                     budget: &mut CompileBudget|
     -> Result<ClipEvalFrame<'a>, SvgError> {
        let level_mask = alloc_mask(budget)?;
        let unit_tf = match (c.units, c.owner_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => bbox_to_user_tf(b, Transform::IDENTITY),
            _ => Transform::IDENTITY,
        };
        let base_tf = concat_tf(
            concat_tf(layer_tf, c.owner_ctm),
            concat_tf(c.clip_tf, unit_tf),
        );
        Ok(ClipEvalFrame {
            clip: c,
            base_tf,
            level_mask,
            next_shape: 0,
            pending_shape_mask: None,
            parent_done: false,
            target,
        })
    };

    let release_all = |frames: Vec<ClipEvalFrame<'_>>, budget: &mut CompileBudget| {
        budget.release_bytes(mask_bytes);
        for f in frames {
            if let Some(p) = f.pending_shape_mask {
                drop(p);
                budget.release_bytes(mask_bytes);
            }
            drop(f.level_mask);
            budget.release_bytes(mask_bytes);
        }
    };

    budget.charge_bytes(mask_bytes)?;
    let root_frame = match make_eval(clip, EvalTarget::Root, budget) {
        Ok(f) => f,
        Err(e) => {
            budget.release_bytes(mask_bytes);
            return Err(e);
        }
    };
    let mut frames: Vec<ClipEvalFrame<'_>> = vec![root_frame];

    while !frames.is_empty() {
        let depth = frames.len();
        let top = frames.last_mut().expect("non-empty frames");
        if top.next_shape < top.clip.shapes.len() {
            let sh = &top.clip.shapes[top.next_shape];
            top.next_shape += 1;
            let tf = concat_tf(top.base_tf, sh.ctm);
            let p: &PathBuf = if transform_is_identity(&tf) {
                &sh.path
            } else {
                dev_path.copy_from(&sh.path);
                if !dev_path.transform_in_place(tf) {
                    continue;
                }
                dev_path
            };
            if let Some(sub_clip) = sh.child_clip.as_deref() {
                if depth >= budget.max_xml_depth {
                    release_all(frames, budget);
                    return Err(SvgError::new("SVG clip path nesting is too deep"));
                }
                let mut shape_mask = match alloc_mask(budget) {
                    Ok(m) => m,
                    Err(e) => {
                        release_all(frames, budget);
                        return Err(e);
                    }
                };
                let _ = rasterize_path_mask_bounded(
                    p,
                    sh.rule,
                    w,
                    h,
                    false,
                    scratch,
                    &mut shape_mask,
                );
                top.pending_shape_mask = Some(shape_mask);
                match make_eval(sub_clip, EvalTarget::ChildShapeIntersect, budget) {
                    Ok(sub_frame) => frames.push(sub_frame),
                    Err(e) => {
                        release_all(frames, budget);
                        return Err(e);
                    }
                }
            } else if let Some([x0, y0, x1, y1]) =
                rasterize_path_mask_tight(p, sh.rule, w, h, false, scratch, tmp_mask)
            {
                let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
                let cw = x1 - x0;
                for y in y0..y1 {
                    let dst_row = y * w + x0;
                    let src_row = (y - y0) * cw;
                    for (dst, &src) in top.level_mask[dst_row..dst_row + cw]
                        .iter_mut()
                        .zip(&tmp_mask[src_row..src_row + cw])
                    {
                        if src > *dst {
                            *dst = src;
                        }
                    }
                }
            }
            continue;
        }

        if !top.parent_done {
            top.parent_done = true;
            if let Some(parent_clip) = top.clip.parent_clip.as_deref() {
                if depth >= budget.max_xml_depth {
                    release_all(frames, budget);
                    return Err(SvgError::new("SVG clip path nesting is too deep"));
                }
                match make_eval(parent_clip, EvalTarget::ParentClipIntersect, budget) {
                    Ok(p_frame) => frames.push(p_frame),
                    Err(e) => {
                        release_all(frames, budget);
                        return Err(e);
                    }
                }
                continue;
            }
        }

        let done = frames.pop().expect("clip eval frame");
        match done.target {
            EvalTarget::Root => {
                layer.apply_alpha_mask(&done.level_mask);
                drop(done.level_mask);
                budget.release_bytes(mask_bytes);
                budget.release_bytes(mask_bytes);
                return Ok(());
            }
            EvalTarget::ChildShapeIntersect => {
                let parent = frames.last_mut().expect("parent frame");
                if let Some(mut shape_mask) = parent.pending_shape_mask.take() {
                    for ((dst, sm), &sub_a) in parent
                        .level_mask
                        .iter_mut()
                        .zip(shape_mask.iter_mut())
                        .zip(done.level_mask.iter())
                    {
                        let clipped = mul255(*sm, u16::from(sub_a));
                        if clipped > *dst {
                            *dst = clipped;
                        }
                    }
                    drop(shape_mask);
                    budget.release_bytes(mask_bytes);
                }
                drop(done.level_mask);
                budget.release_bytes(mask_bytes);
            }
            EvalTarget::ParentClipIntersect => {
                let parent = frames.last_mut().expect("parent frame");
                for (d, &s) in parent.level_mask.iter_mut().zip(done.level_mask.iter()) {
                    *d = mul255(*d, u16::from(s));
                }
                drop(done.level_mask);
                budget.release_bytes(mask_bytes);
            }
        }
    }

    budget.release_bytes(mask_bytes);
    Ok(())
}

/// Applies an already-rendered `<mask>` pixmap to `layer` using `mask-type="alpha"` or
/// `mask-type="luminance"` (`(54*pr + 183*pg + 18*pb + 128) >> 8`).
pub(crate) fn apply_rendered_mask(
    layer: &mut Pixmap,
    mask_pm: &Pixmap,
    mask_type: MaskType,
    rect_user: Option<[f32; 4]>,
    owner_ctm: Transform,
    layer_tf: Transform,
) {
    let w = layer.width();
    let h = layer.height();
    let clip_px = match rect_user {
        Some([rx, ry, rw, rh]) => {
            if !(rx.is_finite()
                && ry.is_finite()
                && rw.is_finite()
                && rh.is_finite()
                && (rx + rw).is_finite()
                && (ry + rh).is_finite()
                && rw > 0.0
                && rh > 0.0)
            {
                layer.clear();
                return;
            }
            let full_tf = concat_tf(layer_tf, owner_ctm);
            let aabb = transform_rect_aabb(full_tf, [rx, ry, rx + rw, ry + rh]);
            if !aabb.iter().all(|v| v.is_finite()) || aabb[2] <= aabb[0] || aabb[3] <= aabb[1] {
                layer.clear();
                return;
            }
            Some(aabb)
        }
        None => None,
    };

    for y in 0..h {
        let yf = y as f32 + 0.5;
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let xf = x as f32 + 0.5;
            let idx = (row + x as usize) * 4;
            let in_rect = clip_px.is_none_or(|[x0, y0, x1, y1]| {
                xf >= x0 && xf < x1 && yf >= y0 && yf < y1
            });
            if !in_rect {
                layer.data_mut()[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let pr = mask_pm.data()[idx];
            let pg = mask_pm.data()[idx + 1];
            let pb = mask_pm.data()[idx + 2];
            let pa = mask_pm.data()[idx + 3];
            let factor = match mask_type {
                MaskType::Alpha => pa,
                MaskType::Luminance => {
                    ((54 * u32::from(pr) + 183 * u32::from(pg) + 18 * u32::from(pb) + 127) / 255)
                        .min(255) as u8
                }
            };
            let px = &mut layer.data_mut()[idx..idx + 4];
            if factor == 0 {
                px.copy_from_slice(&[0, 0, 0, 0]);
            } else if factor < 255 {
                let k = u16::from(factor);
                px[0] = mul255(px[0], k);
                px[1] = mul255(px[1], k);
                px[2] = mul255(px[2], k);
                px[3] = mul255(px[3], k);
            }
        }
    }
}