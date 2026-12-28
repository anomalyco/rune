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
        (frames, renderer.layer_encode_passes(), renderer.layer_stats().extra_passes)
    });

    assert_eq!(shots[0].1, 0, "standalone full-window shader must skip offscreen layer passes");
    assert_eq!(shots[0].2, 0, "standalone full-window shader must report zero extra passes");
    assert!(shots[1].1 > 0, "shader naming t_src must keep the layered path");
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
        let frame0 = target.read(&gpu.device);

        // Drop opacity below 1.0 and settle the default opacity spring immediately.
        rt.state.opacity = 0.5;
        rt.invalidate();
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let passes1 = renderer.layer_encode_passes();
        let frame1 = target.read(&gpu.device);
        (passes0, frame0, passes1, frame1)
    };

    let (direct_p0, direct_f0, direct_p1, direct_f1) = run(STANDALONE_WGSL);
    let (layered_p0, _layered_f0, _layered_p1, layered_f1) = run(LAYERED_WGSL);

    // Frame 0: eligible for in-place drawing, so the backing layer target stays undrawn.
    assert_eq!(direct_p0, 0, "frame 0 must draw in place");
    assert!(layered_p0 > 0, "reference shader must use the layered path");
    // Frame 1: opacity < 1.0 must encode the offscreen layer instead of reusing the undrawn target.
    assert!(direct_p1 > 0, "opacity < 1 must fall back to layer encode");
    assert_ne!(direct_f0, direct_f1, "opacity change must alter rendered pixels");

    let worst = max_channel_diff(&direct_f1, &layered_f1);
    assert!(worst <= 1, "fallback frame differed from layered reference by {worst}");
}
