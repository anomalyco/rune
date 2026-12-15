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

/// Evaluates a [`ClipPlan`] (including chained `parent_clip`s iteratively) into a layer-sized alpha mask
/// with live buffer charge & release.
pub(crate) fn apply_clip_plan(
    layer: &mut Pixmap,
    clip: &ClipPlan,
    layer_tf: Transform,
    scratch: &mut Scratch,
    budget: &mut CompileBudget,
) -> Result<(), SvgError> {
    let w = layer.width() as usize;
    let h = layer.height() as usize;
    let mask_bytes = (w as u64).saturating_mul(h as u64);
    let mut combined: Option<Vec<u8>> = None;
    let mut cur: Option<&ClipPlan> = Some(clip);
    let mut depth = 0usize;

    while let Some(c) = cur {
        depth += 1;
        if depth > budget.max_xml_depth {
            if combined.is_some() {
                budget.release_bytes(mask_bytes);
            }
            return Err(SvgError::new("SVG clip path nesting is too deep"));
        }
        if let Err(e) = budget.charge_bytes(mask_bytes * 2) {
            if combined.is_some() {
                budget.release_bytes(mask_bytes);
            }
            return Err(e);
        }
        let mut level_mask = vec![0u8; w * h];
        let mut tmp_mask = vec![0u8; w * h];

        let unit_tf = match (c.units, c.owner_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => bbox_to_user_tf(b, Transform::IDENTITY),
            _ => Transform::IDENTITY,
        };
        let base_tf = concat_tf(
            concat_tf(layer_tf, c.owner_ctm),
            concat_tf(c.clip_tf, unit_tf),
        );

        for sh in &c.shapes {
            let mut p = sh.path.clone();
            let tf = concat_tf(base_tf, sh.ctm);
            if !p.transform_in_place(tf) {
                continue;
            }
            rasterize_path_mask(&p, sh.rule, w, h, false, scratch, &mut tmp_mask);
            for (dst, &src) in level_mask.iter_mut().zip(tmp_mask.iter()) {
                if src > *dst {
                    *dst = src;
                }
            }
        }
        drop(tmp_mask);
        budget.release_bytes(mask_bytes);

        match &mut combined {
            Some(acc) => {
                for (d, &s) in acc.iter_mut().zip(level_mask.iter()) {
                    *d = mul255(*d, u16::from(s));
                }
                drop(level_mask);
                budget.release_bytes(mask_bytes);
            }
            None => combined = Some(level_mask),
        }
        cur = c.parent_clip.as_deref();
    }

    if let Some(acc) = combined {
        layer.apply_alpha_mask(&acc);
        drop(acc);
        budget.release_bytes(mask_bytes);
    }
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
                    ((54 * u32::from(pr) + 183 * u32::from(pg) + 18 * u32::from(pb) + 128) >> 8)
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