//! Path coverage rasterization (`aaa` + `zeno` fallback + `crispEdges`), `<clipPath>` masks,
//! and `<mask>` luminance/alpha application.

use zeno::{Command, Fill, Format, Mask as ZenoMask, Origin, Scratch, Transform, Vector};

use crate::aaa::{self, Rule};
use crate::blit::pixmap::{Pixmap, mul255};
use crate::compile::defs::{MaskType, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, transform_rect_aabb};
use crate::compile::{ClipPlan, MaskPlan};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::{PathBuf, Segment};

/// Rasterizes `path` (already in layer-local device pixels) into `mask` (`w * h` bytes, cleared first).
///
/// Uses `aaa::fill` (Skia's analytic AA scan converter) for paths whose integer bounds fit inside
/// `4096x4096` and 16.16 fixed-point coordinates, falling back cleanly to `zeno::Mask` for huge
/// off-canvas coordinates or `shape-rendering="crispEdges"`.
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
            Segment::QuadTo(c, p) => cmds.push(Command::QuadTo([c.x, c.y].into(), [p.x, p.y].into())),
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

/// Evaluates a [`ClipPlan`] (including nested `parent_clip`s iteratively) into a layer-sized alpha mask.
pub(crate) fn rasterize_clip_plan(
    clip: &ClipPlan,
    layer_tf: Transform,
    w: usize,
    h: usize,
    scratch: &mut Scratch,
    budget: &mut CompileBudget,
) -> Result<Vec<u8>, SvgError> {
    let mut combined: Option<Vec<u8>> = None;
    let mut cur: Option<&ClipPlan> = Some(clip);
    let mut depth = 0usize;

    while let Some(c) = cur {
        depth += 1;
        if depth > budget.max_xml_depth {
            return Err(SvgError::new("SVG clip path nesting is too deep"));
        }
        budget.charge_pixmap(w as u32, h as u32)?;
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

        match &mut combined {
            Some(acc) => {
                for (d, &s) in acc.iter_mut().zip(level_mask.iter()) {
                    *d = mul255(*d, u16::from(s));
                }
            }
            None => combined = Some(level_mask),
        }
        cur = c.parent_clip.as_deref();
    }
    Ok(combined.unwrap_or_else(|| vec![0u8; w * h]))
}

/// Evaluates a `<mask>` (`MaskPlan`, including chained `parent_mask`s iteratively) and applies
/// either `mask-type="luminance"` or `mask-type="alpha"` to `layer`.
pub(crate) fn apply_mask_plan(
    layer: &mut Pixmap,
    mask: &MaskPlan,
    layer_tf: Transform,
    vp: [f32; 2],
    current_color: [u8; 4],
    stroke_scale: f32,
    budget: &mut CompileBudget,
) -> Result<(), SvgError> {
    let w = layer.width();
    let h = layer.height();
    let mut cur: Option<&MaskPlan> = Some(mask);
    let mut depth = 0usize;

    while let Some(m) = cur {
        depth += 1;
        if depth > budget.max_xml_depth {
            return Err(SvgError::new("SVG mask nesting is too deep"));
        }
        budget.charge_pixmap(w, h)?;
        let mask_pm = super::render_commands_into_pixmap(
            &m.cmds,
            w,
            h,
            layer_tf,
            vp,
            current_color,
            stroke_scale,
            budget,
        )?;

        let clip_px = m.rect_user.map(|[rx, ry, rw, rh]| {
            let full_tf = concat_tf(layer_tf, m.owner_ctm);
            transform_rect_aabb(full_tf, [rx, ry, rx + rw, ry + rh])
        });

        let mut alpha_mask = vec![0u8; (w as usize) * (h as usize)];
        for y in 0..h {
            let yf = y as f32 + 0.5;
            for x in 0..w {
                let xf = x as f32 + 0.5;
                if let Some([x0, y0, x1, y1]) = clip_px
                    && (xf < x0 || xf > x1 || yf < y0 || yf > y1)
                {
                    continue;
                }
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                let pr = mask_pm.data()[idx];
                let pg = mask_pm.data()[idx + 1];
                let pb = mask_pm.data()[idx + 2];
                let pa = mask_pm.data()[idx + 3];
                let factor = match m.mask_type {
                    MaskType::Alpha => pa,
                    MaskType::Luminance => {
                        ((54 * u32::from(pr) + 183 * u32::from(pg) + 18 * u32::from(pb) + 128)
                            >> 8)
                            .min(255) as u8
                    }
                };
                alpha_mask[(y as usize) * (w as usize) + (x as usize)] = factor;
            }
        }
        layer.apply_alpha_mask(&alpha_mask);
        cur = m.parent_mask.as_deref();
    }
    Ok(())
}