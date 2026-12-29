//! Fragment shader body for `RenderEffectPass`, appended after `paint_shader::wgsl::COMMON_WGSL`.
//!
//! Kept separate from `layer_blur.wgsl` and `fx_wgsl_gen.rs.inc` so precompiled `.dxbc`, `.spv`,
//! and `.metallib` archives remain untouched.

pub(super) const BODY_WGSL: &str = r#"
struct EffectUniforms {
    effect_meta: vec4<u32>,
    sizes: vec4<f32>,
    params0: vec4<f32>,
    params1: vec4<f32>,
    params2: vec4<f32>,
    params3: vec4<f32>,
    params4: vec4<f32>,
    taps: array<vec4<f32>, 32>,
};

@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(0) @binding(1) var tex_b: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: EffectUniforms;

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let op = u.effect_meta.x;
    let src_size = vec2<i32>(u.sizes.xy);
    let coord = vec2<i32>(floor(pos.xy));

    if (op == 0u) {
        let scale = u.sizes.xy / max(u.sizes.zw, vec2<f32>(1.0));
        let tile = u.effect_meta.y;
        return sample_bilinear_tiled(tex_a, pos.xy * scale, src_size, tile, tile);
    }
    if (op == 1u || op == 2u) {
        let tile = u.effect_meta.y;
        let radius = min(u.effect_meta.z, 24u);
        let horiz = op == 1u;
        var acc = load_tiled(tex_a, coord.x, coord.y, src_size, tile, tile) * u.taps[0u].x;
        for (var k: u32 = 1u; k <= 24u; k = k + 1u) {
            if (k > radius) {
                break;
            }
            let d = i32(k);
            let wk = u.taps[k].x;
            var a = vec4<f32>(0.0);
            var b = vec4<f32>(0.0);
            if (horiz) {
                a = load_tiled(tex_a, coord.x - d, coord.y, src_size, tile, tile);
                b = load_tiled(tex_a, coord.x + d, coord.y, src_size, tile, tile);
            } else {
                a = load_tiled(tex_a, coord.x, coord.y - d, src_size, tile, tile);
                b = load_tiled(tex_a, coord.x, coord.y + d, src_size, tile, tile);
            }
            acc = acc + (a + b) * wk;
        }
        return acc;
    }
    if (op == 3u) {
        let blur = load_tiled(tex_a, coord.x, coord.y, src_size, 3u, 3u);
        let src = load_tiled(tex_b, coord.x, coord.y, src_size, 3u, 3u);
        let sa = clamp(src.a, 0.0, 1.0);
        let style = u.effect_meta.y;
        if (style == 0u) {
            return blur;
        }
        if (style == 1u) {
            return clamp(src + blur * (1.0 - sa), vec4<f32>(0.0), vec4<f32>(1.0));
        }
        if (style == 2u) {
            return clamp(blur * (1.0 - sa), vec4<f32>(0.0), vec4<f32>(1.0));
        }
        return clamp(blur * sa, vec4<f32>(0.0), vec4<f32>(1.0));
    }
    if (op == 4u) {
        let sp = pos.xy - u.params0.xy;
        let sa = clamp(sample_bilinear_tiled(tex_a, sp, src_size, 3u, 3u).a, 0.0, 1.0);
        let sh = u.params1 * sa;
        if (u.effect_meta.y != 0u) {
            return sh;
        }
        let src = load_tiled(tex_b, coord.x, coord.y, src_size, 3u, 3u);
        return clamp(src + sh * (1.0 - clamp(src.a, 0.0, 1.0)), vec4<f32>(0.0), vec4<f32>(1.0));
    }
    if (op == 5u) {
        let c = load_tiled(tex_a, coord.x, coord.y, src_size, 3u, 3u);
        return apply_color_matrix(c, u.params0, u.params1, u.params2, u.params3, u.params4, u.effect_meta.y != 0u);
    }
    if (op == 6u) {
        let dst = load_tiled(tex_a, coord.x, coord.y, src_size, 3u, 3u);
        let src = decode_blend_src(u.params1, u.effect_meta.z != 0u);
        return blend_premul_unorm(src, dst, u.effect_meta.y);
    }
    if (op == 7u) {
        return sample_bilinear_tiled(tex_a, pos.xy - u.params0.xy, src_size, 3u, 3u);
    }
    if (op == 9u) {
        let src = load_tiled(tex_a, coord.x, coord.y, src_size, 3u, 3u);
        let dst = load_tiled(tex_b, coord.x, coord.y, src_size, 3u, 3u);
        return blend_premul_unorm(src, dst, u.effect_meta.y);
    }
    if (u.effect_meta.y != 0u) {
        let cl = u.params0;
        if (pos.x < cl.x || pos.x >= cl.z || pos.y < cl.y || pos.y >= cl.w) {
            return vec4<f32>(0.0);
        }
    }
    let c = load_tiled(tex_a, coord.x, coord.y, src_size, 3u, 3u);
    return c * u.params1.x;
}
"#;
