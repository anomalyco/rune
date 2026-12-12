//! Painter-stream instances for vector shapes (`El::shape`, `El::shape_with`).
mod gradient;
mod stroke;

use super::*;

/// How `Op::Rect` primitives inside a [`Shape`] map onto device pixels.
#[derive(Clone, Copy)]
pub(in crate::runtime) enum RectSnap {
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
pub(in crate::runtime) struct ShapeEmitFlags {
    /// Any emitted instance uses non-quantized local or window coordinates (expanded stroke
    /// triangles, gradient triangle meshes, or `!quantize` geometry) whose `f32` vertices are not
    /// associative under `Instance::translate_geometry` across any nonzero scroll shift.
    pub(in crate::runtime) unquantized_tri: bool,
    /// Any emitted geometry cannot be translated bit-exactly by a 1/64-px fractional scroll/pose
    /// shift (determined strictly from local ops and local coordinates before adding world
    /// `origin`).
    pub(in crate::runtime) unshiftable: bool,
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_shape(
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
    mut outlines: Option<&mut crate::text::outline::OutlineStore>,
) -> ShapeEmitFlags {
    let quantize = direct_turn.is_none() && !matches!(rect_snap, RectSnap::Exact { .. });
    let mut unshiftable = direct_turn.is_some();
    let turn_sc = direct_turn.map(|(angle, pivot)| {
        let (sin, cos) = angle.sin_cos();
        (sin, cos, pivot)
    });
    let at_upright = |p: [f32; 2]| {
        if quantize {
            [
                origin[0] + pixel_snap::quantize_px(p[0] * k[0]),
                origin[1] + pixel_snap::quantize_px(p[1] * k[1]),
            ]
        } else {
            [origin[0] + p[0] * k[0], origin[1] + p[1] * k[1]]
        }
    };
    let at = |p: [f32; 2]| {
        let q = at_upright(p);
        match turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    };
    let fixed = shape.fixed_arity;
    let push_hidden = |out: &mut Vec<Instance>| {
        out.push(Instance {
            rect: [origin[0], origin[1], 0.0, 0.0],
            radii: [0.0; 4],
            fill: [0.0; 4],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: [0.0; 4],
            fade: [0; 4],
        });
    };
    let mut unquantized = false;
    for op in &shape.ops {
        let before = out.len();
        let mut op_unquantized = false;
        'op: {
            match op {
                Op::Stroke { points, closed, width, cap, color } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 || !width.is_finite() || *width <= 0.0 || points.len() < 2 {
                        break 'op;
                    }
                    let n = points.len();
                    let count = if *closed { n } else { n - 1 };
                    // Fast path: opaque or single-segment Butt/Round strokes stay on zero-triangulation KIND_SEGMENT.
                    if *cap != LineCap::Square && (fill[3] >= 0.9995 || count == 1) {
                        let hw = *width * stroke_k_px * 0.5;
                        unshiftable |= !stroke_seg_local_on_grid(points, k, hw, quantize);
                        push_stroke_segments(out, points, *closed, hw, *cap == LineCap::Round, quantize, &at, fill, clip, fade);
                    } else {
                        unshiftable = true;
                        let join = if *cap == LineCap::Round { crate::shape::LineJoin::Round } else { crate::shape::LineJoin::Bevel };
                        let style = crate::shape::StrokeStyle::new().with_cap(*cap).with_join(join);
                        push_expanded_stroke(out, points, *closed, *width, &style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, fade);
                        op_unquantized = true;
                    }
                }
                Op::Segment { a, b, width, cap, color } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 || !width.is_finite() || *width <= 0.0 {
                        break 'op;
                    }
                    let pts = [*a, *b];
                    if *cap != LineCap::Square {
                        let hw = *width * stroke_k_px * 0.5;
                        unshiftable |= !stroke_seg_local_on_grid(&pts, k, hw, quantize);
                        push_stroke_segments(out, &pts, false, hw, *cap == LineCap::Round, quantize, &at, fill, clip, fade);
                    } else {
                        unshiftable = true;
                        let style = crate::shape::StrokeStyle::new().with_cap(*cap).with_join(crate::shape::LineJoin::Bevel);
                        push_expanded_stroke(out, &pts, false, *width, &style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, fade);
                        op_unquantized = true;
                    }
                }
                Op::Hidden => push_hidden(out),
                Op::StrokeStyled { points, closed, width, style, color } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 || !width.is_finite() || *width <= 0.0 || points.len() < 2 {
                        break 'op;
                    }
                    let single_open = !*closed && points.len() == 2;
                    let round_solid = style.cap() == LineCap::Round && style.join() == crate::shape::LineJoin::Round;
                    if !style.is_dashed()
                        && style.cap() != LineCap::Square
                        && (single_open || (fill[3] >= 0.9995 && round_solid))
                    {
                        let hw = *width * stroke_k_px * 0.5;
                        unshiftable |= !stroke_seg_local_on_grid(points, k, hw, quantize);
                        push_stroke_segments(out, points, *closed, hw, style.cap() == LineCap::Round, quantize, &at, fill, clip, fade);
                    } else {
                        unshiftable = true;
                        push_expanded_stroke(out, points, *closed, *width, style, origin, k, stroke_k_px, quantize, turn_sc, fill, clip, fade);
                        op_unquantized = true;
                    }
                }
                Op::Fill { points, color, anti_alias } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 {
                        break 'op;
                    }
                    unshiftable |= !pts_local_on_grid(points, k, quantize);
                    let tris = crate::shape::triangulate(points);
                    push_triangles(out, points, &tris, *anti_alias, at, |_| fill, clip, fade);
                }
                Op::FillCompound { contours, rule, color, anti_alias } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 {
                        break 'op;
                    }
                    let (verts, tris) = crate::shape::triangulate_compound(contours, *rule);
                    unshiftable |= !pts_local_on_grid(&verts, k, quantize);
                    push_triangles(out, &verts, &tris, *anti_alias, at, |_| fill, clip, fade);
                }
                Op::FillArea { area, color, anti_alias } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005 {
                        break 'op;
                    }
                    let (verts, tris) = area.triangles();
                    unshiftable |= !pts_local_on_grid(verts, k, quantize);
                    push_triangles(out, verts, tris, *anti_alias, at, |_| fill, clip, fade);
                }
                Op::FillDiagram { spec, offset, color, budget } => {
                    let fill = premul(*color, opacity, srgb);
                    if fill[3] <= 0.0005
                        || !offset[0].is_finite()
                        || !offset[1].is_finite()
                        || !origin[0].is_finite()
                        || !origin[1].is_finite()
                        || !k[0].is_finite()
                        || !k[1].is_finite()
                    {
                        break 'op;
                    }
                    let eff_budget = budget.as_deref().unwrap_or(&crate::shape::PathBudget::DEFAULT);
                    let transform = crate::shape::DiagramPathTransform::from_scale_and_turn(k, direct_turn.is_some());
                    if let Some(store) = outlines.as_deref_mut()
                        && let crate::text::outline::DiagramPathResolution::Analytic(resolved) =
                            store.resolve_diagram_path(spec, transform, eff_budget)
                    {
                        unshiftable = true;
                        let pen = [origin[0] + offset[0] * resolved.scale, origin[1] + offset[1] * resolved.scale];
                        let (o, rect) = resolved.outline_and_rect(pen);
                        if pen[0].is_finite() && pen[1].is_finite() && rect.iter().all(|v| v.is_finite()) {
                            out.push(Instance {
                                rect,
                                radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                                fill,
                                border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                                uv: [0.0; 4],
                                clip,
                                fade: crate::render::pack_fade(fade, clip, clip),
                            });
                        }
                        break 'op;
                    }
                    let contours = spec.flatten_contours();
                    if contours.is_empty() {
                        break 'op;
                    }
                    let (verts, tris) = crate::shape::triangulate_compound(&contours, spec.fill_rule());
                    let off = *offset;
                    if verts.iter().any(|p| !(p[0] + off[0]).is_finite() || !(p[1] + off[1]).is_finite()) {
                        break 'op;
                    }
                    unshiftable |= !verts.iter().all(|p| pt_local_on_grid([p[0] + off[0], p[1] + off[1]], k, quantize));
                    push_triangles(out, &verts, &tris, spec.anti_alias(), |p| at([p[0] + off[0], p[1] + off[1]]), |_| fill, clip, fade);
                }
                Op::Tris { points, colors } => {
                    if colors.is_empty() || points.len() < 3 {
                        break 'op;
                    }
                    let palette: Vec<[f32; 4]> = colors.iter().map(|&c| premul(c, opacity, srgb)).collect();
                    if palette.iter().all(|f| f[3] <= 0.0005) {
                        break 'op;
                    }
                    unshiftable |= !pts_local_on_grid(points, k, quantize);
                    let (tris, fills) = ready_triangles(points, &palette);
                    push_triangles(out, points, &tris, true, at, |i| fills[i], clip, fade);
                }
                Op::Rect { rect, radii, color } => {
                    let fill = premul(*color, opacity, srgb);
                    let [_, _, rw, rh] = *rect;
                    if fill[3] <= 0.0005 || rw <= 0.0 || rh <= 0.0 {
                        break 'op;
                    }
                    if direct_turn.is_some() {
                        let pts = crate::shape::rounded_rect_points(*rect, *radii);
                        let tris = crate::shape::triangulate(&pts);
                        push_triangles(out, &pts, &tris, true, at, |_| fill, clip, fade);
                        break 'op;
                    }
                    unshiftable |= matches!(rect_snap, RectSnap::Window { origin_pt: Some(_), .. }) || !rect_local_on_grid(rect, k);
                    let [x0, y0, x1, y1] = resolve_rect_edges(rect, origin, k, rect_snap);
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
                        clip,
                        fade: crate::render::pack_fade(fade, clip, clip),
                    });
                }
                Op::FillGradient { points, gradient } => {
                    unshiftable = true;
                    let tris = crate::shape::triangulate(points);
                    gradient::push_gradient_triangles(
                        out, points, &tris, &at, &at_upright, direct_turn, gradient, opacity, srgb, clip, fade,
                    );
                    op_unquantized = true;
                }
                Op::FillCompoundGradient { contours, rule, gradient } => {
                    unshiftable = true;
                    let (verts, tris) = crate::shape::triangulate_compound(contours, *rule);
                    gradient::push_gradient_triangles(
                        out, &verts, &tris, &at, &at_upright, direct_turn, gradient, opacity, srgb, clip, fade,
                    );
                    op_unquantized = true;
                }
                Op::FillAreaGradient { area, gradient } => {
                    unshiftable = true;
                    let (verts, tris) = area.triangles();
                    gradient::push_gradient_triangles(
                        out, verts, tris, &at, &at_upright, direct_turn, gradient, opacity, srgb, clip, fade,
                    );
                    op_unquantized = true;
                }
                Op::RectGradient { rect, radii, gradient } => {
                    let [_, _, rw, rh] = *rect;
                    if rw <= 0.0 || rh <= 0.0 || gradient.is_empty() {
                        break 'op;
                    }
                    if direct_turn.is_none() {
                        let [x0, y0, x1, y1] = resolve_rect_edges(rect, origin, k, rect_snap);
                        let (bw, bh) = (x1 - x0, y1 - y0);
                        if bw <= 0.0 || bh <= 0.0 {
                            break 'op;
                        }
                        let radii_px = radii.map(|r| r * k_px);
                        if gradient::try_push_rect_gradient(
                            out, [x0, y0, bw, bh], radii_px, origin, k, gradient, opacity, srgb, clip, fade,
                        ) {
                            unshiftable |= matches!(rect_snap, RectSnap::Window { origin_pt: Some(_), .. }) || !rect_local_on_grid(rect, k);
                            break 'op;
                        }
                    }
                    unshiftable = true;
                    let pts = crate::shape::rounded_rect_points(*rect, *radii);
                    let tris = crate::shape::triangulate(&pts);
                    gradient::push_gradient_triangles(
                        out, &pts, &tris, &at, &at_upright, direct_turn, gradient, opacity, srgb, clip, fade,
                    );
                    op_unquantized = true;
                }
            }
        }
        if out.len() > before && (op_unquantized || !quantize) {
            unquantized = true;
        }
        if fixed && out.len() == before {
            push_hidden(out);
        }
    }
    ShapeEmitFlags { unquantized_tri: unquantized, unshiftable }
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

/// Builds `(indices, aa_mask)` and aligned premultiplied fills for ready-made triangles
/// (`3 * k` vertices). Undirected edges are counted by endpoints quantized to 1/64 pt across all
/// visible finite triangles; edges seen once get AA fringe, while shared interior edges stay hard.
#[allow(clippy::type_complexity)]
fn ready_triangles(
    points: &[[f32; 2]],
    palette: &[[f32; 4]],
) -> (Vec<([usize; 3], u32)>, Vec<[f32; 4]>) {
    let count = points.len() / 3;
    let finite = |p: [f32; 2]| p[0].is_finite() && p[1].is_finite();
    let quant = |p: [f32; 2]| [(p[0] * 64.0).round() as i64, (p[1] * 64.0).round() as i64];
    let edge = |u: [i64; 2], v: [i64; 2]| if u <= v { (u, v) } else { (v, u) };

    let mut edges: rustc_hash::FxHashMap<([i64; 2], [i64; 2]), u32> =
        rustc_hash::FxHashMap::with_capacity_and_hasher(count * 3, Default::default());
    let mut kept = Vec::with_capacity(count);
    let mut fills = Vec::with_capacity(count);

    for ti in 0..count {
        let fill = palette[ti.min(palette.len() - 1)];
        if fill[3] <= 0.0005 {
            continue;
        }
        let base = ti * 3;
        let (a, b, c) = (points[base], points[base + 1], points[base + 2]);
        if !finite(a) || !finite(b) || !finite(c) {
            continue;
        }
        let (qa, qb, qc) = (quant(a), quant(b), quant(c));
        *edges.entry(edge(qa, qb)).or_insert(0) += 1;
        *edges.entry(edge(qb, qc)).or_insert(0) += 1;
        *edges.entry(edge(qc, qa)).or_insert(0) += 1;
        kept.push(([base, base + 1, base + 2], (qa, qb, qc)));
        fills.push(fill);
    }

    let tris = kept
        .into_iter()
        .map(|(idx, (qa, qb, qc))| {
            let aa = ((edges[&edge(qa, qb)] == 1) as u32)
                | (((edges[&edge(qb, qc)] == 1) as u32) << 1)
                | (((edges[&edge(qc, qa)] == 1) as u32) << 2);
            (idx, aa)
        })
        .collect();
    (tris, fills)
}

const MAX_RETAINED_SOLID_VERTS: usize = 8192;
const ACTIVE_TRIM_SOLID_VERTS: usize = 2048;

pub(in crate::runtime) use stroke::{begin_stroke_frame, end_stroke_frame};

pub(in crate::runtime) fn clear_stroke_cache() {
    stroke::clear_stroke_cache();
    crate::shape::clear_stroke_scratch();
    gradient::clear_gradient_scratch();
    SOLID_VERTS_SCRATCH.with(|c| { if let Ok(mut v) = c.try_borrow_mut() { *v = Vec::new(); } });
}

pub(in crate::runtime) fn trim_stroke_cache() {
    stroke::trim_stroke_cache();
    crate::shape::trim_stroke_scratch();
    gradient::clear_gradient_scratch();
    SOLID_VERTS_SCRATCH.with(|c| {
        if let Ok(mut v) = c.try_borrow_mut() && v.capacity() > ACTIVE_TRIM_SOLID_VERTS { *v = Vec::new(); }
    });
}

thread_local! {
    static SOLID_VERTS_SCRATCH: std::cell::RefCell<Vec<[f32; 2]>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn with_solid_verts_scratch<R>(f: impl FnOnce(&mut Vec<[f32; 2]>) -> R) -> R {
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
            f(&mut scoped.0)
        }
        Err(_) => f(&mut Vec::new()),
    })
}

/// Signed orientation matching the shader's canonicalized `owns` edge test.
#[inline]
fn owns_side(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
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
fn push_triangles(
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

/// Emits directly rotated geometry for a plain leaf box (`fill` and/or uniform solid `border`)
/// in device pixels, rotating clockwise by `direct_turn.0` radians about `direct_turn.1` without
/// opening an offscreen turned `Kind::Layer`.
///
/// Exact pills/circles and sharp rectangles of at least 1 device px emit a single analytical
/// `KIND_SEGMENT` (identical SDF to `sd_rounded`); other rounded or per-corner radii emit
/// anti-aliased `KIND_TRIANGLE` meshes whose corner clamping matches `sd_rounded`
/// (`r.clamp(0.0, min(w, h) * 0.5)`). Solid borders emit an even-odd compound ring, shrinking the
/// fill under an opaque border by `bw * 0.5` to prevent outer AA fringe bleed (`border_over`).
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_rotated_box(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    bw: f32,
    opacity: f32,
    direct_turn: (f32, [f32; 2]),
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let [x, y, w, h] = rect;
    if !(w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return;
    }
    let has_fill = fill[3] > 0.0005;
    let has_border = bw > 0.0 && border[3] > 0.0005;
    if !has_fill && !has_border {
        return;
    }
    let (angle, pivot) = direct_turn;
    let (sin, cos) = angle.sin_cos();
    // Triangulate in box-local `[0, 0, w, h]` coordinates for full f32 precision far from the
    // viewport origin, then translate and rotate each vertex around `pivot`.
    let at = |p: [f32; 2]| {
        let (dx, dy) = (x + p[0] - pivot[0], y + p[1] - pivot[1]);
        [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
    };
    let half_min = w.min(h) * 0.5;
    let clamped = radii.map(|v| if v.is_finite() { v.clamp(0.0, half_min) } else { 0.0 });
    let local = [0.0, 0.0, w, h];
    let opaque_border = has_border && (border[3] / opacity.clamp(1e-6, 1.0)) > 0.999;
    let (inner_rect, inner_radii) = if has_border {
        super::border::inset_box(local, clamped, [bw; 4])
    } else {
        ([0.0; 4], [0.0; 4])
    };
    let border_has_hole = has_border && inner_rect[2] > 0.0 && inner_rect[3] > 0.0;

    if has_fill && !(opaque_border && !border_has_hole) {
        let (fill_rect, fill_radii) = if opaque_border {
            super::border::inset_box(local, clamped, [bw * 0.5; 4])
        } else {
            (local, clamped)
        };
        if fill_rect[2] > 0.0 && fill_rect[3] > 0.0 {
            let match_border_poly = has_border && (!opaque_border || bw < 1.0);
            if match_border_poly || !try_push_rotated_segment(out, fill_rect, fill_radii, fill, &at, clip, fade) {
                let pts = crate::shape::rounded_rect_points(fill_rect, fill_radii);
                let tris = crate::shape::triangulate(&pts);
                push_triangles(out, &pts, &tris, true, at, |_| fill, clip, fade);
            }
        }
    }

    if has_border {
        if border_has_hole {
            let outer = crate::shape::rounded_rect_points(local, clamped);
            let inner = crate::shape::rounded_rect_points(inner_rect, inner_radii);
            let (verts, tris) = crate::shape::triangulate_compound(&[outer, inner], crate::shape::FillRule::EvenOdd);
            push_triangles(out, &verts, &tris, true, at, |_| border, clip, fade);
        } else if !try_push_rotated_segment(out, local, clamped, border, &at, clip, fade) {
            let pts = crate::shape::rounded_rect_points(local, clamped);
            let tris = crate::shape::triangulate(&pts);
            push_triangles(out, &pts, &tris, true, at, |_| border, clip, fade);
        }
    }
}

/// Emits one exact analytical `KIND_SEGMENT` for a rotated pill/circle or sharp rectangle whose
/// minor axis is at least 1 device pixel (`radii` must already be clamped to `[0, min(w, h)/2]`).
fn try_push_rotated_segment(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    at: &impl Fn([f32; 2]) -> [f32; 2],
    clip: [f32; 4],
    fade: [f32; 4],
) -> bool {
    let [x, y, w, h] = rect;
    let min_dim = w.min(h);
    // Below 1 device px, `KIND_SEGMENT` clamps half-width to 0.5 and scales alpha by `min_dim`;
    // fall back to triangles there to keep exact sub-pixel coverage.
    if min_dim < 1.0 {
        return false;
    }
    let hw = min_dim * 0.5;
    let is_pill = radii.iter().all(|&r| r >= hw - 1e-4);
    let is_sharp = radii == [0.0; 4];
    if !is_pill && !is_sharp {
        return false;
    }
    let (a, b, bounds) = if is_pill {
        let (ua, ub) = if w >= h {
            ([x + hw, y + hw], [x + w - hw, y + hw])
        } else {
            ([x + hw, y + hw], [x + hw, y + h - hw])
        };
        let (a, b) = (at(ua), at(ub));
        let pad = hw + 1.0;
        let (x0, y0) = (a[0].min(b[0]) - pad, a[1].min(b[1]) - pad);
        (a, b, [x0, y0, a[0].max(b[0]) + pad - x0, a[1].max(b[1]) + pad - y0])
    } else {
        let (ua, ub) = if w >= h {
            ([x, y + hw], [x + w, y + hw])
        } else {
            ([x + hw, y], [x + hw, y + h])
        };
        let (a, b) = (at(ua), at(ub));
        let corners = [at([x, y]), at([x + w, y]), at([x + w, y + h]), at([x, y + h])];
        let x0 = corners.iter().fold(f32::INFINITY, |m, p| m.min(p[0])) - 1.0;
        let y0 = corners.iter().fold(f32::INFINITY, |m, p| m.min(p[1])) - 1.0;
        let x1 = corners.iter().fold(f32::NEG_INFINITY, |m, p| m.max(p[0])) + 1.0;
        let y1 = corners.iter().fold(f32::NEG_INFINITY, |m, p| m.max(p[1])) + 1.0;
        (a, b, [x0, y0, x1 - x0, y1 - y0])
    };
    out.push(Instance {
        rect: bounds,
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [hw, KIND_SEGMENT, if is_pill { 1.0 } else { 0.0 }, 1.0],
        uv: [0.0; 4],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    });
    true
}

/// Emits one analytical `KIND_SEGMENT` capsule or flat box per polyline segment.
#[allow(clippy::too_many_arguments)]
fn push_stroke_segments(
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
fn push_expanded_stroke(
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

#[cfg(test)]
#[path = "shape_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "shape_rev_tests.rs"]
mod rev_tests;
#[cfg(test)]
#[path = "shape_live_tests.rs"]
mod live_tests;
#[cfg(test)]
#[path = "shape_active_splice_tests.rs"]
mod active_splice_tests;
#[cfg(test)]
#[path = "shape_active_splice_isolation_tests.rs"]
mod active_splice_isolation_tests;
#[cfg(test)]
#[path = "shape/diagram_tests.rs"]
mod diagram_tests;
#[cfg(test)]
#[path = "shape/rotate_box_tests.rs"]
mod rotate_box_tests;
#[cfg(test)]
#[path = "shape/stroke_tests.rs"]
mod stroke_tests;
#[cfg(test)]
#[path = "shape/fill_parity_tests.rs"]
mod fill_parity_tests;
