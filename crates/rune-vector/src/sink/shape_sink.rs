//! [`VectorSink`] lowering for [`ShapeSink`]: evaluated vector primitives become GPU
//! [`Shape`](rune_shape::Shape) ops.

use super::scratch::GroupFrame;
use super::{
    ALPHA_EPS, CollectedContours, ResolvedPaint, ShapeSink, VectorMatteMode, VectorSink,
    clamp_alpha, clip_polygon_into, clip_polyline_into, transform_points,
};
use rune_core::color::Color;
use rune_shape::{
    Area, FillRule, LineCap, LineJoin, Op, Path, Shape, StrokeStyle, StyledStrokeOp,
    rounded_rect_points,
};
use crate::clip::extract_clip_region_into;
use crate::transform::Affine2;

/// Multiplies a single emitted [`Op`]'s alpha by `factor` so single-op translucent groups fold
/// away without opening an isolated `Op::BeginGroup` / `Op::EndGroup` layer.
fn fold_single_op_opacity(out: &mut Shape, idx: usize, factor: f32) -> bool {
    let grad_idx = match &out.ops[idx] {
        Op::FillGradient { gradient, .. }
        | Op::FillCompoundGradient { gradient, .. }
        | Op::FillAreaGradient { gradient, .. }
        | Op::RectGradient { gradient, .. } => Some(*gradient),
        Op::BeginGroup { .. } | Op::BeginLayer { .. } | Op::FillLayer { .. } | Op::EndGroup | Op::PushClipRect(_) | Op::PopClipRect => return false,
        _ => None,
    };
    if let Some(gid) = grad_idx {
        let scaled = out.gradient(gid).with_alpha(factor);
        let new_gid = out.push_gradient(scaled);
        match &mut out.ops[idx] {
            Op::FillGradient { gradient, .. }
            | Op::FillCompoundGradient { gradient, .. }
            | Op::FillAreaGradient { gradient, .. }
            | Op::RectGradient { gradient, .. } => *gradient = new_gid,
            _ => unreachable!(),
        }
        return true;
    }
    match &mut out.ops[idx] {
        Op::Stroke { color, .. }
        | Op::Segment { color, .. }
        | Op::Fill { color, .. }
        | Op::FillCompound { color, .. }
        | Op::FillArea { color, .. }
        | Op::FillDiagram { color, .. }
        | Op::Rect { color, .. } => color.a *= factor,
        Op::StrokeStyled(s) => s.color.a *= factor,
        Op::RectCorners(rc) => rc.color.a *= factor,
        Op::Tris(t) => t.colors.iter_mut().for_each(|c| c.a *= factor),
        Op::Image(img) => img.opacity *= factor,
        Op::Hidden => {}
        Op::FillGradient { .. }
        | Op::FillCompoundGradient { .. }
        | Op::FillAreaGradient { .. }
        | Op::RectGradient { .. }
        | Op::BeginGroup { .. }
        | Op::BeginLayer { .. }
        | Op::FillLayer { .. }
        | Op::EndGroup
        | Op::PushClipRect(_)
        | Op::PopClipRect => unreachable!(),
    }
    true
}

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

/// Expands a stroke in local coordinates (scaled up by `max_scale` when `> 1` so round caps/joins
/// on small scaled-up shapes stay smooth), transforms the resulting `NonZero` contours into world
/// space, and emits them as a solid or gradient fill. Used for anisotropic transforms and gradient
/// strokes.
#[allow(clippy::too_many_arguments)]
fn emit_expanded_stroke_as_fill(
    sink: &mut ShapeSink<'_>,
    path: &Path,
    width: f32,
    style: &StrokeStyle,
    paint: ResolvedPaint,
    scale_width: bool,
    world_transform: Affine2,
) {
    let det = world_transform.determinant();
    if !det.is_finite() || det.abs() <= 1e-12 {
        return;
    }
    let clipped = sink.has_active_clip();
    let mut contours = CollectedContours::Empty;
    if scale_width {
        let up = world_transform.max_scale().clamp(1.0, 64.0);
        let use_up = up > 1.05;
        let (eff_w, scaled_style, to_world) = if use_up {
            (width * up, style.scaled(up), world_transform.concat(Affine2::uniform_scale(1.0 / up)))
        } else {
            (width, style.clone(), world_transform)
        };
        let xform = (!to_world.is_identity()).then_some(to_world);
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            let rings = if use_up {
                let pts: Vec<[f32; 2]> = sub.points.iter().map(|&[x, y]| [x * up, y * up]).collect();
                rune_shape::expand_stroke_contours(&pts, sub.closed, eff_w, &scaled_style)
            } else {
                rune_shape::expand_stroke_contours(&sub.points, sub.closed, eff_w, &scaled_style)
            };
            for ring in rings {
                if ring.len() < 3 {
                    continue;
                }
                if clipped {
                    sink.clip_polygon_into(&ring, xform, &mut contours);
                } else {
                    contours.push(transform_points(&ring, xform));
                }
            }
        }
    } else {
        let xform = (!world_transform.is_identity()).then_some(world_transform);
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            let pts = transform_points(&sub.points, xform);
            for ring in rune_shape::expand_stroke_contours(&pts, sub.closed, width, style) {
                if ring.len() < 3 {
                    continue;
                }
                if clipped {
                    sink.clip_polygon_into(&ring, None, &mut contours);
                } else {
                    contours.push(ring);
                }
            }
        }
    }
    sink.emit_contours(contours, FillRule::NonZero, true, paint, world_transform);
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

    fn begin_group(&mut self, _world_transform: Affine2, opacity: f32) {
        let accum = clamp_alpha(opacity);
        let (prev_accum, prev_iso) = self
            .scratch
            .scratch
            .groups
            .last()
            .map_or((1.0, 1.0), |g| (g.accum, g.isolated_accum));
        let local = if prev_accum > ALPHA_EPS { (accum / prev_accum).clamp(0.0, 1.0) } else { 0.0 };
        let isolated = local < 1.0 - ALPHA_EPS && accum > ALPHA_EPS;
        let op_start = self.out.ops.len();
        if isolated {
            self.out.ops.push(Op::BeginGroup { opacity: local });
        }
        let isolated_accum = if isolated { prev_iso * local } else { prev_iso };
        self.scratch.scratch.groups.push(GroupFrame {
            accum,
            isolated_accum,
            local,
            op_start,
            isolated,
        });
    }

    fn end_group(&mut self) {
        let Some(frame) = self.scratch.scratch.groups.pop() else {
            return;
        };
        if !frame.isolated {
            return;
        }
        let emitted = self.out.ops.len().saturating_sub(frame.op_start + 1);
        if emitted == 0 {
            self.out.ops.truncate(frame.op_start);
        } else if emitted == 1 && fold_single_op_opacity(self.out, frame.op_start + 1, frame.local) {
            self.out.ops.remove(frame.op_start);
        } else {
            self.out.ops.push(Op::EndGroup);
        }
    }

    fn push_clip(&mut self, path: &Path, rule: FillRule, world_transform: Affine2) {
        let s = &mut self.scratch.scratch;
        let region = extract_clip_region_into(path, rule, world_transform, false, &mut s.spare_rings);
        s.clips.push(region);
    }

    fn pop_clip(&mut self) {
        let s = &mut self.scratch.scratch;
        if let Some(region) = s.clips.pop().flatten() {
            region.recycle(&mut s.spare_rings);
        }
    }

    fn push_matte(
        &mut self,
        mode: VectorMatteMode,
        path: &Path,
        rule: FillRule,
        world_transform: Affine2,
    ) {
        let s = &mut self.scratch.scratch;
        let region = match mode {
            VectorMatteMode::Alpha => {
                extract_clip_region_into(path, rule, world_transform, false, &mut s.spare_rings)
            }
            VectorMatteMode::AlphaInverted => {
                extract_clip_region_into(path, rule, world_transform, true, &mut s.spare_rings)
            }
            VectorMatteMode::Luma | VectorMatteMode::LumaInverted => None,
        };
        s.clips.push(region);
    }

    fn pop_matte(&mut self) {
        let s = &mut self.scratch.scratch;
        if let Some(region) = s.clips.pop().flatten() {
            region.recycle(&mut s.spare_rings);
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
        let opacity = self.local_opacity(opacity);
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
            if clipped {
                self.clip_polygon_into(&sub.points, transform, &mut contours);
            } else {
                contours.push(transform_points(&sub.points, transform));
            }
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
        let raw_opacity = clamp_alpha(opacity);
        if area.is_empty() || raw_opacity <= ALPHA_EPS || !world_transform.is_finite() {
            return;
        }
        if let Some((rect, radii)) = area.rounded_rect()
            && !self.has_active_clip()
            && anti_alias
            && world_transform.is_axis_aligned_positive()
            && (radii == [0.0; 4]
                || (world_transform.0[0] - world_transform.0[3]).abs()
                    <= 1e-4 * world_transform.0[0].max(world_transform.0[3]))
        {
            self.fill_rect(rect, radii, anti_alias, paint, world_transform, raw_opacity);
            return;
        }
        let paint = paint.with_opacity(self.local_opacity(raw_opacity));
        if paint.is_invisible() {
            return;
        }
        if self.has_active_clip() {
            let transform = (!world_transform.is_identity()).then_some(world_transform);
            let mut contours = CollectedContours::Empty;
            area.for_each_contour(|contour| {
                self.clip_polygon_into(contour, transform, &mut contours);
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
        let opacity = self.local_opacity(opacity);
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
        let uniform_or_sharp = clean_radii == [0.0; 4]
            || (world_transform.0[0] - world_transform.0[3]).abs()
                <= 1e-4 * world_transform.0[0].max(world_transform.0[3]);
        if !self.has_active_clip() && anti_alias && world_transform.is_axis_aligned_positive() && uniform_or_sharp {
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

        if self.has_active_clip() {
            let mut contours = CollectedContours::Empty;
            {
                let s = &mut self.scratch.scratch;
                rounded_rect_points_into(rect, clean_radii, &mut s.rect_pts);
                if s.rect_pts.len() < 3 {
                    return;
                }
                clip_polygon_into(
                    &s.clips,
                    &s.rect_pts,
                    Some(world_transform),
                    &mut s.clip_a,
                    &mut s.clip_b,
                    &mut contours,
                );
            }
            match contours {
                CollectedContours::Empty => {}
                CollectedContours::One(points) => {
                    self.emit_simple_fill(points, anti_alias, paint, world_transform);
                }
                many @ CollectedContours::Many(_) => {
                    self.emit_contours(many, FillRule::NonZero, anti_alias, paint, world_transform);
                }
            }
            return;
        }
        let mut pts = rounded_rect_points(rect, clean_radii);
        if pts.len() < 3 {
            return;
        }
        for p in &mut pts {
            *p = world_transform.transform_point(*p);
        }
        self.emit_simple_fill(pts, anti_alias, paint, world_transform);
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
        let opacity = self.local_opacity(opacity);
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
        let eff_color = Color { a: eff_alpha, ..color };
        if scale_width && !world_transform.is_isotropic() {
            let join = if cap == LineCap::Round { LineJoin::Round } else { LineJoin::Bevel };
            let style = StrokeStyle::new().with_cap(cap).with_join(join);
            emit_expanded_stroke_as_fill(self, path, width, &style, ResolvedPaint::Solid(eff_color), true, world_transform);
            return;
        }
        let eff_width = if scale_width { width * world_transform.stroke_scale() } else { width };
        if !eff_width.is_finite() || eff_width <= 0.0 {
            return;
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
        let butt_round_joint = style.cap() == LineCap::Butt
            && style.join() == LineJoin::Round
            && path.subpaths.iter().any(|s| s.closed || s.points.len() > 2);
        let needs_styled = style.cap() == LineCap::Square
            || style.join() != LineJoin::Round
            || style.is_dashed()
            || style.is_overlap_free()
            || butt_round_joint;
        if !needs_styled {
            self.stroke_path(path, width, style.cap(), color, scale_width, world_transform, opacity);
            return;
        }
        let opacity = self.local_opacity(opacity);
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
        let eff_color = Color { a: eff_alpha, ..color };
        if scale_width && !world_transform.is_isotropic() {
            emit_expanded_stroke_as_fill(self, path, width, style, ResolvedPaint::Solid(eff_color), true, world_transform);
            return;
        }
        let scale = if scale_width { world_transform.stroke_scale() } else { 1.0 };
        let eff_width = width * scale;
        if !eff_width.is_finite() || eff_width <= 0.0 {
            return;
        }
        let mut scaled_style = StrokeStyle::new()
            .with_cap(style.cap())
            .with_join(style.join())
            .with_miter_limit(style.miter_limit())
            .with_overlap_free(style.is_overlap_free());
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

    fn stroke_path_gradient(
        &mut self,
        path: &Path,
        width: f32,
        style: &StrokeStyle,
        gradient: &rune_shape::Gradient,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = self.local_opacity(opacity);
        if opacity <= ALPHA_EPS || !world_transform.is_finite() || !width.is_finite() || width <= 0.0 || gradient.is_empty() {
            return;
        }
        let paint = ResolvedPaint::Gradient(gradient.with_alpha(opacity));
        if paint.is_invisible() {
            return;
        }
        emit_expanded_stroke_as_fill(self, path, width, style, paint, scale_width, world_transform);
    }

    fn begin_layer(&mut self, opacity: f32, blend: rune_core::BlendMode, blur: f32, isolated: bool) {
        let local = clamp_alpha(opacity);
        let op_start = self.out.ops.len();
        self.out.ops.push(Op::BeginLayer { opacity: local, blend, blur, isolated });
        let (accum, isolated_accum) = if blend.is_normal() {
            self.scratch.scratch.groups.last().map_or((1.0, 1.0), |g| (g.accum, g.isolated_accum))
        } else {
            // Mask/matte/overlay layers are evaluated with fresh unit parent opacity.
            (1.0, 1.0)
        };
        self.scratch.scratch.groups.push(GroupFrame { accum, isolated_accum, local, op_start, isolated: true });
    }

    fn end_layer(&mut self) {
        if self.scratch.scratch.groups.pop().is_some() {
            self.out.ops.push(Op::EndGroup);
        }
    }

    fn fill_layer(&mut self, color: Color, blend: rune_core::BlendMode) {
        self.out.ops.push(Op::FillLayer { color, blend });
    }

    fn push_clip_rect(&mut self, edges: [f32; 4]) {
        self.out.ops.push(Op::PushClipRect(edges));
    }

    fn pop_clip_rect(&mut self) {
        self.out.ops.push(Op::PopClipRect);
    }

    fn draw_image(&mut self, bytes: &std::sync::Arc<[u8]>, size: [f32; 2], world_transform: Affine2, opacity: f32) {
        let opacity = self.local_opacity(opacity);
        if opacity <= ALPHA_EPS || bytes.is_empty() || !world_transform.is_finite() {
            return;
        }
        self.out.ops.push(Op::Image(Box::new(rune_shape::ImageOp {
            bytes: std::sync::Arc::clone(bytes),
            size,
            transform: world_transform.0,
            opacity,
        })));
    }
}
