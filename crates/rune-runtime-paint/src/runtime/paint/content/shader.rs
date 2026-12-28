//! Custom [`ElementShader`](crate::ElementShader) layer emission and auxiliary texture resolution,
//! dispatched lazily through [`crate::runtime::hooks`] so apps without custom shaders dead-strip
//! this path under LTO.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Per-node parameters passed from `open_node_layers` to [`emit_element_shader_layer`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShaderLayerArgs {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub start_idx: usize,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub r_exact: [f32; 4],
    #[doc(hidden)] pub eff_scale: f32,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub tex_ctx: Option<(crate::SurfacePlace, crate::ImageFilter, f32)>,
}

fn overlay_smoothed_uniforms(
    rt: &RuntimeCore,
    node_id: NodeId,
    uniforms: &crate::el::ShaderUniforms,
    params: &mut [[f32; 4]; 16],
) {
    use crate::live::Property;
    use crate::runtime::motion::props::{
        p_shader_color, p_shader_f32, p_shader_vec2, p_shader_vec4,
    };
    let write = |params: &mut [[f32; 4]; 16], offset: u8, vals: &[f32]| {
        for (k, &v) in vals.iter().enumerate() {
            let idx = usize::from(offset) + k;
            if idx < 64 {
                params[idx / 4][idx % 4] = v;
            }
        }
    };
    for prop in uniforms.smoothed_properties() {
        match prop {
            Property::ShaderF32(off) => {
                if let Some(v) = rt.scene.get(node_id, p_shader_f32(off)) {
                    write(params, off, &[v]);
                }
            }
            Property::ShaderVec2(off) => {
                if let Some(v) = rt.scene.get(node_id, p_shader_vec2(off)) {
                    write(params, off, &[v.x, v.y]);
                }
            }
            Property::ShaderVec4(off) => {
                if let Some(v) = rt.scene.get(node_id, p_shader_vec4(off)) {
                    write(params, off, &v.0);
                }
            }
            Property::ShaderColor(off) => {
                if let Some(c) = rt.scene.get(node_id, p_shader_color(off)) {
                    write(params, off, &[c.r, c.g, c.b, c.a]);
                }
            }
            _ => {}
        }
    }
}

/// Returns `true` when any `Live` or smoothed `Binding` uniform on `shader` is still animating,
/// has an unlatched write, or resolves to different float bits than `draw`.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
pub(crate) fn live_uniforms_dynamic(
    rt: &RuntimeCore,
    node_id: NodeId,
    node_live: &[crate::live::Bound],
    shader: &crate::el::ElementShader,
    draw: &crate::render::ElementShaderDraw,
) -> bool {
    let uniforms = shader.uniform_data();
    if !uniforms.has_live() {
        return false;
    }
    let has_smoothed = uniforms.has_smoothed();
    if has_smoothed {
        let store = rt.scene.store();
        if store.has_pending_sets() {
            return true;
        }
        use crate::live::Property;
        use crate::runtime::motion::props::{
            p_shader_color, p_shader_f32, p_shader_vec2, p_shader_vec4,
        };
        let mut expected_bounds = 0usize;
        for prop in uniforms.smoothed_properties() {
            expected_bounds += 1;
            let animating = match prop {
                Property::ShaderF32(off) => store.is_animating(node_id, p_shader_f32(off)),
                Property::ShaderVec2(off) => store.is_animating(node_id, p_shader_vec2(off)),
                Property::ShaderVec4(off) => store.is_animating(node_id, p_shader_vec4(off)),
                Property::ShaderColor(off) => store.is_animating(node_id, p_shader_color(off)),
                _ => false,
            };
            if animating {
                return true;
            }
        }
        // Check smoothed shader bindings for unlatched writes or active linear sources before
        // overlaying `rt.scene`, because `Color` tracks round-trip through Oklab and a fresh
        // `Live::set` is not in `rt.scene` until `latch_live` runs.
        let mut saw_bounds = 0usize;
        for bound in node_live.iter().filter(|b| b.property.is_shader_uniform()) {
            saw_bounds += 1;
            let (op, active) = bound.peek_read(&rt.frame.live_clock, rt.clock);
            if op.is_some() || active {
                return true;
            }
        }
        if saw_bounds != expected_bounds {
            return true;
        }
    }
    let (mut params, param_count) = uniforms.resolve();
    if param_count != draw.param_count {
        return true;
    }
    if has_smoothed {
        overlay_smoothed_uniforms(rt, node_id, uniforms, &mut params);
    }
    let active_vecs = (param_count as usize).div_ceil(4).min(params.len());
    params[..active_vecs]
        .iter()
        .zip(&draw.params[..active_vecs])
        .any(|(a, b)| a.map(f32::to_bits) != b.map(f32::to_bits))
}

/// Resolves uniform values and auxiliary textures for an isolated [`crate::el::ElementShader`]
/// layer, updates `marker` with `LAYER_SHADER_PARAM` + state hash, and pushes the resulting
/// [`crate::render::ElementShaderDraw`] onto `rt.paint.element_shaders`.
#[doc(hidden)] pub fn emit_element_shader_layer(
    rt: &mut RuntimeCore,
    shader: &crate::el::ElementShader,
    args: ShaderLayerArgs,
    marker: &mut Instance,
) {
    let [rx, ry, w, h] = args.rect;
    let (mut params, param_count) = shader.uniform_data().resolve();
    if shader.uniform_data().has_smoothed() {
        overlay_smoothed_uniforms(rt, args.node_id, shader.uniform_data(), &mut params);
    }
    let time = if shader.uses_clock() { rt.t as f32 } else { 0.0 };
    if shader.uses_clock() && args.visible {
        rt.paint.shader_clocks_active = true;
    }
    let mut draw = crate::render::ElementShaderDraw::new(
        args.start_idx as u32,
        shader.spec().clone(),
        [w / args.eff_scale, h / args.eff_scale],
        [rx, ry, w, h],
        args.eff_scale,
        time,
        params,
        param_count,
    )
    .with_pending(shader.pending_mode());
    if let Some((surface_place, image_filter, snap_u)) = args.tex_ctx {
        let exact_size = [
            (args.r_exact[2] - args.r_exact[0]).max(0.0),
            (args.r_exact[3] - args.r_exact[1]).max(0.0),
        ];
        let textures = resolve_element_shader_textures(
            rt,
            shader,
            [rx, ry, w, h],
            exact_size,
            surface_place,
            image_filter,
            snap_u,
            args.now,
        );
        draw = draw.with_textures(textures);
    }
    marker.params[3] = crate::render::LAYER_SHADER_PARAM;
    marker.uv = crate::render::pack_u64_f32(draw.state_hash);
    rt.paint.element_shaders.push(draw);
}

#[allow(clippy::too_many_arguments)]
fn resolve_element_shader_textures(
    rt: &mut RuntimeCore,
    shader: &crate::el::ElementShader,
    el_rect: [f32; 4],
    exact_size: [f32; 2],
    surface_place: crate::SurfacePlace,
    image_filter: crate::ImageFilter,
    snap_u: f32,
    now: f64,
) -> [crate::render::ElementShaderTexture; crate::render::MAX_SHADER_TEXTURES] {
    let mut out =
        [crate::render::ElementShaderTexture::default(); crate::render::MAX_SHADER_TEXTURES];
    for (slot_idx, tex) in shader
        .textures()
        .iter()
        .enumerate()
        .take(crate::render::MAX_SHADER_TEXTURES)
    {
        let src_size = tex.pixels().size();
        if src_size.0 == 0 || src_size.1 == 0 {
            continue;
        }
        let (drawn_rect, crop) = crate::pixels::fit_in_exact(
            tex.fit(),
            surface_place,
            el_rect,
            exact_size,
            src_size,
            snap_u,
        );
        let span = [crop[2] - crop[0], crop[3] - crop[1]];
        let mip_size = if span[0] > 0.0 && span[1] > 0.0 {
            [drawn_rect[2] / span[0], drawn_rect[3] / span[1]]
        } else {
            [0.0; 2]
        };
        if drawn_rect[2] > 0.0
            && drawn_rect[3] > 0.0
            && span[0] > 0.0
            && span[1] > 0.0
            && let Some((image, next, _held)) =
                rt.images
                    .place_at_filtered_held(tex.pixels(), mip_size, Some(now), image_filter)
        {
            if let Some(at) = next {
                rt.wake_clock(now)
                    .arm_image_wake(&mut rt.paint, &mut rt.motion, at);
            }
            let [ax, ay, aw, ah] = image.rect.map(|v| v as f32);
            let ox = (crop[0] * aw).round().clamp(0.0, (aw - 1.0).max(0.0));
            let oy = (crop[1] * ah).round().clamp(0.0, (ah - 1.0).max(0.0));
            let sw = (span[0] * aw).clamp(0.0, aw - ox);
            let sh = (span[1] * ah).clamp(0.0, ah - oy);
            let mut flags = crate::runtime::paint::helpers::placed_image_flags(&image);
            if image_filter == crate::ImageFilter::Nearest {
                flags |= crate::render::shader_consts::IMAGE_FLAG_NEAREST;
            }
            let content_tag = rt.images.placed_version(tex.pixels(), &image);
            out[slot_idx] = crate::render::ElementShaderTexture {
                page: Some(image.page as u32),
                atlas_uv: [ax + ox, ay + oy, sw, sh],
                place_rect: [
                    drawn_rect[0] - el_rect[0],
                    drawn_rect[1] - el_rect[1],
                    drawn_rect[2],
                    drawn_rect[3],
                ],
                size: [src_size.0 as f32, src_size.1 as f32],
                flags,
                content_tag,
            };
        }
    }
    out
}
