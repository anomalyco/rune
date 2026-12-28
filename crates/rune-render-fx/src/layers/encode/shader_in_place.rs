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

/// Returns `true` when layer `index` can skip its offscreen passes and draw its `El::shader`
/// straight into the main frame pass.
pub(in crate::layers) fn shader_draws_in_place(renderer: &crate::Renderer, index: usize) -> bool {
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

/// Emits the in-place fullscreen element-shader draw into the open main frame pass.
pub(super) fn draw_in_place(
    renderer: &crate::Renderer,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    target: &Target,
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
    renderer.frame_draw_counters.add_draws(1);
    (sh.draw_layer_shader_in_place)(cache, pass, scratch);
}

#[cfg(test)]
#[path = "shader_in_place_tests.rs"]
mod tests;
