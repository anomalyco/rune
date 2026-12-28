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
            renderer.layers_fx().plan.iter().all(|l| l.planned == Planned::Hidden),
            "empty/inverted clip {clip:?} must mark every layer Planned::Hidden: {:?}",
            renderer.layers_fx().plan
        );
        assert!(
            renderer.layers_fx().planner.dispositions.iter().all(|&d| d == Disposition::Skip),
            "empty/inverted clip {clip:?} must skip every layer: {:?}",
            renderer.layers_fx().planner.dispositions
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
    assert_eq!(renderer.layers_fx().plan[0].planned, Planned::Inline);
    assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Render { .. }));
    assert_eq!(renderer.layer_stats().targets, 1);
}

#[test]
fn gpu_empty_fractional_clips_emit_zero_pixels_and_subpixel_clips_render() {
    let Some(gpu) = Gpu::test_headless() else { return };
    rune_render_fx::layers::register_layer_effects();
    let (w, h) = (64u32, 64u32);
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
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

#[test]
fn presence_scale_opacity_and_overshoot_reuse_layer_target_with_zero_extra_passes() {
    use crate::{Color, Cx, El, Env, Runtime, Spring, SpringPair, TextStyle, Transition, col, el, text};

    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (320u32, 240u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);

    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(320.0, 240.0)
            .child(el().absolute(0.0, 0.0).size(320.0, 240.0).fill(Color { r: 0.1, g: 0.15, b: 0.25, a: 1.0 }));
        if *open {
            root = root.child(
                col()
                    .key("detail")
                    .absolute(0.0, 0.0)
                    .size(320.0, 240.0)
                    .padding(16.0)
                    .gap(8.0)
                    .fill(Color { r: 0.85, g: 0.2, b: 0.2, a: 1.0 })
                    .transition(
                        Transition::opacity()
                            .combined(Transition::scale(0.97))
                            .springs(SpringPair::new(Spring::new(0.24, 0.0), Spring::new(0.20, 0.0))),
                    )
                    .child(text("Title").font(TextStyle::new(16.0, 600.0)).color(Color::WHITE))
                    .child(el().size(100.0, 40.0).fill(Color { r: 0.2, g: 0.7, b: 0.3, a: 1.0 })),
            );
        }
        root
    }

    let mut rt = Runtime::new(false, view, (w as f32, h as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|open, _| *open = true);

    let mut encoded_first = false;
    let mut reused_frames = 0usize;
    for step in 1..=12 {
        rt.frame(1.0 / 60.0);
        if !rt.instances.iter().any(|i| i.is_affine_layer()) {
            continue;
        }
        renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
        if !encoded_first {
            assert_eq!(renderer.layer_stats().extra_passes, 1, "first affine scale+opacity frame encodes once");
            encoded_first = true;
        } else {
            assert_eq!(
                renderer.layer_stats().extra_passes,
                0,
                "step {step}: animating opacity + scale must reuse cached layer target (extra_passes == 0)",
            );
            reused_frames += 1;
        }
        // Pipelined submit WITHOUT waiting on `device.poll(wait_indefinitely)`.
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        renderer.submit(&gpu.queue, enc);
    }
    assert!(encoded_first && reused_frames >= 4, "must verify pipelined reuse across >=4 frames, got {reused_frames}");

    // Spring overshoot (`scale > 1.0`, e.g. 1.004 -> 1.001) must NOT shrink viewport-bounded `vis`
    // and break `LayerRenderSig.rect_bits`.
    let make_overshoot = |k: f32, alpha: f32| {
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        let lt = LayerTransform::Affine([k, 0.0, 0.0, k, cx - k * cx, cy - k * cy]);
        vec![
            Instance::begin_layer([0.0, 0.0, w as f32, h as f32], NO_CLIP, LayerSpec { opacity: alpha, ..Default::default() })
                .with_layer_transform(lt),
            clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, RED),
            Instance::end_layer(),
        ]
    };
    let mut atlas = Atlas::new();
    let f0 = make_overshoot(0.97, 0.4);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f0, (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc);

    for (k, alpha) in [(1.004f32, 0.85), (1.002, 0.92), (1.001, 0.97)] {
        let f = make_overshoot(k, alpha);
        renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f, (w, h));
        assert_eq!(
            renderer.layer_stats().extra_passes,
            0,
            "overshoot scale={k} opacity={alpha} must keep LayerRenderSig stable",
        );
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        renderer.submit(&gpu.queue, enc);
    }

    // Held unsubmitted encoder must still fail closed (`extra_passes == 1`).
    let f_new = vec![
        Instance::begin_layer([0.0, 0.0, w as f32, h as f32], NO_CLIP, LayerSpec { opacity: 0.5, ..Default::default() }),
        clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, [0.0, 0.8, 0.2, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f_new, (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc_held = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_held, &target.view, [0.0; 4]);
    let f_new_fade = vec![
        Instance::begin_layer([0.0, 0.0, w as f32, h as f32], NO_CLIP, LayerSpec { opacity: 0.75, ..Default::default() }),
        clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, [0.0, 0.8, 0.2, 1.0]),
        Instance::end_layer(),
    ];
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &f_new_fade, (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1, "unsubmitted held encoder must fail closed");
    drop(enc_held);
}

#[test]
fn per_page_image_upload_invalidates_only_layers_sampling_that_page() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (64u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut images = ImageAtlas::default();

    // Fill page 0 with four 512x512 tiles so the next image lands on page 1.
    let p0_tiles: Vec<Pixels> = (0..4)
        .map(|_| {
            let p = Pixels::new();
            p.set(512, 512, [20, 40, 60, 255].repeat(512 * 512));
            p
        })
        .collect();
    let mut p0_placed = None;
    for p in &p0_tiles {
        let pl = images.place(p, [512.0; 2]).expect("place on page 0");
        assert_eq!(pl.page, 0);
        p0_placed = Some(pl);
    }
    let p0_placed = p0_placed.unwrap();

    let p1 = Pixels::new();
    p1.set(4, 4, [200, 10, 10, 255].repeat(16));
    let p1_placed = images.place(&p1, [4.0, 4.0]).expect("place on page 1");
    assert_eq!(p1_placed.page, 1);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let make_layer = |alpha: f32| {
        vec![
            Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec { opacity: alpha, ..Default::default() }),
            Instance {
                rect: [4.0, 4.0, 32.0, 32.0],
                radii: [0.0; 4],
                fill: [0.0, 0.0, 0.0, 1.0],
                border: [0.0; 4],
                params: [p0_placed.page as f32, KIND_IMAGE, 0.0, 1.0],
                uv: p0_placed.rect.map(|v| v as f32),
                clip: NO_CLIP,
                fade: [0; 4],
            },
            Instance::end_layer(),
        ]
    };

    // Frame 0: cold encode layer referencing only page 0.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &make_layer(0.4), (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc);

    // Mutate and upload ONLY page 1: page-0 layer MUST still reuse (`extra_passes == 0`).
    p1.set(4, 4, [10, 220, 10, 255].repeat(16));
    let p1_again = images.place(&p1, [4.0, 4.0]).expect("replace on page 1");
    assert_eq!(p1_again.page, 1);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &make_layer(0.7), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        0,
        "upload to unrelated image page 1 must not invalidate layer sampling only page 0",
    );

    // Mutate and upload page 0: page-0 layer MUST invalidate (`extra_passes == 1`).
    p0_tiles[3].set(512, 512, [90, 10, 200, 255].repeat(512 * 512));
    let p0_again = images.place(&p0_tiles[3], [512.0; 2]).expect("replace on page 0");
    assert_eq!(p0_again.page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &make_layer(0.85), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "upload to sampled image page 0 must invalidate layer reuse",
    );
}

#[test]
fn gpu_affine_presence_scale_reused_layer_matches_cold_reference_pixels() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (w, h) = (64u32, 64u32);
    let format = OFFSCREEN_FORMAT;
    let target = Offscreen::with_format(&gpu.device, w, h, format);
    let mut atlas = Atlas::new();

    let make_frame = |k: f32, alpha: f32| {
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        let lt = LayerTransform::Affine([k, 0.0, 0.0, k, cx - k * cx, cy - k * cy]);
        let mut layer = Instance::begin_layer(
            [4.0, 4.0, 56.0, 56.0],
            NO_CLIP,
            LayerSpec { opacity: alpha, ..Default::default() },
        )
        .with_layer_transform(lt);
        layer.fill[0] = 1.0;
        vec![
            clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, [0.1, 0.2, 0.4, 1.0]),
            layer,
            clipped_rect([4.0, 4.0, 56.0, 56.0], NO_CLIP, [0.9, 0.25, 0.15, 1.0]),
            clipped_rect([16.0, 16.0, 32.0, 32.0], NO_CLIP, [0.15, 0.85, 0.3, 1.0]),
            Instance::end_layer(),
        ]
    };

    let render_px = |r: &mut Renderer, atlas: &mut Atlas, inst: &[Instance]| -> Vec<u8> {
        r.prepare(&gpu.device, &gpu.queue, atlas, inst, (w, h));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0; 4]);
        target.copy(&mut enc);
        r.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };

    let mut warm = Renderer::new(&gpu.device, format);
    warm.attach_gpu(&gpu);
    let _first_px = render_px(&mut warm, &mut atlas, &make_frame(0.95, 0.4));
    assert_eq!(warm.layer_stats().extra_passes, 1);

    // Second frame animates both scale and opacity: reuses offscreen target and matches cold render.
    let f2 = make_frame(0.98, 0.75);
    warm.prepare(&gpu.device, &gpu.queue, &mut atlas, &f2, (w, h));
    assert_eq!(warm.layer_stats().extra_passes, 0, "affine scale+opacity transition must reuse target");
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    warm.draw(&mut enc, &target.view, [0.0; 4]);
    target.copy(&mut enc);
    warm.submit(&gpu.queue, enc);
    let reused_px = target.read(&gpu.device);

    let mut cold = Renderer::new(&gpu.device, format);
    cold.attach_gpu(&gpu);
    let cold_px = render_px(&mut cold, &mut atlas, &f2);
    let max_diff = reused_px.iter().zip(&cold_px).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "reused affine layer drifted from cold reference by {max_diff} LSB");
}

#[test]
fn dropped_or_held_encoder_with_unrelated_submit_and_detached_renderer_fail_closed() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (64u32, 64u32);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();

    let layer_frame = |alpha: f32, color: [f32; 4]| {
        vec![
            Instance::begin_layer(
                [0.0, 0.0, w as f32, h as f32],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, color),
            Instance::end_layer(),
        ]
    };
    let plain_bg = vec![clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, [0.1, 0.1, 0.1, 1.0])];

    // 1. Dropped enc1 + unrelated submit without an intervening prepare must fail closed.
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.5, [0.1, 0.8, 0.2, 1.0]), (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc1 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    drop(enc1);
    let enc2 = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, enc2);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.75, [0.1, 0.8, 0.2, 1.0]), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "dropped enc1 followed by unrelated submit must not skip unwritten target",
    );

    // 2. Held enc1 followed by an empty enc2 submit with NO intervening prepare must fail closed.
    let mut enc_held_direct = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_held_direct, &target.view, [0.0; 4]);
    let enc_empty = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, enc_empty);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.8, [0.1, 0.8, 0.2, 1.0]), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "held enc1 followed by empty submit without intervening prepare must not skip unwritten target",
    );
    assert!(
        !renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "held enc1 followed by empty submit without intervening prepare must keep skip_render == false",
    );
    drop(enc_held_direct);

    // 3. Held enc1 while Frame 2 hides the layer and submits enc2 must fail closed on Frame 3.
    let mut enc_held = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_held, &target.view, [0.0; 4]);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &plain_bg, (w, h));
    let mut enc_other = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_other, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_other);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.85, [0.1, 0.8, 0.2, 1.0]), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "held enc1 followed by hidden Frame 2 submit must not skip unwritten target on Frame 3",
    );
    drop(enc_held);

    // Once held encoders drop and a fresh frame prepares and submits cleanly, pipelined reuse recovers.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.88, [0.1, 0.8, 0.2, 1.0]), (w, h));
    let mut enc_ok = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_ok, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_ok);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.9, [0.1, 0.8, 0.2, 1.0]), (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        0,
        "after held encoders drop and a valid frame submits, pipelined reuse recovers",
    );
    assert!(
        renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "recovered target sets skip_render == true",
    );

    // 4. Standalone Renderer without `attach_gpu` stays fail-closed even after `submit`.
    let mut detached = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    detached.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.5, RED), (w, h));
    assert_eq!(detached.layer_stats().extra_passes, 1);
    let mut enc_det = gpu.device.create_command_encoder(&Default::default());
    detached.draw(&mut enc_det, &target.view, [0.0; 4]);
    detached.submit(&gpu.queue, enc_det);
    detached.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.8, RED), (w, h));
    assert_eq!(
        detached.layer_stats().extra_passes,
        1,
        "standalone Renderer without host_hooks must stay fail-closed",
    );
}

#[test]
fn hidden_cached_layer_invalidates_when_image_atlas_page_mutates_while_hidden() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (64u32, 64u32);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut images = ImageAtlas::default();

    let px = Pixels::new();
    px.set(4, 4, [240, 20, 20, 255].repeat(16));
    let placed = images.place(&px, [4.0, 4.0]).expect("place on page 0");
    assert_eq!(placed.page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let cached_scene = vec![
        cached_layer_begin([0.0, 0.0, 64.0, 64.0], NO_CLIP, 77, 1),
        Instance {
            rect: [4.0, 4.0, 32.0, 32.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            fade: [0; 4],
        },
        Instance::end_layer(),
    ];
    let hidden_scene = vec![clipped_rect([0.0, 0.0, 64.0, 64.0], NO_CLIP, [0.1, 0.1, 0.1, 1.0])];

    // Frame 1: populate cached El::cache target referencing image page 0.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_scene, (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc1 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc1);

    // Frame 2: hide cached layer so it moves into `retained` and clears GPU bind groups.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &hidden_scene, (w, h));
    let mut enc2 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc2);

    // Overwrite image atlas page 0 while the cached target is hidden in `retained`.
    px.set(4, 4, [20, 240, 40, 255].repeat(16));
    let placed2 = images.place(&px, [4.0, 4.0]).expect("replace on page 0");
    assert_eq!(placed2.page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    // Frame 3: re-show with the exact same cache key (77, 1) -> MUST re-render, never serve stale pixels.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_scene, (w, h));
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "hidden retained El::cache target must invalidate when its baked image page mutates",
    );
}

#[test]
fn late_out_of_order_submit_invalidates_target_reuse() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (64u32, 64u32);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);

    let layer_frame = |alpha: f32, color: [f32; 4]| {
        vec![
            Instance::begin_layer(
                [0.0, 0.0, w as f32, h as f32],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, color),
            Instance::end_layer(),
        ]
    };
    let content_a = [1.0, 0.1, 0.1, 1.0];
    let content_b = [0.1, 0.2, 1.0, 1.0];

    // 1. Encode content A into enc_a and hold enc_a without submitting.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.5, content_a), (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc_a = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_a, &target.view, [0.0; 4]);

    // 2. Encode & submit newer content B into enc_b (same target & projection).
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.5, content_b), (w, h));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc_b = gpu.device.create_command_encoder(&Default::default());
    assert_eq!(
        encode::EncoderKey::from_encoder(&enc_a),
        encode::EncoderKey::from_encoder(&enc_a),
        "collision-free EncoderKey must be stable for the same encoder",
    );
    assert_ne!(
        encode::EncoderKey::from_encoder(&enc_a),
        encode::EncoderKey::from_encoder(&enc_b),
        "collision-free EncoderKey must distinguish live encoders",
    );
    renderer.draw(&mut enc_b, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_b);

    // 3. Submit older held enc_a out of order: GPU texture is overwritten with A's pixels.
    renderer.submit(&gpu.queue, enc_a);

    // 4. Prepare content B again (same target & projection, animating opacity): MUST re-render!
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.75, content_b), (w, h));
    assert!(
        !renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "late out-of-order submit of older enc_a must invalidate target (skip_render == false)",
    );
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "late out-of-order submit of older enc_a must force content B to re-render",
    );

    // 5. After re-encoding and submitting content B cleanly, pipelined reuse recovers.
    let mut enc_c = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_c, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_c);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &layer_frame(0.85, content_b), (w, h));
    assert!(
        renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "cleanly submitted content B must recover pipelined reuse",
    );
    assert_eq!(renderer.layer_stats().extra_passes, 0);
}

#[test]
fn late_out_of_order_cached_submit_invalidates_reused_uncached_target() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (w, h) = (64u32, 64u32);
    let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);

    let px = Pixels::new();
    px.set(4, 4, [240, 20, 20, 255].repeat(16));
    let placed = images.place(&px, [4.0, 4.0]).expect("place on page 0");
    assert_eq!(placed.page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    let cached_a = vec![
        cached_layer_begin([0.0, 0.0, w as f32, h as f32], NO_CLIP, 91, 1),
        Instance {
            rect: [4.0, 4.0, 32.0, 32.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, 0.0, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip: NO_CLIP,
            fade: [0; 4],
        },
        Instance::end_layer(),
    ];
    let uncached_b = |alpha: f32| {
        vec![
            Instance::begin_layer(
                [0.0, 0.0, w as f32, h as f32],
                NO_CLIP,
                LayerSpec { opacity: alpha, ..Default::default() },
            ),
            clipped_rect([0.0, 0.0, w as f32, h as f32], NO_CLIP, [0.1, 0.2, 1.0, 1.0]),
            Instance::end_layer(),
        ]
    };

    // 1. Encode cached pass A into enc_a targeting slot S, and hold enc_a without submitting.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &cached_a, (w, h));
    assert!(matches!(
        renderer.layers_fx().planner.dispositions.as_slice(),
        [Disposition::Render { cache: Some(_), .. }]
    ));
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let slot_a_id = renderer.layers_fx().targets[0].as_ref().expect("cached layer target").identity;
    let mut enc_a = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_a, &target.view, [0.0; 4]);

    // 2. Invalidate A's image page so slot S loses its cache tag and is reused for uncached B.
    px.set(4, 4, [20, 240, 40, 255].repeat(16));
    let placed2 = images.place(&px, [4.0, 4.0]).expect("replace on page 0");
    assert_eq!(placed2.page, 0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &uncached_b(0.5), (w, h));
    assert!(matches!(
        renderer.layers_fx().planner.dispositions.as_slice(),
        [Disposition::Render { cache: None, .. }]
    ));
    assert_eq!(
        renderer.layers_fx().targets[0].as_ref().expect("uncached layer target").identity,
        slot_a_id,
        "uncached pass B must reuse physical target slot S from invalidated cached pass A",
    );
    assert_eq!(renderer.layer_stats().extra_passes, 1);
    let mut enc_b = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_b, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_b);

    // 3. Submit held cached enc_a late: GPU texture of slot S is overwritten with A's pixels.
    renderer.submit(&gpu.queue, enc_a);

    // 4. Prepare uncached B again: MUST re-render (skip_render == false), never reuse A's pixels.
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &uncached_b(0.75), (w, h));
    assert!(
        !renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "late out-of-order submit of cached enc_a must invalidate reused target (skip_render == false)",
    );
    assert_eq!(
        renderer.layer_stats().extra_passes,
        1,
        "late out-of-order submit of cached enc_a must force uncached B to re-render",
    );

    // 5. After re-encoding and submitting uncached B cleanly, pipelined reuse recovers.
    let mut enc_c = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc_c, &target.view, [0.0; 4]);
    renderer.submit(&gpu.queue, enc_c);
    renderer.prepare(&gpu.device, &gpu.queue, &mut atlas, &uncached_b(0.85), (w, h));
    assert!(
        renderer.layers_fx().targets[0].as_ref().expect("active layer target").skip_render,
        "cleanly submitted uncached B must recover pipelined reuse",
    );
    assert_eq!(renderer.layer_stats().extra_passes, 0);
}

#[test]
fn draw_layer_range_binary_search_matches_linear_scan_across_nested_and_culled_ranges() {
    let mk_layer = |begin: u32, end: u32, parent: Option<usize>| Layer {
        begin, end, parent,
        edges: [0.0, 0.0, 10.0, 10.0], vis: [0.0, 0.0, 10.0, 10.0], clip: NO_CLIP, limit: NO_CLIP,
        fade: [0; 4], opacity: 1.0, blend: Blend::SourceOver, blend_mode: BlendMode::Normal, isolated: false, filter: crate::render::LayerFilter::Linear, mips: false,
        blur: 0.0, blur_atlas: false, shader: None, mask: None, motion_blur: None, motion_blur_reach: [0.0; 2], drop_shadow: None, drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        scroll_fade_blur: None, fade_stops: None, support: 0.0, cache: None, cached_hit: false,
        planned: Planned::Inline, turn: None, free: false, hw_bilinear: false,
        frame: [0.0; 4], hole: [0.0; 4], inline_cutout: cutout::InlineCutout::None, dither: Default::default(),
    };
    let plan = vec![
        mk_layer(5, 40, None), mk_layer(8, 18, Some(0)), mk_layer(10, 14, Some(1)),
        mk_layer(22, 35, Some(0)), mk_layer(50, 60, None), mk_layer(80, 120, None),
        mk_layer(85, 95, Some(5)), mk_layer(100, 110, Some(5)),
    ];
    let linear = |range: std::ops::Range<u32>| -> Vec<usize> {
        let mut out = Vec::new();
        let mut cursor = range.start;
        for (i, l) in plan.iter().enumerate() {
            if l.begin < cursor || l.begin >= range.end { continue; }
            out.push(i);
            cursor = l.end + 1;
        }
        out
    };
    for r in [0..0, 0..5, 0..130, 6..40, 9..18, 41..50, 41..65, 50..61, 61..80, 81..120, 121..140] {
        assert_eq!(encode::plan_indices_in_range(&plan, r.clone()), linear(r.clone()), "range {r:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn can_keep_unchanged_layers_retains_masked_scroll_fade_blur_and_tiled_and_fails_closed() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    rune_render_fx::layers::register_layer_effects();
    let mut atlas = Atlas::new();
    let confirm = |renderer: &Renderer| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut enc);
        renderer.submit(&gpu.queue, enc);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll device");
    };

    // 0. Detached renderer (host_hooks == None) must fail closed even after submit/poll.
    {
        let mut detached = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mask = LayerMaskDraw::new(0, [0.0, 0.0, 64.0, 64.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
        let mut begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 64.0, 64.0], LayerSpec::default());
        begin.params[3] = LAYER_MASK_PARAM;
        begin.uv = pack_u64_f32(mask.state_hash);
        let instances = vec![begin, clipped_rect([4.0, 4.0, 40.0, 40.0], NO_CLIP, RED), Instance::end_layer()];
        detached.set_layer_masks(std::slice::from_ref(&mask));
        detached.next_instances(1, None, &instances);
        detached.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (128, 128));
        confirm(&detached);
        let staging = detached.uploads.staging.as_ref().expect("staging").clone();
        assert!(!detached.can_keep_unchanged_layers(instances.len(), (128, 128), &staging), "detached renderer must fail closed");
    }

    // 1. Masked layer: fails closed while unconfirmed or held across prepare_ui, retains once confirmed.
    {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let mask = LayerMaskDraw::new(0, [0.0, 0.0, 64.0, 64.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
        let mut begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 64.0, 64.0], LayerSpec::default());
        begin.params[3] = LAYER_MASK_PARAM;
        begin.uv = pack_u64_f32(mask.state_hash);
        let mut instances = vec![
            begin,
            clipped_rect([4.0, 4.0, 40.0, 40.0], NO_CLIP, RED),
            Instance::end_layer(),
            clipped_rect([72.0, 8.0, 20.0, 20.0], NO_CLIP, RED),
        ];
        renderer.set_layer_masks(std::slice::from_ref(&mask));
        renderer.next_instances(1, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (128, 128));
        let staging = renderer.uploads.staging.as_ref().expect("staging").clone();
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging), "unconfirmed mask upload must fail closed");

        // A held unsubmitted encoder keeps mask confirmation false even after prepare_ui swaps unsubmitted_flush.
        let mut held = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut held);
        instances[3].fill = [0.0, 0.5, 0.5, 1.0];
        renderer.next_instances(2, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (128, 128));
        assert_eq!(renderer.layers_fx().prepares, 2, "held unsubmitted encoder must not retain masked plan");
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging));
        drop(held);
        // Drain Frame 2's pending descriptor batch before Frame 3 stages a fresh post-loss epoch.
        confirm(&renderer);

        // Clean prepare + submit + poll confirms mask uniforms so outside-layer edits retain the plan.
        renderer.next_instances(3, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (128, 128));
        let prepares_confirmed = renderer.layers_fx().prepares;
        confirm(&renderer);
        assert!(renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging));

        instances[3].fill = [0.0, 1.0, 0.0, 1.0];
        renderer.next_instances(4, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (128, 128));
        assert_eq!(renderer.layers_fx().prepares, prepares_confirmed, "confirmed masked plan must be retained");

        let mask_changed = LayerMaskDraw::new(0, [0.0, 0.0, 64.0, 64.0], 0.5, &[(0.0, 0.0), (1.0, 1.0)]);
        renderer.set_layer_masks(&[mask_changed]);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging));
        renderer.set_layer_masks(std::slice::from_ref(&mask));
        assert!(renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging));

        renderer.layers_fx_mut().forget_descriptors();
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (128, 128), &staging));
    }

    // 2. Scroll-fade-blur: promotes skip_render on Frame 2, then retains Frame 3+ with zero blur passes.
    {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let mk_sfb = |sigma: f32| {
            LayerScrollFadeBlurDraw::new(
                0,
                [0.0, 0.0, 128.0, 128.0],
                [
                    ScrollFadeBlurEdge::default(),
                    ScrollFadeBlurEdge { strip_width_px: 24.0, sigma_edge_px: sigma },
                    ScrollFadeBlurEdge::default(),
                    ScrollFadeBlurEdge::default(),
                ],
            )
            .expect("active top strip")
        };
        let sfb = mk_sfb(4.0);
        let mut begin = Instance::begin_layer([0.0, 0.0, 128.0, 128.0], [0.0, 0.0, 128.0, 128.0], LayerSpec::default());
        begin.params[3] = LAYER_SCROLL_FADE_BLUR_PARAM;
        begin.uv = pack_u64_f32(sfb.state_hash);
        let mut instances = vec![
            begin,
            clipped_rect([4.0, 4.0, 120.0, 120.0], NO_CLIP, RED),
            Instance::end_layer(),
            clipped_rect([0.0, 136.0, 20.0, 20.0], NO_CLIP, RED),
        ];
        renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&sfb));
        renderer.next_instances(1, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (160, 160));
        assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::ScrollFadeBlur { .. }));
        let staging = renderer.uploads.staging.as_ref().expect("staging").clone();
        // Frame 1: strip has skip_render == false, so plan must not retain before promoting skip_render.
        confirm(&renderer);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (160, 160), &staging));

        // Frame 2: prepare_scroll_fade_blurs promotes skip_render = true; Frame 3+ retains with 0 extra passes.
        renderer.next_instances(2, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (160, 160));
        assert_eq!(renderer.layers_fx().prepares, 2);
        assert_eq!(renderer.layer_stats().extra_passes, 0, "Frame 2 must promote strip skip_render = true");
        assert!(renderer.can_keep_unchanged_layers(instances.len(), (160, 160), &staging));

        instances[3].fill = [0.0, 0.0, 1.0, 1.0];
        renderer.next_instances(3, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (160, 160));
        assert_eq!(renderer.layers_fx().prepares, 2, "promoted scroll-fade-blur plan must retain on outside edit");
        assert_eq!(renderer.layer_stats().extra_passes, 0);

        renderer.set_fade_stops([0.1, 0.9]);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (160, 160), &staging));
        renderer.set_fade_stops([0.0, 0.0]);
        assert!(renderer.can_keep_unchanged_layers(instances.len(), (160, 160), &staging));
        renderer.set_layer_scroll_fade_blurs(&[mk_sfb(6.0)]);
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (160, 160), &staging));
    }

    // 3. Tiled cached layer: fails closed while unconfirmed/needs_render, retains once confirmed, fails closed on forget/evict.
    {
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        let mut instances = vec![
            cached_layer_begin([0.0, 0.0, 5000.0, 5000.0], [0.0, 0.0, 256.0, 256.0], 77, 1),
            clipped_rect([8.0, 8.0, 120.0, 120.0], NO_CLIP, RED),
            Instance::end_layer(),
            clipped_rect([260.0, 8.0, 20.0, 20.0], NO_CLIP, RED),
        ];
        renderer.next_instances(1, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (320, 320));
        assert!(matches!(renderer.layers_fx().planner.dispositions[0], Disposition::Tiled { .. }));
        let staging = renderer.uploads.staging.as_ref().expect("staging").clone();
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (320, 320), &staging));
        confirm(&renderer);

        renderer.next_instances(2, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (320, 320));
        assert_eq!(renderer.layers_fx().prepares, 2);
        confirm(&renderer);
        assert!(renderer.can_keep_unchanged_layers(instances.len(), (320, 320), &staging));

        instances[3].fill = [0.2, 0.8, 0.2, 1.0];
        renderer.next_instances(3, None, &instances);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &instances, (320, 320));
        assert_eq!(renderer.layers_fx().prepares, 2, "confirmed resident tiled plan must retain on outside edit");

        renderer.layers_fx_mut().forget_descriptors();
        assert!(!renderer.can_keep_unchanged_layers(instances.len(), (320, 320), &staging));
    }
}
