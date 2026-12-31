//! Direct-to-frame fast path for full-window standalone `El::shader` layers on phones and TVs.
//!
//! When a top-level `El::shader` layer covers the entire viewport, never reads its own rendered
//! contents (`t_src`) or fragment-position builtins, and its composite would be a plain 1:1
//! `Blend::SourceOver` copy, skipping the offscreen subtree and shader passes avoids two
//! full-window render passes per frame. Every uncertain case fails closed to the layered path.

use super::super::cutout::InlineCutout;
use super::super::plan::{Disposition, Planned};
use super::super::*;

/// Returns `true` when `source` cannot read the element's rendered contents (`t_src`,
/// `rune_sample*`, `rune_src_uv`), declare resource bindings, or inspect fragment builtins such
/// as `RuneShaderIn::pos`.
///
/// This is a conservative lexical scan: a match inside a comment also returns `false`, which only
/// forfeits the in-place fast path and falls back to the layered route.
pub(crate) fn shader_source_stands_alone(source: &str) -> bool {
    const FORBIDDEN: &[&str] = &[
        "t_src",
        "rune_sample",
        "rune_src_uv",
        "builtin",
        "@group",
        "@binding",
    ];
    if FORBIDDEN.iter().any(|needle| source.contains(needle)) {
        return false;
    }
    let bytes = source.as_bytes();
    !has_member_pos(bytes) && !has_attr_binding(bytes)
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == 0x0b {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        break;
    }
    i
}

fn has_member_pos(bytes: &[u8]) -> bool {
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'.' {
            continue;
        }
        let j = skip_ws_and_comments(bytes, i + 1);
        if bytes[j..].starts_with(b"pos")
            && bytes.get(j + 3).is_none_or(|&next| !is_ident_continue(next))
        {
            return true;
        }
    }
    false
}

fn has_attr_binding(bytes: &[u8]) -> bool {
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'@' {
            continue;
        }
        let j = skip_ws_and_comments(bytes, i + 1);
        let rest = &bytes[j..];
        if (rest.starts_with(b"group")
            && rest.get(5).is_none_or(|&next| !is_ident_continue(next)))
            || (rest.starts_with(b"binding")
                && rest.get(7).is_none_or(|&next| !is_ident_continue(next)))
        {
            return true;
        }
    }
    false
}

/// Pure, fail-closed eligibility check on a planned layer and its settled disposition.
pub(crate) fn layer_eligible(
    l: &Layer,
    disp: Disposition,
    has_child_layer: bool,
    viewport: (u32, u32),
    sdr_8bit_layer: bool,
) -> bool {
    if viewport.0 == 0 || viewport.1 == 0 || has_child_layer {
        return false;
    }
    let Disposition::Render { rect, cache: None } = disp else {
        return false;
    };
    let (w, h) = (viewport.0 as f32, viewport.1 as f32);
    // With `fade == [0; 4]` (no edge fade and no rounded clip radii), `clip_alpha_stops` evaluates
    // `clamp(d + 0.5, 0.0, 1.0) == 1.0` at every pixel centre in `[0, w) x [0, h)` whenever the
    // clip covers `[0, 0, w, h]`.
    let clip_covers_window = l.clip == NO_CLIP
        || (l.clip.iter().all(|v| v.is_finite())
            && l.clip[0] <= 0.0
            && l.clip[1] <= 0.0
            && l.clip[2] >= w
            && l.clip[3] >= h);
    let dither_is_noop = sdr_8bit_layer || l.dither == rune_paint::dither::LayerDither::None;
    rect == [0.0, 0.0, w, h]
        && l.planned == Planned::Inline
        && l.parent.is_none()
        && l.shader.is_some()
        && l.opacity == 1.0
        && l.blend == Blend::SourceOver
        && l.blend_mode.is_normal()
        && !l.isolated
        && l.filter.is_linear()
        && !l.mips
        && !l.uses_filtered_composite()
        && l.fade == [0; 4]
        && l.fade_stops.is_none()
        && clip_covers_window
        && l.hole == [0.0; 4]
        && l.inline_cutout == InlineCutout::None
        && l.blur == 0.0
        && !l.blur_atlas
        && l.turn.is_none()
        && !l.free
        && !l.hw_bilinear
        && l.mask.is_none()
        && l.motion_blur.is_none()
        && l.motion_blur_reach == [0.0; 2]
        && l.scroll_fade_blur.is_none()
        && l.drop_shadow.is_none()
        && l.drop_shadow_reach == [0.0; 4]
        && l.render_effect.is_none()
        && l.render_effect_reach == [0.0; 4]
        && l.cache.is_none()
        && !l.cached_hit
        && dither_is_noop
}

/// Maximum full-width opaque occluder strips tracked per frame; skipping extras only draws more.
const MAX_COVERS: usize = 16;

/// Upper bound on instances scanned past the shader scope to keep worst-case CPU cost bounded.
const MAX_OCCLUSION_SCAN: usize = 16_384;

/// Maximum finite integer coordinate magnitude (`2^20`), matching `draw::runs` and `upload::spatial`
/// so `rect + offset` remains exact in `f32`.
const MAX_OPAQUE_COORD: f32 = 1_048_576.0;

/// Visible vertical row interval `[top, bottom)` (in window device pixels) of an in-place
/// full-window shader layer starting at `begin`, valid for an unscaled root pass drawing at least
/// through instance `end` (exclusive) under the same `viewport` and `spatial_gen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::layers) struct ShaderSeen {
    pub begin: u32,
    pub end: u32,
    pub rows: [u32; 2],
    pub viewport: (u32, u32),
    pub spatial_gen: u64,
}

#[inline]
fn is_exact_int_coord(v: f32) -> bool {
    v.is_finite() && v.fract() == 0.0 && v.abs() <= MAX_OPAQUE_COORD
}

#[inline]
fn has_any_surface(renderer: &crate::Renderer) -> bool {
    #[cfg(feature = "media")]
    {
        renderer.surfaces.as_ref().is_some_and(|s| !s.is_empty())
    }
    #[cfg(not(feature = "media"))]
    {
        let _ = renderer;
        false
    }
}

#[inline]
fn first_effect_after(renderer: &crate::Renderer, after: u32) -> Option<u32> {
    let idx = renderer.effects.partition_point(|(at, _)| *at <= after);
    renderer.effects.get(idx).map(|(at, _)| *at)
}

/// Computes the trimmed visible row interval `([top, bottom), end)` for a full-window in-place
/// shader layer spanning `shader_begin..=shader_end`, or `None` when no top/bottom rows are
/// provably hidden.
///
/// Only accepts top-level (`depth == 0`, root `SourceOver`), integer-aligned, fully opaque,
/// unrounded, borderless, unfeathered, hard-clipped `Kind::Rect` boxes (`is_opaque_flat_rect`)
/// whose optional `SpatialNode` has unit opacity, zero fade/meta/ancestor-fade, and exact integer
/// offset and clip. Stops immediately at any `Kind::BackdropBlur`, `Kind::Effect`, unknown `Kind`,
/// non-normal/non-`SourceOver` `Kind::Layer`, or `stop_before` effect hook so nothing drawn after
/// a potential backdrop read can hide rows it sampled.
pub(crate) fn compute_visible_rows(
    instances: &[Instance],
    shader_begin: u32,
    shader_end: u32,
    viewport: (u32, u32),
    spatial_nodes: &[rune_paint::SpatialNode],
    stop_before: Option<u32>,
) -> Option<([u32; 2], u32)> {
    if viewport.0 == 0 || viewport.1 == 0 || shader_begin >= shader_end {
        return None;
    }
    if instances.get(shader_begin as usize).and_then(Instance::kind) != Some(Kind::Layer)
        || instances.get(shader_end as usize).and_then(Instance::kind) != Some(Kind::LayerEnd)
    {
        return None;
    }
    let start = (shader_end as usize).checked_add(1)?;
    let limit = stop_before
        .map_or(instances.len(), |at| (at as usize).min(instances.len()))
        .min(start.saturating_add(MAX_OCCLUSION_SCAN));
    if start >= limit {
        return None;
    }
    let (w, h) = (viewport.0 as f32, viewport.1);
    let mut depth = 0usize;
    let mut covers = [([0u32; 2], 0u32); MAX_COVERS];
    let mut len = 0usize;
    for (rel, inst) in instances[start..limit].iter().enumerate() {
        let n = start + rel;
        match inst.kind() {
            Some(Kind::Layer) => {
                if inst.layer_blend() != Blend::SourceOver || !inst.layer_blend_mode().is_normal() {
                    break;
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    break;
                };
                depth = next;
            }
            Some(Kind::BackdropBlur | Kind::Effect) | None => break,
            Some(Kind::Rect)
                if depth == 0 && len < MAX_COVERS && crate::draw::is_opaque_flat_rect(inst) =>
            {
                if inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
                    continue;
                }
                let sid = rune_paint::unpack_spatial_id(inst.params[1]);
                let (offset, bound) = if sid == 0 {
                    ([0.0; 2], NO_CLIP)
                } else {
                    let Some(&sn) = spatial_nodes.get(sid as usize) else {
                        continue;
                    };
                    if sn.opacity != 1.0
                        || sn.fade != [0; 4]
                        || sn.meta != 0
                        || sn.effective_meta() != 0
                        || !sn.offset.iter().all(|&v| is_exact_int_coord(v))
                        || !sn.clip.iter().all(|&v| is_exact_int_coord(v))
                        || sn.clip[2] <= sn.clip[0]
                        || sn.clip[3] <= sn.clip[1]
                    {
                        continue;
                    }
                    (sn.offset, sn.clip)
                };
                let x0 = (inst.rect[0].max(inst.clip[0]) + offset[0]).max(bound[0]);
                let x1 = ((inst.rect[0] + inst.rect[2]).min(inst.clip[2]) + offset[0]).min(bound[2]);
                let y0 = (inst.rect[1].max(inst.clip[1]) + offset[1]).max(bound[1]);
                let y1 = ((inst.rect[1] + inst.rect[3]).min(inst.clip[3]) + offset[1]).min(bound[3]);
                let top = y0.ceil().max(0.0);
                let bottom = y1.floor().min(h as f32);
                if x0 <= 0.0 && x1 >= w && top < bottom {
                    let Ok(at) = u32::try_from(n + 1) else {
                        break;
                    };
                    covers[len] = ([top as u32, bottom as u32], at);
                    len += 1;
                }
            }
            _ => {}
        }
    }
    let (mut rows, mut end) = ([0u32, h], 0u32);
    loop {
        let before = rows;
        for &([top, bottom], at) in &covers[..len] {
            if top <= rows[0] && bottom > rows[0] {
                rows[0] = bottom;
                end = end.max(at);
            }
            if bottom >= rows[1] && top < rows[1] {
                rows[1] = top;
                end = end.max(at);
            }
        }
        if rows[0] >= rows[1] {
            rows = [0, 0];
            break;
        }
        if rows == before {
            break;
        }
    }
    (end > 0).then_some((rows, end))
}

/// Intersects visible `rows` `[top, bottom)` with the active `outer` scissor, target `size`, and
/// optional borrowed-pass `bound`. Returns `None` when the resulting draw is completely empty.
#[inline]
pub(crate) fn scissor_for_rows(
    rows: [u32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<[u32; 4]> {
    if rows[0] >= rows[1] || size[0] == 0 || size[1] == 0 {
        return None;
    }
    let within = outer.unwrap_or([0, 0, size[0], size[1]]);
    let x0 = within[0].min(size[0]);
    let x1 = within[0].saturating_add(within[2]).min(size[0]);
    let top = rows[0].max(within[1]);
    let bottom = rows[1].min(within[1].saturating_add(within[3])).min(size[1]);
    if x0 >= x1 || top >= bottom {
        return None;
    }
    let sc = [x0, top, x1 - x0, bottom - top];
    let clamped = crate::pass::clamp_scissor(sc, bound);
    (clamped[2] > 0 && clamped[3] > 0).then_some(sc)
}

/// Recomputes [`Layers::shader_seen`] for the current frame's first in-place standalone shader.
pub(in crate::layers) fn refresh_shader_seen(
    renderer: &mut crate::Renderer,
    instances: &[Instance],
    viewport: (u32, u32),
) {
    let seen = if element_shader::abi::IN_PLACE_ENABLED
        && !renderer.layers.pending_shaders.is_empty()
        && !has_any_surface(renderer)
    {
        let scope = renderer.layers.fx.layers_ref().and_then(|fx| {
            (0..fx.plan.len())
                .find(|&i| shader_draws_in_place(renderer, i))
                .map(|i| (fx.plan[i].begin, fx.plan[i].end))
        });
        scope.and_then(|(begin, shader_end)| {
            let stop_before = first_effect_after(renderer, shader_end);
            let (rows, end) = compute_visible_rows(
                instances,
                begin,
                shader_end,
                viewport,
                renderer.active_spatial_nodes(),
                stop_before,
            )?;
            Some(ShaderSeen {
                begin,
                end,
                rows,
                viewport,
                spatial_gen: renderer.spatial_gen(),
            })
        })
    } else {
        None
    };
    if let Some(fx) = renderer.layers.fx.layers_mut() {
        fx.shader_seen = seen;
    }
}

fn visible_rows(renderer: &crate::Renderer, begin: u32, range_end: u32) -> [u32; 2] {
    let full = [0, renderer.layers.viewport.1];
    if has_any_surface(renderer) {
        return full;
    }
    let Some(seen) = renderer.layers.fx.layers_ref().and_then(|fx| fx.shader_seen) else {
        return full;
    };
    if seen.begin == begin
        && range_end >= seen.end
        && seen.viewport == renderer.layers.viewport
        && seen.spatial_gen == renderer.spatial_gen()
        && first_effect_after(renderer, begin).is_none_or(|at| at >= seen.end)
    {
        seen.rows
    } else {
        full
    }
}

/// Returns `true` when layer `index` is eligible to draw its `El::shader` straight into the main
/// frame pass based on the settled plan and compiled shader cache, before its target is allocated.
///
/// When this returns `true`, the layer's offscreen target and shader scratch textures stay undrawn
/// and may be backed by 1×1 stand-ins (`Target::stands_for`).
pub(in crate::layers) fn shader_needs_no_target(renderer: &crate::Renderer, index: usize) -> bool {
    if !element_shader::abi::IN_PLACE_ENABLED {
        return false;
    }
    let layer_fmt = renderer.layer_format();
    if layer_fmt != renderer.format
        || !renderer.extra.iter().all(|(f, _)| *f == renderer.format)
        || renderer.layer_blend(None) != Blend::SourceOver
    {
        return false;
    }
    let Some(fx) = renderer.layers.fx.layers_ref() else {
        return false;
    };
    let (Some(l), Some(&disp)) = (fx.plan.get(index), fx.planner.dispositions.get(index)) else {
        return false;
    };
    let has_child_layer = fx.plan.get(index + 1).is_some_and(|n| n.begin <= l.end);
    let sdr_8bit = crate::layers_core::policy::is_sdr_8bit(layer_fmt);
    if !layer_eligible(l, disp, has_child_layer, renderer.layers.viewport, sdr_8bit) {
        return false;
    }
    if super::opaque::layer_has_effect_or_surface(renderer, l) {
        return false;
    }
    let Some(shader_idx) = l.shader else {
        return false;
    };
    let Some(draw) = renderer.layers.pending_shaders.get(shader_idx) else {
        return false;
    };
    if !shader_source_stands_alone(draw.spec.source()) {
        return false;
    }
    let (Some(cache), Some(sh)) = (
        renderer.layers.element_shaders.as_ref(),
        element_shader::hooks::get(),
    ) else {
        return false;
    };
    (sh.has_working_layer_shader)(cache, draw.spec.content_hash(), renderer.format)
}

/// Pure, fail-closed check for whether an `El::shader` layer scope is empty and its shader source
/// cannot observe its own input texture (`t_src` or `textureDimensions(t_src)`).
#[inline]
pub(crate) fn layer_reads_no_input(
    l: &Layer,
    has_effect_or_surface: bool,
    source: &str,
) -> bool {
    l.shader.is_some()
        && l.begin + 1 == l.end
        && !has_effect_or_surface
        && shader_source_stands_alone(source)
}

/// Returns `true` when layer `index` is an empty `El::shader` scope whose shader cannot read its
/// own input texture ([`shader_source_stands_alone`]), so its scratch input may be a 1×1 stand-in
/// while the shader still renders into the full-size layer target.
pub(in crate::layers) fn shader_reads_no_input(renderer: &crate::Renderer, index: usize) -> bool {
    let Some(l) = renderer.layers.fx.layers_ref().and_then(|fx| fx.plan.get(index)) else {
        return false;
    };
    if l.begin + 1 != l.end {
        return false;
    }
    let Some(draw) = l.shader.and_then(|s| renderer.layers.pending_shaders.get(s)) else {
        return false;
    };
    layer_reads_no_input(
        l,
        super::opaque::layer_has_effect_or_surface(renderer, l),
        draw.spec.source(),
    )
}

/// Returns `true` when any live 1×1 stand-in target belongs to a slot that no longer qualifies for
/// [`shader_needs_no_target`] (for example, after a secondary output format was registered).
pub(in crate::layers) fn has_stale_stand_in(renderer: &crate::Renderer) -> bool {
    if !element_shader::abi::IN_PLACE_ENABLED {
        return false;
    }
    let Some(fx) = renderer.layers.fx.layers_ref() else {
        return false;
    };
    (0..fx.targets.len()).any(|slot| {
        fx.targets[slot].as_ref().is_some_and(|t| t.stands_for.is_some())
            && !shader_needs_no_target(renderer, slot)
    })
}

/// Returns `true` when layer `index` can skip its offscreen passes and draw its `El::shader`
/// straight into the main frame pass.
pub(in crate::layers) fn shader_draws_in_place(renderer: &crate::Renderer, index: usize) -> bool {
    if !shader_needs_no_target(renderer, index) {
        return false;
    }
    let Some(fx) = renderer.layers.fx.layers_ref() else {
        return false;
    };
    let Some(target) = fx.targets.get(index).and_then(Option::as_ref) else {
        return false;
    };
    if target.blur.is_some() {
        return false;
    }
    let Some(scratch) = target.shader.as_ref().filter(|s| s.active()) else {
        return false;
    };
    let (Some(cache), Some(sh)) = (
        renderer.layers.element_shaders.as_ref(),
        element_shader::hooks::get(),
    ) else {
        return false;
    };
    (sh.can_draw_layer_shader_in_place)(cache, scratch, renderer.format)
}

/// Emits the in-place fullscreen element-shader draw into the open main frame pass, scissoring
/// away top/bottom rows strictly covered by later solid full-width boxes when the pass is 1:1.
pub(super) fn draw_in_place(
    renderer: &crate::Renderer,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    target: &Target,
    begin: u32,
    range_end: u32,
) {
    if format != renderer.format {
        debug_assert!(false, "in-place element shader requires primary pass format");
        return;
    }
    let (Some(cache), Some(sh), Some(scratch)) = (
        renderer.layers.element_shaders.as_ref(),
        element_shader::hooks::get(),
        target.shader.as_ref().filter(|s| s.active()),
    ) else {
        return;
    };
    let size = [renderer.layers.viewport.0, renderer.layers.viewport.1];
    let rows = if pass.is_unscaled_viewport() {
        visible_rows(renderer, begin, range_end)
    } else {
        [0, size[1]]
    };
    if rows[0] >= rows[1] {
        return;
    }
    if rows == [0, size[1]] {
        renderer.frame_draw_counters.add_draws(1);
        (sh.draw_layer_shader_in_place)(cache, pass, scratch);
        return;
    }
    let outer = pass.scissor();
    let Some(sc) = scissor_for_rows(rows, size, outer, pass.bound()) else {
        return;
    };
    pass.set_scissor(Some(sc), size);
    renderer.frame_draw_counters.add_draws(1);
    (sh.draw_layer_shader_in_place)(cache, pass, scratch);
    pass.set_scissor(outer, size);
}

#[cfg(test)]
#[path = "shader_in_place_tests.rs"]
mod tests;
