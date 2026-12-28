//! Conservative write-only (`blend: None`) composite fast path for plain `Kind::Layer` targets.
//!
//! Reuses the existing `Kind::Layer` pinned shader (`variant::PINNED_SLOT_LAYER_OPAQUE`) with no
//! WGSL changes: `shader.wgsl` already discards fragments outside `i.rect`, and when either
//! `l.clip` or an inset `opaque_rect` (such as the 1 px `GROW_RECT_PAD` halo around an unclipped
//! `El::cache` card) is strictly smaller than `disp_rect`, a hardware scissor trims the draw to
//! the exact integer-aligned opaque intersection so no `alpha < 1` or clipped-out pixel ever writes
//! with blending disabled. Every uncertain case fails closed to `Blend::SourceOver`.

use super::super::plan::{Disposition, Planned};
use super::super::tiles::ActiveTiledLayer;
use super::super::*;
use super::cull::inline_clip_scissor;

/// Maximum finite integer coordinate magnitude (`2^20`, covering `NO_CLIP = ±1e6`), matching
/// `rune_render_core::draw::runs` so `rect.xy + rect.zw` and pixel centres stay exact in `f32`.
const MAX_OPAQUE_COORD: f32 = 1_048_576.0;

/// Upper bound on instances scanned per freshly rendered layer to keep worst-case CPU cost bounded.
const MAX_OPAQUE_SCAN_INSTANCES: usize = 16_384;

#[inline]
fn is_exact_int_coord(v: f32) -> bool {
    v.is_finite() && v.fract() == 0.0 && v.abs() <= MAX_OPAQUE_COORD
}

#[inline]
fn is_exact_int_rect(rect: [f32; 4]) -> bool {
    let [x, y, w, h] = rect;
    w > 0.0
        && h > 0.0
        && is_exact_int_coord(x)
        && is_exact_int_coord(y)
        && is_exact_int_coord(w)
        && is_exact_int_coord(h)
}

#[inline]
fn intersect_edges(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let out = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (out[2] > out[0] && out[3] > out[1]).then_some(out)
}

#[inline]
fn contains_edges(outer: [f32; 4], inner: [f32; 4]) -> bool {
    inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

#[inline]
fn union_opt(acc: &mut Option<[f32; 4]>, b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] {
        return;
    }
    *acc = Some(match *acc {
        Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        None => b,
    });
}

/// Conservative integer-aligned window-space bounds `[x0, y0, x1, y1]` covering every pixel where
/// a non-scope `inst` (with `spatial_id == 0`) can emit non-zero alpha.
#[inline]
fn conservative_painted_edges(inst: &Instance) -> Option<[f32; 4]> {
    // Plain unfeathered, borderless, non-slanted, integer-aligned `Kind::Rect` (including
    // `radii >= 0`) has `sd_rounded >= 0.5` at every pixel centre outside `inst.rect`, so its
    // coverage is strictly zero in the 1 px `GROW_RECT_PAD` apron.
    if crate::draw::is_fast_rect(inst)
        && inst.params[0] == 0.0
        && inst.params[2] == 0.0
        && inst.rect.iter().all(|&v| is_exact_int_coord(v))
    {
        let [rx, ry, rw, rh] = inst.rect;
        if !(rw > 0.0 && rh > 0.0) {
            return None;
        }
        let c = inst.clip;
        if !(c[2] > c[0] && c[3] > c[1]) {
            return None;
        }
        let clip_i = [c[0].floor(), c[1].floor(), c[2].ceil(), c[3].ceil()];
        return intersect_edges([rx, ry, rx + rw, ry + rh], clip_i);
    }
    let (x0, y0, x1, y1) = inst.layer_bounds_non_scope();
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
        return Some([f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY]);
    }
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    Some([x0.floor(), y0.floor(), x1.ceil(), y1.ceil()])
}

/// Summary of a layer scope's provably opaque coverage in window device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpaqueSummary {
    /// Largest exact-integer opaque flat `Kind::Rect` (clipped by its own `clip`) at depth 0.
    best_opaque: [f32; 4],
    /// Conservative union of all non-zero-alpha pixels drawn by instances inside the scope.
    painted_union: Option<[f32; 4]>,
    /// True if a non-hidden descendant layer is cached or applies a transform/filter whose
    /// output is not bounded solely by its inline instance records.
    has_complex_child: bool,
}

impl OpaqueSummary {
    /// Returns the target-local `[x0, y0, x1, y1]` opaque rect for a target positioned at
    /// `target_rect = [x, y, w, h]` with backing texture `tex_size`, or `None` if any pixel inside
    /// `target_rect` could be partially transparent or non-zero outside the opaque rect.
    pub(crate) fn for_target_rect(
        self,
        target_rect: [f32; 4],
        tex_size: [u32; 2],
    ) -> Option<[f32; 4]> {
        if !is_exact_int_rect(target_rect) {
            return None;
        }
        let [tx, ty, tw, th] = target_rect;
        if (tw as u32) > tex_size[0] || (th as u32) > tex_size[1] {
            return None;
        }
        let t_edges = [tx, ty, tx + tw, ty + th];
        let opaque = intersect_edges(self.best_opaque, t_edges)?;
        if opaque != t_edges {
            if self.has_complex_child {
                return None;
            }
            if let Some(painted) = self.painted_union
                && let Some(in_target) = intersect_edges(painted, t_edges)
                && !contains_edges(opaque, in_target)
            {
                return None;
            }
        }
        Some([opaque[0] - tx, opaque[1] - ty, opaque[2] - tx, opaque[3] - ty])
    }
}

/// Scans `plan[index]`'s instance body once and returns an [`OpaqueSummary`] when every pixel
/// inside its largest direct opaque flat rect is guaranteed to finish the offscreen pass with
/// `alpha == 1.0` (on an 8-bit SDR `SourceOver` target).
pub(crate) fn scan_opaque_summary(
    plan: &[Layer],
    index: usize,
    instances: &[Instance],
    has_effect_or_surface: bool,
    sdr_8bit: bool,
) -> Option<OpaqueSummary> {
    if !sdr_8bit || has_effect_or_surface {
        return None;
    }
    let l = plan.get(index)?;
    if l.blend != Blend::SourceOver
        || l.blur != 0.0
        || l.shader.is_some()
        || l.render_effect.is_some()
        || l.scroll_fade_blur.is_some()
        || l.inline_cutout != super::super::cutout::InlineCutout::None
    {
        return None;
    }
    let start = (l.begin as usize).checked_add(1)?;
    let end = l.end as usize;
    if start >= end || end > instances.len() || end - start > MAX_OPAQUE_SCAN_INSTANCES {
        return None;
    }
    let mut has_complex_child = false;
    for child in plan.iter().skip(index + 1) {
        if child.begin >= l.end {
            break;
        }
        if child.planned == Planned::Hidden {
            continue;
        }
        // Non-Normal blend modes (e.g. Porter-Duff DstIn/SrcIn/DstOut/Clear/Xor) can erase
        // destination alpha below 1.0.
        if !child.blend_mode.is_normal() || child.blend != Blend::SourceOver {
            return None;
        }
        if child.cache.is_some()
            || child.turn.is_some()
            || child.blur != 0.0
            || child.shader.is_some()
            || child.mask.is_some()
            || child.motion_blur.is_some()
            || child.scroll_fade_blur.is_some()
            || child.drop_shadow.is_some()
            || child.render_effect.is_some()
        {
            has_complex_child = true;
        }
    }

    let mut depth = 0u32;
    let mut best_opaque: Option<[f32; 4]> = None;
    let mut best_area = 0.0f64;
    let mut painted_union: Option<[f32; 4]> = None;
    for inst in &instances[start..end] {
        // Spatial nodes can translate, clip, or fade primitives at GPU time.
        if inst.spatial_id() != 0 {
            return None;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                if !inst.layer_blend_mode().is_normal() || inst.layer_blend() != Blend::SourceOver {
                    return None;
                }
                depth = depth.saturating_add(1);
            }
            Some(Kind::LayerEnd) => {
                depth = depth.saturating_sub(1);
            }
            Some(Kind::Effect | Kind::BackdropBlur) | None => return None,
            Some(Kind::Rect) if depth == 0 && crate::draw::is_opaque_flat_rect(inst) => {
                let r = [
                    inst.rect[0],
                    inst.rect[1],
                    inst.rect[0] + inst.rect[2],
                    inst.rect[1] + inst.rect[3],
                ];
                if let Some(clipped) = intersect_edges(r, inst.clip) {
                    let area = f64::from(clipped[2] - clipped[0]) * f64::from(clipped[3] - clipped[1]);
                    if area > best_area {
                        best_area = area;
                        best_opaque = Some(clipped);
                    }
                    union_opt(&mut painted_union, clipped);
                }
            }
            Some(_) => {
                if let Some(edges) = conservative_painted_edges(inst) {
                    union_opt(&mut painted_union, edges);
                }
            }
        }
    }
    Some(OpaqueSummary {
        best_opaque: best_opaque?,
        painted_union,
        has_complex_child,
    })
}

#[inline]
pub(super) fn layer_has_effect_or_surface(renderer: &crate::Renderer, l: &Layer) -> bool {
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return true;
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return true;
    }
    false
}

/// Recomputes `Target::opaque_rect` for every freshly rendered monolithic layer target this frame.
pub(crate) fn refresh_monolithic_opaque_rects(
    renderer: &mut crate::Renderer,
    instances: &[Instance],
) {
    let sdr_8bit = crate::layers_core::policy::is_sdr_8bit(renderer.layer_format());
    let Some(plan_len) = renderer.layers.fx.layers_ref().map(|fx| fx.plan.len()) else {
        return;
    };
    for index in 0..plan_len {
        let (l, rect, tex_size) = {
            let Some(fx) = renderer.layers.fx.layers_ref() else { return };
            let Some(Disposition::Render { rect, .. }) = fx.planner.dispositions.get(index).copied()
            else {
                continue;
            };
            let Some(t) = fx.targets.get(index).and_then(Option::as_ref) else {
                continue;
            };
            if t.skip_render {
                continue;
            }
            (fx.plan[index], rect, [t.texture.width(), t.texture.height()])
        };
        let has_ext = layer_has_effect_or_surface(renderer, &l);
        let Some(fx) = renderer.layers.fx.layers_mut() else { return };
        let opaque_rect = scan_opaque_summary(&fx.plan, index, instances, has_ext, sdr_8bit)
            .and_then(|s| s.for_target_rect(rect, tex_size));
        if let Some(t) = fx.targets.get_mut(index).and_then(Option::as_mut) {
            t.opaque_rect = opaque_rect;
        }
    }
}

/// Recomputes `Target::opaque_rect` for every dirty tile of every active tiled `El::cache` layer.
pub(crate) fn refresh_tiled_opaque_rects(renderer: &mut crate::Renderer, instances: &[Instance]) {
    let sdr_8bit = crate::layers_core::policy::is_sdr_8bit(renderer.layer_format());
    let Some(active_len) = renderer.layers.fx.layers_ref().map(|fx| fx.tiled.active.len()) else {
        return;
    };
    for slot in 0..active_len {
        let (layer_index, l) = {
            let Some(fx) = renderer.layers.fx.layers_ref() else { return };
            let al = &fx.tiled.active[slot];
            if !al.tiles.iter().any(|t| t.needs_render) {
                continue;
            }
            let Some(&l) = fx.plan.get(al.layer_index) else { continue };
            (al.layer_index, l)
        };
        let has_ext = layer_has_effect_or_surface(renderer, &l);
        let Some(fx) = renderer.layers.fx.layers_mut() else { return };
        let summary = scan_opaque_summary(&fx.plan, layer_index, instances, has_ext, sdr_8bit);
        for tile in &mut fx.tiled.active[slot].tiles {
            if !tile.needs_render {
                continue;
            }
            let tex_size = [tile.target.texture.width(), tile.target.texture.height()];
            tile.target.opaque_rect = summary.and_then(|s| s.for_target_rect(tile.rect, tex_size));
        }
    }
}

/// Composite decision for one plain `Kind::Layer` draw when `PINNED_SLOT_LAYER_OPAQUE` is ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpaqueComposite {
    /// Fall back to the normal `Blend::SourceOver` composite pipeline.
    Blended,
    /// Completely clipped out by `l.clip` / `opaque_rect` / pass scissor; emit no draw.
    Skip,
    /// Draw with `blend: None` using the pass's existing scissor.
    Direct,
    /// Draw with `blend: None` under an exact integer hardware scissor, then restore `outer`.
    Scissored([u32; 4]),
}

/// Pure eligibility and scissor check for compositing `l` (at `disp_rect`) with `blend: None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_opaque_composite(
    l: &Layer,
    disp_rect: [f32; 4],
    content_size: [f32; 2],
    opaque_local: Option<[f32; 4]>,
    unscaled_viewport: bool,
    parent_blend: Blend,
    origin: [f32; 2],
    target_size: [u32; 2],
    outer_scissor: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> OpaqueComposite {
    let Some([lx0, ly0, lx1, ly1]) = opaque_local else {
        return OpaqueComposite::Blended;
    };
    if !unscaled_viewport
        || parent_blend != Blend::SourceOver
        || !is_exact_int_coord(origin[0])
        || !is_exact_int_coord(origin[1])
    {
        return OpaqueComposite::Blended;
    }
    if l.opacity != 1.0
        || l.blend != Blend::SourceOver
        || !l.blend_mode.is_normal()
        || l.fade != [0; 4]
        || l.fade_stops.is_some()
        || l.turn.is_some()
        || l.uses_filtered_composite()
        || l.hole != [0.0; 4]
        || l.blur != 0.0
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.scroll_fade_blur.is_some()
        || l.drop_shadow.is_some()
        || l.render_effect.is_some()
    {
        return OpaqueComposite::Blended;
    }
    if !is_exact_int_rect(disp_rect) {
        return OpaqueComposite::Blended;
    }
    let [rx, ry, rw, rh] = disp_rect;
    // Require exact 1:1 texel mapping (no bilinear resampling via `quad.uv.zw`).
    if content_size != [rw, rh] {
        return OpaqueComposite::Blended;
    }
    if !(is_exact_int_coord(lx0)
        && is_exact_int_coord(ly0)
        && is_exact_int_coord(lx1)
        && is_exact_int_coord(ly1)
        && lx0 >= 0.0
        && ly0 >= 0.0
        && lx1 > lx0
        && ly1 > ly0
        && lx1 <= rw
        && ly1 <= rh)
    {
        return OpaqueComposite::Blended;
    }
    // Fail closed on any fractional clip edge (which produces partial-alpha AA in `clip_alpha_stops`).
    if !l.clip.iter().all(|&c| is_exact_int_coord(c)) {
        return OpaqueComposite::Blended;
    }
    if !(l.clip[2] > l.clip[0] && l.clip[3] > l.clip[1]) {
        return OpaqueComposite::Skip;
    }
    let full = [rx, ry, rx + rw, ry + rh];
    let opaque_win = [rx + lx0, ry + ly0, rx + lx1, ry + ly1];
    let Some(draw_clip) = intersect_edges(opaque_win, l.clip) else {
        return OpaqueComposite::Skip;
    };
    if draw_clip == full {
        return OpaqueComposite::Direct;
    }
    match inline_clip_scissor(draw_clip, origin, target_size, outer_scissor, bound) {
        None => OpaqueComposite::Skip,
        Some(sc) if outer_scissor == Some(sc) => OpaqueComposite::Direct,
        Some(sc) => OpaqueComposite::Scissored(sc),
    }
}

#[inline]
fn pinned_opaque_pipeline(
    renderer: &crate::Renderer,
    format: rune_gpu::TextureFormat,
) -> Option<&rune_gpu::RenderPipeline> {
    #[cfg(feature = "frame-profile")]
    if crate::pinned_forced() == Some(false) {
        return None;
    }
    if format != renderer.format {
        return None;
    }
    renderer
        .pinned
        .as_deref()
        .and_then(|p| p.get(variant::PINNED_SLOT_LAYER_OPAQUE))
        .and_then(Option::as_ref)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn emit_one(
    renderer: &crate::Renderer,
    fx: &Layers,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    opaque_pipe: Option<&rune_gpu::RenderPipeline>,
    parent_blend: Blend,
    origin: [f32; 2],
    target_size: [u32; 2],
    l: &Layer,
    disp_rect: [f32; 4],
    t: &Target,
) -> bool {
    let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) else {
        return false;
    };
    let decision = if opaque_pipe.is_some() {
        decide_opaque_composite(
            l,
            disp_rect,
            t.content_size,
            t.opaque_rect,
            pass.is_unscaled_viewport(),
            parent_blend,
            origin,
            target_size,
            pass.scissor(),
            pass.bound(),
        )
    } else {
        OpaqueComposite::Blended
    };
    match (decision, opaque_pipe) {
        (OpaqueComposite::Skip, _) => false,
        (OpaqueComposite::Direct, Some(pipe)) => {
            #[cfg(any(test, feature = "test-hooks"))]
            fx.opaque_composites.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &t.composite, &[]);
            pass.set_vertex_buffer(0, quad);
            renderer.frame_draw_counters.add_draws(1);
            pass.draw(0..4, 0..1);
            true
        }
        (OpaqueComposite::Scissored(sc), Some(pipe)) => {
            #[cfg(any(test, feature = "test-hooks"))]
            fx.opaque_composites.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let outer = pass.scissor();
            pass.set_scissor(Some(sc), target_size);
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &t.composite, &[]);
            pass.set_vertex_buffer(0, quad);
            renderer.frame_draw_counters.add_draws(1);
            pass.draw(0..4, 0..1);
            pass.set_scissor(outer, target_size);
            true
        }
        _ => {
            let pipe = if parent_blend == Blend::PlusLighter {
                &renderer.layers.additive.as_ref().expect("prepared dissolve").1
            } else {
                renderer.layer_composite_pipeline(format)
            };
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &t.composite, &[]);
            pass.set_vertex_buffer(0, quad);
            renderer.frame_draw_counters.add_draws(1);
            pass.draw(0..4, 0..1);
            true
        }
    }
}

/// Composites one plain `BlendMode::Normal` monolithic layer target, using the write-only
/// `PINNED_SLOT_LAYER_OPAQUE` (`blend: None`) pipeline when provably opaque and aligned.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_plain_composite(
    renderer: &crate::Renderer,
    fx: &Layers,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    target: Option<usize>,
    l: &Layer,
    disp_rect: [f32; 4],
    t: &Target,
) {
    let parent_blend = renderer.layer_blend(target);
    let opaque_pipe = (parent_blend == Blend::SourceOver && t.opaque_rect.is_some())
        .then(|| pinned_opaque_pipeline(renderer, format))
        .flatten();
    let (origin, target_size) = if opaque_pipe.is_some() {
        renderer.target_frame(target)
    } else {
        ([0.0, 0.0], [0, 0])
    };
    let _ = emit_one(
        renderer,
        fx,
        pass,
        format,
        opaque_pipe,
        parent_blend,
        origin,
        target_size,
        l,
        disp_rect,
        t,
    );
}

/// Composites all active tiles of a `Disposition::Tiled` layer, selecting
/// `PINNED_SLOT_LAYER_OPAQUE` (`blend: None`) per tile when provably opaque and aligned.
pub(super) fn draw_tiled_composite(
    renderer: &crate::Renderer,
    fx: &Layers,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    target: Option<usize>,
    l: &Layer,
    al: &ActiveTiledLayer,
) {
    let parent_blend = renderer.layer_blend(target);
    let opaque_pipe = (parent_blend == Blend::SourceOver
        && al.tiles.iter().any(|tile| tile.target.opaque_rect.is_some()))
    .then(|| pinned_opaque_pipeline(renderer, format))
    .flatten();
    let (origin, target_size) = if opaque_pipe.is_some() {
        renderer.target_frame(target)
    } else {
        ([0.0, 0.0], [0, 0])
    };
    let mut drew_tile = false;
    for tile in &al.tiles {
        drew_tile |= emit_one(
            renderer,
            fx,
            pass,
            format,
            opaque_pipe,
            parent_blend,
            origin,
            target_size,
            l,
            tile.rect,
            &tile.target,
        );
    }
    if drew_tile {
        pass.mark_read_tiled();
    }
}

#[cfg(test)]
#[path = "opaque_tests.rs"]
mod tests;
