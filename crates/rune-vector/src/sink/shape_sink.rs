//! [`VectorSink`] lowering for [`ShapeSink`]: evaluated vector primitives become GPU
//! [`Shape`](rune_shape::Shape) ops.

use super::{ALPHA_EPS, ResolvedPaint, ShapeSink, VectorMatteMode, VectorSink, clamp_alpha};
use rune_core::color::Color;
use rune_shape::{
    Area, FillRule, LineCap, LineJoin, Op, Path, StrokeStyle, StyledStrokeOp, rounded_rect_points,
};
use crate::clip::extract_convex_clip;
use crate::transform::Affine2;

impl VectorSink for ShapeSink<'_> {
    fn begin_scene(&mut self, view_box: [f32; 2]) {
        if self.apply_view_box
            && view_box[0].is_finite()
            && view_box[1].is_finite()
            && view_box[0] > 0.0
            && view_box[1] > 0.0
        {
            self.out.view_box = Some(view_box);
        }
    }

    fn push_clip(&mut self, path: &Path, _rule: FillRule, world_transform: Affine2) {
        self.clips.push(extract_convex_clip(path, world_transform));
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn push_matte(
        &mut self,
        mode: VectorMatteMode,
        path: &Path,
        _rule: FillRule,
        world_transform: Affine2,
    ) {
        let ring = if mode == VectorMatteMode::Alpha {
            extract_convex_clip(path, world_transform)
        } else {
            None
        };
        self.clips.push(ring);
    }

    fn pop_matte(&mut self) {
        self.clips.pop();
    }

    fn fill_path(
        &mut self,
        path: &Path,
        rule: FillRule,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS || !world_transform.is_finite() {
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        let identity = world_transform.is_identity();
        let clipped = self.has_active_clip();
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .filter_map(|sub| {
                let pts = if identity {
                    sub.points.clone()
                } else {
                    sub.points.iter().map(|&p| world_transform.transform_point(p)).collect()
                };
                if clipped {
                    let c = self.clip_polygon(pts);
                    (c.len() >= 3).then_some(c)
                } else {
                    Some(pts)
                }
            })
            .collect();
        self.emit_contours(contours, rule, anti_alias, paint, world_transform);
    }

    fn fill_area(
        &mut self,
        area: &Area,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if area.is_empty() || opacity <= ALPHA_EPS || !world_transform.is_finite() {
            return;
        }
        if let Some((rect, radii)) = area.rounded_rect()
            && !self.has_active_clip()
            && anti_alias
            && world_transform.is_axis_aligned_positive()
        {
            self.fill_rect(rect, radii, anti_alias, paint, world_transform, opacity);
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        if self.has_active_clip() {
            let identity = world_transform.is_identity();
            let contours: Vec<Vec<[f32; 2]>> = area
                .contours()
                .iter()
                .filter(|c| c.len() >= 3)
                .filter_map(|c| {
                    let pts = if identity {
                        c.clone()
                    } else {
                        c.iter().map(|&p| world_transform.transform_point(p)).collect()
                    };
                    let clipped = self.clip_polygon(pts);
                    (clipped.len() >= 3).then_some(clipped)
                })
                .collect();
            self.emit_contours(contours, area.rule(), anti_alias, paint, world_transform);
            return;
        }
        let transformed_area = area.transformed(world_transform.0);
        if transformed_area.is_empty() {
            return;
        }
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::FillArea {
                    area: transformed_area,
                    color,
                    anti_alias,
                });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed_grad = gradient.transformed(world_transform.0);
                if !transformed_grad.is_empty() {
                    let gradient = self.out.push_gradient(transformed_grad);
                    self.out.ops.push(Op::FillAreaGradient {
                        area: transformed_area,
                        gradient,
                    });
                }
            }
        }
    }

    fn fill_rect(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS
            || !world_transform.is_finite()
            || !rect.iter().all(|v| v.is_finite())
            || rect[2] <= 0.0
            || rect[3] <= 0.0
        {
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        let clean_radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
        if !self.has_active_clip() && anti_alias && world_transform.is_axis_aligned_positive() {
            let [sx, _, _, sy, tx, ty] = world_transform.0;
            let [x, y, w, h] = rect;
            let world_rect = [x * sx + tx, y * sy + ty, w * sx, h * sy];
            if !world_rect.iter().all(|v| v.is_finite())
                || world_rect[2] <= 0.0
                || world_rect[3] <= 0.0
            {
                return;
            }
            let r_scale = sx.min(sy);
            let world_radii = clean_radii.map(|r| r * r_scale);
            match paint {
                ResolvedPaint::Solid(color) => {
                    self.out.ops.push(Op::rect_with_radii(world_rect, world_radii, color));
                }
                ResolvedPaint::Gradient(gradient) => {
                    let transformed = gradient.transformed(world_transform.0);
                    if !transformed.is_empty() {
                        let gradient = self.out.push_gradient(transformed);
                        self.out.ops.push(Op::RectGradient {
                            rect: world_rect,
                            radii: world_radii,
                            gradient,
                        });
                    }
                }
            }
            return;
        }

        let pts = rounded_rect_points(rect, clean_radii);
        if pts.len() < 3 {
            return;
        }
        let mut points: Vec<[f32; 2]> =
            pts.into_iter().map(|p| world_transform.transform_point(p)).collect();
        if self.has_active_clip() {
            points = self.clip_polygon(points);
            if points.len() < 3 {
                return;
            }
        }
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::Fill { points, color, anti_alias });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed = gradient.transformed(world_transform.0);
                if !transformed.is_empty() {
                    let gradient = self.out.push_gradient(transformed);
                    self.out.ops.push(Op::FillGradient { points, gradient });
                }
            }
        }
    }

    fn stroke_path(
        &mut self,
        path: &Path,
        width: f32,
        cap: LineCap,
        color: Color,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS
            || !world_transform.is_finite()
            || !width.is_finite()
            || width <= 0.0
        {
            return;
        }
        let eff_alpha = clamp_alpha(color.a) * opacity;
        if eff_alpha <= ALPHA_EPS {
            return;
        }
        let eff_width = if scale_width { width * world_transform.stroke_scale() } else { width };
        if !eff_width.is_finite() || eff_width <= 0.0 {
            return;
        }
        let eff_color = Color { a: eff_alpha, ..color };
        let identity = world_transform.is_identity();
        let clipped = self.has_active_clip();
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            let points: Vec<[f32; 2]> = if identity {
                sub.points.clone()
            } else {
                sub.points.iter().map(|&p| world_transform.transform_point(p)).collect()
            };
            if clipped {
                for piece in self.clip_polyline(&points, sub.closed) {
                    self.out.ops.push(Op::Stroke {
                        points: piece,
                        closed: false,
                        width: eff_width,
                        cap,
                        color: eff_color,
                    });
                }
            } else {
                self.out.ops.push(Op::Stroke {
                    points,
                    closed: sub.closed,
                    width: eff_width,
                    cap,
                    color: eff_color,
                });
            }
        }
    }

    fn stroke_path_styled(
        &mut self,
        path: &Path,
        width: f32,
        style: &StrokeStyle,
        color: Color,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let needs_styled =
            style.cap() == LineCap::Square || style.join() != LineJoin::Round || style.is_dashed();
        if !needs_styled {
            self.stroke_path(path, width, style.cap(), color, scale_width, world_transform, opacity);
            return;
        }
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS
            || !world_transform.is_finite()
            || !width.is_finite()
            || width <= 0.0
        {
            return;
        }
        let eff_alpha = clamp_alpha(color.a) * opacity;
        if eff_alpha <= ALPHA_EPS {
            return;
        }
        let scale = if scale_width { world_transform.stroke_scale() } else { 1.0 };
        let eff_width = width * scale;
        if !eff_width.is_finite() || eff_width <= 0.0 {
            return;
        }
        let eff_color = Color { a: eff_alpha, ..color };
        let mut scaled_style = StrokeStyle::new()
            .with_cap(style.cap())
            .with_join(style.join())
            .with_miter_limit(style.miter_limit());
        if style.is_dashed() {
            let scaled_dashes: Vec<f32> = style.dash_array().iter().map(|&d| d * scale).collect();
            scaled_style = scaled_style
                .with_dash_array(scaled_dashes)
                .with_dash_offset(style.dash_offset() * scale);
        }
        let identity = world_transform.is_identity();
        let clipped = self.has_active_clip();
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            let points: Vec<[f32; 2]> = if identity {
                sub.points.clone()
            } else {
                sub.points.iter().map(|&p| world_transform.transform_point(p)).collect()
            };
            if clipped {
                for piece in self.clip_polyline(&points, sub.closed) {
                    self.out.ops.push(Op::StrokeStyled(Box::new(StyledStrokeOp {
                        points: piece,
                        closed: false,
                        width: eff_width,
                        style: scaled_style.clone(),
                        color: eff_color,
                    })));
                }
            } else {
                self.out.ops.push(Op::StrokeStyled(Box::new(StyledStrokeOp {
                    points,
                    closed: sub.closed,
                    width: eff_width,
                    style: scaled_style.clone(),
                    color: eff_color,
                })));
            }
        }
    }
}
