//! Painter-stream instances for vector shapes (`El::shape`, `El::shape_with`).
#[doc(hidden)] pub mod dashed;
#[doc(hidden)] pub mod gradient;
#[doc(hidden)] pub mod mask;
#[doc(hidden)] pub mod rotate_box;
#[doc(hidden)] pub mod stroke;
mod group;
mod image;
mod tris;
use mask::inverse_fill_local_bounds;

#[doc(hidden)] pub use rotate_box::push_rotated_box;

use super::*;

/// How `Op::Rect` primitives inside a [`Shape`] map onto device pixels.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum RectSnap {
    /// Snap all four edges independently in window space with `pixel_snap::snap` against `rigid`
    /// (device px), matching a child box element's fill.
    ///
    /// When `origin_pt` is `Some([ox, oy])` (no `view_box`, unscaled), each edge is quantized on
    /// the 1/64 px grid via `rune_motion::snap::grid(ox + local, s) * s` before snapping so it
    /// matches a child box at `absolute(x, y).size(w, h)` bit-for-bit. Otherwise (`view_box` or
    /// grid-row overlay), edges scale from `origin` by `k` before snapping.
    Window {
        origin_pt: Option<[f32; 2]>,
        s: f32,
        rigid: [f32; 2],
        shift: [f32; 2],
    },
    /// Exact (unsnapped) placement from `origin` (device px) scaled by `k`: used when pixel
    /// snapping is disabled, rotated, scaled, gliding, or in a matched flight.
    Exact {
        origin: [f32; 2],
    },
}

/// Instances for a vector shape whose origin sits at `origin` (device px), with `k` device px per
/// coordinate unit on each axis, `k_px` device px per point for filled-rect corner radii, and
/// `stroke_k_px` device px per point for stroke widths (equals `s` under
/// `El::non_scaling_strokes`, else `k_px`). When `direct_turn` is `Some((angle, pivot))`,
/// geometry and gradients rotate clockwise by `angle` radians about `pivot` (device px) directly
/// without opening an offscreen layer.
/// Shift-safety facts collected while emitting a [`Shape`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ShapeEmitFlags {
    /// Any emitted instance uses non-quantized local or window coordinates (expanded stroke
    /// triangles, gradient triangle meshes, or `!quantize` geometry) whose `f32` vertices are not
    /// associative under `Instance::translate_geometry` across any nonzero scroll shift.
    #[doc(hidden)] pub unquantized_tri: bool,
    /// Any emitted geometry cannot be translated bit-exactly by a 1/64-px fractional scroll/pose
    /// shift (determined strictly from local ops and local coordinates before adding world
    /// `origin`).
    #[doc(hidden)] pub unshiftable: bool,
    /// At least one dashed stroke was trimmed or culled against the leaf's cull window (including
    /// when zero instances were emitted), so the recorded instances cannot be shift- or
    /// reclip-reused across clip/viewport changes.
    #[doc(hidden)] pub clip_culled: bool,
    /// A solid fill needed `ImageAtlas` for an AA sliver mask while `images` was `None`.
    #[doc(hidden)] pub needs_images: bool,
    #[doc(hidden)] pub deferred_mask: bool,
}

#[derive(Clone, Copy)]
struct ShapeCtx {
    origin: [f32; 2], k: [f32; 2], k_px: f32, stroke_k_px: f32, rect_snap: RectSnap,
    direct_turn: Option<(f32, [f32; 2])>, turn_sc: Option<(f32, f32, [f32; 2])>,
    quantize: bool, opacity: f32, srgb: bool, clip: [f32; 4], cull_clip: [f32; 4], fade: [f32; 4],
}

impl ShapeCtx {
    #[inline]
    fn at_upright(&self, p: [f32; 2]) -> [f32; 2] {
        if self.quantize {
            [self.origin[0] + pixel_snap::quantize_px(p[0] * self.k[0]), self.origin[1] + pixel_snap::quantize_px(p[1] * self.k[1])]
        } else {
            [self.origin[0] + p[0] * self.k[0], self.origin[1] + p[1] * self.k[1]]
        }
    }

    #[inline]
    fn at(&self, p: [f32; 2]) -> [f32; 2] {
        let q = self.at_upright(p);
        match self.turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_shape(
    out: &mut Vec<Instance>,
    shape: &Shape,
    origin: [f32; 2],
    k: [f32; 2],
    k_px: f32,
    stroke_k_px: f32,
    rect_snap: RectSnap,
    direct_turn: Option<(f32, [f32; 2])>,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
    outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> ShapeEmitFlags {
    push_shape_culled(
        out, shape, origin, k, k_px, stroke_k_px, rect_snap, direct_turn, opacity, srgb, clip, clip, fade, outlines,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_shape_culled(
    out: &mut Vec<Instance>, shape: &Shape, origin: [f32; 2], k: [f32; 2], k_px: f32, stroke_k_px: f32,
    rect_snap: RectSnap, direct_turn: Option<(f32, [f32; 2])>, opacity: f32, srgb: bool,
    clip: [f32; 4], cull_clip: [f32; 4], fade: [f32; 4], outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> ShapeEmitFlags {
    push_shape_culled_with_images(
        out, shape, origin, k, k_px, stroke_k_px, rect_snap, direct_turn, opacity, srgb, clip, cull_clip, fade, outlines, None,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_shape_culled_with_images(
    out: &mut Vec<Instance>, shape: &Shape, origin: [f32; 2], k: [f32; 2], k_px: f32, stroke_k_px: f32,
    rect_snap: RectSnap, direct_turn: Option<(f32, [f32; 2])>, opacity: f32, srgb: bool,
    clip: [f32; 4], cull_clip: [f32; 4], fade: [f32; 4],
    mut outlines: Option<&mut crate::text::outline::OutlineStore>,
    mut images: Option<&mut crate::pixels::ImageAtlas>,
) -> ShapeEmitFlags {
    let quantize = direct_turn.is_none() && !matches!(rect_snap, RectSnap::Exact { .. });
    let mut unshiftable = direct_turn.is_some();
    let mut clip_culled = false;
    let turn_sc = direct_turn.map(|(angle, pivot)| {
        let (sin, cos) = angle.sin_cos();
        (sin, cos, pivot)
    });
    let mut ctx = ShapeCtx { origin, k, k_px, stroke_k_px, rect_snap, direct_turn, turn_sc, quantize, opacity, srgb, clip, cull_clip, fade };
    let fixed = shape.fixed_arity;
    let (mut unquantized, mut needs_images) = (false, false);
    let (mut groups, mut clips): (Vec<group::OpenGroup>, Vec<group::SavedClip>) = (Vec::new(), Vec::new());
    for op in &shape.ops {
        let before = out.len();
        let mut op_unquantized = false;
        'op: {
            match op {
                Op::Stroke { points, closed, width, cap, color } => {
                    let fill = premul(*color, ctx.opacity, srgb);
                    if fill[3] <= 0.0005 || !width.is_finite() || *width <= 0.0 || points.len() < 2 {
                        break 'op;
                    }
                    let n = points.len();
                    let count = if *closed { n } else { n - 1 };
                    // Fast path: opaque or single-segment Butt/Round strokes stay on zero-triangulation KIND_SEGMENT.
                    if *cap != LineCap::Square && (fill[3] >= 0.9995 || count == 1) {
                        let hw = *width * stroke_k_px * 0.5;
                        unshiftable |= !stroke_seg_local_on_grid(points, k, hw, quantize);
                        push_shape_segments(out, points, *closed, hw, *cap == LineCap::Round, fill, &ctx);
                    } else {
                        unshiftable = true;
                        let join = if *cap == LineCap::Round { crate::shape::LineJoin::Round } else { crate::shape::LineJoin::Bevel };
                        let style = crate::shape::StrokeStyle::new().with_cap(*cap).with_join(join);
                        clip_culled |= push_expanded_shape_stroke(out, points, *closed, *width, &style, fill, &ctx, images.as_deref_mut(), &mut needs_images);
                        op_unquantized = true;
                    }
                }
                Op::Segment { a, b, width, cap, color } => {
                    let fill = premul(*color, ctx.opacity, srgb);
                    if fill[3] <= 0.0005 || !width.is_finite() || *width <= 0.0 {
                        break 'op;
                    }
                    let pts = [*a, *b];
                    if *cap != LineCap::Square {
                        let hw = *width * stroke_k_px * 0.5;
                        unshiftable |= !stroke_seg_local_on_grid(&pts, k, hw, quantize);
                        push_shape_segments(out, &pts, false, hw, *cap == LineCap::Round, fill, &ctx);
                    } else {
                        unshiftable = true;
                        let style = crate::shape::StrokeStyle::new().with_cap(*cap).with_join(crate::shape::LineJoin::Bevel);
                        clip_culled |= push_expanded_shape_stroke(out, &pts, false, *width, &style, fill, &ctx, images.as_deref_mut(), &mut needs_images);
                        op_unquantized = true;
                    }
                }
                Op::Hidden => push_hidden_instance(out, origin),
                Op::BeginGroup { opacity: g } => { unshiftable = true; clip_culled = true; group::begin_group(out, &mut groups, &mut ctx, *g); }
                Op::BeginLayer { opacity: g, blend, blur, isolated } => { unshiftable = true; clip_culled = true; group::begin_layer(out, &mut groups, &mut ctx, *g, *blend, *blur, *isolated); }
                Op::FillLayer { color, blend } => { unshiftable = true; clip_culled = true; group::fill_layer(out, &groups, &ctx, *color, *blend); }
                Op::EndGroup => { unshiftable = true; clip_culled = true; group::end_group(out, &mut groups, &mut ctx); }
                Op::PushClipRect(r) => { unshiftable = true; clip_culled = true; group::push_clip_rect(out, &mut groups, &mut clips, &mut ctx, *r); }
                Op::PopClipRect => { unshiftable = true; clip_culled = true; group::pop_clip_rect(out, &mut groups, &mut clips, &mut ctx); }
                Op::Fill { points, color, anti_alias } => {
                    let fill = premul(*color, ctx.opacity, srgb);
                    if fill[3] <= 0.0005 { break 'op; }
                    let c = std::slice::from_ref(points);
                    if mask::try_push_fill_mask(out, c, [0.0; 2], crate::shape::FillRule::NonZero, *anti_alias, fill, &ctx, images.as_deref_mut()) {
                        unshiftable = true; clip_culled = true; op_unquantized = true; break 'op;
                    }
                    let tris = crate::shape::triangulate(points);
                    if mask::try_push_sliver_mask(out, c, points, &tris, crate::shape::FillRule::NonZero, *anti_alias, fill, &ctx, images.as_deref_mut(), &mut needs_images) {
                        unshiftable = true; clip_culled = true; op_unquantized = true; break 'op;
                    }
                    unshiftable |= !pts_local_on_grid(points, k, quantize);
                    push_flat_triangles(out, points, &tris, *anti_alias, fill, &ctx);
                }
                Op::Rect { .. } | Op::RectCorners(..) => {
                    let (rect, radii, color) = match op {
                        Op::Rect { rect, radius, color } => (*rect, [*radius; 4], *color),
                        Op::RectCorners(rc) => (rc.rect, rc.radii, rc.color),
                        _ => unreachable!(),
                    };
                    let fill = premul(color, ctx.opacity, srgb);
                    let [_, _, rw, rh] = rect;
                    if fill[3] <= 0.0005 || rw <= 0.0 || rh <= 0.0 {
                        break 'op;
                    }
                    if direct_turn.is_some() {
                        push_turned_rect_cold(out, rect, radii, fill, &ctx);
                        break 'op;
                    }
                    unshiftable |= matches!(rect_snap, RectSnap::Window { origin_pt: Some(_), .. }) || !rect_local_on_grid(&rect, k);
                    let [x0, y0, x1, y1] = resolve_rect_edges(&rect, origin, k, rect_snap);
                    let (bw, bh) = (x1 - x0, y1 - y0);
                    if bw <= 0.0 || bh <= 0.0 {
                        break 'op;
                    }
                    out.push(Instance {
                        rect: [x0, y0, bw, bh],
                        radii: radii.map(|r| r * k_px),
                        fill,
                        border: [0.0; 4],
                        params: [0.0, KIND_RECT, 0.0, 1.0],
                        uv: [0.0; 4],
                        clip: ctx.clip,
                        fade: crate::render::pack_fade(ctx.fade, ctx.clip, ctx.clip),
                    });
                }
                Op::StrokeStyled(_)
                | Op::FillCompound { .. }
                | Op::FillArea { .. }
                | Op::FillDiagram { .. }
                | Op::Tris(_)
                | Op::FillGradient { .. }
                | Op::FillCompoundGradient { .. }
                | Op::FillAreaGradient { .. }
                | Op::RectGradient { .. }
                | Op::Image(..) => {
                    op_unquantized = push_cold_op(out, shape, op, &ctx, outlines.as_deref_mut(), images.as_deref_mut(), &mut unshiftable, &mut clip_culled, &mut needs_images);
                }
            }
        }
        if out.len() > before && (op_unquantized || !quantize) {
            unquantized = true;
        }
        if fixed && out.len() == before {
            push_hidden_instance(out, origin);
        }
    }
    while !clips.is_empty() { group::pop_clip_rect(out, &mut groups, &mut clips, &mut ctx); }
    group::close_all(out, &mut groups, &mut ctx);
    ShapeEmitFlags { unquantized_tri: unquantized, unshiftable, clip_culled, needs_images, deferred_mask: false }
}

/// Emits a zero-extent placeholder slot keeping `clip: [0.0; 4]` so `Instance::pixel_bounds` stays
/// `[0; 4]`; `shift::layers::is_hidden_shape_slot` keeps that sentinel clip zeroed across shifts.
#[cold]
#[inline(never)]
fn push_hidden_instance(out: &mut Vec<Instance>, origin: [f32; 2]) {
    out.push(Instance {
        rect: [origin[0], origin[1], 0.0, 0.0],
        radii: [0.0; 4], fill: [0.0; 4], border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: [0.0; 4], fade: [0; 4],
    });
}

#[inline(never)]
fn push_shape_segments(out: &mut Vec<Instance>, points: &[[f32; 2]], closed: bool, hw: f32, round: bool, fill: [f32; 4], ctx: &ShapeCtx) {
    push_stroke_segments(out, points, closed, hw, round, ctx.quantize, &|p| ctx.at(p), fill, ctx.clip, ctx.fade);
}

#[inline(never)]
fn push_flat_triangles(out: &mut Vec<Instance>, verts: &[[f32; 2]], tris: &[([usize; 3], u32)], anti_alias: bool, fill: [f32; 4], ctx: &ShapeCtx) {
    push_triangles(out, verts, tris, anti_alias, |p| ctx.at(p), |_| fill, ctx.clip, ctx.fade);
}

use stroke::push_expanded_shape_stroke;

#[cold]
#[inline(never)]
fn push_turned_rect_cold(out: &mut Vec<Instance>, rect: [f32; 4], radii: [f32; 4], fill: [f32; 4], ctx: &ShapeCtx) {
    let pts = crate::shape::rounded_rect_points(rect, radii);
    let tris = crate::shape::triangulate(&pts);
    push_flat_triangles(out, &pts, &tris, true, fill, ctx);
}

#[cold]
#[inline(never)]
fn push_gradient_mesh(out: &mut Vec<Instance>, verts: &[[f32; 2]], tris: &[([usize; 3], u32)], gradient: &crate::shape::Gradient, ctx: &ShapeCtx) {
    gradient::push_gradient_triangles(
        out, verts, tris, &|p| ctx.at(p), &|p| ctx.at_upright(p), ctx.direct_turn, gradient, ctx.opacity, ctx.srgb, ctx.clip, ctx.fade,
    );
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn push_fill_diagram_cold(
    out: &mut Vec<Instance>, spec: &crate::shape::DiagramPathSpec, offset: [f32; 2], color: Color,
    budget: Option<&crate::shape::PathBudget>, ctx: &ShapeCtx,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
    images: Option<&mut crate::pixels::ImageAtlas>,
    clip_culled: &mut bool,
) -> bool {
    let fill = premul(color, ctx.opacity, ctx.srgb);
    if fill[3] <= 0.0005 || !offset[0].is_finite() || !offset[1].is_finite()
        || !ctx.origin[0].is_finite() || !ctx.origin[1].is_finite() || !ctx.k[0].is_finite() || !ctx.k[1].is_finite()
    {
        return false;
    }
    let eff_budget = budget.unwrap_or(&crate::shape::PathBudget::DEFAULT);
    let transform = crate::shape::DiagramPathTransform::from_scale_and_turn(ctx.k, ctx.direct_turn.is_some());
    if let Some(store) = outlines
        && let crate::text::outline::DiagramPathResolution::Analytic(resolved) = store.resolve_diagram_path(spec, transform, eff_budget)
    {
        let pen = [ctx.origin[0] + offset[0] * resolved.scale, ctx.origin[1] + offset[1] * resolved.scale];
        let (o, rect) = resolved.outline_and_rect(pen);
        if pen[0].is_finite() && pen[1].is_finite() && rect.iter().all(|v| v.is_finite()) {
            out.push(Instance {
                rect,
                radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                fill,
                border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                uv: [0.0; 4],
                clip: ctx.clip,
                fade: crate::render::pack_fade(ctx.fade, ctx.clip, ctx.clip),
            });
        }
        return true;
    }
    let contours = spec.flatten_contours();
    let rule = spec.fill_rule();
    if contours.is_empty() && !rule.is_inverse() { return false; }
    if mask::try_push_fill_mask(out, &contours, offset, rule, spec.anti_alias(), fill, ctx, images) {
        *clip_culled = true;
        return true;
    }
    let (verts, tris) = if rule.is_inverse() {
        let Some([x0, y0, x1, y1]) = inverse_fill_local_bounds(ctx) else { return false };
        let b = [x0 - offset[0], y0 - offset[1], x1 - offset[0], y1 - offset[1]];
        crate::shape::triangulate_compound_in_bounds(&contours, rule, b)
    } else {
        crate::shape::triangulate_compound(&contours, rule)
    };
    if verts.iter().any(|p| !(p[0] + offset[0]).is_finite() || !(p[1] + offset[1]).is_finite()) {
        return false;
    }
    let off_grid = rule.is_inverse()
        || !verts.iter().all(|p| pt_local_on_grid([p[0] + offset[0], p[1] + offset[1]], ctx.k, ctx.quantize));
    push_triangles(out, &verts, &tris, spec.anti_alias(), |p| ctx.at([p[0] + offset[0], p[1] + offset[1]]), |_| fill, ctx.clip, ctx.fade);
    off_grid
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn push_cold_op(
    out: &mut Vec<Instance>, shape: &Shape, op: &Op, ctx: &ShapeCtx,
    outlines: Option<&mut crate::text::outline::OutlineStore>,
    mut images: Option<&mut crate::pixels::ImageAtlas>,
    unshiftable: &mut bool, clip_culled: &mut bool, needs_images: &mut bool,
) -> bool {
    match op {
        Op::StrokeStyled(styled) => {
            let crate::shape::StyledStrokeOp { points, closed, width, style, color } = styled.as_ref();
            let fill = premul(*color, ctx.opacity, ctx.srgb);
            if fill[3] <= 0.0005 || !width.is_finite() || points.len() < 2 { return false; }
            let eff_width = if style.is_hairline() {
                if *width < 0.0 || !ctx.stroke_k_px.is_finite() || ctx.stroke_k_px <= 0.0 { return false; }
                1.0 / ctx.stroke_k_px
            } else {
                if *width <= 0.0 { return false; }
                *width
            };
            let single_open = !*closed && points.len() == 2;
            let round_solid = style.cap() == LineCap::Round && style.join() == crate::shape::LineJoin::Round;
            let curved_round = style.is_overlap_free() && !style.is_dashed() && !single_open && round_solid && fill[3] >= 0.9995 && stroke::has_curved_round_joints(points, *closed, ctx.k);
            if curved_round && images.is_none() { *needs_images = true; }
            if !style.is_dashed() && style.cap() != LineCap::Square && (single_open || (fill[3] >= 0.9995 && round_solid && !(curved_round && images.is_some()))) {
                let hw = if style.is_hairline() { 0.5 } else { eff_width * ctx.stroke_k_px * 0.5 };
                *unshiftable |= !stroke_seg_local_on_grid(points, ctx.k, hw, ctx.quantize);
                push_shape_segments(out, points, *closed, hw, style.cap() == LineCap::Round, fill, ctx);
                false
            } else if style.is_dashed() && style.cap() != LineCap::Square
                && color.a >= 1.0 && ctx.opacity >= 1.0 && fill[3] >= 1.0 && ctx.fade == [0.0; 4]
                && let Some(flags) = dashed::try_push_opaque_dashed_stroke(
                    out, points, *closed, eff_width, style, ctx.origin, ctx.k, ctx.stroke_k_px, ctx.quantize, ctx.turn_sc, fill, ctx.clip, ctx.cull_clip, ctx.fade,
                )
            {
                *clip_culled |= flags.clip_culled;
                if flags.emitted_triangles || !flags.all_on_grid { *unshiftable = true; true } else { false }
            } else {
                *unshiftable = true;
                *clip_culled |= push_expanded_shape_stroke(out, points, *closed, eff_width, style, fill, ctx, images, needs_images);
                true
            }
        }
        Op::FillCompound { contours, rule, color, anti_alias } => {
            let fill = premul(*color, ctx.opacity, ctx.srgb);
            if fill[3] <= 0.0005 { return false; }
            if mask::try_push_fill_mask(out, contours, [0.0; 2], *rule, *anti_alias, fill, ctx, images.as_deref_mut()) {
                *unshiftable = true; *clip_culled = true; return true;
            }
            let (verts, tris) = if rule.is_inverse() {
                *unshiftable = true;
                *clip_culled = true;
                let Some(b) = inverse_fill_local_bounds(ctx) else { return false };
                crate::shape::triangulate_compound_in_bounds(contours, *rule, b)
            } else {
                crate::shape::triangulate_compound(contours, *rule)
            };
            if mask::try_push_sliver_mask(out, contours, &verts, &tris, *rule, *anti_alias, fill, ctx, images, needs_images) {
                *unshiftable = true; *clip_culled = true; return true;
            }
            *unshiftable |= !pts_local_on_grid(&verts, ctx.k, ctx.quantize);
            push_flat_triangles(out, &verts, &tris, *anti_alias, fill, ctx);
            rule.is_inverse()
        }
        Op::FillArea { area, color, anti_alias } => {
            let fill = premul(*color, ctx.opacity, ctx.srgb);
            if fill[3] <= 0.0005 { return false; }
            if mask::try_push_fill_mask(out, area.contours(), [0.0; 2], area.rule(), *anti_alias, fill, ctx, images.as_deref_mut()) {
                *unshiftable = true; *clip_culled = true; return true;
            }
            if area.rule().is_inverse() {
                *unshiftable = true;
                *clip_culled = true;
                let Some(b) = inverse_fill_local_bounds(ctx) else { return false };
                let (verts, tris) = crate::shape::triangulate_compound_in_bounds(area.contours(), area.rule(), b);
                push_flat_triangles(out, &verts, &tris, *anti_alias, fill, ctx);
                return true;
            }
            let (verts, tris) = area.triangles();
            if mask::try_push_sliver_mask(out, area.contours(), verts, tris, area.rule(), *anti_alias, fill, ctx, images, needs_images) {
                *unshiftable = true; *clip_culled = true; return true;
            }
            *unshiftable |= !pts_local_on_grid(verts, ctx.k, ctx.quantize);
            push_flat_triangles(out, verts, tris, *anti_alias, fill, ctx);
            false
        }
        Op::FillDiagram { spec, offset, color, budget } => {
            if spec.fill_rule().is_inverse() {
                *clip_culled = true;
            }
            let mut masked = false;
            *unshiftable |= push_fill_diagram_cold(out, spec, *offset, *color, budget.as_deref(), ctx, outlines, images, &mut masked);
            *clip_culled |= masked;
            spec.fill_rule().is_inverse() || masked
        }
        Op::Image(img) => {
            *unshiftable = true;
            *clip_culled = true;
            image::push_shape_image(out, img, ctx, images, needs_images);
            true
        }
        Op::Tris(tris) => {
            let crate::shape::TrisOp { points, colors } = tris.as_ref();
            tris::push_ready_tris(out, points, colors, ctx, unshiftable);
            false
        }
        Op::FillGradient { points, gradient } => {
            *unshiftable = true;
            let tris = crate::shape::triangulate(points);
            push_gradient_mesh(out, points, &tris, shape.gradient(*gradient), ctx);
            true
        }
        Op::FillCompoundGradient { contours, rule, gradient } => {
            *unshiftable = true;
            let (verts, tris) = if rule.is_inverse() {
                *clip_culled = true;
                let Some(b) = inverse_fill_local_bounds(ctx) else { return false };
                crate::shape::triangulate_compound_in_bounds(contours, *rule, b)
            } else {
                crate::shape::triangulate_compound(contours, *rule)
            };
            push_gradient_mesh(out, &verts, &tris, shape.gradient(*gradient), ctx);
            true
        }
        Op::FillAreaGradient { area, gradient } => {
            *unshiftable = true;
            if area.rule().is_inverse() {
                *clip_culled = true;
                let Some(b) = inverse_fill_local_bounds(ctx) else { return false };
                let (verts, tris) = crate::shape::triangulate_compound_in_bounds(area.contours(), area.rule(), b);
                push_gradient_mesh(out, &verts, &tris, shape.gradient(*gradient), ctx);
                return true;
            }
            let (verts, tris) = area.triangles();
            push_gradient_mesh(out, verts, tris, shape.gradient(*gradient), ctx);
            true
        }
        Op::RectGradient { rect, radii, gradient } => {
            let gradient = shape.gradient(*gradient);
            let [_, _, rw, rh] = *rect;
            if rw <= 0.0 || rh <= 0.0 || gradient.is_empty() { return false; }
            if ctx.direct_turn.is_none() {
                let [x0, y0, x1, y1] = resolve_rect_edges(rect, ctx.origin, ctx.k, ctx.rect_snap);
                let (bw, bh) = (x1 - x0, y1 - y0);
                if bw <= 0.0 || bh <= 0.0 { return false; }
                let radii_px = radii.map(|r| r * ctx.k_px);
                if gradient::try_push_rect_gradient(out, [x0, y0, bw, bh], radii_px, ctx.origin, ctx.k, gradient, ctx.opacity, ctx.srgb, ctx.clip, ctx.fade) {
                    *unshiftable |= matches!(ctx.rect_snap, RectSnap::Window { origin_pt: Some(_), .. }) || !rect_local_on_grid(rect, ctx.k);
                    return false;
                }
            }
            *unshiftable = true;
            let pts = crate::shape::rounded_rect_points(*rect, *radii);
            let tris = crate::shape::triangulate(&pts);
            push_gradient_mesh(out, &pts, &tris, gradient, ctx);
            true
        }
        _ => false,
    }
}

#[inline(always)]
fn local_on_grid(v: f32) -> bool { v.is_finite() && v.abs() < 131_072.0 && pixel_snap::quantize_px(v) == v }

#[inline(always)]
fn pt_local_on_grid(p: [f32; 2], k: [f32; 2], quantize: bool) -> bool {
    let (x, y) = (p[0] * k[0], p[1] * k[1]);
    if quantize { x.is_finite() && y.is_finite() && x.abs() < 131_072.0 && y.abs() < 131_072.0 } else { local_on_grid(x) && local_on_grid(y) }
}

#[inline(always)]
fn pts_local_on_grid(pts: &[[f32; 2]], k: [f32; 2], quantize: bool) -> bool { pts.iter().all(|&p| pt_local_on_grid(p, k, quantize)) }

#[inline(always)]
fn stroke_seg_local_on_grid(pts: &[[f32; 2]], k: [f32; 2], hw: f32, quantize: bool) -> bool {
    let pad = hw.max(0.5) + 1.0;
    ((quantize && pad < 131_072.0) || local_on_grid(pad)) && pts_local_on_grid(pts, k, quantize)
}

#[inline(always)]
fn rect_local_on_grid(r: &[f32; 4], k: [f32; 2]) -> bool {
    local_on_grid(r[0] * k[0]) && local_on_grid(r[1] * k[1]) && local_on_grid((r[0] + r[2]) * k[0]) && local_on_grid((r[1] + r[3]) * k[1])
}

fn resolve_rect_edges(rect: &[f32; 4], origin: [f32; 2], k: [f32; 2], rect_snap: RectSnap) -> [f32; 4] {
    let [rx, ry, rw, rh] = *rect;
    match rect_snap {
        RectSnap::Window { origin_pt, s, rigid, shift } => {
            let edge_px = match origin_pt {
                Some([ox, oy]) => {
                    let px = |v: f32| rune_motion::snap::grid(v, s) * s;
                    [px(ox + rx), px(oy + ry), px(ox + rx + rw), px(oy + ry + rh)]
                }
                None => [
                    origin[0] + rx * k[0],
                    origin[1] + ry * k[1],
                    origin[0] + (rx + rw) * k[0],
                    origin[1] + (ry + rh) * k[1],
                ],
            };
            pixel_snap::snap_with_shift(edge_px, [0.0; 4], rigid, shift, None, |_, c| c).0
        }
        RectSnap::Exact { origin: ro } => [
            ro[0] + rx * k[0],
            ro[1] + ry * k[1],
            ro[0] + (rx + rw) * k[0],
            ro[1] + (ry + rh) * k[1],
        ],
    }
}

#[doc(hidden)] pub const MAX_RETAINED_SOLID_VERTS: usize = 8192;
const ACTIVE_TRIM_SOLID_VERTS: usize = 2048;

#[doc(hidden)] pub fn begin_stroke_frame() { stroke::begin_stroke_frame(); mask::begin_mask_frame(); image::begin_image_frame(); }
#[doc(hidden)] pub fn end_stroke_frame() { stroke::end_stroke_frame(); mask::end_mask_frame(); image::end_image_frame(); }

#[doc(hidden)] pub fn clear_stroke_cache() {
    stroke::clear_stroke_cache();
    mask::clear_mask_cache();
    image::clear_image_cache();
    crate::shape::clear_stroke_scratch();
    gradient::clear_gradient_scratch();
    SOLID_VERTS_SCRATCH.with(|c| { if let Ok(mut v) = c.try_borrow_mut() { *v = Vec::new(); } });
}

#[doc(hidden)] pub fn trim_stroke_cache() {
    stroke::trim_stroke_cache();
    mask::trim_mask_cache();
    image::trim_image_cache();
    crate::shape::trim_stroke_scratch();
    gradient::clear_gradient_scratch();
    SOLID_VERTS_SCRATCH.with(|c| {
        if let Ok(mut v) = c.try_borrow_mut() && v.capacity() > ACTIVE_TRIM_SOLID_VERTS { *v = Vec::new(); }
    });
}

rune_core::tls::thread_local! {
    #[doc(hidden)] pub static SOLID_VERTS_SCRATCH: std::cell::RefCell<Vec<[f32; 2]>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[inline]
fn with_solid_verts_scratch(f: impl FnOnce(&mut Vec<[f32; 2]>)) {
    let mut f = Some(f);
    with_solid_verts_scratch_dyn(&mut |pts: &mut Vec<[f32; 2]>| {
        if let Some(run) = f.take() {
            run(pts);
        }
    });
}

#[inline(never)]
fn with_solid_verts_scratch_dyn(f: &mut dyn FnMut(&mut Vec<[f32; 2]>)) {
    struct ScratchGuard<'a>(std::cell::RefMut<'a, Vec<[f32; 2]>>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.clear();
            if self.0.capacity() > MAX_RETAINED_SOLID_VERTS {
                *self.0 = Vec::new();
            }
        }
    }
    SOLID_VERTS_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(guard) => {
            let mut scoped = ScratchGuard(guard);
            f(&mut scoped.0);
        }
        Err(_) => f(&mut Vec::new()),
    });
}

/// Signed orientation matching the shader's canonicalized `owns` edge test.
#[inline]
#[doc(hidden)] pub fn owns_side(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let swap = a[0] > b[0] || (a[0] == b[0] && a[1] > b[1]);
    let (lo, hi) = if swap { (b, a) } else { (a, b) };
    (hi[0] - lo[0]) * (c[1] - lo[1]) - (hi[1] - lo[1]) * (c[0] - lo[0])
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_solid_tri(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    mask: u32,
    ti: usize,
    fill: &impl Fn(usize) -> [f32; 4],
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    let nz = |s: f32| s.is_finite() && s != 0.0;
    // In `owns`, `side == 0.0` takes the `v < 0.0` branch, so a collinear triangle whose
    // edges are all hard (`mask == 0`) would fill the half-plane inside its 1 px padded quad.
    if mask == 0 && !(nz(owns_side(a, b, c)) && nz(owns_side(b, c, a)) && nz(owns_side(c, a, b))) {
        return;
    }
    let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
    let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
    out.push(Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill: fill(ti),
        border: [0.0; 4],
        params: [mask as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade: packed_fade,
    });
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_triangles(
    out: &mut Vec<Instance>,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    anti_alias: bool,
    at: impl Fn([f32; 2]) -> [f32; 2],
    fill: impl Fn(usize) -> [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if tris.is_empty() {
        return;
    }
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    let aa_mask = if anti_alias { u32::MAX } else { 0 };
    // Pre-transform shared vertices once when reuse beats scratch setup (`3 * tris > verts + 4`);
    // single ears, small quads, and non-shared `Op::Tris` stay direct.
    if tris.len().saturating_mul(3) > verts.len().saturating_add(4) {
        with_solid_verts_scratch(|pts| {
            pts.clear();
            pts.reserve(verts.len());
            pts.extend(verts.iter().map(|&p| at(p)));
            for (ti, &([ia, ib, ic], aa)) in tris.iter().enumerate() {
                emit_solid_tri(out, pts[ia], pts[ib], pts[ic], aa & aa_mask, ti, &fill, clip, packed_fade);
            }
        });
    } else {
        for (ti, &([ia, ib, ic], aa)) in tris.iter().enumerate() {
            emit_solid_tri(
                out,
                at(verts[ia]),
                at(verts[ib]),
                at(verts[ic]),
                aa & aa_mask,
                ti,
                &fill,
                clip,
                packed_fade,
            );
        }
    }
}

/// Emits one analytical `KIND_SEGMENT` capsule or flat box per polyline segment.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_stroke_segments(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    hw: f32,
    round: bool,
    quantize: bool,
    at: &impl Fn([f32; 2]) -> [f32; 2],
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if !hw.is_finite() || hw <= 0.0 || points.is_empty() {
        return;
    }
    let n = points.len();
    let count = if closed { n } else { n - 1 };
    if count == 0 {
        return;
    }
    let raw_pad = hw.max(0.5) + 1.0;
    let pad = if quantize && raw_pad < 131_072.0 { (raw_pad * 64.0).ceil() / 64.0 } else { raw_pad };
    let cap_flag = if round { 1.0 } else { 0.0 };
    let packed_fade = crate::render::pack_fade(fade, clip, clip);
    out.reserve(count);
    let mut push = |a: [f32; 2], b: [f32; 2]| {
        let (x0, y0) = (a[0].min(b[0]) - pad, a[1].min(b[1]) - pad);
        out.push(Instance {
            rect: [x0, y0, a[0].max(b[0]) + pad - x0, a[1].max(b[1]) + pad - y0],
            radii: [a[0], a[1], b[0], b[1]],
            fill,
            border: [0.0; 4],
            params: [hw, KIND_SEGMENT, cap_flag, 1.0],
            uv: [0.0; 4],
            clip,
            fade: packed_fade,
        });
    };
    let first = at(points[0]);
    let mut prev = first;
    for &point in &points[1..] {
        let next = at(point);
        push(prev, next);
        prev = next;
    }
    if closed {
        push(prev, first);
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_expanded_stroke(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &crate::shape::StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    stroke::push_expanded_stroke(
        out, points, closed, width, style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, fade,
    );
}
