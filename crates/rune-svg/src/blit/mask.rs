//! Non-recursive path coverage rasterization (`aaa` + `zeno` fallback + `crispEdges`),
//! `<clipPath>` alpha masks, and `<mask>` luminance/alpha application.

use zeno::{Command, Fill, Format, Mask as ZenoMask, Origin, Scratch, Transform, Vector};

use crate::aaa::{self, Rule};
use crate::blit::pixmap::{Pixmap, mul255};
use crate::compile::ClipPlan;
use crate::compile::defs::{MaskType, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, transform_rect_aabb};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::{PathBuf, Segment};

/// Rasterizes `path` (already in layer-local device pixels) into `out` (`w * h` bytes, cleared first).
pub(crate) fn rasterize_path_mask(
    path: &PathBuf,
    rule: Rule,
    w: usize,
    h: usize,
    crisp_edges: bool,
    scratch: &mut Scratch,
    out: &mut [u8],
) {
    out.fill(0);
    if w == 0 || h == 0 || path.verbs().is_empty() {
        return;
    }
    let b = path.bounds();
    let max_coord = b
        .left()
        .abs()
        .max(b.top().abs())
        .max(b.right().abs())
        .max(b.bottom().abs());
    let ir_w = b.right().ceil() - b.left().floor();
    let ir_h = b.bottom().ceil() - b.top().floor();
    if !crisp_edges
        && max_coord < 30_000.0
        && ir_w > 0.0
        && ir_h > 0.0
        && ir_w <= 4096.0
        && ir_h <= 4096.0
        && (ir_w as u64) * (ir_h as u64) <= 4096 * 4096
    {
        aaa::fill(path, rule, w, h, out);
        return;
    }

    let mut cmds: Vec<Command> = Vec::with_capacity(path.verbs().len());
    for seg in path.segments() {
        match seg {
            Segment::MoveTo(p) => cmds.push(Command::MoveTo([p.x, p.y].into())),
            Segment::LineTo(p) => cmds.push(Command::LineTo([p.x, p.y].into())),
            Segment::QuadTo(c, p) => {
                cmds.push(Command::QuadTo([c.x, c.y].into(), [p.x, p.y].into()))
            }
            Segment::CubicTo(c1, c2, p) => cmds.push(Command::CurveTo(
                [c1.x, c1.y].into(),
                [c2.x, c2.y].into(),
                [p.x, p.y].into(),
            )),
            Segment::ConicTo(c, p, _) => {
                cmds.push(Command::QuadTo([c.x, c.y].into(), [p.x, p.y].into()));
            }
            Segment::Close => cmds.push(Command::Close),
        }
    }
    let style = match rule {
        Rule::NonZero => Fill::NonZero,
        Rule::EvenOdd => Fill::EvenOdd,
    };
    ZenoMask::with_scratch(&cmds[..], scratch)
        .style(style)
        .format(Format::Alpha)
        .origin(Origin::TopLeft)
        .size(w as u32, h as u32)
        .offset(Vector::new(0.0, 0.0))
        .render_into(out, None);

    if crisp_edges {
        for a in out.iter_mut() {
            *a = if *a >= 128 { 255 } else { 0 };
        }
    }
}

/// Evaluates a [`ClipPlan`] (including chained `parent_clip`s and per-shape `child_clip`s)
/// strictly iteratively, unioning siblings within each `<clipPath>` and intersecting nested clips.
pub(crate) fn apply_clip_plan<'a>(
    layer: &mut Pixmap,
    clip: &'a ClipPlan,
    layer_tf: Transform,
    scratch: &mut Scratch,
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
    let mask_bytes = (w as u64).saturating_mul(h as u64);

    let alloc_mask = |budget: &mut CompileBudget| -> Result<Vec<u8>, SvgError> {
        budget.charge_bytes(mask_bytes)?;
        Ok(vec![0u8; w * h])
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

    let release_all = |frames: Vec<ClipEvalFrame<'_>>, tmp: Option<Vec<u8>>, budget: &mut CompileBudget| {
        if let Some(t) = tmp {
            drop(t);
            budget.release_bytes(mask_bytes);
        }
        for f in frames {
            if let Some(p) = f.pending_shape_mask {
                drop(p);
                budget.release_bytes(mask_bytes);
            }
            drop(f.level_mask);
            budget.release_bytes(mask_bytes);
        }
    };

    let mut tmp_mask = alloc_mask(budget)?;
    let root_frame = match make_eval(clip, EvalTarget::Root, budget) {
        Ok(f) => f,
        Err(e) => {
            drop(tmp_mask);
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
            let mut p = sh.path.clone();
            let tf = concat_tf(top.base_tf, sh.ctm);
            if !p.transform_in_place(tf) {
                continue;
            }
            if let Some(sub_clip) = sh.child_clip.as_deref() {
                if depth >= budget.max_xml_depth {
                    release_all(frames, Some(tmp_mask), budget);
                    return Err(SvgError::new("SVG clip path nesting is too deep"));
                }
                let mut shape_mask = match alloc_mask(budget) {
                    Ok(m) => m,
                    Err(e) => {
                        release_all(frames, Some(tmp_mask), budget);
                        return Err(e);
                    }
                };
                rasterize_path_mask(&p, sh.rule, w, h, false, scratch, &mut shape_mask);
                top.pending_shape_mask = Some(shape_mask);
                match make_eval(sub_clip, EvalTarget::ChildShapeIntersect, budget) {
                    Ok(sub_frame) => frames.push(sub_frame),
                    Err(e) => {
                        release_all(frames, Some(tmp_mask), budget);
                        return Err(e);
                    }
                }
            } else {
                rasterize_path_mask(&p, sh.rule, w, h, false, scratch, &mut tmp_mask);
                for (dst, &src) in top.level_mask.iter_mut().zip(tmp_mask.iter()) {
                    if src > *dst {
                        *dst = src;
                    }
                }
            }
            continue;
        }

        if !top.parent_done {
            top.parent_done = true;
            if let Some(parent_clip) = top.clip.parent_clip.as_deref() {
                if depth >= budget.max_xml_depth {
                    release_all(frames, Some(tmp_mask), budget);
                    return Err(SvgError::new("SVG clip path nesting is too deep"));
                }
                match make_eval(parent_clip, EvalTarget::ParentClipIntersect, budget) {
                    Ok(p_frame) => frames.push(p_frame),
                    Err(e) => {
                        release_all(frames, Some(tmp_mask), budget);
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
                drop(tmp_mask);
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

    drop(tmp_mask);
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
    let clip_px = rect_user.map(|[rx, ry, rw, rh]| {
        let full_tf = concat_tf(layer_tf, owner_ctm);
        transform_rect_aabb(full_tf, [rx, ry, rx + rw, ry + rh])
    });

    for y in 0..h {
        let yf = y as f32 + 0.5;
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let xf = x as f32 + 0.5;
            let idx = (row + x as usize) * 4;
            let in_rect = clip_px.is_none_or(|[x0, y0, x1, y1]| {
                xf >= x0 && xf <= x1 && yf >= y0 && yf <= y1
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