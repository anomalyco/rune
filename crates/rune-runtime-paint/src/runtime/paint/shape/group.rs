//! Isolated opacity group scoping (`Op::BeginGroup` / `Op::EndGroup`) inside `push_shape`.

use crate::render::{Instance, Kind, LayerSpec, NO_CLIP, pack_fade};

use super::ShapeCtx;

pub(super) struct OpenGroup {
    start: usize,
    clip: [f32; 4],
    cull_clip: [f32; 4],
    fade: [f32; 4],
    opacity: f32,
}

#[inline]
fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

/// Opens an isolated `KIND_LAYER` scope so overlapping child primitives composite together before
/// `group_opacity` (and any outer `ctx.opacity`) is applied once.
#[cold]
#[inline(never)]
pub(super) fn begin_group(
    out: &mut Vec<Instance>,
    stack: &mut Vec<OpenGroup>,
    ctx: &mut ShapeCtx,
    group_opacity: f32,
) {
    let g = if group_opacity.is_finite() { group_opacity.clamp(0.0, 1.0) } else { 0.0 };
    let eff = (g * ctx.opacity).clamp(0.0, 1.0);
    let start = out.len();
    let mut marker = Instance::begin_layer(
        [0.0; 4],
        ctx.clip,
        LayerSpec { opacity: eff, ..Default::default() },
    );
    marker.fade = pack_fade(ctx.fade, ctx.clip, ctx.clip);
    out.push(marker);
    stack.push(OpenGroup {
        start,
        clip: ctx.clip,
        cull_clip: ctx.cull_clip,
        fade: ctx.fade,
        opacity: ctx.opacity,
    });
    ctx.cull_clip = intersect_rect(ctx.clip, ctx.cull_clip);
    ctx.clip = NO_CLIP;
    ctx.fade = [0.0; 4];
    ctx.opacity = if eff <= 0.0005 { 0.0 } else { 1.0 };
}

/// Closes the innermost isolated `KIND_LAYER` scope, computing its device-pixel content bounds from
/// the emitted child instances and dropping empty or invisible groups.
#[cold]
#[inline(never)]
pub(super) fn end_group(
    out: &mut Vec<Instance>,
    stack: &mut Vec<OpenGroup>,
    ctx: &mut ShapeCtx,
) {
    let Some(open) = stack.pop() else {
        return;
    };
    ctx.clip = open.clip;
    ctx.cull_clip = open.cull_clip;
    ctx.fade = open.fade;
    ctx.opacity = open.opacity;

    let body_start = open.start + 1;
    if out.len() <= body_start || out[open.start].fill[3] <= 0.0005 {
        out.truncate(open.start);
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for inst in &out[body_start..] {
        let b = match inst.kind() {
            Some(Kind::LayerEnd) => None,
            Some(Kind::Layer) => {
                let [rx, ry, rw, rh] = inst.rect;
                (rw > 0.0 && rh > 0.0).then_some((rx, ry, rx + rw, ry + rh))
            }
            _ => inst.damage_quad_bounds(),
        };
        if let Some((bx0, by0, bx1, by1)) = b
            && bx0.is_finite()
            && by0.is_finite()
            && bx1.is_finite()
            && by1.is_finite()
            && bx1 > bx0
            && by1 > by0
        {
            x0 = x0.min(bx0);
            y0 = y0.min(by0);
            x1 = x1.max(bx1);
            y1 = y1.max(by1);
        }
    }
    if !(x1 > x0 && y1 > y0) {
        out.truncate(open.start);
        return;
    }
    let bx0 = (x0 - 1.0).floor().max(open.clip[0].floor());
    let by0 = (y0 - 1.0).floor().max(open.clip[1].floor());
    let bx1 = (x1 + 1.0).ceil().min(open.clip[2].ceil());
    let by1 = (y1 + 1.0).ceil().min(open.clip[3].ceil());
    if !(bx1 > bx0 && by1 > by0 && bx0.is_finite() && by0.is_finite() && bx1.is_finite() && by1.is_finite()) {
        out.truncate(open.start);
        return;
    }
    out[open.start].rect = [bx0, by0, bx1 - bx0, by1 - by0];
    out.push(Instance::end_layer());
}

/// Closes any unbalanced `Op::BeginGroup` scopes so the emitted instance stream always keeps
/// balanced `KIND_LAYER` / `KIND_LAYER_END` markers.
#[inline]
pub(super) fn close_all(
    out: &mut Vec<Instance>,
    stack: &mut Vec<OpenGroup>,
    ctx: &mut ShapeCtx,
) {
    while !stack.is_empty() {
        end_group(out, stack, ctx);
    }
}
