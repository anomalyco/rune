//! Browser Canvas 2D draw-plan exporter built directly on [`IconPlan`] / [`CompiledSvg`].
//!
//! Converts the flat [`DrawCmd`] stream produced by [`super::compile_icon_plan`] into Canvas 2D
//! `Path2D` strings, affine CTMs, clip paths, and resolved solid/gradient paints with zero
//! duplicate SVG/CSS/defs parsing.

use std::fmt::Write as _;

use crate::geom::{Cap, Join, Transform};

use crate::aaa::Rule;
use crate::blit::pixmap::BlendMode;
use crate::compile::defs::{GradientDef, GradientStop, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, invert_tf, map_pt, transform_rect_aabb, viewport_diag};
use crate::compile::{ClipPlan, DrawCmd, IconPlan, MaskPlan, Paint};
use crate::path_stroke::{PathBuf, Segment};

/// Compiled flat Canvas 2D command list for a square colour icon.
#[derive(Clone, Debug)]
pub struct CanvasIconPlan {
    pub px: u32,
    pub ops: Vec<CanvasDrawOp>,
}

/// One Canvas 2D clip path in device pixel space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasClipOp {
    pub path: String,
    pub rule: Rule,
}

/// One Canvas 2D gradient stop.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasGradientStop {
    pub offset: f32,
    pub color: String,
}

/// Resolved Canvas 2D linear gradient coordinates in shape user space.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasLinearGradient {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub stops: Vec<CanvasGradientStop>,
}

/// Resolved Canvas 2D radial gradient coordinates in shape user space.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasRadialGradient {
    pub x0: f64,
    pub y0: f64,
    pub r0: f64,
    pub x1: f64,
    pub y1: f64,
    pub r1: f64,
    pub stops: Vec<CanvasGradientStop>,
}

/// Resolved Canvas 2D paint style.
#[derive(Clone, Debug, PartialEq)]
pub enum CanvasPaint {
    Color(String),
    LinearGradient(CanvasLinearGradient),
    RadialGradient(CanvasRadialGradient),
}

/// Canvas 2D fill attributes for one draw op.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasFill {
    pub paint: CanvasPaint,
    pub rule: Rule,
    pub alpha: f64,
}

/// Canvas 2D stroke attributes for one draw op.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasStroke {
    pub paint: CanvasPaint,
    pub width: f64,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f64,
    pub dash: Vec<f64>,
    pub dash_offset: f64,
    pub alpha: f64,
    pub non_scaling_path: Option<String>,
}

/// One Canvas 2D shape draw operation.
#[derive(Clone, Debug)]
pub struct CanvasDrawOp {
    pub ctm: [f64; 6],
    pub path: String,
    pub clips: Vec<CanvasClipOp>,
    pub fill: Option<CanvasFill>,
    pub stroke: Option<CanvasStroke>,
}

/// Maximum cumulative expanded gradient stops across one exported [`CanvasIconPlan`].
///
/// Compiled gradients share `Arc<[GradientStop]>`, while Canvas 2D owns a formatted
/// `Vec<CanvasGradientStop>` per paint op; capping the total bounds worst-case expansion
/// when many shapes reference the same many-stop gradient.
pub(crate) const MAX_EXPORT_GRADIENT_STOPS: usize = 65_536;

struct StopBudgetExceeded;

#[inline]
fn tf_is_finite(t: Transform) -> bool {
    [t.xx, t.xy, t.yx, t.yy, t.x, t.y].iter().all(|v| v.is_finite())
}

struct LayerState {
    opacity: f64,
    clips_len: usize,
    suppressed: bool,
}

/// Exports `plan` into a flat [`CanvasIconPlan`] for synchronous Canvas 2D execution.
///
/// Returns `None` when the icon produces no visible draw ops, uses a feature not expressible
/// as a flat Canvas 2D pass (such as filters, patterns, embedded images, or non-normal blend modes),
/// or exceeds [`MAX_EXPORT_GRADIENT_STOPS`] cumulative expanded gradient stops.
pub(crate) fn build_canvas_icon_plan(plan: &IconPlan) -> Option<CanvasIconPlan> {
    let (_, _, root_tf) = plan
        .compiled
        .resolve_render_transform(&super::RenderOptions {
            target_px: [plan.px, plan.px],
            view_box_override: None,
            current_color: Some(plan.current_color),
            stroke_scale: plan.stroke_scale,
        })
        .ok()?;
    if !tf_is_finite(root_tf) {
        return None;
    }
    let vp = plan.compiled.viewport_size;
    let mut ops = Vec::new();
    let mut clips: Vec<CanvasClipOp> = Vec::new();
    let mut layers: Vec<LayerState> = Vec::new();
    let mut cur_opacity = 1.0f64;
    let mut suppressed = false;
    let mut remaining_stops = MAX_EXPORT_GRADIENT_STOPS;

    for cmd in &plan.compiled.cmds {
        match cmd {
            DrawCmd::PushLayer {
                opacity,
                blend_mode,
                rect_clip,
                clip,
                mask,
                filter,
                ..
            } => {
                if *blend_mode != BlendMode::Normal || filter.is_some() {
                    return None;
                }
                let prev = LayerState {
                    opacity: cur_opacity,
                    clips_len: clips.len(),
                    suppressed,
                };
                layers.push(prev);
                cur_opacity *= f64::from(opacity.clamp(0.0, 1.0));
                if cur_opacity <= 0.0 {
                    suppressed = true;
                }
                if !suppressed {
                    if let Some((r, tf)) = rect_clip {
                        let dev_tf = concat_tf(root_tf, *tf);
                        if !tf_is_finite(dev_tf) {
                            return None;
                        }
                        let path = rect_path_d(*r, dev_tf)?;
                        clips.push(CanvasClipOp {
                            path,
                            rule: Rule::NonZero,
                        });
                    }
                    if let Some(cp) = clip {
                        if !push_clip_plan(cp, root_tf, &mut clips)? {
                            suppressed = true;
                        }
                    }
                    if !suppressed
                        && let Some(m) = mask
                        && !push_silhouette_mask(m, root_tf, plan.current_color, &mut clips)?
                    {
                        suppressed = true;
                    }
                }
            }
            DrawCmd::PopLayer => {
                if let Some(prev) = layers.pop() {
                    cur_opacity = prev.opacity;
                    clips.truncate(prev.clips_len);
                    suppressed = prev.suppressed;
                }
            }
            DrawCmd::DrawImage { .. } => return None,
            DrawCmd::DrawPath {
                path,
                ctm,
                fill,
                stroke,
                object_bbox,
                ..
            } => {
                if suppressed {
                    continue;
                }
                let dev_tf = concat_tf(root_tf, *ctm);
                if !tf_is_finite(dev_tf) {
                    return None;
                }
                let Some(path_d) = format_path_d(path, None) else {
                    continue;
                };
                if path_d.is_empty() {
                    continue;
                }
                let c_fill = if let Some(f) = fill {
                    let alpha = cur_opacity * f64::from(f.opacity.clamp(0.0, 1.0));
                    if alpha <= 0.0 {
                        None
                    } else {
                        resolve_canvas_paint(
                            &f.paint,
                            *object_bbox,
                            vp,
                            plan.current_color,
                            None,
                            &mut remaining_stops,
                        )
                        .ok()?
                        .map(|paint| CanvasFill {
                            paint,
                            rule: f.rule,
                            alpha,
                        })
                    }
                } else {
                    None
                };
                let c_stroke = if let Some(s) = stroke {
                    let alpha = cur_opacity * f64::from(s.opacity.clamp(0.0, 1.0));
                    let width = if s.non_scaling {
                        f64::from(s.width)
                    } else {
                        f64::from(s.width * plan.stroke_scale)
                    };
                    if alpha <= 0.0 || !width.is_finite() || width <= 0.0 {
                        None
                    } else {
                        resolve_canvas_paint(
                            &s.paint,
                            *object_bbox,
                            vp,
                            plan.current_color,
                            s.non_scaling.then_some(dev_tf),
                            &mut remaining_stops,
                        )
                        .ok()?
                        .map(|paint| CanvasStroke {
                            paint,
                            width,
                            cap: s.cap,
                            join: s.join,
                            miter_limit: f64::from(s.miter_limit),
                            dash: s.dasharray.iter().copied().map(f64::from).collect(),
                            dash_offset: f64::from(s.dashoffset),
                            alpha,
                            non_scaling_path: s
                                .non_scaling
                                .then(|| format_path_d(path, Some(dev_tf)))
                                .flatten(),
                        })
                    }
                } else {
                    None
                };
                if c_fill.is_none() && c_stroke.is_none() {
                    continue;
                }
                ops.push(CanvasDrawOp {
                    ctm: [
                        f64::from(dev_tf.xx),
                        f64::from(dev_tf.xy),
                        f64::from(dev_tf.yx),
                        f64::from(dev_tf.yy),
                        f64::from(dev_tf.x),
                        f64::from(dev_tf.y),
                    ],
                    path: path_d,
                    clips: clips.clone(),
                    fill: c_fill,
                    stroke: c_stroke,
                });
            }
        }
    }

    if ops.is_empty() {
        return None;
    }
    Some(CanvasIconPlan { px: plan.px, ops })
}

fn push_clip_plan(plan: &ClipPlan, root_tf: Transform, out: &mut Vec<CanvasClipOp>) -> Option<bool> {
    if let Some(parent) = &plan.parent_clip
        && !push_clip_plan(parent, root_tf, out)?
    {
        return Some(false);
    }
    if plan.shapes.is_empty() {
        return Some(false);
    }
    let clip_base = match plan.units {
        Units::ObjectBoundingBox => {
            let Some(bbox) = plan.owner_bbox else {
                return Some(false);
            };
            let bw = bbox[2] - bbox[0];
            let bh = bbox[3] - bbox[1];
            if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
                return Some(false);
            }
            concat_tf(
                concat_tf(root_tf, plan.owner_ctm),
                bbox_to_user_tf(bbox, plan.clip_tf),
            )
        }
        Units::UserSpaceOnUse => concat_tf(concat_tf(root_tf, plan.owner_ctm), plan.clip_tf),
    };
    if !tf_is_finite(clip_base) {
        return None;
    }
    let rule = plan.shapes[0].rule;
    if plan.shapes.len() > 1
        && plan
            .shapes
            .iter()
            .any(|sh| sh.rule == Rule::EvenOdd || sh.rule != rule || sh.child_clip.is_some())
    {
        return None;
    }
    let mut combined = String::new();
    for shape in &plan.shapes {
        let tf = concat_tf(clip_base, shape.ctm);
        if !tf_is_finite(tf) {
            return None;
        }
        if let Some(seg) = format_path_d(&shape.path, Some(tf)) {
            if !combined.is_empty() && !seg.is_empty() {
                combined.push(' ');
            }
            combined.push_str(&seg);
        }
    }
    if combined.is_empty() {
        return Some(false);
    }
    out.push(CanvasClipOp {
        path: combined,
        rule,
    });
    if plan.shapes.len() == 1
        && let Some(sub) = plan.shapes[0].child_clip.as_deref()
        && !push_clip_plan(sub, root_tf, out)?
    {
        return Some(false);
    }
    Some(true)
}

fn push_silhouette_mask(
    plan: &MaskPlan,
    root_tf: Transform,
    current_color: [u8; 4],
    out: &mut Vec<CanvasClipOp>,
) -> Option<bool> {
    if let Some(parent) = &plan.parent_mask
        && !push_silhouette_mask(parent, root_tf, current_color, out)?
    {
        return Some(false);
    }
    let rect_bounds = match plan.rect_user {
        Some([rx, ry, rw, rh]) => {
            let (x1, y1) = (rx + rw, ry + rh);
            if !(rx.is_finite()
                && ry.is_finite()
                && rw.is_finite()
                && rh.is_finite()
                && x1.is_finite()
                && y1.is_finite()
                && rw > 0.0
                && rh > 0.0)
            {
                return Some(false);
            }
            Some([rx, ry, x1, y1])
        }
        None => None,
    };
    let inv_owner = rect_bounds.and_then(|_| invert_tf(plan.owner_ctm));
    let mut needs_rect_clip = rect_bounds.is_some() && inv_owner.is_none();
    let mut combined = String::new();
    let mut rule = Rule::NonZero;
    for cmd in &plan.cmds {
        if let DrawCmd::DrawPath {
            path,
            ctm,
            fill: Some(fill),
            ..
        } = cmd
        {
            if fill.opacity <= 0.0 {
                continue;
            }
            let color = match &fill.paint {
                Paint::Solid(c) => Some(*c),
                Paint::CurrentColor => Some(current_color),
                _ => None,
            };
            let bright = match color {
                Some([r, g, b, a]) => {
                    if a == 0 {
                        false
                    } else if matches!(plan.mask_type, crate::compile::defs::MaskType::Alpha) {
                        true
                    } else {
                        u16::from(r) + u16::from(g) + u16::from(b) > 0
                    }
                }
                None => true,
            };
            if !bright {
                continue;
            }
            if !needs_rect_clip
                && let (Some(rb), Some(inv)) = (rect_bounds, inv_owner)
            {
                let local_tf = concat_tf(inv, *ctm);
                let pb = path.bounds();
                let bb = transform_rect_aabb(local_tf, [pb.left(), pb.top(), pb.right(), pb.bottom()]);
                if !tf_is_finite(local_tf)
                    || !bb.iter().all(|v| v.is_finite())
                    || bb[0] < rb[0]
                    || bb[1] < rb[1]
                    || bb[2] > rb[2]
                    || bb[3] > rb[3]
                {
                    needs_rect_clip = true;
                }
            }
            if combined.is_empty() {
                rule = fill.rule;
            }
            let tf = concat_tf(root_tf, *ctm);
            if !tf_is_finite(tf) {
                return None;
            }
            if let Some(seg) = format_path_d(path, Some(tf)) {
                if !combined.is_empty() && !seg.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(&seg);
            }
        }
    }
    if combined.is_empty() {
        return Some(false);
    }
    if needs_rect_clip && let Some(rb) = rect_bounds {
        let rect_tf = concat_tf(root_tf, plan.owner_ctm);
        if !tf_is_finite(rect_tf) {
            return None;
        }
        out.push(CanvasClipOp {
            path: rect_path_d(rb, rect_tf)?,
            rule: Rule::NonZero,
        });
    }
    out.push(CanvasClipOp {
        path: combined,
        rule,
    });
    Some(true)
}

fn resolve_canvas_paint(
    paint: &Paint,
    object_bbox: [f32; 4],
    vp: [f32; 2],
    current_color: [u8; 4],
    extra_tf: Option<Transform>,
    remaining_stops: &mut usize,
) -> Result<Option<CanvasPaint>, StopBudgetExceeded> {
    match paint {
        Paint::CurrentColor => Ok(Some(CanvasPaint::Color(format_rgba(current_color, 1.0)))),
        Paint::Solid(c) => Ok(Some(CanvasPaint::Color(format_rgba(*c, 1.0)))),
        Paint::Pattern(_) => Ok(None),
        Paint::Gradient(GradientDef::Linear(g)) => {
            let base_tf = match g.units {
                Units::ObjectBoundingBox => {
                    let bw = object_bbox[2] - object_bbox[0];
                    let bh = object_bbox[3] - object_bbox[1];
                    if bw <= 0.0 || bh <= 0.0 {
                        return Ok(None);
                    }
                    bbox_to_user_tf(object_bbox, g.transform)
                }
                Units::UserSpaceOnUse => g.transform,
            };
            let grad_to_user = match extra_tf {
                Some(t) => concat_tf(t, base_tf),
                None => base_tf,
            };
            let (rw, rh) = match g.units {
                Units::ObjectBoundingBox => (1.0, 1.0),
                Units::UserSpaceOnUse => (vp[0], vp[1]),
            };
            let (x0, y0) = map_pt(grad_to_user, g.x1.resolve(rw, 12.0), g.y1.resolve(rh, 12.0));
            let (x1, y1) = map_pt(grad_to_user, g.x2.resolve(rw, 12.0), g.y2.resolve(rh, 12.0));
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                return Ok(None);
            }
            let stops = build_canvas_stops(&g.stops, current_color, remaining_stops)?;
            if stops.is_empty() {
                return Ok(None);
            }
            Ok(Some(CanvasPaint::LinearGradient(CanvasLinearGradient {
                x0: f64::from(x0),
                y0: f64::from(y0),
                x1: f64::from(x1),
                y1: f64::from(y1),
                stops,
            })))
        }
        Paint::Gradient(GradientDef::Radial(g)) => {
            let base_tf = match g.units {
                Units::ObjectBoundingBox => {
                    let bw = object_bbox[2] - object_bbox[0];
                    let bh = object_bbox[3] - object_bbox[1];
                    if bw <= 0.0 || bh <= 0.0 {
                        return Ok(None);
                    }
                    bbox_to_user_tf(object_bbox, g.transform)
                }
                Units::UserSpaceOnUse => g.transform,
            };
            let grad_to_user = match extra_tf {
                Some(t) => concat_tf(t, base_tf),
                None => base_tf,
            };
            let (rw, rh, rdiag) = match g.units {
                Units::ObjectBoundingBox => (1.0, 1.0, 1.0),
                Units::UserSpaceOnUse => {
                    (vp[0], vp[1], viewport_diag(vp))
                }
            };
            let cx = g.cx.resolve(rw, 12.0);
            let cy = g.cy.resolve(rh, 12.0);
            let r1_raw = g.r.resolve(rdiag, 12.0).max(0.0);
            let fx = g.fx.map_or(cx, |l| l.resolve(rw, 12.0));
            let fy = g.fy.map_or(cy, |l| l.resolve(rh, 12.0));
            let r0_raw = g.fr.resolve(rdiag, 12.0).max(0.0);
            let (x0, y0) = map_pt(grad_to_user, fx, fy);
            let (x1, y1) = map_pt(grad_to_user, cx, cy);
            let sx = (grad_to_user.xx * grad_to_user.xx + grad_to_user.xy * grad_to_user.xy).sqrt();
            let sy = (grad_to_user.yx * grad_to_user.yx + grad_to_user.yy * grad_to_user.yy).sqrt();
            let scale = (sx * sy).sqrt();
            let r0 = r0_raw * scale;
            let r1 = r1_raw * scale;
            if !(x0.is_finite()
                && y0.is_finite()
                && x1.is_finite()
                && y1.is_finite()
                && r0.is_finite()
                && r1.is_finite())
            {
                return Ok(None);
            }
            let stops = build_canvas_stops(&g.stops, current_color, remaining_stops)?;
            if stops.is_empty() {
                return Ok(None);
            }
            Ok(Some(CanvasPaint::RadialGradient(CanvasRadialGradient {
                x0: f64::from(x0),
                y0: f64::from(y0),
                r0: f64::from(r0),
                x1: f64::from(x1),
                y1: f64::from(y1),
                r1: f64::from(r1),
                stops,
            })))
        }
    }
}

fn build_canvas_stops(
    stops: &[GradientStop],
    current_color: [u8; 4],
    remaining_stops: &mut usize,
) -> Result<Vec<CanvasGradientStop>, StopBudgetExceeded> {
    let Some(next) = remaining_stops.checked_sub(stops.len()) else {
        return Err(StopBudgetExceeded);
    };
    *remaining_stops = next;
    Ok(stops
        .iter()
        .map(|s| {
            let op = if s.stop_opacity.is_finite() {
                s.stop_opacity.clamp(0.0, 1.0)
            } else {
                1.0
            };
            let color = if s.is_current_color {
                format_rgba(current_color, op)
            } else {
                let [r, g, b, a] = s.color;
                if a == 255 {
                    format!("#{r:02x}{g:02x}{b:02x}")
                } else if a == 0 && r == 0 && g == 0 && b == 0 && (op - 1.0).abs() <= 1e-4 {
                    "rgba(0,0,0,0)".to_owned()
                } else if (op - 1.0).abs() > 1e-4 && a == (255.0 * op).round().clamp(0.0, 255.0) as u8 {
                    format!("rgba({r},{g},{b},{op:.4})")
                } else {
                    let eff_a = f32::from(a) / 255.0;
                    format!("rgba({r},{g},{b},{eff_a:.4})")
                }
            };
            CanvasGradientStop {
                offset: s.offset.clamp(0.0, 1.0),
                color,
            }
        })
        .collect())
}

fn format_rgba([r, g, b, a]: [u8; 4], extra_opacity: f32) -> String {
    let eff_a = (f32::from(a) / 255.0) * extra_opacity.clamp(0.0, 1.0);
    if (eff_a - 1.0).abs() <= 1e-4 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else if eff_a <= 0.0 && r == 0 && g == 0 && b == 0 {
        "rgba(0,0,0,0)".to_owned()
    } else {
        format!("rgba({r},{g},{b},{eff_a:.4})")
    }
}

fn rect_path_d(r: [f32; 4], tf: Transform) -> Option<String> {
    let pts = [
        map_pt(tf, r[0], r[1]),
        map_pt(tf, r[2], r[1]),
        map_pt(tf, r[2], r[3]),
        map_pt(tf, r[0], r[3]),
    ];
    if pts.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return None;
    }
    let mut out = String::with_capacity(64);
    out.push('M');
    push_num(&mut out, pts[0].0);
    out.push(' ');
    push_num(&mut out, pts[0].1);
    for &(x, y) in &pts[1..] {
        out.push('L');
        push_num(&mut out, x);
        out.push(' ');
        push_num(&mut out, y);
    }
    out.push('Z');
    Some(out)
}

fn format_path_d(path: &PathBuf, tf: Option<Transform>) -> Option<String> {
    let mut out = String::with_capacity(path.verbs().len() * 12);
    let map = |x: f32, y: f32| -> Option<(f32, f32)> {
        let (mx, my) = match tf {
            Some(t) => map_pt(t, x, y),
            None => (x, y),
        };
        if mx.is_finite() && my.is_finite() {
            Some((mx, my))
        } else {
            None
        }
    };
    for seg in path.segments() {
        match seg {
            Segment::MoveTo(p) => {
                let (x, y) = map(p.x, p.y)?;
                out.push('M');
                push_num(&mut out, x);
                out.push(' ');
                push_num(&mut out, y);
            }
            Segment::LineTo(p) => {
                let (x, y) = map(p.x, p.y)?;
                out.push('L');
                push_num(&mut out, x);
                out.push(' ');
                push_num(&mut out, y);
            }
            Segment::QuadTo(c, p) => {
                let (cx, cy) = map(c.x, c.y)?;
                let (x, y) = map(p.x, p.y)?;
                out.push('Q');
                push_num(&mut out, cx);
                out.push(' ');
                push_num(&mut out, cy);
                out.push(' ');
                push_num(&mut out, x);
                out.push(' ');
                push_num(&mut out, y);
            }
            Segment::CubicTo(c1, c2, p) => {
                let (x1, y1) = map(c1.x, c1.y)?;
                let (x2, y2) = map(c2.x, c2.y)?;
                let (x, y) = map(p.x, p.y)?;
                out.push('C');
                push_num(&mut out, x1);
                out.push(' ');
                push_num(&mut out, y1);
                out.push(' ');
                push_num(&mut out, x2);
                out.push(' ');
                push_num(&mut out, y2);
                out.push(' ');
                push_num(&mut out, x);
                out.push(' ');
                push_num(&mut out, y);
            }
            Segment::ConicTo(c, p, _) => {
                let (cx, cy) = map(c.x, c.y)?;
                let (x, y) = map(p.x, p.y)?;
                out.push('Q');
                push_num(&mut out, cx);
                out.push(' ');
                push_num(&mut out, cy);
                out.push(' ');
                push_num(&mut out, x);
                out.push(' ');
                push_num(&mut out, y);
            }
            Segment::Close => out.push('Z'),
        }
    }
    Some(out)
}

fn push_num(out: &mut String, v: f32) {
    let clean = if v.abs() < 1e-6 { 0.0 } else { v };
    if !clean.is_finite() {
        out.push('0');
        return;
    }
    if (clean - clean.round()).abs() < 1e-4 {
        if clean.abs() < 9.0e18 {
            write!(out, "{}", clean.round() as i64).ok();
        } else {
            write!(out, "{clean:.0}").ok();
        }
    } else {
        write!(out, "{clean:.4}").ok();
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
}