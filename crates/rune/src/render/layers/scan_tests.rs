use super::*;
use crate::pixels::{ImageAtlas, Pixels};
use crate::text::Atlas;

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

fn clipped_rect(rect: [f32; 4], clip: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    }
}

fn cached_layer_begin(rect: [f32; 4], clip: [f32; 4], node_id: u64, sig: u64) -> Instance {
    let mut layer = Instance::begin_layer(rect, clip, LayerSpec::default());
    layer.params[3] = 1.0;
    layer.radii = pack_u64_f32(node_id);
    layer.uv = pack_u64_f32(sig);
    layer
}

fn empty_clip_layer_stream(clip: [f32; 4]) -> Vec<Instance> {
    let box_r = [0.0, 0.0, 64.0, 64.0];
    let body = clipped_rect(box_r, NO_CLIP, RED);
    let mut rounded = Instance::begin_layer(box_r, clip, LayerSpec::default());
    rounded.round_clip_corners([6.0; 4]);
    vec![
        // Isolated opacity layer
        Instance::begin_layer(box_r, clip, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        body,
        Instance::end_layer(),
        // Blurred isolated layer
        Instance::begin_layer(box_r, clip, LayerSpec { opacity: 1.0, blur: 4.0, ..LayerSpec::default() }),
        body,
        Instance::end_layer(),
        // Rounded-clip layer
        rounded,
        body,
        Instance::end_layer(),
        // Turned layer
        Instance::begin_layer(box_r, clip, LayerSpec::default()).turned(0.4, [32.0, 32.0]),
        body,
        Instance::end_layer(),
        // Cached layer
        cached_layer_begin(box_r, clip, 42, 7),
        body,
        Instance::end_layer(),
        // Inline opaque clipped layer
        Instance::begin_layer(box_r, clip, LayerSpec::default()),
        body,
        Instance::end_layer(),
    ]
}

#[test]
fn empty_and_inverted_fractional_clips_plan_hidden_with_zero_targets() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();

    for clip in [
        [10.4, 20.4, 10.4, 20.4],
        [10.4, 20.6, 10.4, 50.0],
        [10.6, 20.4, 10.4, 50.0],
    ] {
        let instances = empty_clip_layer_stream(clip);
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &instances, (64, 64));
        assert!(
            renderer.layers.plan.iter().all(|l| l.planned == Planned::Hidden),
            "empty/inverted clip {clip:?} must mark every layer Planned::Hidden: {:?}",
            renderer.layers.plan
        );
        assert!(
            renderer.layers.planner.dispositions.iter().all(|&d| d == Disposition::Skip),
            "empty/inverted clip {clip:?} must skip every layer: {:?}",
            renderer.layers.planner.dispositions
        );
        let stats = renderer.layer_stats();
        assert_eq!((stats.targets, stats.extra_passes), (0, 0), "clip {clip:?} must allocate zero targets");
    }

    // Non-empty subpixel clip still plans and renders an isolated layer target.
    let subpixel = [10.4, 20.4, 10.6, 20.6];
    let subpixel_instances = [
        Instance::begin_layer([0.0, 0.0, 64.0, 64.0], subpixel, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
        clipped_rect([0.0, 0.0, 64.0, 64.0], NO_CLIP, RED),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &subpixel_instances, (64, 64));
    assert_eq!(renderer.layers.plan[0].planned, Planned::Inline);
    assert!(matches!(renderer.layers.planner.dispositions[0], Disposition::Render { .. }));
    assert_eq!(renderer.layer_stats().targets, 1);
}

#[test]
fn gpu_empty_fractional_clips_emit_zero_pixels_and_subpixel_clips_render() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (64u32, 64u32);
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let clear = [0.0, 0.0, 0.0, 0.0];

    let px = Pixels::new();
    px.set(8, 8, [255, 0, 0, 255].repeat(64));
    let mut images = ImageAtlas::default();
    let placed = images.place(&px, [8.0, 8.0]).expect("places red image");

    let mut instances = Vec::new();
    for clip in [
        [10.4, 20.4, 10.4, 20.4],
        [10.4, 20.6, 10.4, 50.0],
        [10.6, 20.4, 10.4, 50.0],
    ] {
        // Direct uber rect
        instances.push(clipped_rect([0.0, 0.0, 64.0, 64.0], clip, RED));
        // Rounded-clip direct rect
        let mut rounded_rect = clipped_rect([0.0, 0.0, 64.0, 64.0], clip, RED);
        rounded_rect.round_clip_corners([6.0; 4]);
        instances.push(rounded_rect);
        // Image instance (exercises image_fast.wgsl on Vulkan and clip_alpha_stops on all backends)
        instances.push(Instance {
            rect: [0.0, 0.0, 64.0, 64.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip,
            fade: [0; 4],
        });
        instances.extend(empty_clip_layer_stream(clip));
    }

    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.set_srgb_blend(true);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    let mut atlas = Atlas::new();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (w, h));
    assert_eq!(renderer.layer_stats().targets, 0, "empty fractional clips must allocate zero layer targets");

    let target = Offscreen::with_format(&gpu.device, w, h, format);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let empty_px = target.read(&gpu.device);
    assert!(
        empty_px.iter().all(|&b| b == 0),
        "empty/inverted fractional clips must emit zero non-zero pixels or AA bleed"
    );

    // Non-empty subpixel clip [10.4, 20.4, 10.6, 20.6] still renders visible coverage at (10, 20).
    let subpixel = [10.4, 20.4, 10.6, 20.6];
    let subpixel_instances = [
        clipped_rect([0.0, 0.0, 64.0, 64.0], subpixel, RED),
    ];
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &subpixel_instances, (w, h));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let sub_px = target.read(&gpu.device);
    let at = ((20 * w + 10) * 4) as usize;
    assert!(
        sub_px[at + 2] > 0 && sub_px[at + 3] > 0,
        "non-empty subpixel clip must render red coverage at (10, 20), got BGRA={:?}",
        &sub_px[at..at + 4]
    );
}
