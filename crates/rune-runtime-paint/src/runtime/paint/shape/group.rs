//! Isolated opacity, blend/mask, and blur layer scoping (`Op::BeginGroup`, `Op::BeginLayer`,
//! `Op::FillLayer`, `Op::EndGroup`) inside `push_shape`.

use rune_core::BlendMode;
use rune_core::color::Color;

use crate::render::{Instance, KIND_RECT, Kind, LayerSpec, NO_CLIP, pack_fade};

use super::{ShapeCtx, premul};

pub(super) struct OpenGroup {
    start: usize,
    clip: [f32; 4],
    cull_clip: [f32; 4],
    fade: [f32; 4],
    opacity: f32,
    blend: BlendMode,
    blur_px: f32,
    /// Device-pixel `[x0, y0, x1, y1]` bounds of the enclosing destination content when this layer
    /// acts as a mask/overlay (`DstIn`, `DstOut`, `SrcIn`, `SrcAtop`, etc.), inherited by nested
    /// mask-accumulator layers so `Op::FillLayer` and destination-clearing blends cover the exact
    /// target region.
    scope_bounds: Option<[f32; 4]>,
}

#[inline]
fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

#[inline]
fn valid_edges(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1]
}

fn layer_instance_bounds(inst: &Instance) -> Option<(f32, f32, f32, f32)> {
    let [rx, ry, rw, rh] = inst.rect;
    if !(rw > 0.0 && rh > 0.0) {
        return None;
    }
    if inst.is_affine_layer() {
        let [a, b, c, d] = inst.border;
        let (tx, ty) = (inst.uv[0], inst.uv[1]);
        let corners = [[rx, ry], [rx + rw, ry], [rx + rw, ry + rh], [rx, ry + rh]];
        let (mut x0, mut y0, mut x1, mut y1) =
            (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for [px, py] in corners {
            let qx = a * px + b * py + tx;
            let qy = c * px + d * py + ty;
            x0 = x0.min(qx);
            y0 = y0.min(qy);
            x1 = x1.max(qx);
            y1 = y1.max(qy);
        }
        return Some((x0, y0, x1, y1));
    }
    Some((rx, ry, rx + rw, ry + rh))
}

/// Computes the padded, integer-aligned device-pixel `[x0, y0, x1, y1]` bounds of top-level
/// instances in `slice` (skipping the interior of nested `Kind::Layer` scopes whose own `rect`
/// already summarizes their post-transform / post-blur extent), clamped to `limit`.
fn slice_bounds(slice: &[Instance], limit: [f32; 4], pad: f32) -> Option<[f32; 4]> {
    let (mut x0, mut y0, mut x1, mut y1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut depth = 0usize;
    for inst in slice {
        match inst.kind() {
            Some(Kind::LayerEnd) => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Some(Kind::Layer) => {
                if depth == 0
                    && let Some((bx0, by0, bx1, by1)) = layer_instance_bounds(inst)
                    && valid_edges([bx0, by0, bx1, by1])
                {
                    x0 = x0.min(bx0);
                    y0 = y0.min(by0);
                    x1 = x1.max(bx1);
                    y1 = y1.max(by1);
                }
                depth += 1;
                continue;
            }
            _ if depth > 0 => continue,
            _ => {}
        }
        if let Some((bx0, by0, bx1, by1)) = inst.damage_quad_bounds()
            && valid_edges([bx0, by0, bx1, by1])
        {
            x0 = x0.min(bx0);
            y0 = y0.min(by0);
            x1 = x1.max(bx1);
            y1 = y1.max(by1);
        }
    }
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let bx0 = (x0 - pad).floor().max(limit[0].floor());
    let by0 = (y0 - pad).floor().max(limit[1].floor());
    let bx1 = (x1 + pad).ceil().min(limit[2].ceil());
    let by1 = (y1 + pad).ceil().min(limit[3].ceil());
    let edges = [bx0, by0, bx1, by1];
    valid_edges(edges).then_some(edges)
}

#[inline]
fn outer_limit(clip: [f32; 4], cull_clip: [f32; 4]) -> [f32; 4] {
    if clip == NO_CLIP { cull_clip } else { clip }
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
    begin_layer(out, stack, ctx, group_opacity, BlendMode::Normal, 0.0, false);
}

/// Opens an isolated `KIND_LAYER` scope with explicit `blend`, `blur` (in shape units), and
/// `isolated` flag.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn begin_layer(
    out: &mut Vec<Instance>,
    stack: &mut Vec<OpenGroup>,
    ctx: &mut ShapeCtx,
    group_opacity: f32,
    blend: BlendMode,
    blur: f32,
    isolated: bool,
) {
    let g = if group_opacity.is_finite() { group_opacity.clamp(0.0, 1.0) } else { 0.0 };
    let eff = (g * ctx.opacity).clamp(0.0, 1.0);
    let blur_px = if blur.is_finite() && blur > 0.0 {
        (blur * ctx.k_px).min(rune_paint::MAX_LAYER_BLUR_SIGMA)
    } else {
        0.0
    };
    let is_dest_scoped = !blend.is_normal()
        && matches!(
            blend,
            BlendMode::DstIn
                | BlendMode::DstOut
                | BlendMode::SrcIn
                | BlendMode::SrcAtop
                | BlendMode::Clear
                | BlendMode::Src
                | BlendMode::SrcOut
                | BlendMode::DstAtop
                | BlendMode::Modulate
        );
    let scope_bounds = if let Some(parent) = stack.last() {
        if is_dest_scoped {
            let parent_limit = outer_limit(parent.clip, parent.cull_clip);
            let prior = slice_bounds(&out[parent.start + 1..], parent_limit, 1.0);
            match (prior, parent.scope_bounds) {
                (Some(p), Some(s)) => {
                    let u = [p[0].min(s[0]), p[1].min(s[1]), p[2].max(s[2]), p[3].max(s[3])];
                    Some(u)
                }
                (Some(p), None) => Some(p),
                (None, s) => s,
            }
        } else {
            parent.scope_bounds
        }
    } else {
        None
    };

    if blur_px > 0.0 || blend.reads_backdrop() {
        rune_core::render_used::mark_layer_effects();
    } else if eff > 0.0005 || !blend.is_normal() || isolated {
        // Any surviving Kind::Layer scope carries opacity, clip, and fade (children reset to
        // opacity 1.0 and NO_CLIP), so isolation hooks must be latched even for normal-blend
        // opacity-only groups (e.g. fading multi-shape Lottie layers).
        rune_core::render_used::mark_layer_isolation();
    }

    let start = out.len();
    let mut marker = Instance::begin_layer(
        [0.0; 4],
        ctx.clip,
        LayerSpec { opacity: eff, blur: blur_px, ..Default::default() },
    );
    if !blend.is_normal() {
        marker = marker.with_blend_mode(blend);
    }
    if isolated {
        marker = marker.with_isolated(true);
    }
    marker.fade = pack_fade(ctx.fade, ctx.clip, ctx.clip);
    out.push(marker);
    stack.push(OpenGroup {
        start,
        clip: ctx.clip,
        cull_clip: ctx.cull_clip,
        fade: ctx.fade,
        opacity: ctx.opacity,
        blend,
        blur_px,
        scope_bounds,
    });
    let mut next_cull = intersect_rect(ctx.clip, ctx.cull_clip);
    if let Some(sb) = scope_bounds
        && is_dest_scoped
    {
        next_cull = intersect_rect(next_cull, sb);
    }
    if blur_px > 0.0 {
        let pad = (blur_px * 3.0).ceil();
        next_cull = [next_cull[0] - pad, next_cull[1] - pad, next_cull[2] + pad, next_cull[3] + pad];
    }
    ctx.cull_clip = next_cull;
    ctx.clip = NO_CLIP;
    ctx.fade = [0.0; 4];
    ctx.opacity = if eff <= 0.0005 { 0.0 } else { 1.0 };
}

/// Fills the innermost open layer's destination/scope bounds with `color` using `blend`.
#[cold]
#[inline(never)]
pub(super) fn fill_layer(
    out: &mut Vec<Instance>,
    stack: &[OpenGroup],
    ctx: &ShapeCtx,
    color: Color,
    blend: BlendMode,
) {
    let Some(parent) = stack.last() else {
        return;
    };
    let limit = outer_limit(parent.clip, parent.cull_clip);
    let bounds = parent
        .scope_bounds
        .or_else(|| slice_bounds(&out[parent.start + 1..], limit, 1.0));
    let Some([x0, y0, x1, y1]) = bounds else {
        return;
    };
    let fill = premul(color, ctx.opacity, ctx.srgb);
    if fill[3] <= 0.0005 {
        if !blend.preserves_transparent_source() {
            out.truncate(parent.start + 1);
        }
        return;
    }
    let rect = [x0, y0, x1 - x0, y1 - y0];
    let draw = Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    if blend.is_normal() {
        out.push(draw);
    } else {
        if blend.reads_backdrop() {
            rune_core::render_used::mark_layer_effects();
        } else {
            rune_core::render_used::mark_layer_isolation();
        }
        out.push(
            Instance::begin_layer(rect, [x0, y0, x1, y1], LayerSpec::default())
                .with_blend_mode(blend),
        );
        out.push(draw);
        out.push(Instance::end_layer());
    }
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
    let empty_or_invisible = out.len() <= body_start || out[open.start].fill[3] <= 0.0005;
    let clears_dst = !open.blend.preserves_transparent_source();

    if empty_or_invisible {
        out.truncate(open.start);
        if clears_dst
            && let Some(parent) = stack.last()
        {
            out.truncate(parent.start + 1);
        }
        return;
    }

    if clears_dst {
        let Some(sb) = open.scope_bounds else {
            out.truncate(open.start);
            return;
        };
        let Some(body_b) = slice_bounds(&out[body_start..], sb, 1.0) else {
            out.truncate(open.start);
            if let Some(parent) = stack.last() {
                out.truncate(parent.start + 1);
            }
            return;
        };
        let _ = body_b;
        out[open.start].rect = [sb[0], sb[1], sb[2] - sb[0], sb[3] - sb[1]];
        out[open.start].clip = sb;
        out.push(Instance::end_layer());
        return;
    }

    let pad = 1.0 + if open.blur_px > 0.0 { (open.blur_px * 3.0).ceil() } else { 0.0 };
    let mut limit = outer_limit(open.clip, open.cull_clip);
    if open.blend == BlendMode::DstOut
        && let Some(sb) = open.scope_bounds
    {
        limit = intersect_rect(limit, sb);
    }
    let Some([bx0, by0, bx1, by1]) = slice_bounds(&out[body_start..], limit, pad) else {
        out.truncate(open.start);
        return;
    };
    out[open.start].rect = [bx0, by0, bx1 - bx0, by1 - by0];
    if open.blend == BlendMode::DstOut {
        out[open.start].clip = [bx0, by0, bx1, by1];
    }
    out.push(Instance::end_layer());
}

/// Closes any unbalanced `Op::BeginGroup` / `Op::BeginLayer` scopes so the emitted instance stream
/// always keeps balanced `KIND_LAYER` / `KIND_LAYER_END` markers.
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

pub(super) enum SavedClip {
    Scissor { clip: [f32; 4], cull_clip: [f32; 4] },
    TurnedLayer([f32; 4]),
}

/// Pushes an axis-aligned clip rectangle `[x0, y0, x1, y1]` (shape coordinates) directly onto
/// `ctx.clip` / `ctx.cull_clip` without opening an offscreen layer or `DstIn` blend pass. Falls
/// back to an isolated `DstIn` layer only when `ctx.direct_turn` is active.
#[cold]
#[inline(never)]
pub(super) fn push_clip_rect(
    out: &mut Vec<Instance>,
    groups: &mut Vec<OpenGroup>,
    clips: &mut Vec<SavedClip>,
    ctx: &mut ShapeCtx,
    edges: [f32; 4],
) {
    let [x0, y0, x1, y1] = edges;
    if ctx.direct_turn.is_some() {
        let rect = [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()];
        clips.push(SavedClip::TurnedLayer(rect));
        begin_layer(out, groups, ctx, 1.0, BlendMode::Normal, 0.0, true);
        return;
    }
    clips.push(SavedClip::Scissor { clip: ctx.clip, cull_clip: ctx.cull_clip });
    let r = if edges.iter().all(|v| v.is_finite()) && x1 > x0 && y1 > y0 {
        let p0 = ctx.at_upright([x0, y0]);
        let p1 = ctx.at_upright([x1, y1]);
        [p0[0].min(p1[0]), p0[1].min(p1[1]), p0[0].max(p1[0]), p0[1].max(p1[1])]
    } else {
        [0.0; 4]
    };
    let clamp_empty = |c: [f32; 4]| {
        if c[2] > c[0] && c[3] > c[1] { c } else { [c[0], c[1], c[0], c[1]] }
    };
    ctx.clip = clamp_empty(intersect_rect(ctx.clip, r));
    ctx.cull_clip = clamp_empty(intersect_rect(ctx.cull_clip, r));
}

/// Pops the most recent [`push_clip_rect`] scope.
#[cold]
#[inline(never)]
pub(super) fn pop_clip_rect(
    out: &mut Vec<Instance>,
    groups: &mut Vec<OpenGroup>,
    clips: &mut Vec<SavedClip>,
    ctx: &mut ShapeCtx,
) {
    let Some(saved) = clips.pop() else {
        return;
    };
    match saved {
        SavedClip::Scissor { clip, cull_clip } => {
            ctx.clip = clip;
            ctx.cull_clip = cull_clip;
        }
        SavedClip::TurnedLayer(rect) => {
            begin_layer(out, groups, ctx, 1.0, BlendMode::DstIn, 0.0, false);
            if rect[2] > 0.0 && rect[3] > 0.0 {
                let white = premul(Color::WHITE, 1.0, ctx.srgb);
                super::push_turned_rect_cold(out, rect, [0.0; 4], white, ctx);
            }
            end_group(out, groups, ctx);
            end_group(out, groups, ctx);
        }
    }
}