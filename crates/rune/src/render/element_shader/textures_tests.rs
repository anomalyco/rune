use super::*;
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use crate::window::damage::{Damage, GlyphAtlas, Plan};
use crate::{
    Color, ColorGamut, Cx, El, ElementShader, Env, MAX_SHADER_TEXTURES, Pixels, Runtime,
    ShaderSpec, SurfaceFit, el,
};

const PASSTHROUGH_SRC_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_sample(in.uv);
}
"#;

const PASSTHROUGH_TEX0_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    return rune_tex0(in.uv);
}
"#;

const MIX_BLEND_SPACE_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let a = rune_sample(in.uv);
    let b = rune_tex0(in.uv);
    let t = clamp(rune_param(0u), 0.0, 1.0);
    return mix(a, b, t);
}
"#;

const MIX_SRGB_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let a = rune_sample_srgb(in.uv);
    let b = rune_tex0_srgb(in.uv);
    let t = clamp(rune_param(0u), 0.0, 1.0);
    return rune_from_srgb(mix(a, b, t));
}
"#;

const TEX0_SIZE_WGSL: &str = r#"
@fragment
fn fs_main(_in: RuneShaderIn) -> @location(0) vec4<f32> {
    let sz = rune_tex0_size();
    return rune_from_srgb(vec4<f32>(sz.x / 255.0, sz.y / 255.0, 0.0, 1.0));
}
"#;

const FOUR_QUADRANTS_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    if (in.uv.y < 0.5) {
        if (in.uv.x < 0.5) { return rune_tex0(in.uv); }
        return rune_tex1(in.uv);
    }
    if (in.uv.x < 0.5) { return rune_tex2(in.uv); }
    return rune_tex3(in.uv);
}
"#;

const EDGE_CLAMP_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    if (in.uv.y < 0.25) {
        return rune_tex0(vec2<f32>(0.0005, 0.0005));
    }
    if (in.uv.y < 0.5) {
        return rune_tex0(vec2<f32>(0.9995, 0.9995));
    }
    if (in.uv.y < 0.75) {
        return rune_tex0(vec2<f32>(-0.25, 0.5));
    }
    return rune_tex0(vec2<f32>(1.25, 0.5));
}
"#;

fn solid_pixels(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        data.extend_from_slice(&rgba);
    }
    Pixels::from_rgba(w, h, data)
}

fn solid_pixels_gamut(w: u32, h: u32, rgba: [u8; 4], gamut: ColorGamut) -> Pixels {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        data.extend_from_slice(&rgba);
    }
    let px = Pixels::new();
    px.set_gamut(w, h, data, gamut);
    px
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn assert_rgba_near(actual: [u8; 4], expected: [u8; 4], tol: u8, label: &str) {
    for ch in 0..4 {
        let diff = actual[ch].abs_diff(expected[ch]);
        assert!(
            diff <= tol,
            "{label}: channel {ch} actual={actual:?} expected={expected:?} (diff {diff} > {tol})"
        );
    }
}

#[test]
fn element_shader_texture_slots_capacity_abi_and_equality() {
    assert_eq!(MAX_SHADER_TEXTURES, 4);
    assert_eq!(std::mem::size_of::<ShaderTexUniform>(), 48);
    assert_eq!(std::mem::size_of::<UniformBlock>(), 496);

    let p0 = solid_pixels(4, 4, [255, 0, 0, 255]);
    let p1 = solid_pixels(8, 8, [0, 255, 0, 255]);
    let p2 = solid_pixels(4, 4, [0, 0, 255, 255]);
    let p3 = solid_pixels(4, 4, [255, 255, 0, 255]);
    let p4 = solid_pixels(4, 4, [255, 0, 255, 255]);

    let a = ElementShader::new(PASSTHROUGH_TEX0_WGSL)
        .texture(&p0)
        .texture_fit(&p1, SurfaceFit::Fit);
    let b = ElementShader::new(PASSTHROUGH_TEX0_WGSL)
        .texture(&p0)
        .texture_fit(&p1, SurfaceFit::Fit);
    let c = ElementShader::new(PASSTHROUGH_TEX0_WGSL)
        .texture(&p0)
        .texture_fit(&p1, SurfaceFit::Fill);
    let d = ElementShader::new(PASSTHROUGH_TEX0_WGSL)
        .texture(&p1)
        .texture_fit(&p1, SurfaceFit::Fit);

    assert_eq!(a.texture_count(), 2);
    assert_eq!(a, b);
    assert_ne!(a, c, "fit mode participates in ElementShader equality");
    assert_ne!(a, d, "Pixels handle identity participates in ElementShader equality");

    let full = ElementShader::new(FOUR_QUADRANTS_WGSL)
        .texture(&p0)
        .texture(&p1)
        .texture(&p2)
        .texture(&p3)
        .texture(&p4);
    assert_eq!(full.texture_count(), MAX_SHADER_TEXTURES);

    let mut tex = [ElementShaderTexture::default(); MAX_SHADER_TEXTURES];
    tex[0] = ElementShaderTexture {
        page: Some(2),
        atlas_uv: [4.0, 8.0, 16.0, 12.0],
        place_rect: [0.0, 10.0, 32.0, 24.0],
        size: [16.0, 12.0],
        flags: 9,
        content_tag: (7, 3),
    };
    let mut draw = ElementShaderDraw::new(
        0,
        ShaderSpec::new(PASSTHROUGH_TEX0_WGSL),
        [32.0, 44.0],
        [10.0, 20.0, 32.0, 44.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    )
    .with_textures(tex);
    let block_bound = UniformBlock::from_draw_with_bound(&draw, [10.0, 20.0, 32.0, 44.0], true, 0b0001);
    assert_eq!(block_bound.tex[0].atlas_uv, [4.0, 8.0, 16.0, 12.0]);
    assert_eq!(block_bound.tex[0].place_rect, [0.0, 10.0, 32.0, 24.0]);
    assert_eq!(block_bound.tex[0].size, [16.0, 12.0]);
    assert_eq!(block_bound.tex[0].flags, 9);
    let block_unbound = UniformBlock::from_draw_with_bound(&draw, [10.0, 20.0, 32.0, 44.0], true, 0);
    assert_eq!(block_unbound.tex[0], ShaderTexUniform::default());
    let hash_before = draw.state_hash;
    draw.translate(5.0, -3.0);
    assert_ne!(draw.state_hash, hash_before);
    assert_eq!(draw.textures[0].place_rect, [0.0, 10.0, 32.0, 24.0]);
}

#[test]
fn shader_texture_live_wake_empty_transition_and_damage_on_inplace_mutation() {
    struct State {
        tex: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(120.0, 120.0).padding(10.0).child(
            el().size(32.0, 32.0)
                .fill(Color::WHITE)
                .shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture(&s.tex)),
        )
    }

    let mut rt = Runtime::new(State { tex: Pixels::new() }, view, (120.0, 120.0), Env::new(true, 1.0));
    let mut damage = Damage::default();
    let clear = [0.0, 0.0, 0.0, 1.0];
    let size = (120, 120);

    // Frame 1: empty Pixels -> slot has page == None, zero atlas_uv and zero size.
    assert!(!rt.frame(0.0), "static shader with empty Pixels rests cleanly");
    let commits = rt.stats.commits;
    let d0 = rt.core().element_shaders()[0].clone();
    assert_eq!(d0.textures[0].page, None);
    assert_eq!(d0.textures[0].atlas_uv, [0.0; 4]);
    assert_eq!(d0.textures[0].size, [0.0, 0.0]);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    let _plan = damage.plan_with(None, &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false);
    let prev = rt.instances.clone();

    // Async decode / set on the attached Pixels wakes the runtime without rebuilding the view.
    rt.state.tex.set(4, 4, [255, 0, 0, 255].repeat(16));
    assert!(rt.live_pending(), "Pixels::set on shader texture must wake the runtime live lane");

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "Pixels::set must not rebuild view");
    let d1 = rt.core().element_shaders()[0].clone();
    assert!(d1.textures[0].page.is_some());
    assert_eq!(d1.textures[0].size, [4.0, 4.0]);
    assert_ne!(d0.state_hash, d1.state_hash);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    let p1 = damage.plan_with(Some(&prev), &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false);
    assert!(
        matches!(p1, Plan::Part { ref draw, .. } if draw.as_slice() == [[8, 8, 36, 36]]),
        "damage stays bounded to element, got {p1:?}",
    );
    let prev = rt.instances.clone();

    // Same-size in-place mutation keeps the same atlas slot but changes content_tag & state_hash.
    rt.state.tex.set(4, 4, [0, 255, 0, 255].repeat(16));
    assert!(rt.live_pending(), "in-place Pixels::set must wake the runtime live lane");
    rt.frame(1.0 / 60.0);
    let d2 = rt.core().element_shaders()[0].clone();
    assert_eq!(d1.textures[0].page, d2.textures[0].page);
    assert_eq!(d1.textures[0].atlas_uv, d2.textures[0].atlas_uv);
    assert_ne!(d1.textures[0].content_tag, d2.textures[0].content_tag);
    assert_ne!(d1.state_hash, d2.state_hash);
    let atlas = GlyphAtlas::of(&rt.text.atlas);
    let p2 = damage.plan_with(Some(&prev), &rt.instances, size, clear, 1, atlas, rt.fade_stops(), true, false);
    assert!(
        matches!(p2, Plan::Part { ref draw, .. } if draw.as_slice() == [[8, 8, 36, 36]]),
        "in-place Pixels update must emit partial damage on the shaded layer, got {p2:?}",
    );
}

#[test]
fn gpu_two_texture_mix_matches_in_srgb_and_linear_blend_modes() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        outgoing: Pixels,
        incoming: Pixels,
        wgsl: &'static str,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(64.0, 64.0).padding(8.0).child(
            el().size(32.0, 32.0)
                .pixels(&s.outgoing)
                .shader(
                    ElementShader::new(s.wgsl)
                        .texture(&s.incoming)
                        .uniform_f32(0.5),
                ),
        )
    }

    let outgoing = solid_pixels(8, 8, [255, 0, 0, 255]);
    let incoming = solid_pixels(20, 12, [0, 0, 255, 255]);

    // 1. Blend-space mix(rune_sample(uv), rune_tex0(uv), 0.5) in srgb_blend = true -> (128, 0, 128).
    let mut rt_srgb = Runtime::new(
        State { outgoing: outgoing.clone(), incoming: incoming.clone(), wgsl: MIX_BLEND_SPACE_WGSL },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_srgb.transparent = true;
    let mut ren_srgb = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tgt_srgb = Offscreen::new(&gpu.device, 64, 64);
    rt_srgb.frame(0.0);
    ren_srgb.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_srgb, &mut rt_srgb);
    let rgba_srgb = tgt_srgb.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_srgb, 64, 24, 24), [128, 0, 128, 255], 3, "blend-space mix (srgb_blend)");

    // 2. Blend-space mix(rune_sample(uv), rune_tex0(uv), 0.5) in linear-light -> linear 0.5 -> sRGB ~188.
    let mut rt_lin = Runtime::new(
        State { outgoing: outgoing.clone(), incoming: incoming.clone(), wgsl: MIX_BLEND_SPACE_WGSL },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_lin.transparent = true;
    rt_lin.set_srgb_blend(false);
    let mut ren_lin = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    ren_lin.set_srgb_blend(false);
    let tgt_lin = Offscreen::with_format(&gpu.device, 64, 64, OFFSCREEN_FORMAT_LINEAR);
    rt_lin.frame(0.0);
    ren_lin.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_lin, &mut rt_lin);
    let rgba_lin = tgt_lin.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_lin, 64, 24, 24), [188, 0, 188, 255], 3, "blend-space mix (linear)");

    // 3. Straight sRGB mix via rune_sample_srgb + rune_tex0_srgb matches (128, 0, 128) in linear mode too.
    let mut rt_srgb_helper = Runtime::new(
        State { outgoing: outgoing.clone(), incoming: incoming.clone(), wgsl: MIX_SRGB_WGSL },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_srgb_helper.transparent = true;
    rt_srgb_helper.set_srgb_blend(false);
    rt_srgb_helper.frame(0.0);
    ren_lin.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_lin, &mut rt_srgb_helper);
    let rgba_helper = tgt_lin.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_helper, 64, 24, 24), [128, 0, 128, 255], 3, "srgb helper mix (linear)");

    // 4. u_rune.tex[0].size / rune_tex0_size() reports incoming's exact source pixel dimensions (20, 12).
    let mut rt_sz = Runtime::new(
        State { outgoing, incoming, wgsl: TEX0_SIZE_WGSL },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_sz.transparent = true;
    rt_sz.frame(0.0);
    ren_srgb.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_srgb, &mut rt_sz);
    let rgba_sz = tgt_srgb.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_sz, 64, 24, 24), [20, 12, 0, 255], 2, "rune_tex0_size()");
}

#[test]
fn gpu_display_p3_and_semitransparent_alpha_parity_with_rune_sample() {
    let Some(gpu) = Gpu::test_headless() else { return };

    for (label, px) in [
        ("semi-transparent sRGB", solid_pixels(8, 8, [220, 80, 40, 128])),
        ("opaque Display P3", solid_pixels_gamut(8, 8, [255, 0, 0, 255], ColorGamut::DisplayP3)),
        ("semi-transparent Display P3", solid_pixels_gamut(8, 8, [40, 240, 60, 160], ColorGamut::DisplayP3)),
    ] {
        for srgb_blend in [true, false] {
            let format = if srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
            let mut rt_src = Runtime::new(
                px.clone(),
                |p: &Pixels, _| {
                    el().size(32.0, 32.0)
                        .pixels(p)
                        .shader(ElementShader::new(PASSTHROUGH_SRC_WGSL))
                },
                (32.0, 32.0),
                Env::new(true, 1.0),
            );
            rt_src.transparent = true;
            rt_src.set_srgb_blend(srgb_blend);

            let mut rt_tex = Runtime::new(
                px.clone(),
                |p: &Pixels, _| {
                    el().size(32.0, 32.0)
                        .shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture(p))
                },
                (32.0, 32.0),
                Env::new(true, 1.0),
            );
            rt_tex.transparent = true;
            rt_tex.set_srgb_blend(srgb_blend);

            let mut ren_a = Renderer::new(&gpu.device, format);
            ren_a.set_srgb_blend(srgb_blend);
            let mut ren_b = Renderer::new(&gpu.device, format);
            ren_b.set_srgb_blend(srgb_blend);
            let tgt_a = Offscreen::with_format(&gpu.device, 32, 32, format);
            let tgt_b = Offscreen::with_format(&gpu.device, 32, 32, format);

            rt_src.frame(0.0);
            rt_tex.frame(0.0);
            ren_a.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_a, &mut rt_src);
            ren_b.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt_b, &mut rt_tex);

            let a = pixel_at(&tgt_a.read(&gpu.device), 32, 16, 16);
            let b = pixel_at(&tgt_b.read(&gpu.device), 32, 16, 16);
            assert_rgba_near(b, a, 2, &format!("{label} (srgb_blend={srgb_blend})"));
            assert!(a[3] > 0, "{label} must render non-zero alpha");
        }
    }
}

#[test]
fn gpu_texture_fit_matches_pixels_fit_for_fit_and_fill() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 40x10 striped image: x in 0..10 red, 10..30 green, 30..40 blue.
    let mut wide_bytes = Vec::with_capacity(40 * 10 * 4);
    for _y in 0..10 {
        for x in 0..40 {
            let rgba = if x < 10 {
                [255, 0, 0, 255]
            } else if x < 30 {
                [0, 255, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            wide_bytes.extend_from_slice(&rgba);
        }
    }
    let wide = Pixels::from_rgba(40, 10, wide_bytes);

    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tgt = Offscreen::new(&gpu.device, 40, 40);

    // SurfaceFit::Fit -> letterboxed to y = 15..25, transparent outside.
    let mut rt_fit = Runtime::new(
        wide.clone(),
        |p: &Pixels, _| {
            el().size(40.0, 40.0)
                .shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture_fit(p, SurfaceFit::Fit))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_fit.transparent = true;
    rt_fit.frame(0.0);
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_fit);
    let rgba_fit = tgt.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_fit, 40, 20, 4), [0, 0, 0, 0], 0, "Fit top letterbox");
    assert_rgba_near(pixel_at(&rgba_fit, 40, 20, 35), [0, 0, 0, 0], 0, "Fit bottom letterbox");
    assert_rgba_near(pixel_at(&rgba_fit, 40, 4, 20), [255, 0, 0, 255], 2, "Fit left red");
    assert_rgba_near(pixel_at(&rgba_fit, 40, 20, 20), [0, 255, 0, 255], 2, "Fit center green");
    assert_rgba_near(pixel_at(&rgba_fit, 40, 36, 20), [0, 0, 255, 255], 2, "Fit right blue");

    // SurfaceFit::Fill -> covers 40x40 by cropping left/right ends, showing only middle green strip.
    let mut rt_fill = Runtime::new(
        wide,
        |p: &Pixels, _| {
            el().size(40.0, 40.0)
                .shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture_fit(p, SurfaceFit::Fill))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt_fill.transparent = true;
    rt_fill.frame(0.0);
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_fill);
    let rgba_fill = tgt.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba_fill, 40, 4, 4), [0, 255, 0, 255], 2, "Fill top-left green");
    assert_rgba_near(pixel_at(&rgba_fill, 40, 20, 20), [0, 255, 0, 255], 2, "Fill center green");
    assert_rgba_near(pixel_at(&rgba_fill, 40, 36, 36), [0, 255, 0, 255], 2, "Fill bottom-right green");
}

#[test]
fn gpu_atlas_slot_edge_clamping_never_bleeds_adjacent_slots() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        red: Pixels,
        green: Pixels,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Place both 4x4 slots on the same atlas page right next to each other.
        el().size(64.0, 64.0)
            .child(el().absolute(0.0, 0.0).size(4.0, 4.0).pixels(&s.green))
            .child(
                el().absolute(8.0, 0.0)
                    .size(48.0, 64.0)
                    .shader(ElementShader::new(EDGE_CLAMP_WGSL).texture(&s.red)),
            )
    }

    let mut rt = Runtime::new(
        State {
            red: solid_pixels(4, 4, [255, 0, 0, 255]),
            green: solid_pixels(4, 4, [0, 255, 0, 255]),
        },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tgt = Offscreen::new(&gpu.device, 64, 64);

    rt.frame(0.0);
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt);
    let rgba = tgt.read(&gpu.device);

    // Top-left & bottom-right extreme edge samples stay pure red with zero green bleed.
    assert_rgba_near(pixel_at(&rgba, 64, 32, 8), [255, 0, 0, 255], 0, "top-left slot edge");
    assert_rgba_near(pixel_at(&rgba, 64, 32, 24), [255, 0, 0, 255], 0, "bottom-right slot edge");
    // Out-of-bounds UVs (< 0 or > 1) return transparent zero.
    assert_rgba_near(pixel_at(&rgba, 64, 32, 40), [0, 0, 0, 0], 0, "negative UV transparent");
    assert_rgba_near(pixel_at(&rgba, 64, 32, 56), [0, 0, 0, 0], 0, "overflow UV transparent");
}

#[test]
fn gpu_four_slots_empty_fallback_prepare_before_upload_and_single_tex_compat() {
    let Some(gpu) = Gpu::test_headless() else { return };

    // 1. All 4 slots bound simultaneously in quadrants.
    let p0 = solid_pixels(4, 4, [255, 0, 0, 255]);
    let p1 = solid_pixels(4, 4, [0, 255, 0, 255]);
    let p2 = solid_pixels(4, 4, [0, 0, 255, 255]);
    let p3 = solid_pixels(4, 4, [255, 255, 0, 255]);

    let mut rt_quad = Runtime::new(
        [p0.clone(), p1, p2, p3],
        |p: &[Pixels; 4], _| {
            el().size(32.0, 32.0).shader(
                ElementShader::new(FOUR_QUADRANTS_WGSL)
                    .texture(&p[0])
                    .texture(&p[1])
                    .texture(&p[2])
                    .texture(&p[3]),
            )
        },
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_quad.transparent = true;
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let tgt = Offscreen::new(&gpu.device, 32, 32);

    rt_quad.frame(0.0);
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_quad);
    let rgba = tgt.read(&gpu.device);
    assert_rgba_near(pixel_at(&rgba, 32, 8, 8), [255, 0, 0, 255], 2, "slot 0 red");
    assert_rgba_near(pixel_at(&rgba, 32, 24, 8), [0, 255, 0, 255], 2, "slot 1 green");
    assert_rgba_near(pixel_at(&rgba, 32, 8, 24), [0, 0, 255, 255], 2, "slot 2 blue");
    assert_rgba_near(pixel_at(&rgba, 32, 24, 24), [255, 255, 0, 255], 2, "slot 3 yellow");

    // 2. Empty Pixels fallback produces transparent zero cleanly.
    let mut rt_empty = Runtime::new(
        Pixels::new(),
        |p: &Pixels, _| el().size(32.0, 32.0).shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture(p)),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_empty.transparent = true;
    rt_empty.frame(0.0);
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_empty);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 16, 16), [0, 0, 0, 0], 0, "empty texture fallback");

    // 3. Reversed call order: prepare BEFORE upload_images still binds and renders accurately.
    let mut ren_rev = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ren_rev.set_sync_element_shaders(true);
    let mut rt_rev = Runtime::new(
        p0,
        |p: &Pixels, _| el().size(32.0, 32.0).shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture(p)),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_rev.transparent = true;
    rt_rev.frame(0.0);
    {
        let core = rt_rev.core_mut();
        ren_rev.set_element_shaders(core.element_shaders());
        ren_rev.prepare(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (32, 32));
        ren_rev.upload_images(&gpu.device, &gpu.queue, &mut core.images);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    ren_rev.draw(&mut encoder, &tgt.view, rt_rev.core().clear_color());
    tgt.copy(&mut encoder);
    let _submission = ren_rev.submit(&gpu.queue, encoder);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 16, 16), [255, 0, 0, 255], 2, "prepare-before-upload red");

    // 4. clear_images drops shader texture bindings cleanly and subsequent frame rebinds.
    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(ren_rev.clear_images());
        rt_rev.core_mut().images.invalidate();
        rt_rev.frame(0.0);
        ren_rev.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_rev);
        assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 16, 16), [255, 0, 0, 255], 2, "rebind after clear_images");
    }

    // 5. Existing single-texture shader keeps tex_bind_group == None (zero extra bind group).
    let mut ren_single = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt_single = Runtime::new(
        (),
        |_, _| el().size(32.0, 32.0).fill(Color::WHITE).shader(ElementShader::new(PASSTHROUGH_SRC_WGSL)),
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt_single.transparent = true;
    rt_single.frame(0.0);
    ren_single.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt_single);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 16, 16), [255, 255, 255, 255], 2, "single-tex white");
    let scratch = ren_single
        .layers_fx()
        .targets
        .iter()
        .flatten()
        .find_map(|t| t.shader.as_ref())
        .expect("single-tex scratch");
    assert!(scratch.tex_bind_group.is_none(), "single-texture shader must not allocate an extra bind group");
}

#[test]
fn reused_atlas_slot_is_not_uploaded_until_page_sync() {
    let mut atlas = crate::pixels::ImageAtlas::default();
    let mut pb = crate::render::layers::bindings::PageBindings::default();
    let keep = solid_pixels(4, 4, [255, 255, 255, 255]);
    let a = solid_pixels(4, 4, [0, 255, 0, 255]);

    // Frame 1: upload both slots onto page 0.
    let pk = atlas.place(&keep, [4.0, 4.0]).unwrap();
    let pa = atlas.place(&a, [4.0, 4.0]).unwrap();
    let tag_k = atlas.placed_version(&keep, &pk);
    let tag_a = atlas.placed_version(&a, &pa);
    atlas.end_frame();
    pb.sync_uploaded_image_slots(pa.page, &atlas);
    assert!(pb.is_image_slot_uploaded(pk.page, tag_k));
    assert!(pb.is_image_slot_uploaded(pa.page, tag_a));

    // Frame 2: evict `a` while `keep` keeps page 0 active on GPU.
    let _ = atlas.place(&keep, [4.0, 4.0]).unwrap();
    atlas.end_frame();
    drop(a);
    atlas.rest();

    // Frame 3: `b` reuses `a`'s exact freed atlas slot on page 0.
    let b = solid_pixels(4, 4, [0, 0, 255, 255]);
    let pb_slot = atlas.place(&b, [4.0, 4.0]).unwrap();
    assert_eq!(pb_slot.page, pa.page);
    assert_eq!(pb_slot.rect, pa.rect);
    let tag_b = atlas.placed_version(&b, &pb_slot);
    assert_ne!(tag_b, tag_a);

    // Before upload_images syncs page 0, the reused slot is NOT uploaded -> uniform stays zeroed.
    assert!(pb.is_image_slot_uploaded(pk.page, tag_k));
    assert!(
        !pb.is_image_slot_uploaded(pb_slot.page, tag_b),
        "reused atlas slot must remain unbound until upload_images writes it",
    );
    let mut tex = [ElementShaderTexture::default(); MAX_SHADER_TEXTURES];
    tex[0] = ElementShaderTexture {
        page: Some(pb_slot.page as u32),
        atlas_uv: pb_slot.rect.map(|v| v as f32),
        place_rect: [0.0, 0.0, 4.0, 4.0],
        size: [4.0, 4.0],
        flags: 0,
        content_tag: tag_b,
    };
    let draw = ElementShaderDraw::new(
        0, ShaderSpec::new(PASSTHROUGH_TEX0_WGSL), [4.0, 4.0], [0.0, 0.0, 4.0, 4.0], 1.0, 0.0, [[0.0; 4]; 16], 0,
    ).with_textures(tex);
    let mask_before = u8::from(pb.is_image_slot_uploaded(pb_slot.page, tag_b));
    assert_eq!(mask_before, 0);
    assert_eq!(
        UniformBlock::from_draw_with_bound(&draw, [0.0, 0.0, 4.0, 4.0], true, mask_before).tex[0],
        ShaderTexUniform::default(),
    );

    // Once upload_images syncs page 0, the reused slot binds and the evicted tag is gone.
    pb.sync_uploaded_image_slots(pb_slot.page, &atlas);
    assert!(pb.is_image_slot_uploaded(pb_slot.page, tag_b));
    assert!(!pb.is_image_slot_uploaded(pa.page, tag_a));
    let mask_after = u8::from(pb.is_image_slot_uploaded(pb_slot.page, tag_b));
    assert_eq!(mask_after, 1);
    assert_eq!(
        UniformBlock::from_draw_with_bound(&draw, [0.0, 0.0, 4.0, 4.0], true, mask_after).tex[0].atlas_uv,
        pb_slot.rect.map(|v| v as f32),
    );
}

#[test]
fn same_pixels_moving_x0_gen1_to_x4_gen9_on_same_page_has_distinct_upload_tag() {
    let mut atlas = crate::pixels::ImageAtlas::default();
    let mut pb = crate::render::layers::bindings::PageBindings::default();
    let px = solid_pixels(4, 4, [255, 0, 0, 255]);
    let (keep, keep2, occupier) = (
        solid_pixels(4, 4, [0, 255, 0, 255]),
        solid_pixels(4, 4, [0, 0, 255, 255]),
        solid_pixels(4, 4, [255, 255, 0, 255]),
    );
    let p1 = atlas.place(&px, [4.0, 4.0]).unwrap();
    assert_eq!((p1.rect, px.signature().1), ([0, 0, 4, 4], 1));
    let tag1 = atlas.placed_version(&px, &p1);
    atlas.end_frame();
    pb.sync_uploaded_image_slots(p1.page, &atlas);
    let _ = (atlas.place(&keep, [4.0, 4.0]).unwrap(), atlas.place(&keep2, [4.0, 4.0]).unwrap());
    atlas.end_frame();
    atlas.rest();
    let _ = (atlas.place(&occupier, [4.0, 4.0]).unwrap(), atlas.place(&keep2, [4.0, 4.0]).unwrap());
    atlas.end_frame();
    atlas.rest();
    for i in 0..8u8 { px.set(4, 4, [i, 0, 0, 255].repeat(16)); }
    let p2 = atlas.place(&px, [4.0, 4.0]).unwrap();
    assert_eq!((p2.page, p2.rect, px.signature().1), (p1.page, [4, 0, 4, 4], 9));
    let tag2 = atlas.placed_version(&px, &p2);
    assert_ne!(tag2, tag1, "lossless upload_rev must not collide across (x=0,gen=1)->(x=4,gen=9)");
    assert!(!pb.is_image_slot_uploaded(p2.page, tag2));
    pb.sync_uploaded_image_slots(p2.page, &atlas);
    assert!(pb.is_image_slot_uploaded(p2.page, tag2) && !pb.is_image_slot_uploaded(p1.page, tag1));
}

#[test]
fn gpu_reused_atlas_slot_is_transparent_until_uploaded() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        keep: Pixels,
        slot: Option<Pixels>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .size(32.0, 32.0)
            .child(el().absolute(0.0, 0.0).size(4.0, 4.0).pixels(&s.keep));
        if let Some(px) = &s.slot {
            root = root.child(
                el().absolute(8.0, 0.0)
                    .size(24.0, 32.0)
                    .shader(ElementShader::new(PASSTHROUGH_TEX0_WGSL).texture(px)),
            );
        }
        root
    }

    let green = solid_pixels(4, 4, [0, 255, 0, 255]);
    let blue = solid_pixels(4, 4, [0, 0, 255, 255]);
    let mut rt = Runtime::new(
        State { keep: solid_pixels(4, 4, [255, 255, 255, 255]), slot: Some(green) },
        view,
        (32.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.transparent = true;
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    ren.set_sync_element_shaders(true);
    let tgt = Offscreen::new(&gpu.device, 32, 32);

    // Frame 1: upload `keep` and `green` onto page 0 and verify green renders.
    rt.frame(0.0);
    let d_green = rt.core().element_shaders()[0].textures[0];
    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &tgt, &mut rt);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 20, 16), [0, 255, 0, 255], 2, "initial green");

    // Frame 2: drop `green` (settling immediately so it does not linger in an exit fade) and
    // rest the atlas while `keep` keeps page 0 alive on GPU.
    rt.state.slot = None;
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.core_mut().images.rest();
    if let Some(serial) = rt.core_mut().images.seal_page_free_serial(0) {
        rt.core_mut().images.advance_page_retired_serial(0, serial);
    }

    // Frame 3: place `blue` (settling enter fade) reusing `green`'s freed atlas slot on page 0.
    rt.state.slot = Some(blue);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let d_blue = rt.core().element_shaders()[0].textures[0];
    assert_eq!(d_blue.page, d_green.page, "blue reuses page 0");
    assert_eq!(d_blue.atlas_uv, d_green.atlas_uv, "blue reuses green's freed atlas slot");
    assert_ne!(d_blue.content_tag, d_green.content_tag);

    // Prepare and draw BEFORE upload_images: page 0 exists on GPU, but `blue`'s slot is not
    // uploaded yet, so rune_tex0 must return transparent zero instead of stale green.
    {
        let core = rt.core_mut();
        ren.set_element_shaders(core.element_shaders());
        ren.prepare(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (32, 32));
    }
    let scratch_before = ren.layers_fx().targets.iter().flatten().find_map(|t| t.shader.as_ref()).expect("scratch before");
    assert!(scratch_before.tex_bind_group.is_none(), "unuploaded reused slot must not bind page 0 yet");
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    ren.draw(&mut encoder, &tgt.view, rt.core().clear_color());
    tgt.copy(&mut encoder);
    let _sub = ren.submit(&gpu.queue, encoder);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 20, 16), [0, 0, 0, 0], 0, "unuploaded reused slot -> transparent");

    // Once upload_images uploads the slot, sync_image_bindings binds it and blue renders.
    {
        let core = rt.core_mut();
        ren.upload_images(&gpu.device, &gpu.queue, &mut core.images);
    }
    let scratch_after = ren.layers_fx().targets.iter().flatten().find_map(|t| t.shader.as_ref()).expect("scratch after");
    assert!(scratch_after.tex_bind_group.is_some(), "uploaded reused slot must bind page 0");
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    ren.draw(&mut encoder, &tgt.view, rt.core().clear_color());
    tgt.copy(&mut encoder);
    let _sub = ren.submit(&gpu.queue, encoder);
    assert_rgba_near(pixel_at(&tgt.read(&gpu.device), 32, 20, 16), [0, 0, 255, 255], 2, "reused slot renders blue");
}
