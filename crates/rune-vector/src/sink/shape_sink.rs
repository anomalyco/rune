//! [`VectorSink`] lowering for [`ShapeSink`]: evaluated vector primitives become GPU
//! [`Shape`](rune_shape::Shape) ops.

use super::{
    ALPHA_EPS, CollectedContours, ResolvedPaint, ShapeSink, VectorMatteMode, VectorSink,
    clamp_alpha, clip_polygon_with, clip_polyline_into, recycle_ring, transform_points,
};
use rune_core::color::Color;
use rune_shape::{
    Area, FillRule, LineCap, LineJoin, Op, Path, StrokeStyle, StyledStrokeOp, rounded_rect_points,
};
use crate::clip::extract_convex_clip_into;
use crate::transform::Affine2;

/// Matches `rune_shape::TOLERANCE` (`0.1`) so [`rounded_rect_points_into`] is bit-identical to
/// [`rune_shape::rounded_rect_points`].
const ROUNDED_RECT_TOLERANCE: f32 = 0.1;

/// Populates `out` with the same vertices as [`rounded_rect_points`] so clipped `fill_rect` calls
/// reuse pooled capacity instead of allocating a temporary `Vec`.
pub(super) fn rounded_rect_points_into(rect: [f32; 4], radii: [f32; 4], out: &mut Vec<[f32; 2]>) {
    out.clear();
    let [x, y, w, h] = rect;
    if !(w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return;
    }
    let mut r = radii.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let mut f = 1.0f32;
    if r[0] + r[1] > w {
        f = f.min(w / (r[0] + r[1]));
    }
    if r[2] + r[3] > w {
        f = f.min(w / (r[2] + r[3]));
    }
    if r[0] + r[3] > h {
        f = f.min(h / (r[0] + r[3]));
    }
    if r[1] + r[2] > h {
        f = f.min(h / (r[1] + r[2]));
    }
    for v in &mut r {
        *v *= f;
    }
    if r == [0.0; 4] {
        out.extend_from_slice(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
        return;
    }
    let corners = [
        ([x + r[0], y + r[0]], r[0], std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        ([x + w - r[1], y + r[1]], r[1], 1.5 * std::f32::consts::PI, std::f32::consts::TAU),
        ([x + w - r[2], y + h - r[2]], r[2], 0.0, std::f32::consts::FRAC_PI_2),
        ([x + r[3], y + h - r[3]], r[3], std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
    ];
    for (c, rad, a0, a1) in corners {
        if rad <= 1e-4 {
            out.push(c);
        } else {
            let arc_len = rad * std::f32::consts::FRAC_PI_2;
            let steps = ((arc_len / ROUNDED_RECT_TOLERANCE).sqrt() * 0.5)
                .ceil()
                .clamp(2.0, 64.0) as usize;
            out.reserve(steps + 1);
            for step in 0..=steps {
                let a = a0 + (a1 - a0) * (step as f32 / steps as f32);
                let (s, co) = a.sin_cos();
                let p = [c[0] + rad * co, c[1] + rad * s];
                if out.last().is_none_or(|&prev| (prev[0] - p[0]).hypot(prev[1] - p[1]) > 1e-4) {
                    out.push(p);
                }
            }
        }
    }
    if out.len() > 2
        && (out[0][0] - out[out.len() - 1][0]).hypot(out[0][1] - out[out.len() - 1][1]) <= 1e-4
    {
        out.pop();
    }
}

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
        let s = &mut self.scratch.scratch;
        let ring = extract_convex_clip_into(path, world_transform, &mut s.spare_rings);
        s.clips.push(ring);
    }

    fn pop_clip(&mut self) {
        let s = &mut self.scratch.scratch;
        if let Some(ring) = s.clips.pop().flatten() {
            recycle_ring(ring, &mut s.spare_rings);
        }
    }

    fn push_matte(
        &mut self,
        mode: VectorMatteMode,
        path: &Path,
        _rule: FillRule,
        world_transform: Affine2,
    ) {
        let s = &mut self.scratch.scratch;
        let ring = if mode == VectorMatteMode::Alpha {
            extract_convex_clip_into(path, world_transform, &mut s.spare_rings)
        } else {
            None
        };
        s.clips.push(ring);
    }

    fn pop_matte(&mut self) {
        let s = &mut self.scratch.scratch;
        if let Some(ring) = s.clips.pop().flatten() {
            recycle_ring(ring, &mut s.spare_rings);
        }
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
        let transform = (!world_transform.is_identity()).then_some(world_transform);
        let clipped = self.has_active_clip();
        let mut contours = CollectedContours::Empty;
        for sub in &path.subpaths {
            if sub.points.len() < 3 {
                continue;
            }
            let points = if clipped {
                let Some(points) = self.clip_polygon(&sub.points, transform) else {
                    continue;
                };
                points
            } else {
                transform_points(&sub.points, transform)
            };
            contours.push(points);
        }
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
            let transform = (!world_transform.is_identity()).then_some(world_transform);
            let mut contours = CollectedContours::Empty;
            area.for_each_contour(|contour| {
                if let Some(clipped) = self.clip_polygon(contour, transform) {
                    contours.push(clipped);
                }
            });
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

        let points: Vec<[f32; 2]> = if self.has_active_clip() {
            let s = &mut self.scratch.scratch;
            rounded_rect_points_into(rect, clean_radii, &mut s.rect_pts);
            if s.rect_pts.len() < 3 {
                return;
            }
            let Some(clipped) = clip_polygon_with(
                &s.clips,
                &s.rect_pts,
                Some(world_transform),
                &mut s.clip_a,
                &mut s.clip_b,
            ) else {
                return;
            };
            clipped
        } else {
            let mut pts = rounded_rect_points(rect, clean_radii);
            if pts.len() < 3 {
                return;
            }
            for p in &mut pts {
                *p = world_transform.transform_point(*p);
            }
            pts
        };
        self.emit_simple_fill(points, anti_alias, paint, world_transform);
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
        let transform = (!world_transform.is_identity()).then_some(world_transform);
        let clipped = self.has_active_clip();
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            if clipped {
                let out_ops = &mut self.out.ops;
                let s = &mut self.scratch.scratch;
                clip_polyline_into(
                    &s.clips,
                    &sub.points,
                    sub.closed,
                    transform,
                    &mut s.run_scratch,
                    |run| {
                        out_ops.push(Op::Stroke {
                            points: run.to_vec(),
                            closed: false,
                            width: eff_width,
                            cap,
                            color: eff_color,
                        });
                    },
                );
            } else {
                self.out.ops.push(Op::Stroke {
                    points: transform_points(&sub.points, transform),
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
        let transform = (!world_transform.is_identity()).then_some(world_transform);
        let clipped = self.has_active_clip();
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            if clipped {
                let out_ops = &mut self.out.ops;
                let s = &mut self.scratch.scratch;
                clip_polyline_into(
                    &s.clips,
                    &sub.points,
                    sub.closed,
                    transform,
                    &mut s.run_scratch,
                    |run| {
                        out_ops.push(Op::StrokeStyled(Box::new(StyledStrokeOp {
                            points: run.to_vec(),
                            closed: false,
                            width: eff_width,
                            style: scaled_style.clone(),
                            color: eff_color,
                        })));
                    },
                );
            } else {
                self.out.ops.push(Op::StrokeStyled(Box::new(StyledStrokeOp {
                    points: transform_points(&sub.points, transform),
                    closed: sub.closed,
                    width: eff_width,
                    style: scaled_style.clone(),
                    color: eff_color,
                })));
            }
        }
    }
}
