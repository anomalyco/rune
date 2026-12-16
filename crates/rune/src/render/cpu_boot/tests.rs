use super::bin::{Bins, Show};
use super::{CpuPainter, Pixels, Scene, Target, drift, paint};
use crate::color::Color;
use crate::pixels::ImageAtlas;
use crate::render::{
    Gpu, Instance, KIND_BACKDROP_BLUR, KIND_RECT, LayerSpec, MAX_BACKDROP_BLURS, NO_CLIP, Offscreen,
    Renderer, pack_clip_radii, pack_fade,
};
use crate::text::Atlas;

fn rect(bounds: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: bounds,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

fn render_gpu_bgra(gpu: &Gpu, instances: &[Instance], size: (u32, u32), clear: [f32; 4]) -> Vec<u8> {
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    let mut atlas = Atlas::new();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, instances, size);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

#[test]
fn many_backdrop_blurs_match_gpu() {
    let (w, h) = (256u32, 64u32);
    let clear = Color { r: 0.05, g: 0.08, b: 0.12, a: 1.0 }.premul_srgb(1.0);
    let mut instances = Vec::new();
    // High-contrast vertical stripes so blurring vs not blurring produces a clear pixel delta.
    for x in (0..w).step_by(8) {
        let color = if (x / 8) % 2 == 0 {
            Color { r: 0.9, g: 0.15, b: 0.1, a: 1.0 }.premul_srgb(1.0)
        } else {
            Color { r: 0.1, g: 0.85, b: 0.25, a: 1.0 }.premul_srgb(1.0)
        };
        instances.push(rect([x as f32, 0.0, 8.0, h as f32], color, NO_CLIP));
    }
    // Emit more than MAX_BACKDROP_BLURS backdrop blurs; both CPU boot and GPU blur every one.
    let count = MAX_BACKDROP_BLURS + 2;
    for k in 0..count {
        let x = 4.0 + k as f32 * 40.0;
        instances.push(Instance {
            rect: [x, 8.0, 32.0, 48.0],
            radii: [4.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }

    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let bins = Bins::of(&scene);
    assert_eq!(bins.blurs.len(), count, "CPU boot must blur every backdrop blur record");

    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut cpu_px, w, h), 1).expect("CPU paints backdrop blurs");
    let gpu_px = render_gpu_bgra(&gpu, &instances, (w, h), clear);
    let d = drift(
        Pixels::bgra(&cpu_px, w, h, w as usize * 4),
        Pixels::bgra(&gpu_px, w, h, w as usize * 4),
    );
    assert_eq!(d.over_two, 0, "CPU and GPU backdrop blur frames drifted: {d:?}");
}

#[test]
fn translucent_backdrop_blur_matches_gpu() {
    let (w, h) = (160u32, 80u32);
    let alpha = 0.82f32;
    let clear = [0.0; 4];
    let mut instances = Vec::new();
    for x in (0..w).step_by(4) {
        let color = if (x / 4) % 2 == 0 {
            Color { r: 0.0, g: 0.0, b: 0.0, a: alpha }.premul_srgb(1.0)
        } else {
            Color { r: 1.0, g: 1.0, b: 1.0, a: alpha }.premul_srgb(1.0)
        };
        instances.push(rect([x as f32, 0.0, 4.0, h as f32], color, NO_CLIP));
    }
    instances.push(Instance {
        rect: [24.0, 16.0, 112.0, 48.0],
        radii: [12.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..rect([0.0; 4], [0.0; 4], NO_CLIP)
    });
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::backdrop_blur::register_backdrop_blur();
    let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut cpu_px, w, h), 1).expect("CPU paints translucent backdrop blur");
    let gpu_px = render_gpu_bgra(&gpu, &instances, (w, h), clear);
    let d = drift(
        Pixels::bgra(&cpu_px, w, h, w as usize * 4),
        Pixels::bgra(&gpu_px, w, h, w as usize * 4),
    );
    assert!(d.max <= 2, "CPU and GPU translucent backdrop blur drifted: {d:?} (worst: {:?})",
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                let m = (0..4).map(|c| cpu_px[i + c].abs_diff(gpu_px[i + c])).max().unwrap();
                (m, x, y, &cpu_px[i..i + 4], &gpu_px[i..i + 4])
            })
            .max_by_key(|t| t.0));
    let expected_a = (alpha * 255.0).round() as i32;
    let (mut min_r, mut max_r) = (255u8, 0u8);
    for x in 44..116 {
        let i = ((40 * w + x) * 4) as usize;
        min_r = min_r.min(cpu_px[i + 2]);
        max_r = max_r.max(cpu_px[i + 2]);
        assert!((cpu_px[i + 3] as i32 - expected_a).abs() <= 2, "CPU alpha drifted at {x}: {}", cpu_px[i + 3]);
    }
    assert!(max_r - min_r <= 3, "CPU translucent backdrop blur leaked stripes: spread={}", max_r - min_r);
}

#[test]
fn scissor_clipped_layer_flattens_and_matches_gpu() {
    let (w, h) = (128u32, 64u32);
    let clear = Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 }.premul_srgb(1.0);
    let atlas = Atlas::new();
    let images = ImageAtlas::default();

    // 1. Planning rules match GPU `layers/plan.rs` `is_scissor_clip`:
    //    - integer-aligned square clip with zero fade flattens (`Show::Flat`)
    //    - fractional clip isolates (`Show::Render`)
    //    - soft-faded or rounded clip isolates (`Show::Render`)
    let child = rect([0.0, 0.0, 128.0, 64.0], Color { r: 0.8, g: 0.25, b: 0.15, a: 1.0 }.premul_srgb(1.0), NO_CLIP);
    let int_clip = [16.0, 16.0, 80.0, 48.0];
    let mut soft_layer = Instance::begin_layer([0.0, 0.0, 128.0, 64.0], int_clip, LayerSpec::default());
    soft_layer.fade = pack_fade([8.0, 0.0, 0.0, 0.0], int_clip, int_clip);
    let mut rounded_layer = Instance::begin_layer([0.0, 0.0, 128.0, 64.0], int_clip, LayerSpec::default());
    rounded_layer.fade[3] = pack_clip_radii(int_clip, [6.0; 4]);
    let plan_instances = [
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], int_clip, LayerSpec::default()),
        child,
        Instance::end_layer(),
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [16.5, 16.0, 80.0, 48.0], LayerSpec::default()),
        child,
        Instance::end_layer(),
        soft_layer,
        child,
        Instance::end_layer(),
        rounded_layer,
        child,
        Instance::end_layer(),
    ];
    let plan_scene = Scene::new(&plan_instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let plan_bins = Bins::of(&plan_scene);
    assert_eq!(plan_bins.layers[0].show, Show::Flat, "integer square clip with no fade must flatten");
    assert_eq!(plan_bins.layers[1].show, Show::Render, "fractional clip must isolate");
    assert_eq!(plan_bins.layers[2].show, Show::Render, "soft-faded clip must isolate");
    assert_eq!(plan_bins.layers[3].show, Show::Render, "rounded clip must isolate");

    // 2. Flattened scissor-clipped layers (including nested) clip children accurately and match GPU.
    let instances = [
        // Outer scissor-clipped flat layer: [16, 16, 80, 48]
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [16.0, 16.0, 80.0, 48.0], LayerSpec::default()),
        // Unclipped child larger than the layer's clip: must stay strictly inside [16, 16, 80, 48].
        rect([0.0, 0.0, 128.0, 64.0], Color { r: 0.75, g: 0.2, b: 0.15, a: 0.8 }.premul_srgb(1.0), NO_CLIP),
        // Nested scissor-clipped flat layer: [32, 8, 96, 40] -> effective intersection [32, 16, 80, 40].
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [32.0, 8.0, 96.0, 40.0], LayerSpec::default()),
        rect([0.0, 0.0, 128.0, 64.0], Color { r: 0.15, g: 0.7, b: 0.9, a: 0.65 }.premul_srgb(1.0), NO_CLIP),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::layers::register_layer_effects();
    let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut cpu_px, w, h), 1).expect("CPU paints flat scissor layers");
    let gpu_px = render_gpu_bgra(&gpu, &instances, (w, h), clear);
    let d = drift(
        Pixels::bgra(&cpu_px, w, h, w as usize * 4),
        Pixels::bgra(&gpu_px, w, h, w as usize * 4),
    );
    assert_eq!(d.over_two, 0, "CPU and GPU scissor-clipped flat layers drifted: {d:?}");
    // Pixel (4, 4) is outside the outer scissor: must keep the clear colour.
    let at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let bg_px = at(&cpu_px, 4, 4);
    assert_eq!(bg_px, at(&gpu_px, 4, 4));
    // Pixel (85, 30) is outside outer [16..80] even though inside nested [32..96]: must be clear.
    assert_eq!(at(&cpu_px, 85, 30), bg_px, "outer scissor must clip nested flat layer");
    // Pixel (40, 24) is inside both clips: must differ from clear.
    assert_ne!(at(&cpu_px, 40, 24), bg_px);

    // 3. Incremental `CpuPainter` repaints tiles when a flattened layer's scissor shrinks even if
    //    the child instance itself didn't change.
    let mut painter = CpuPainter::new(1);
    let mut retained = vec![0u8; (w * h * 4) as usize];
    let frame1 = [
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [16.0, 16.0, 80.0, 48.0], LayerSpec::default()),
        child,
        Instance::end_layer(),
    ];
    let frame2 = [
        Instance::begin_layer([0.0, 0.0, 128.0, 64.0], [16.0, 16.0, 48.0, 48.0], LayerSpec::default()),
        child,
        Instance::end_layer(),
    ];
    painter.paint(&Scene::new(&frame1, &atlas, &images, (w, h), clear).srgb_blend(true), &mut Target::new(&mut retained, w, h)).unwrap();
    assert_ne!(at(&retained, 60, 30), bg_px, "frame 1 paints inside [16..80]");
    painter.paint(&Scene::new(&frame2, &atlas, &images, (w, h), clear).srgb_blend(true), &mut Target::new(&mut retained, w, h)).unwrap();
    assert_eq!(at(&retained, 60, 30), bg_px, "frame 2 must repaint pixel exposed when flat scissor shrinks");
}

#[test]
fn plus_lighter_overlapping_opaque_rects_match_gpu() {
    use crate::render::Blend;

    let (w, h) = (64u32, 48u32);
    let clear = Color { r: 0.04, g: 0.06, b: 0.1, a: 1.0 }.premul_srgb(1.0);
    let instances = [
        rect([0.0, 0.0, w as f32, h as f32], [0.05, 0.1, 0.2, 1.0], NO_CLIP),
        Instance::begin_layer(
            [4.0, 4.0, 56.0, 40.0],
            NO_CLIP,
            LayerSpec { opacity: 0.7, blend: Blend::PlusLighter, ..Default::default() },
        ),
        // Two overlapping opaque primaries inside a PlusLighter layer: red + blue must sum to
        // magenta [1, 0, 1, 2] -> clamped [1, 0, 1, 1], never let the second rect occlude the first.
        rect([8.0, 8.0, 28.0, 24.0], [1.0, 0.0, 0.0, 1.0], NO_CLIP),
        rect([20.0, 12.0, 28.0, 24.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP),
        // Two overlapping translucent bright rects whose sum saturates past 1.0.
        rect([10.0, 28.0, 24.0, 12.0], [0.8, 0.25, 0.0, 0.8], NO_CLIP),
        rect([18.0, 28.0, 24.0, 12.0], [0.8, 0.25, 0.0, 0.8], NO_CLIP),
        Instance::end_layer(),
    ];

    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render::layers::register_layer_effects();
    let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let mut cpu_px = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut cpu_px, w, h), 1).expect("CPU paints PlusLighter layers");
    let gpu_px = render_gpu_bgra(&gpu, &instances, (w, h), clear);

    let at = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let mut max_diff = 0u8;
    let mut worst = None;
    for y in 0..h {
        for x in 0..w {
            let (c, g) = (at(&cpu_px, x, y), at(&gpu_px, x, y));
            let d = (0..4).map(|k| c[k].abs_diff(g[k])).max().unwrap();
            if d > max_diff {
                max_diff = d;
                worst = Some((x, y, c, g));
            }
        }
    }
    assert!(
        max_diff <= 1,
        "CPU boot and GPU drifted on PlusLighter layer: max_diff={max_diff} worst={worst:?} (overlap (24,20) cpu={:?} gpu={:?})",
        at(&cpu_px, 24, 20),
        at(&gpu_px, 24, 20),
    );
}

#[test]
fn plus_lighter_turned_and_scaled_layers_saturate_before_interpolation() {
    use crate::render::{Blend, OFFSCREEN_FORMAT, pack_u64_f32};

    let (w, h) = (64u32, 48u32);
    let Some(gpu) = Gpu::test_headless() else { return };
    let render = |renderer: &mut Renderer, instances: &[Instance]| -> Vec<u8> {
        let mut atlas = Atlas::new();
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, instances, (w, h));
        let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };
    #[allow(clippy::type_complexity)]
    let max_diff = |a: &[u8], b: &[u8]| -> (u8, Option<(u32, u32, [u8; 4], [u8; 4])>) {
        let mut max_d = 0u8;
        let mut worst = None;
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let pa = [a[i], a[i + 1], a[i + 2], a[i + 3]];
                let pb = [b[i], b[i + 1], b[i + 2], b[i + 3]];
                let d = (0..4).map(|k| pa[k].abs_diff(pb[k])).max().unwrap();
                if d > max_d {
                    max_d = d;
                    worst = Some((x, y, pa, pb));
                }
            }
        }
        (max_d, worst)
    };

    // 1. Turned PlusLighter layer: two overlapping [0.8, 0.2, 0.0, 0.8] rects saturate to
    //    [1.0, 0.4, 0.0, 1.0], so rotating the layer must match a single [1.0, 0.4, 0.0, 1.0] rect.
    let box_rect = [16.0, 12.0, 24.0, 24.0];
    let turned_open = Instance::begin_layer(
        box_rect,
        NO_CLIP,
        LayerSpec { opacity: 0.8, blend: Blend::PlusLighter, ..Default::default() },
    )
    .turned(0.4, [28.0, 24.0]);
    let single_turned = [turned_open, rect(box_rect, [1.0, 0.4, 0.0, 1.0], NO_CLIP), Instance::end_layer()];
    let doubled_turned = [
        turned_open,
        rect(box_rect, [0.8, 0.2, 0.0, 0.8], NO_CLIP),
        rect(box_rect, [0.8, 0.2, 0.0, 0.8], NO_CLIP),
        Instance::end_layer(),
    ];
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let a = render(&mut renderer, &single_turned);
    let b = render(&mut renderer, &doubled_turned);
    let (diff_turned, worst_turned) = max_diff(&a, &b);

    // 2. Scaled cached PlusLighter layer (`uv.z > 0`): frame 1 renders a 20x20 cache with a 12x12
    //    inner saturated shape and transparent border; frame 2 composites the cached target scaled
    //    to 36x36 so bilinear resampling crosses the shape's boundary.
    let cache_frame = |node: u64, bounds: [f32; 4], children: &[Instance]| -> Vec<Instance> {
        let mut open = Instance::begin_layer(
            bounds,
            NO_CLIP,
            LayerSpec { opacity: 0.8, blend: Blend::PlusLighter, ..Default::default() },
        );
        open.params[3] = 1.0;
        open.radii = pack_u64_f32(node);
        open.uv = pack_u64_f32(1);
        let mut out = vec![open];
        out.extend_from_slice(children);
        out.push(Instance::end_layer());
        out
    };
    let inner = [12.0, 12.0, 12.0, 12.0];
    let base_bounds = [8.0, 8.0, 20.0, 20.0];
    let scaled_bounds = [8.0, 8.0, 36.0, 36.0];
    let mut r_single = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = render(&mut r_single, &cache_frame(1, base_bounds, &[rect(inner, [1.0, 0.4, 0.0, 1.0], NO_CLIP)]));
    let scaled_single = render(&mut r_single, &cache_frame(1, scaled_bounds, &[]));

    let mut r_doubled = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let _ = render(
        &mut r_doubled,
        &cache_frame(
            2,
            base_bounds,
            &[rect(inner, [0.8, 0.2, 0.0, 0.8], NO_CLIP), rect(inner, [0.8, 0.2, 0.0, 0.8], NO_CLIP)],
        ),
    );
    let scaled_doubled = render(&mut r_doubled, &cache_frame(2, scaled_bounds, &[]));
    let (diff_scaled, worst_scaled) = max_diff(&scaled_single, &scaled_doubled);
    assert!(
        diff_turned <= 1 && diff_scaled <= 1,
        "PlusLighter layer interpolated unclamped texels: turned max={diff_turned} worst={worst_turned:?}; scaled max={diff_scaled} worst={worst_scaled:?}",
    );
}

#[test]
fn backdrop_blur_multithreaded_matches_single_thread() {
    let (w, h) = (320u32, 173u32);
    let clear = Color { r: 0.05, g: 0.08, b: 0.12, a: 1.0 }.premul_srgb(1.0);
    let mut instances = Vec::new();
    for y in (0..h).step_by(12) {
        for x in (0..w).step_by(12) {
            let color = if ((x / 12) + (y / 12)) % 2 == 0 {
                Color { r: 0.9, g: 0.2, b: 0.1, a: 1.0 }.premul_srgb(1.0)
            } else {
                Color { r: 0.1, g: 0.75, b: 0.85, a: 1.0 }.premul_srgb(1.0)
            };
            instances.push(rect([x as f32, y as f32, 12.0, 12.0], color, NO_CLIP));
        }
    }
    for (k, sigma) in [2.5f32, 8.0, 24.0].into_iter().enumerate() {
        let x = 10.0 + k as f32 * 96.0;
        instances.push(Instance {
            rect: [x, 12.0, 84.0, 149.0],
            radii: [6.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let scene = Scene::new(&instances, &atlas, &images, (w, h), clear).srgb_blend(true);
    let mut single = vec![0u8; (w * h * 4) as usize];
    let mut multi = vec![0u8; (w * h * 4) as usize];
    paint(&scene, &mut Target::new(&mut single, w, h), 1).expect("single-thread paint");
    paint(&scene, &mut Target::new(&mut multi, w, h), 4).expect("multi-thread paint");
    assert_eq!(single, multi, "multi-threaded backdrop blur must match single-threaded pixels bit-for-bit");
}

#[test]
fn move_tiles_matches_reference_across_shifts_strides_and_threads() {
    use super::bin::{TILE_H, TILE_W};
    let size = (275u32, 210u32);
    let cols = size.0.div_ceil(TILE_W);
    let tile_rows = size.1.div_ceil(TILE_H);
    let row_bytes = size.0 as usize * 4;

    for (stride, extra_tail) in [(row_bytes, 0usize), (row_bytes + 48, 0usize), (row_bytes + 48, (row_bytes + 48) * 3 + 12)] {
        let buf_len = stride * (size.1 as usize - 1) + row_bytes + extra_tail;
        let initial: Vec<u8> = (0..buf_len).map(|i| ((i.wrapping_mul(131) ^ (i >> 5)) & 0xff) as u8).collect();
        let shifts = [
            // Pure vertical shifts (single-row, sub-wave, multi-wave).
            (0i32, -130i32), (0, -64), (0, -33), (0, -12), (0, -1),
            (0, 1), (0, 12), (0, 33), (0, 64), (0, 130),
            // Pure horizontal shifts (including |dx| > TILE_W to exercise multi-span overlap order).
            (-140, 0), (-70, 0), (-33, 0), (-16, 0), (-1, 0),
            (1, 0), (16, 0), (33, 0), (70, 0), (140, 0),
            // Diagonal 2D shifts (both small sequential and large multi-wave).
            (-24, -18), (24, -72), (-70, 72), (16, 20),
        ];
        for (dx, dy) in shifts {
            let mut clean = vec![false; (cols * tile_rows) as usize];
            for ty in 0..tile_rows {
                let (y0, y1) = (ty * TILE_H, ((ty + 1) * TILE_H).min(size.1));
                if y0 as i32 - dy < 0 || y1 as i32 - dy > size.1 as i32 { continue; }
                for tx in 0..cols {
                    let (x0, x1) = (tx * TILE_W, ((tx + 1) * TILE_W).min(size.0));
                    if x0 as i32 - dx < 0 || x1 as i32 - dx > size.0 as i32 { continue; }
                    // Mix gaps (dirty tile at tx=2 on odd rows) with contiguous runs.
                    if !(tx == 2 && ty % 2 == 1) && !(dx == 0 && tx == 0) {
                        clean[(ty * cols + tx) as usize] = true;
                    }
                }
            }
            let mut expected = initial.clone();
            for ty in 0..tile_rows {
                let (y0, y1) = (ty * TILE_H, ((ty + 1) * TILE_H).min(size.1));
                for tx in 0..cols {
                    if !clean[(ty * cols + tx) as usize] { continue; }
                    let (dx0, dx1) = (tx * TILE_W, ((tx + 1) * TILE_W).min(size.0));
                    let (sx0, sx1) = ((dx0 as i32 - dx) as usize * 4, (dx1 as i32 - dx) as usize * 4);
                    let (bx0, bx1) = (dx0 as usize * 4, dx1 as usize * 4);
                    for y in y0..y1 {
                        let (src_y, dst_y) = ((y as i32 - dy) as usize, y as usize);
                        expected[dst_y * stride + bx0..dst_y * stride + bx1]
                            .copy_from_slice(&initial[src_y * stride + sx0..src_y * stride + sx1]);
                    }
                }
            }
            for threads in [1usize, 4] {
                let mut actual = initial.clone();
                let mut target = Target::with_stride(&mut actual, size.0, size.1, stride);
                super::painter::move_tiles(&super::raster::Spawn(threads), &mut target, size, cols, &clean, dx, dy);
                assert_eq!(actual, expected, "mismatch for stride={stride} tail={extra_tail} dx={dx} dy={dy} threads={threads}");
            }
        }
    }
}

fn rect_area(rects: &[[u32; 4]]) -> u64 {
    rects.iter().map(|r| u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))).sum()
}

/// Applies `plan` to a retained BGRA `surface` of `size` using newly painted pixels from `buf`,
/// mirroring what the web 2D canvas does (`drawImage` self-blit from a snapshot of `surface`, then
/// `putImageData` for each upload rect), and returns the number of pixels uploaded.
fn apply_upload_plan(surface: &mut [u8], buf: &[u8], size: (u32, u32), plan: &super::UploadPlan<'_>) -> u64 {
    let (w, h) = size;
    let stride = w as usize * 4;
    if let Some(b) = plan.blit {
        assert!(b.width > 0 && b.height > 0, "empty scroll blit: {b:?}");
        assert!(b.src_x + b.width <= w && b.src_y + b.height <= h, "scroll blit src out of bounds: {b:?} in {size:?}");
        assert!(b.dst_x + b.width <= w && b.dst_y + b.height <= h, "scroll blit dst out of bounds: {b:?} in {size:?}");
        let snap = surface.to_vec();
        let row_bytes = b.width as usize * 4;
        for row in 0..b.height as usize {
            let src = (b.src_y as usize + row) * stride + b.src_x as usize * 4;
            let dst = (b.dst_y as usize + row) * stride + b.dst_x as usize * 4;
            surface[dst..dst + row_bytes].copy_from_slice(&snap[src..src + row_bytes]);
        }
    }
    let mut uploaded = 0u64;
    for &[x0, y0, x1, y1] in plan.uploads {
        assert!(x0 <= x1 && x1 <= w && y0 <= y1 && y1 <= h, "upload rect out of bounds: {:?} in {size:?}", [x0, y0, x1, y1]);
        let (rw, rh) = (x1 - x0, y1 - y0);
        if rw == 0 || rh == 0 { continue; }
        let row_bytes = rw as usize * 4;
        for y in y0..y1 {
            let at = y as usize * stride + x0 as usize * 4;
            surface[at..at + row_bytes].copy_from_slice(&buf[at..at + row_bytes]);
        }
        uploaded += u64::from(rw) * u64::from(rh);
    }
    uploaded
}

fn full_repaint(instances: &[Instance], size: (u32, u32), clear: [f32; 4]) -> Vec<u8> {
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let scene = Scene::new(instances, &atlas, &images, size, clear).srgb_blend(true);
    let mut out = vec![0u8; size.0 as usize * size.1 as usize * 4];
    paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("full CPU paint");
    out
}

fn scroll_list_scene(
    size: (u32, u32),
    clip: [f32; 4],
    scroll_y: f32,
    header_badge_color: [f32; 4],
    footer_badge_color: [f32; 4],
) -> Vec<Instance> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut out = Vec::new();
    // Window background.
    out.push(rect([0.0, 0.0, w, h], [0.08, 0.09, 0.11, 1.0], NO_CLIP));
    // Static header above the scroll clip + badge that can change independently.
    out.push(rect([0.0, 0.0, w, clip[1]], [0.12, 0.13, 0.16, 1.0], NO_CLIP));
    out.push(rect([24.0, 24.0, 72.0, 32.0], header_badge_color, NO_CLIP));
    // 72 message cards inside the scroll viewport.
    for i in 0..72u32 {
        let y = clip[1] + 12.0 + i as f32 * 84.0 - scroll_y;
        let card_x = clip[0] + 16.0;
        let card_w = (clip[2] - clip[0] - 32.0).max(32.0);
        let fill = [
            0.16 + ((i * 37) % 50) as f32 / 100.0,
            0.18 + ((i * 53) % 50) as f32 / 100.0,
            0.22 + ((i * 71) % 50) as f32 / 100.0,
            1.0,
        ];
        out.push(rect([card_x, y, card_w, 68.0], fill, clip));
        // Inner accent bar per card so every row has distinct detail across tiles.
        let accent = [1.0 - fill[0], 0.4 + (i % 5) as f32 * 0.1, fill[1], 1.0];
        out.push(rect([card_x + 12.0, y + 14.0, 48.0 + (i % 7) as f32 * 24.0, 14.0], accent, clip));
    }
    // Static footer below the scroll clip + badge that can change independently.
    out.push(rect([0.0, clip[3], w, (h - clip[3]).max(0.0)], [0.12, 0.13, 0.16, 1.0], NO_CLIP));
    out.push(rect([w - 96.0, clip[3] + 24.0, 72.0, 32.0], footer_badge_color, NO_CLIP));
    out
}

#[test]
fn scroll_upload_plan_reuses_shifted_pixels_and_matches_full_repaint() {
    // 1082x2064 matches DPR 2.625 (non-tile-aligned width, height and clip edges).
    let size = (1082u32, 2064u32);
    let clip = [18.0, 147.0, 1064.0, 1917.0];
    let clear = [0.08, 0.09, 0.11, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let badge_a = [0.2, 0.6, 0.95, 1.0];
    let badge_b = [0.95, 0.35, 0.2, 1.0];

    let mut painter = CpuPainter::new(1);
    let mut cpu_buf = vec![0u8; size.0 as usize * size.1 as usize * 4];
    let mut surface = vec![0u8; size.0 as usize * size.1 as usize * 4];

    // Frame 1: initial full paint.
    let f1 = scroll_list_scene(size, clip, 400.0, badge_a, badge_a);
    let p1 = painter.paint(&Scene::new(&f1, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let plan1 = painter.upload_plan(&p1, size);
    assert!(plan1.blit.is_none());
    apply_upload_plan(&mut surface, &cpu_buf, size, &plan1);
    assert_eq!(surface, full_repaint(&f1, size, clear), "frame 1 must match full repaint");

    // Frame 2: scroll down by 42 device px (content moves up, dy = -42).
    let f2 = scroll_list_scene(size, clip, 442.0, badge_a, badge_a);
    let p2 = painter.paint(&Scene::new(&f2, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let rects_px_down = rect_area(&p2.rects);
    let plan2 = painter.upload_plan(&p2, size);
    assert!(p2.scrolled.is_some_and(|(_, d)| d == (0, -42)), "expected (0, -42) scroll, got {:?}", p2.scrolled);
    assert!(plan2.blit.is_some(), "scroll down must produce a self-blit plan");
    let uploaded_down = apply_upload_plan(&mut surface, &cpu_buf, size, &plan2);
    assert_eq!(surface, full_repaint(&f2, size, clear), "scroll down must match full repaint byte for byte");
    assert!(
        uploaded_down * 10 < rects_px_down,
        "scroll down should upload far fewer pixels than merged rects: uploaded={uploaded_down} rects={rects_px_down}",
    );

    // Frame 3: scroll up by 57 device px (content moves down, dy = +57).
    let f3 = scroll_list_scene(size, clip, 385.0, badge_a, badge_a);
    let p3 = painter.paint(&Scene::new(&f3, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let rects_px_up = rect_area(&p3.rects);
    let plan3 = painter.upload_plan(&p3, size);
    assert!(p3.scrolled.is_some_and(|(_, d)| d == (0, 57)), "expected (0, +57) scroll, got {:?}", p3.scrolled);
    assert!(plan3.blit.is_some(), "scroll up must produce a self-blit plan");
    let uploaded_up = apply_upload_plan(&mut surface, &cpu_buf, size, &plan3);
    assert_eq!(surface, full_repaint(&f3, size, clear), "scroll up must match full repaint byte for byte");
    assert!(
        uploaded_up * 10 < rects_px_up,
        "scroll up should upload far fewer pixels than merged rects: uploaded={uploaded_up} rects={rects_px_up}",
    );

    // Frame 4: scroll larger than the viewport (> 2064 px) falls back cleanly with no self-blit.
    let f4 = scroll_list_scene(size, clip, 2600.0, badge_a, badge_a);
    let p4 = painter.paint(&Scene::new(&f4, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let plan4 = painter.upload_plan(&p4, size);
    assert!(p4.scrolled.is_none(), "scroll larger than viewport must not report a scroll blit");
    assert!(plan4.blit.is_none());
    apply_upload_plan(&mut surface, &cpu_buf, size, &plan4);
    assert_eq!(surface, full_repaint(&f4, size, clear), "large jump scroll must match full repaint byte for byte");

    // Frame 5: scroll AND change content outside the scrolled region (header + footer badges).
    let f5 = scroll_list_scene(size, clip, 2636.0, badge_b, badge_b);
    let p5 = painter.paint(&Scene::new(&f5, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let plan5 = painter.upload_plan(&p5, size);
    assert!(plan5.blit.is_some(), "scroll with outside changes must still self-blit");
    let uploaded_mixed = apply_upload_plan(&mut surface, &cpu_buf, size, &plan5);
    assert_eq!(surface, full_repaint(&f5, size, clear), "scroll + outside changes must match full repaint byte for byte");
    assert!(uploaded_mixed * 4 < rect_area(&p5.rects), "scroll + outside changes uploaded too much: {uploaded_mixed} vs {}", rect_area(&p5.rects));

    // Frame 6: unchanged frame after a scroll uploads zero pixels (does not leak stale dirty rects).
    let p6 = painter.paint(&Scene::new(&f5, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let plan6 = painter.upload_plan(&p6, size);
    assert!(plan6.blit.is_none());
    assert_eq!(apply_upload_plan(&mut surface, &cpu_buf, size, &plan6), 0, "idle frame must upload 0 pixels");
    assert_eq!(surface, full_repaint(&f5, size, clear));

    // Frame 7: recolour-only frame after a scroll uploads only the recoloured region.
    let f7 = scroll_list_scene(size, clip, 2636.0, badge_a, badge_b);
    let p7 = painter.paint(&Scene::new(&f7, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    let plan7 = painter.upload_plan(&p7, size);
    assert!(plan7.blit.is_none());
    let uploaded_recolour = apply_upload_plan(&mut surface, &cpu_buf, size, &plan7);
    assert!(uploaded_recolour > 0 && uploaded_recolour < 64 * 64 * 4, "recolour uploaded {uploaded_recolour} px");
    assert_eq!(surface, full_repaint(&f7, size, clear), "recolour after scroll must match full repaint byte for byte");
}

#[test]
fn scroll_upload_plan_handles_fractional_dpr_and_straddling_tiles() {
    // Fractional DPR (2.625): logical 152.76x225.9 -> 401x593 physical pixels with fractional clip
    // edges, a static floating overlay inside the scroll clip, and an unclipped gutter marker in
    // the tile straddling clip[0] that moves with the list.
    let size = (401u32, 593u32);
    let clip = [20.5, 52.5, 381.25, 540.75];
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = Atlas::new();
    let images = ImageAtlas::default();

    let build = |scroll_y: f32| -> Vec<Instance> {
        let mut out = vec![rect([0.0, 0.0, size.0 as f32, size.1 as f32], clear, NO_CLIP)];
        for i in 0..24u32 {
            let y = 20.0 + i as f32 * 40.0 - scroll_y;
            let fill = [0.2 + (i % 4) as f32 * 0.15, 0.35, 0.75 - (i % 5) as f32 * 0.1, 1.0];
            out.push(rect([clip[0] + 8.0, y, 320.0, 28.0], fill, clip));
            // Unclipped gutter dot at x = 4..14 (left of clip[0] = 20.5, inside tile tx = 0)
            // moving by the same integer dy as the scroll list.
            out.push(rect([4.0, y + 6.0, 10.0, 12.0], [0.95, 0.75, 0.2, 1.0], NO_CLIP));
        }
        // Static floating pill inside the scroll viewport.
        out.push(rect([140.0, 250.0, 110.0, 28.0], [0.9, 0.15, 0.4, 1.0], NO_CLIP));
        out
    };

    let mut painter = CpuPainter::new(1);
    let mut cpu_buf = vec![0u8; size.0 as usize * size.1 as usize * 4];
    let mut blit_surface = vec![0u8; size.0 as usize * size.1 as usize * 4];
    let mut rects_surface = vec![0u8; size.0 as usize * size.1 as usize * 4];

    let f1 = build(100.0);
    let p1 = painter.paint(&Scene::new(&f1, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
    apply_upload_plan(&mut blit_surface, &cpu_buf, size, &painter.upload_plan(&p1, size));
    apply_upload_plan(&mut rects_surface, &cpu_buf, size, &super::UploadPlan { blit: None, uploads: &p1.rects, present_rects: &p1.rects });

    // Scroll snapped to whole device pixels at DPR 2.625 (e.g. 10pt * 2.625 = 26.25 -> 26px).
    for scroll_y in [126.0f32, 100.0, 152.0] {
        let frame = build(scroll_y);
        let p = painter.paint(&Scene::new(&frame, &atlas, &images, size, clear).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).unwrap();
        let plan = painter.upload_plan(&p, size);
        assert!(plan.blit.is_some(), "expected scroll blit at scroll_y={scroll_y}");
        let expected = full_repaint(&frame, size, clear);
        apply_upload_plan(&mut blit_surface, &cpu_buf, size, &plan);
        assert_eq!(blit_surface, expected, "scroll blit surface diverged at scroll_y={scroll_y}");
        // Fallback / Win32 path (no self-blit, upload painted.rects) must also match byte for byte.
        apply_upload_plan(&mut rects_surface, &cpu_buf, size, &super::UploadPlan { blit: None, uploads: &p.rects, present_rects: &p.rects });
        assert_eq!(rects_surface, expected, "painted.rects fallback surface diverged at scroll_y={scroll_y}");
    }
}

#[test]
fn damage_hashes_rehash_and_scope_marks_match_across_nested_layers_and_flats() {
    use super::bin::{BinsScratch, plan_layers};
    use super::damage::{Flat, hashes, rehash};
    use super::image_stamps::ImageStamps;
    use super::raster::Spawn;

    let size = (256u32, 128u32);
    let build = |inner_red: f32, flat_w: f32| -> Vec<Instance> {
        let mut cutout = Instance::begin_layer([128.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
        cutout.radii = [160.0, 32.0, 6.0, 10.0];
        let mut nested_cutout = Instance::begin_layer([16.0, 16.0, 32.0, 32.0], NO_CLIP, LayerSpec::default());
        nested_cutout.radii = [32.0, 32.0, 4.0, 8.0];
        let mut rounded_flat = rect([0.0, 64.0, flat_w, 64.0], [0.2, 0.4, 0.6, 0.8], NO_CLIP);
        rounded_flat.radii = [12.0; 4];
        vec![
            rect([0.0, 0.0, 256.0, 128.0], [0.08, 0.09, 0.11, 1.0], NO_CLIP),
            Instance::begin_layer([0.0, 0.0, 128.0, 128.0], NO_CLIP, LayerSpec::default())
                .turned(std::f32::consts::FRAC_PI_2, [64.0, 64.0]),
            Instance::begin_layer([8.0, 8.0, 64.0, 64.0], NO_CLIP, LayerSpec::default())
                .turned(std::f32::consts::FRAC_PI_2, [40.0, 40.0]),
            rect([12.0, 12.0, 24.0, 24.0], [inner_red, 0.3, 0.2, 1.0], NO_CLIP),
            nested_cutout,
            rect([18.0, 18.0, 20.0, 20.0], [0.1, 0.8, 0.4, 1.0], NO_CLIP),
            Instance::end_layer(),
            Instance::end_layer(),
            Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default()),
            rect([4.0, 4.0, 12.0, 12.0], [0.9, 0.9, 0.1, 1.0], NO_CLIP),
            Instance::end_layer(),
            Instance::begin_layer([0.0, 0.0, 32.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.0, ..LayerSpec::default() }),
            rect([2.0, 2.0, 8.0, 8.0], [1.0, 0.0, 1.0, 1.0], NO_CLIP),
            Instance::end_layer(),
            Instance::end_layer(),
            cutout,
            rect([132.0, 4.0, 56.0, 56.0], [0.3, 0.6, 0.9, 1.0], NO_CLIP),
            Instance::end_layer(),
            rounded_flat,
            Instance::begin_layer([64.0, 0.0, 128.0, 64.0], NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
            rect([64.0, 0.0, 128.0, 64.0], [0.4, 0.2, 0.8, 1.0], NO_CLIP),
            Instance::end_layer(),
            rect([200.0, 100.0, 18.0, 14.0], [0.95, 0.5, 0.1, 1.0], NO_CLIP),
            rect([220.0, 8.0, 12.0, 12.0], [0.2, 0.9, 0.9, 1.0], NO_CLIP),
        ]
    };

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let base_insts = build(0.7, 192.0);
    let empty_insts: [Instance; 0] = [];
    let no_flat_insts = [rect([4.0, 4.0, 12.0, 12.0], [0.5, 0.5, 0.5, 1.0], NO_CLIP)];
    let mut reused = Bins::default();
    let mut b_scratch = BinsScratch::default();
    for insts in [&base_insts[..], &empty_insts[..], &no_flat_insts[..], &base_insts[..]] {
        let scene = Scene::new(insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
        reused.refill(&scene, &mut b_scratch);
        let (_, want_scope) = plan_layers(insts, size);
        let marks = reused.scope.as_slice();
        assert!(marks.windows(2).all(|w| w[0].0 < w[1].0), "scope marks must stay strictly ascending");
        assert_eq!(marks.len(), want_scope.len());
        for idx in 0..=(insts.len() as u32 + 2) {
            assert_eq!(reused.scope.get(&idx), want_scope.get(&idx), "scope mismatch at {idx}");
        }
    }
    assert!(reused.layers.iter().any(|l| matches!(l.show, Show::InlineCutout(_))));
    assert!(reused.layers.iter().any(|l| l.show == Show::Render && l.turn.is_some()));

    let base_scene = Scene::new(&base_insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let (mut each1, mut out1, mut flats1, mut stamps1) =
        (Vec::new(), Vec::new(), Vec::<(u32, Flat)>::new(), ImageStamps::default());
    let (mut each4, mut out4, mut flats4, mut stamps4) =
        (Vec::new(), Vec::new(), Vec::<(u32, Flat)>::new(), ImageStamps::default());
    hashes(&base_scene, &reused, &mut each1, &mut out1, &mut flats1, &mut stamps1, &Spawn(1));
    hashes(&base_scene, &reused, &mut each4, &mut out4, &mut flats4, &mut stamps4, &Spawn(4));
    assert_eq!(out1, out4);
    let mut r_scratch = Vec::new();
    for (t, &want) in out1.iter().enumerate() {
        assert_eq!(rehash(&base_scene, &reused, &each1, &mut r_scratch, t), want, "rehash tile {t}");
    }

    // Mutating the rect inside the nested turned-in-turned scope invalidates the outer turned tile
    // while leaving the disjoint bottom-right tile untouched.
    let mut_insts = build(0.2, 192.0);
    let mut_scene = Scene::new(&mut_insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let mut_bins = Bins::of(&mut_scene);
    let (mut meach, mut mout, mut mflats, mut mstamps) =
        (Vec::new(), Vec::new(), Vec::new(), ImageStamps::default());
    hashes(&mut_scene, &mut_bins, &mut meach, &mut mout, &mut mflats, &mut mstamps, &Spawn(1));
    assert_ne!(mout[0], out1[0]);
    assert_eq!(mout[out1.len() - 1], out1[out1.len() - 1]);

    // Growing `rounded_flat` outward keeps tile (1, 2) (covered by its solid span) clean.
    let grown_insts = build(0.7, 256.0);
    let grown_scene = Scene::new(&grown_insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]);
    let grown_bins = Bins::of(&grown_scene);
    let (mut geach, mut gout, mut gflats, mut gstamps) =
        (Vec::new(), Vec::new(), Vec::new(), ImageStamps::default());
    hashes(&grown_scene, &grown_bins, &mut geach, &mut gout, &mut gflats, &mut gstamps, &Spawn(1));
    assert_eq!(gout[2 * reused.cols as usize + 1], out1[2 * reused.cols as usize + 1]);
}

#[test]
fn check_target_rejects_overflowing_strides_and_oversized_dimensions_without_panicking() {
    use super::bin::{TILE_H, TILE_W};
    use super::{NeedsGpu, check_target};

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = |w, h| Scene::new(&[], &atlas, &images, (w, h), [0.0; 4]);
    let mut empty: [u8; 0] = [];
    let mut small = [0u8; 64];

    assert_eq!(Target::new(&mut empty, u32::MAX, 1).stride, (u32::MAX as usize).saturating_mul(4));

    for (w, h, stride) in [
        (1, 2, usize::MAX),
        (1, 2, usize::MAX - 2),
        (1, 3, (usize::MAX / 2) + 1),
        (1, 5, (usize::MAX / 4) + 1),
        (4, 2, 12),
    ] {
        assert_eq!(
            check_target(&scene(w, h), &Target::with_stride(&mut small, w, h, stride)),
            Err(NeedsGpu::Target),
            "size=({w}, {h}) stride={stride}",
        );
    }
    assert_eq!(
        paint(&scene(1, 3), &mut Target::with_stride(&mut small, 1, 3, (usize::MAX / 2) + 1), 1)
            .unwrap_err(),
        NeedsGpu::Target,
    );

    let over_i32 = (i32::MAX as u32) + 1;
    let wide_tiles = TILE_W * 65_536;
    let tall_tiles = TILE_H * 65_536;
    for (w, h) in [(u32::MAX, 1), (over_i32, 1), (1, over_i32), (0x4000_0001, 1), (wide_tiles, tall_tiles)] {
        assert_eq!(
            check_target(&scene(w, h), &Target::new(&mut empty, w, h)),
            Err(NeedsGpu::Target),
            "size=({w}, {h})",
        );
    }

    assert_eq!(check_target(&scene(0, 0), &Target::new(&mut empty, 0, 0)), Ok(()));
    assert_eq!(check_target(&scene(4, 0), &Target::new(&mut empty, 4, 0)), Err(NeedsGpu::Target));
    assert_eq!(check_target(&scene(4, 0), &Target::new(&mut small[..16], 4, 0)), Ok(()));
    assert_eq!(check_target(&scene(4, 2), &Target::new(&mut small[..31], 4, 2)), Err(NeedsGpu::Target));
    assert_eq!(check_target(&scene(4, 2), &Target::new(&mut small[..32], 4, 2)), Ok(()));
    assert_eq!(check_target(&scene(4, 2), &Target::with_stride(&mut small[..39], 4, 2, 24)), Err(NeedsGpu::Target));
    assert_eq!(check_target(&scene(4, 2), &Target::with_stride(&mut small[..40], 4, 2, 24)), Ok(()));
}

#[path = "paint_mode_tests.rs"]
mod paint_mode;
