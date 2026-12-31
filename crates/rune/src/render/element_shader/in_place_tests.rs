//! GPU parity tests for drawing full-window standalone `El::shader` layers straight into the frame.

use crate::color::srgb_decode;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{Color, Cx, El, ElementShader, Env, Live, Runtime, el};

const STANDALONE_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let cell = floor(in.uv * u_rune.size / 2.0);
    let stripe = fract((cell.x + cell.y) * 0.5) * 2.0;
    return rune_from_srgb(vec4<f32>(in.uv.x, stripe, rune_param(0u), 0.25 + 0.75 * in.uv.y));
}
"#;

const LAYERED_WGSL: &str = r#"
// t_src forces the conservative layered route for pixel-parity comparison.
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let cell = floor(in.uv * u_rune.size / 2.0);
    let stripe = fract((cell.x + cell.y) * 0.5) * 2.0;
    return rune_from_srgb(vec4<f32>(in.uv.x, stripe, rune_param(0u), 0.25 + 0.75 * in.uv.y));
}
"#;

fn srgb_color(r: f32, g: f32, b: f32) -> Color {
    Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a: 1.0 }
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

#[test]
fn gpu_full_window_standalone_shader_draws_in_place_and_matches_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        source: &'static str,
        blue: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(48.0, 48.0)
            .fill(srgb_color(0.2, 0.4, 0.6))
            .child(
                el().absolute(0.0, 0.0)
                    .size(48.0, 48.0)
                    .fill(Color::WHITE)
                    .shader(ElementShader::new(s.source).live_f32(&s.blue)),
            )
            .child(
                el().absolute(8.0, 8.0)
                    .size(12.0, 12.0)
                    .radius(4.0)
                    .fill(srgb_color(1.0, 0.0, 0.0)),
            )
    }

    let shots = [STANDALONE_WGSL, LAYERED_WGSL].map(|source| {
        let mut rt = Runtime::new(
            State { source, blue: Live::new(0.1) },
            view,
            (48.0, 48.0),
            Env::new(true, 1.0),
        );
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, 48, 48);
        let mut frames = Vec::new();
        for (n, blue) in [0.1_f32, 0.9, 0.9].into_iter().enumerate() {
            rt.state.blue.set(blue);
            rt.frame(n as f64 / 60.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            frames.push(target.read(&gpu.device));
        }
        let stats = renderer.layer_stats();
        (frames, renderer.layer_encode_passes(), stats.extra_passes, stats.bytes)
    });

    assert_eq!(shots[0].1, 0, "standalone full-window shader must skip offscreen layer passes");
    assert_eq!(shots[0].2, 0, "standalone full-window shader must report zero extra passes");
    assert!(
        shots[0].3 <= 16,
        "in-place shader must use 1x1 stand-in textures, got {} bytes",
        shots[0].3
    );
    assert!(shots[1].1 > 0, "shader naming t_src must keep the layered path");
    assert!(
        shots[1].3 >= 48 * 48 * 4 * 2,
        "layered shader should allocate full-size target and scratch, got {} bytes",
        shots[1].3
    );
    for (n, (direct, layered)) in shots[0].0.iter().zip(&shots[1].0).enumerate() {
        let worst = max_channel_diff(direct, layered);
        assert!(worst <= 1, "frame {n}: direct vs layered differed by {worst}");
    }
    assert_ne!(shots[0].0[0], shots[0].0[1], "live uniform update must change rendered pixels");
}

#[test]
fn gpu_in_place_shader_reencodes_when_leaving_fast_path() {
    let Some(gpu) = Gpu::test_headless() else { return };
    struct State {
        source: &'static str,
        opacity: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(32.0, 32.0)
            .fill(srgb_color(0.1, 0.3, 0.5))
            .child(
                el().absolute(0.0, 0.0)
                    .size(32.0, 32.0)
                    .opacity(s.opacity)
                    .fill(Color::WHITE)
                    .shader(ElementShader::new(s.source).uniform_f32(0.7)),
            )
    }

    let run = |source: &'static str| {
        let mut rt = Runtime::new(
            State { source, opacity: 1.0 },
            view,
            (32.0, 32.0),
            Env::new(true, 1.0),
        );
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, 32, 32);

        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let passes0 = renderer.layer_encode_passes();
        let bytes0 = renderer.layer_stats().bytes;
        let frame0 = target.read(&gpu.device);

        // Drop opacity below 1.0 and settle the default opacity spring immediately.
        rt.state.opacity = 0.5;
        rt.invalidate();
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let passes1 = renderer.layer_encode_passes();
        let bytes1 = renderer.layer_stats().bytes;
        let frame1 = target.read(&gpu.device);
        (passes0, bytes0, frame0, passes1, bytes1, frame1)
    };

    let (direct_p0, direct_b0, direct_f0, direct_p1, direct_b1, direct_f1) = run(STANDALONE_WGSL);
    let (layered_p0, _layered_b0, _layered_f0, _layered_p1, _layered_b1, layered_f1) =
        run(LAYERED_WGSL);

    // Frame 0: eligible for in-place drawing, so the backing layer target is a 1x1 stand-in.
    assert_eq!(direct_p0, 0, "frame 0 must draw in place");
    assert!(direct_b0 <= 16, "frame 0 must allocate 1x1 stand-ins, got {direct_b0} bytes");
    assert!(layered_p0 > 0, "reference shader must use the layered path");
    // Frame 1: opacity < 1.0 must upgrade the stand-in to full-size and encode the offscreen layer.
    assert!(direct_p1 > 0, "opacity < 1 must fall back to layer encode");
    assert!(
        direct_b1 >= 32 * 32 * 4 * 2,
        "frame 1 must upgrade stand-in to full-size textures, got {direct_b1} bytes"
    );
    assert_ne!(direct_f0, direct_f1, "opacity change must alter rendered pixels");

    let worst = max_channel_diff(&direct_f1, &layered_f1);
    assert!(worst <= 1, "fallback frame differed from layered reference by {worst}");
}

#[test]
fn gpu_in_place_shader_skips_occluded_rows_and_matches_layer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    #[derive(Clone, Copy)]
    enum Cover {
        TopAndBottom,
        Full,
        None,
        RoundedFull,
        TranslucentFull,
    }
    struct State {
        source: &'static str,
        cover: Cover,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let root = el()
            .size(48.0, 48.0)
            .fill(srgb_color(0.15, 0.25, 0.35))
            .child(
                el().absolute(0.0, 0.0)
                    .size(48.0, 48.0)
                    .fill(Color::WHITE)
                    .shader(ElementShader::new(s.source).uniform_f32(0.6)),
            );
        match s.cover {
            Cover::TopAndBottom => root
                .child(el().absolute(0.0, 0.0).size(48.0, 16.0).fill(srgb_color(0.8, 0.1, 0.1)))
                .child(el().absolute(0.0, 32.0).size(48.0, 16.0).fill(srgb_color(0.1, 0.8, 0.2))),
            Cover::Full => {
                root.child(el().absolute(0.0, 0.0).size(48.0, 48.0).fill(srgb_color(0.2, 0.2, 0.9)))
            }
            Cover::None => root,
            Cover::RoundedFull => root.child(
                el().absolute(0.0, 0.0)
                    .size(48.0, 48.0)
                    .radius(12.0)
                    .fill(srgb_color(0.9, 0.5, 0.1)),
            ),
            Cover::TranslucentFull => root.child(
                el().absolute(0.0, 0.0)
                    .size(48.0, 48.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.9, a: 0.5 }),
            ),
        }
    }

    let cases = [
        Cover::TopAndBottom,
        Cover::Full,
        Cover::None,
        Cover::RoundedFull,
        Cover::TranslucentFull,
    ];
    let run = |source: &'static str| {
        let mut rt = Runtime::new(
            State { source, cover: cases[0] },
            view,
            (48.0, 48.0),
            Env::new(true, 1.0),
        );
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, 48, 48);
        let mut out = Vec::new();
        for (n, cover) in cases.into_iter().enumerate() {
            rt.state.cover = cover;
            rt.invalidate();
            rt.frame(n as f64 / 60.0);
            renderer.reset_frame_draw_stats();
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            let stats = renderer.take_frame_draw_stats();
            out.push((target.read(&gpu.device), stats.draw_calls));
        }
        (out, renderer.layer_encode_passes())
    };

    let (direct, direct_passes) = run(STANDALONE_WGSL);
    let (layered, _layered_passes) = run(LAYERED_WGSL);
    assert_eq!(direct_passes, 0, "all frames must remain on the in-place path");
    for (n, ((df, _), (lf, _))) in direct.iter().zip(&layered).enumerate() {
        let worst = max_channel_diff(df, lf);
        assert!(worst <= 1, "case {n}: direct vs layered differed by {worst}");
    }
    // Fully covered frame skips the shader draw altogether, whereas the translucent full cover
    // keeps the shader draw (same primitive count, one extra draw call for the shader).
    assert!(
        direct[1].1 < direct[4].1,
        "fully occluded shader must skip its draw (full={}, translucent={})",
        direct[1].1,
        direct[4].1
    );
}

#[test]
fn gpu_partial_empty_standalone_shader_uses_1x1_input_and_upgrades() {
    let Some(gpu) = Gpu::test_headless() else { return };
    const CHECK_DIM_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let dim = textureDimensions(t_src);
    let _src = rune_sample(in.uv);
    if dim.x >= 48u && dim.y >= 48u {
        return rune_from_srgb(vec4<f32>(0.0, 1.0, 0.0, 1.0));
    }
    return rune_from_srgb(vec4<f32>(1.0, 0.0, 0.0, 1.0));
}
"#;
    struct State {
        source: &'static str,
        with_child: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut shaded = el()
            .absolute(8.0, 8.0)
            .size(48.0, 48.0)
            .shader(ElementShader::new(s.source).uniform_f32(0.4));
        if s.with_child {
            shaded = shaded.child(el().size(16.0, 16.0).fill(Color::WHITE));
        }
        el().size(64.0, 64.0).fill(srgb_color(0.1, 0.2, 0.3)).child(shaded)
    }

    // Reference: identical shader mentioning `t_src` in a comment keeps a full-size input texture.
    let mut ref_rt = Runtime::new(
        State { source: LAYERED_WGSL, with_child: false },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let ref_target = Offscreen::new(&gpu.device, 64, 64);
    ref_rt.frame(0.0);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
    let ref_bytes = ref_renderer.layer_stats().bytes;
    let ref_pixels = ref_target.read(&gpu.device);
    assert!(
        ref_bytes >= 48 * 48 * 4 * 2,
        "reference shader should allocate full-size target and input, got {ref_bytes} bytes"
    );

    // Empty standalone partial-window shader backs its input with a 1x1 stand-in and matches pixels.
    let mut rt = Runtime::new(
        State { source: STANDALONE_WGSL, with_child: false },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 64, 64);
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let empty_bytes = renderer.layer_stats().bytes;
    let empty_pixels = target.read(&gpu.device);
    assert!(
        empty_bytes <= ref_bytes / 2 + 16,
        "empty standalone shader should use a 1x1 input (empty={empty_bytes}, ref={ref_bytes})"
    );
    assert_eq!(
        max_channel_diff(&empty_pixels, &ref_pixels),
        0,
        "1x1 input stand-in must match full-size input output byte for byte"
    );

    // Adding a child upgrades the scratch input to full size.
    rt.state.with_child = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let child_bytes = renderer.layer_stats().bytes;
    assert_eq!(
        child_bytes, ref_bytes,
        "adding a child must upgrade the shader input to full size"
    );

    // Swapping an empty standalone shader for one that reads `t_src` upgrades the input and
    // preserves `textureDimensions(t_src)`.
    let mut swap_rt = Runtime::new(
        State { source: STANDALONE_WGSL, with_child: false },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut swap_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    swap_rt.frame(0.0);
    swap_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut swap_rt);
    assert!(swap_renderer.layer_stats().bytes <= ref_bytes / 2 + 16);

    swap_rt.state.source = CHECK_DIM_WGSL;
    swap_rt.invalidate();
    swap_rt.frame(1.0 / 60.0);
    swap_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut swap_rt);
    assert_eq!(
        swap_renderer.layer_stats().bytes,
        ref_bytes,
        "swapping to a shader that reads t_src must upgrade the shader input to full size"
    );
    let dim_pixels = target.read(&gpu.device);
    let px = (32 * 64 + 32) * 4;
    assert!(
        dim_pixels[px + 1] > 200 && dim_pixels[px] < 20 && dim_pixels[px + 2] < 20,
        "expected green pixel from full-size textureDimensions(t_src), got {:?}",
        &dim_pixels[px..px + 4]
    );
}
