//! CPU-vs-GPU conformance tests for `rune_cpu_boot::Scene::software_effects(true)` against
//! `Renderer` (Metal on macOS, DX12 on Windows, Vulkan on Linux; skipped cleanly when no GPU is
//! available via `Gpu::test_headless`).

use std::f32::consts::FRAC_PI_4;

use bytemuck::Zeroable;
use rune::render::{
    Gpu, Instance, KIND_BACKDROP_BLUR, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT,
    OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, cpu_boot,
};
use rune::{BlendMode, Env, Runtime, el};

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn render_gpu_rgba(
    gpu: &Gpu,
    rt: &mut Runtime<()>,
    instances: &[Instance],
    size: (u32, u32),
    clear: [f32; 4],
    srgb_blend: bool,
) -> Vec<u8> {
    let format = if srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(srgb_blend);
    renderer.set_dither(false);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, instances, size);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &target.view, clear);
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

fn render_cpu_rgba(
    rt: &Runtime<()>,
    instances: &[Instance],
    size: (u32, u32),
    clear: [f32; 4],
    srgb_blend: bool,
) -> Vec<u8> {
    let scene = cpu_boot::Scene::new(instances, &rt.text.atlas, &rt.images, size, clear)
        .srgb_blend(srgb_blend)
        .dither(false)
        .software_effects(true);
    assert_eq!(scene.needs_gpu(), None);
    let mut bgra = vec![0u8; (size.0 * size.1 * 4) as usize];
    cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut bgra, size.0, size.1), 1)
        .expect("cpu_boot software_effects paint");
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    bgra
}

fn diff_stats(a: &[u8], b: &[u8]) -> (u8, f64) {
    assert_eq!(a.len(), b.len());
    let mut max_d = 0u8;
    let mut sum = 0u64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let d = x.abs_diff(y);
        max_d = max_d.max(d);
        sum += u64::from(d);
    }
    (max_d, sum as f64 / a.len().max(1) as f64)
}

#[test]
fn cpu_software_effects_match_gpu_renderer() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (64u32, 64u32);
    let mut rt = Runtime::new((), |_, _| el(), (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Linear-light blending (Bgra8UnormSrgb / Rgba8UnormSrgb).
    let linear_insts = [
        rect([0.0, 0.0, 64.0, 64.0], [0.1, 0.2, 0.4, 1.0]),
        rect([8.0, 8.0, 48.0, 48.0], [0.4, 0.15, 0.05, 0.5]),
        Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.6, ..Default::default() }),
        rect([16.0, 16.0, 32.0, 32.0], [0.0, 0.8, 0.2, 1.0]),
        Instance::end_layer(),
    ];
    let gpu_lin = render_gpu_rgba(&gpu, &mut rt, &linear_insts, size, [0.0, 0.0, 0.0, 1.0], false);
    let cpu_lin = render_cpu_rgba(&rt, &linear_insts, size, [0.0, 0.0, 0.0, 1.0], false);
    let (max_d, mean_d) = diff_stats(&cpu_lin, &gpu_lin);
    assert!(max_d <= 2, "linear blend max_d={max_d} mean_d={mean_d:.3}");

    // 2. Non-90° rotation, 2x3 affine, and 3x3 perspective layers.
    let bar = [16.0, 26.0, 32.0, 12.0];
    let rot_insts = [
        Instance::begin_layer(bar, NO_CLIP, LayerSpec::default()).turned(FRAC_PI_4, [32.0, 32.0]),
        rect(bar, [0.9, 0.2, 0.1, 1.0]),
        Instance::end_layer(),
    ];
    let (max_d, mean_d) = diff_stats(
        &render_cpu_rgba(&rt, &rot_insts, size, [0.0, 0.0, 0.0, 1.0], true),
        &render_gpu_rgba(&gpu, &mut rt, &rot_insts, size, [0.0, 0.0, 0.0, 1.0], true),
    );
    assert!(mean_d < 1.5 && max_d <= 8, "rotate 45° max_d={max_d} mean_d={mean_d:.3}");

    let aff_insts = [
        Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec::default())
            .affine([1.5, 0.25, -0.1, 1.25, 16.0, 18.0]),
        rect([0.0, 0.0, 16.0, 16.0], [0.2, 0.8, 0.3, 1.0]),
        Instance::end_layer(),
    ];
    let (max_d, mean_d) = diff_stats(
        &render_cpu_rgba(&rt, &aff_insts, size, [0.0, 0.0, 0.0, 1.0], true),
        &render_gpu_rgba(&gpu, &mut rt, &aff_insts, size, [0.0, 0.0, 0.0, 1.0], true),
    );
    assert!(mean_d < 1.5 && max_d <= 8, "affine max_d={max_d} mean_d={mean_d:.3}");

    let persp_insts = [
        Instance::begin_layer([0.0, 0.0, 20.0, 20.0], NO_CLIP, LayerSpec::default())
            .perspective([1.0, 0.0, 18.0, 0.0, 1.0, 18.0, 0.004, 0.002, 1.0]),
        rect([0.0, 0.0, 20.0, 20.0], [0.1, 0.4, 0.9, 1.0]),
        Instance::end_layer(),
    ];
    let (max_d, mean_d) = diff_stats(
        &render_cpu_rgba(&rt, &persp_insts, size, [0.0, 0.0, 0.0, 1.0], true),
        &render_gpu_rgba(&gpu, &mut rt, &persp_insts, size, [0.0, 0.0, 0.0, 1.0], true),
    );
    assert!(mean_d < 1.5 && max_d <= 8, "perspective max_d={max_d} mean_d={mean_d:.3}");

    // 3. LayerBlur.
    let blur_insts = [
        Instance::begin_layer([20.0, 20.0, 24.0, 24.0], NO_CLIP, LayerSpec { blur: 3.0, ..Default::default() }),
        rect([20.0, 20.0, 24.0, 24.0], [1.0, 0.6, 0.2, 1.0]),
        Instance::end_layer(),
    ];
    let (max_d, mean_d) = diff_stats(
        &render_cpu_rgba(&rt, &blur_insts, size, [0.0, 0.0, 0.0, 1.0], true),
        &render_gpu_rgba(&gpu, &mut rt, &blur_insts, size, [0.0, 0.0, 0.0, 1.0], true),
    );
    assert!(mean_d < 3.0 && max_d <= 16, "layer blur max_d={max_d} mean_d={mean_d:.3}");

    // 4. Nested BackdropBlur inside an isolated layer.
    let nested_bd = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() }),
        rect([0.0, 0.0, 32.0, 64.0], [1.0, 0.0, 0.0, 1.0]),
        rect([32.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0]),
        Instance {
            rect: [16.0, 16.0, 32.0, 32.0],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        Instance::end_layer(),
    ];
    let (max_d, mean_d) = diff_stats(
        &render_cpu_rgba(&rt, &nested_bd, size, [0.0, 0.0, 0.0, 1.0], true),
        &render_gpu_rgba(&gpu, &mut rt, &nested_bd, size, [0.0, 0.0, 0.0, 1.0], true),
    );
    assert!(mean_d < 3.0 && max_d <= 16, "nested backdrop blur max_d={max_d} mean_d={mean_d:.3}");

    // 5. All 29 BlendModes over an opaque backdrop (where fixed-function and Skia-exact
    // Multiply/Darken/Lighten coincide; translucent Skia-exact math is verified in rune-cpu-boot).
    let (bw, bh) = (16u32, 16u32);
    for mode in BlendMode::ALL {
        let insts = [
            rect([0.0, 0.0, 16.0, 16.0], [0.4, 0.6, 0.2, 1.0]),
            Instance::begin_layer([0.0, 0.0, 16.0, 16.0], NO_CLIP, LayerSpec::default())
                .with_blend_mode(mode),
            rect([0.0, 0.0, 16.0, 16.0], [0.7, 0.3, 0.5, 1.0]),
            Instance::end_layer(),
        ];
        let cpu = render_cpu_rgba(&rt, &insts, (bw, bh), [0.0; 4], true);
        let gpu_px = render_gpu_rgba(&gpu, &mut rt, &insts, (bw, bh), [0.0; 4], true);
        let at = ((8 * bw + 8) * 4) as usize;
        let (max_d, _) = diff_stats(&cpu[at..at + 4], &gpu_px[at..at + 4]);
        assert!(
            max_d <= 2,
            "blend {mode:?}: cpu={:?} gpu={:?}",
            &cpu[at..at + 4],
            &gpu_px[at..at + 4]
        );
    }
}
