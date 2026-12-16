use super::{SurfaceDamagePlan, changed_surfaces_in_plain_scopes};
use crate::*;
use rune_media::native_surface::{
    ByteFrame, ColorInfo, Format, NativeSurface, SurfaceDraw, SurfaceFit,
};

struct LiveHostHooks;

impl crate::HostDeviceHooks for LiveHostHooks {
    fn is_lost(&self) -> bool { false }
    fn error_gen(&self) -> u64 { 0 }
    #[cfg(not(target_arch = "wasm32"))]
    fn is_lost_or_terminal_failed(&self) -> bool { false }
    #[cfg(not(target_arch = "wasm32"))]
    fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
}

fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        desc.backends = rune_gpu::Backends::DX12;
    }
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let pick = match rune_gpu::pick::pick(&instance, None, false) {
        Ok(pick) => pick,
        Err(err) => {
            rune_gpu::skip_test_without_gpu(&err);
            return None;
        }
    };
    let limits = rune_gpu::Limits::downlevel_defaults()
        .using_resolution(pick.adapter.limits())
        .using_alignment(pick.adapter.limits());
    let (device, queue) =
        rune_core::task::block_on(pick.adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("rune-render-surfaces-test"),
            required_features: rune_gpu::backend::free_features(&pick.adapter),
            required_limits: limits,
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()?;
    Some((device, queue))
}

fn plain_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn solid_byte_frame(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        plane.extend_from_slice(&bgra);
    }
    ByteFrame::new(
        width,
        height,
        Format::Bgra,
        ColorInfo::default(),
        [plane, Vec::new()],
    )
}

#[test]
fn changed_surfaces_in_plain_scopes_accepts_root_and_plain_layers_and_rejects_blurred_or_turned() {
    let plain_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            ..LayerSpec::default()
        },
    );
    let blurred_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            blur: 6.0,
            ..LayerSpec::default()
        },
    );
    let turned_open = plain_open.turned(0.25, [16.0, 16.0]);
    let close = Instance::end_layer();
    let child = plain_rect([4.0, 4.0, 16.0, 16.0], [1.0; 4]);

    let plain_scene = [plain_open, child, close];
    assert!(changed_surfaces_in_plain_scopes(
        &plain_scene,
        &[0, 1, 2, 3]
    ));

    let blur_scene = [blurred_open, child, close];
    assert!(changed_surfaces_in_plain_scopes(&blur_scene, &[0, 3]));
    assert!(!changed_surfaces_in_plain_scopes(&blur_scene, &[1]));
    assert!(!changed_surfaces_in_plain_scopes(&blur_scene, &[2]));

    let turn_scene = [turned_open, child, close];
    assert!(!changed_surfaces_in_plain_scopes(&turn_scene, &[1]));
}

#[test]
fn prepare_surfaces_preserves_unrelated_layer_render_reuse_and_admits_stationary_fade_stops() {
    let Some((device, queue)) = test_gpu() else {
        return;
    };
    crate::layers::register_layer_effects();
    crate::backdrop_blur::register_backdrop_blur();
    let size = (128u32, 64u32);
    let mut atlas = Atlas::new();
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));

    // Layer 0 (indices 0..=2): half-opacity isolated layer WITH custom fade_stops, NO surface.
    // Layer 1 (indices 3..=5): half-opacity isolated layer enclosing a NativeSurface at before_instance = 5.
    let spec = LayerSpec {
        opacity: 0.6,
        ..LayerSpec::default()
    };
    let l0_open = Instance::begin_layer([0.0, 0.0, 48.0, 48.0], [0.0, 0.0, 48.0, 48.0], spec)
        .with_fade_stops([0.2, 0.85]);
    let l0_rect = plain_rect([4.0, 4.0, 32.0, 32.0], [1.0, 0.0, 0.0, 1.0]);
    let l1_open = Instance::begin_layer([64.0, 0.0, 48.0, 48.0], [64.0, 0.0, 112.0, 48.0], spec);
    let l1_rect = plain_rect([68.0, 4.0, 16.0, 16.0], [0.0, 1.0, 0.0, 1.0]);
    let close = Instance::end_layer();
    let instances = [l0_open, l0_rect, close, l1_open, l1_rect, close];

    let surface = NativeSurface::new();
    surface
        .push_bytes(solid_byte_frame(16, 16, [255, 0, 0, 255]), 1)
        .unwrap();
    let draws = [SurfaceDraw {
        fit: SurfaceFit::Fill,
        before_instance: 5,
        clip: [64.0, 0.0, 112.0, 48.0],
        ..SurfaceDraw::new(surface.clone(), [80.0, 8.0, 24.0, 24.0])
    }];

    let target = Offscreen::new(&device, size.0, size.1);

    // Frame 1: initial encode + submit confirms Layer 0's offscreen target and custom fade_stops globals.
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).unwrap();

    // Stationary custom `fade_stops` layer must now pass `can_keep_unchanged_layers`!
    let staging = renderer.uploads.staging(&device, &queue);
    assert!(
        renderer.can_keep_unchanged_layers(instances.len(), size, &staging),
        "stationary layer with custom fade_stops must keep unchanged layer plan"
    );
    assert!(
        renderer.layers.targets[0]
            .as_ref()
            .unwrap()
            .rendered_sig
            .is_some(),
        "Layer 0 (no surface) must retain its rendered_sig"
    );

    // Frame 2: NativeSurface inside Layer 1 advances! Layer 0's rendered_sig MUST stay intact!
    surface
        .push_bytes(solid_byte_frame(16, 16, [0, 255, 0, 255]), 2)
        .unwrap();
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    assert!(
        renderer.layers.targets[0]
            .as_ref()
            .unwrap()
            .rendered_sig
            .is_some(),
        "advancing a surface in Layer 1 must NOT invalidate unrelated Layer 0"
    );
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    assert!(
        renderer.layers.targets[0].as_ref().unwrap().skip_render,
        "unrelated Layer 0 must skip re-encoding its offscreen pass"
    );
    let passes_before = renderer
        .layer_encode_passes
        .load(std::sync::atomic::Ordering::Relaxed);
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc2);
    let passes_delta = renderer
        .layer_encode_passes
        .load(std::sync::atomic::Ordering::Relaxed)
        - passes_before;
    assert_eq!(
        passes_delta, 1,
        "only Layer 1 (enclosing the surface) should encode a layer pass"
    );
}

#[test]
fn native_surface_allows_partial_damage_when_stationary_and_localizes_dirty_subrects() {
    let Some((device, queue)) = test_gpu() else {
        return;
    };
    let size = (128u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut atlas = Atlas::new();
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_retained_damage_policy(damaged::RetainedDamagePolicy::Standard);

    let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("surface-partial-dst"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target = Offscreen::from_texture(dst_tex).with_readback(&device);

    let surface = NativeSurface::new();
    surface
        .push_bytes(solid_byte_frame(32, 32, [0, 0, 255, 255]), 1)
        .unwrap();
    let draws = [SurfaceDraw {
        fit: SurfaceFit::Fill,
        before_instance: 1,
        ..SurfaceDraw::new(surface.clone(), [64.0, 16.0, 32.0, 32.0])
    }];
    let mut instances = [
        plain_rect([0.0, 0.0, 128.0, 64.0], [0.1, 0.1, 0.1, 1.0]),
        plain_rect([8.0, 8.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0]),
    ];

    // Frame 1: initial whole frame.
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    assert!(matches!(
        renderer.plan_surface_damage(&instances, size),
        SurfaceDamagePlan::Rects(_)
    ));
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, clear);
    assert!(renderer.damage_drawn().is_err());
    renderer.submit(&queue, enc1);

    // Frames 2..=4: surface is unchanged -> 0 surface damage rects, non_spatial_in_place is Ok(()),
    // and partial UI edits prime direct (2), allocate & catch up whole (3), then draw Partial (4)!
    for (step, green) in [(2, 0.4f32), (3, 0.7f32), (4, 0.9f32)] {
        instances[1].fill = [0.0, green, 0.0, 1.0];
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        assert_eq!(
            renderer.plan_surface_damage(&instances, size),
            SurfaceDamagePlan::Unchanged,
            "frame {step}: unchanged NativeSurface must emit Unchanged"
        );
        assert_eq!(renderer.non_spatial_in_place(false), Ok(()));
        renderer.arm_damage_culled(
            &device,
            &queue,
            &instances,
            &[[7, 7, 18, 18]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        let drawn = renderer.damage_drawn();
        renderer.submit(&queue, enc);
        if step < 4 {
            assert_eq!(drawn, Ok(KeptDraw::Whole));
        } else {
            assert_eq!(drawn, Ok(KeptDraw::Partial));
        }
    }

    // Frame 4: sequential ByteFrame with a 4x4 dirty sub-rect [8, 8, 4, 4] inside the 32x32 surface
    // at [64, 16, 32, 32] -> maps to a small localized screen rect around [72..76, 24..28] and draws Partial!
    let mut sub_plane = solid_byte_frame(32, 32, [0, 0, 255, 255]).planes;
    for y in 8..12usize {
        for x in 8..12usize {
            let idx = (y * 32 + x) * 4;
            sub_plane[0][idx..idx + 4].copy_from_slice(&[0, 255, 0, 255]); // green in BGRA
        }
    }
    surface
        .push_dirty_bytes(
            ByteFrame::new(32, 32, Format::Bgra, ColorInfo::default(), sub_plane)
                .with_predecessor_frame_id(1)
                .with_dirty_rects(vec![[8, 8, 4, 4]]),
            2,
        )
        .unwrap();
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    let SurfaceDamagePlan::Rects(s_rects) = renderer.plan_surface_damage(&instances, size) else {
        panic!("expected localized SurfaceDamagePlan::Rects");
    };
    assert_eq!(s_rects.len(), 1);
    let r = s_rects[0];
    let xywh = [r[0], r[1], r[2] - r[0], r[3] - r[1]];
    assert!(
        xywh[2] <= 10 && xywh[3] <= 10,
        "expected tight mapped sub-rect, got {xywh:?}"
    );
    renderer.arm_damage_culled(
        &device,
        &queue,
        &instances,
        &[xywh],
        clear,
        size,
        OFFSCREEN_FORMAT,
        true,
    );
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    let mut enc4 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc4, &target.view, clear);
    let drawn4 = renderer.damage_drawn();
    target.copy(&mut enc4);
    renderer.submit(&queue, enc4);
    assert_eq!(drawn4, Ok(KeptDraw::Partial));
    let px = target.read(&device);
    let center_sub = ((26 * size.0 + 74) * 4) as usize;
    let untouched_surface = ((20 * size.0 + 66) * 4) as usize;
    assert_eq!(
        &px[center_sub..center_sub + 4],
        &[0, 255, 0, 255],
        "dirty sub-rect updated to green"
    );
    assert_eq!(
        &px[untouched_surface..untouched_surface + 4],
        &[255, 0, 0, 255],
        "rest of surface stayed red"
    );

    // Frame 5: shifting `before_instance` (painter order relative to UI instances) without pushing
    // a new frame MUST emit full-footprint surface damage rather than reporting `Unchanged`.
    let reordered_draws = [SurfaceDraw {
        fit: SurfaceFit::Fill,
        before_instance: 2,
        ..SurfaceDraw::new(surface.clone(), [64.0, 16.0, 32.0, 32.0])
    }];
    renderer.prepare_surfaces(&device, &queue, &reordered_draws, size);
    assert!(
        matches!(
            renderer.plan_surface_damage(&instances, size),
            SurfaceDamagePlan::Rects(_)
        ),
        "changing before_instance must invalidate the surface footprint"
    );
    assert_eq!(renderer.first_changed_surface_before(), Some(1));
    let mut enc5 = device.create_command_encoder(&Default::default());
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    renderer.draw(&mut enc5, &target.view, clear);
    renderer.submit(&queue, enc5);

    // Frame 6: enclosing `Kind::Layer` wraps the stationary surface at the same `before_instance = 2`:
    // `plan_surface_damage` detects the enclosing layer membership change!
    let plain_layer = Instance::begin_layer(
        [0.0, 0.0, 128.0, 64.0],
        [0.0, 0.0, 128.0, 64.0],
        LayerSpec {
            opacity: 0.5,
            ..LayerSpec::default()
        },
    );
    let layered_instances = [plain_layer, instances[0], Instance::end_layer()];
    renderer.prepare_surfaces(&device, &queue, &reordered_draws, size);
    assert!(
        matches!(
            renderer.plan_surface_damage(&layered_instances, size),
            SurfaceDamagePlan::Rects(_)
        ),
        "enclosing Kind::Layer membership change must emit surface damage"
    );
}

#[test]
fn changed_surface_under_backdrop_blur_clamps_prefix_and_rejects_partial_halo_redraw() {
    let Some((device, queue)) = test_gpu() else {
        return;
    };
    crate::layers::register_layer_effects();
    crate::backdrop_blur::register_backdrop_blur();
    let size = (128u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut atlas = Atlas::new();
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_retained_damage_policy(damaged::RetainedDamagePolicy::Standard);

    let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("surface-blur-halo-dst"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target = Offscreen::from_texture(dst_tex);

    // Surface draws at `before_instance = 1` ([40, 16, 24, 24]); `BackdropBlur` at index `1`
    // ([56, 16, 32, 24], radius 12) samples the surface inside its backdrop/halo!
    let surface = NativeSurface::new();
    surface
        .push_bytes(solid_byte_frame(24, 24, [255, 0, 0, 255]), 1)
        .unwrap();
    let draws = [SurfaceDraw {
        fit: SurfaceFit::Fill,
        before_instance: 1,
        ..SurfaceDraw::new(surface.clone(), [40.0, 16.0, 24.0, 24.0])
    }];
    let blur = Instance {
        rect: [56.0, 16.0, 32.0, 24.0],
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut instances = [
        plain_rect([0.0, 0.0, 128.0, 64.0], [0.1, 0.1, 0.1, 1.0]),
        blur,
        plain_rect([4.0, 4.0, 8.0, 8.0], [1.0, 1.0, 1.0, 1.0]),
    ];

    // Frame 1: initial whole frame introducing the surface so subsequent frames see it stationary.
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    let _ = renderer.plan_surface_damage(&instances, size);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    let mut enc0 = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc0, &target.view, clear);
    renderer.submit(&queue, enc0);

    // Prime direct, allocate & catch up whole, then draw partial while the surface is stationary.
    for green in [0.4f32, 0.6f32, 0.8f32] {
        instances[2].fill = [0.0, green, 0.0, 1.0];
        renderer.prepare_surfaces(&device, &queue, &draws, size);
        let _ = renderer.plan_surface_damage(&instances, size);
        renderer.arm_damage_culled(
            &device,
            &queue,
            &instances,
            &[[3, 3, 10, 10]],
            clear,
            size,
            OFFSCREEN_FORMAT,
            true,
        );
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        renderer.submit(&queue, enc);
    }
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));

    // Now advance the NativeSurface underneath/adjacent to the BackdropBlur (`before_instance = 1 <= blur.at = 1`)
    // without changing any `Instance`: `check_armed_in_place` MUST clamp `first_changed` to `1` and
    // decline partial redraw (`Err("backdrop blur")`) so the BackdropBlur re-samples the new surface pixels!
    surface
        .push_bytes(solid_byte_frame(24, 24, [0, 255, 0, 255]), 2)
        .unwrap();
    renderer.prepare_surfaces(&device, &queue, &draws, size);
    let SurfaceDamagePlan::Rects(s_rects) = renderer.plan_surface_damage(&instances, size) else {
        panic!("expected surface damage rects");
    };
    let r = s_rects[0];
    renderer.arm_damage_culled(
        &device,
        &queue,
        &instances,
        &[[r[0], r[1], r[2] - r[0], r[3] - r[1]]],
        clear,
        size,
        OFFSCREEN_FORMAT,
        true,
    );
    renderer.note_armed_dirty_image(&instances, renderer.first_changed_surface_before());
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, clear);
    assert_eq!(
        renderer.damage_drawn(),
        Err("backdrop blur"),
        "changed surface painted before BackdropBlur and intersecting its halo must decline partial redraw"
    );
    renderer.submit(&queue, enc);
}

#[test]
fn frameless_surface_draws_do_not_build_surface_renderer_until_first_frame_arrives() {
    let Some((device, queue)) = test_gpu() else {
        return;
    };
    let size = (32u32, 32u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    let draw = SurfaceDraw::new(surface.clone(), [0.0, 0.0, 16.0, 16.0]);

    let done_fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_flag = done_fired.clone();
    renderer.build_surfaces(&device, std::slice::from_ref(&draw), move || {
        done_flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    assert!(
        !renderer.surfaces_pending(),
        "build_surfaces must not start compiling when every draw has latest().is_none()"
    );
    assert!(renderer.surfaces.is_none());
    assert!(renderer.surfaces_building.is_none());
    assert!(!done_fired.load(std::sync::atomic::Ordering::SeqCst));

    renderer.prepare_surfaces(&device, &queue, std::slice::from_ref(&draw), size);
    assert!(
        renderer.surfaces.is_none(),
        "prepare_surfaces must not eagerly construct SurfaceRenderer for frameless draws"
    );

    // Once frame 0 arrives, build_surfaces starts async compilation and fires its follow-up wake,
    // and prepare_surfaces installs SurfaceRenderer once ready.
    surface
        .push_bytes(solid_byte_frame(8, 8, [0, 255, 0, 255]), 1)
        .unwrap();
    let (built_tx, built_rx) = std::sync::mpsc::sync_channel(1);
    renderer.build_surfaces(&device, std::slice::from_ref(&draw), move || {
        built_tx.send(()).ok();
    });
    built_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("build_surfaces must fire follow-up wake once frame 0 triggers pipeline build");
    renderer.prepare_surfaces(&device, &queue, &[draw], size);
    assert!(
        renderer.surfaces.is_some(),
        "prepare_surfaces must construct SurfaceRenderer once a draw has a frame"
    );
    assert!(renderer.has_any_surfaces());

    // Clearing draws and trimming idle surfaces leaves zero active draws cleanly.
    renderer.prepare_surfaces(&device, &queue, &[], size);
    renderer.trim_unused_surfaces();
    assert!(!renderer.has_any_surfaces());
    assert!(!renderer.has_active_surfaces());
}

#[test]
fn give_back_and_trim_unused_trim_surfaces_and_retire_idle_completion() {
    let Some((device, queue)) = test_gpu() else {
        return;
    };
    let size = (32u32, 32u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut atlas = Atlas::new();
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let dst_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("surface-trim-dst"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let target = Offscreen::from_texture(dst_tex);
    let instances = [plain_rect([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 0.0, 1.0])];

    let surface = NativeSurface::new();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    surface.set_observer(std::sync::Arc::new(move |t| {
        if t.completed_at.is_some() {
            done_tx.send(t.frame_id).ok();
        }
    }));
    let draws = [SurfaceDraw::new(surface.clone(), [0.0, 0.0, 16.0, 16.0])];

    let draw_frame = |renderer: &mut Renderer, atlas: &mut Atlas, draws: &[SurfaceDraw]| {
        renderer.prepare_surfaces(&device, &queue, draws, size);
        renderer.prepare_ui(&device, &queue, atlas, &instances, size);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        renderer.submit(&queue, enc);
    };
    let wait_completion_retired = |renderer: &Renderer| {
        let deadline = rune_core::time::now() + std::time::Duration::from_secs(10);
        while renderer
            .surfaces
            .as_ref()
            .is_some_and(rune_media::native_surface::SurfaceRenderer::completion_spawned)
            && rune_core::time::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            !renderer.surfaces.as_ref().unwrap().completion_spawned(),
            "idle video completion worker must retire"
        );
    };

    // Build a 2-slot ByteRing + active completion worker across two frames, then one stationary frame.
    surface
        .push_bytes(solid_byte_frame(16, 16, [255, 0, 0, 255]), 1)
        .unwrap();
    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(1));

    surface
        .push_bytes(solid_byte_frame(16, 16, [0, 255, 0, 255]), 2)
        .unwrap();
    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(2));

    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(2));
    assert!(renderer.surfaces.as_ref().unwrap().completion_spawned());
    assert!(
        renderer.surfaces.as_ref().unwrap().residency().evictable_bytes > 0,
        "2-slot ByteRing should expose an evictable standby slot before trim"
    );

    let mut resident = std::collections::HashMap::new();
    let images = ImageAtlas::default();
    renderer.trim_unused(&mut resident, &images);
    assert_eq!(
        renderer.surfaces.as_ref().unwrap().residency().evictable_bytes,
        0,
        "Renderer::trim_unused must trim idle ByteRing standby slots"
    );

    // Grow back to 2 slots, settle stationary, and verify Renderer::give_back trims surfaces too.
    surface
        .push_bytes(solid_byte_frame(16, 16, [0, 0, 255, 255]), 3)
        .unwrap();
    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(3));
    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(3));
    assert!(renderer.surfaces.as_ref().unwrap().residency().evictable_bytes > 0);
    renderer.give_back(false, &mut resident, &images);
    assert_eq!(
        renderer.surfaces.as_ref().unwrap().residency().evictable_bytes,
        0,
        "Renderer::give_back must trim idle ByteRing standby slots"
    );

    // Clearing draws + give_back retires completion and drops unshown surface residency to zero.
    renderer.prepare_surfaces(&device, &queue, &[], size);
    renderer.give_back(false, &mut resident, &images);
    wait_completion_retired(&renderer);
    assert_eq!(renderer.surfaces.as_ref().unwrap().residency().allocated_bytes, 0);

    // A new surface frame respawns completion cleanly, and clearing + trim_unused retires it again.
    surface
        .push_bytes(solid_byte_frame(16, 16, [255, 255, 0, 255]), 4)
        .unwrap();
    draw_frame(&mut renderer, &mut atlas, &draws);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(10)), Ok(4));
    assert!(renderer.surfaces.as_ref().unwrap().completion_spawned());

    renderer.prepare_surfaces(&device, &queue, &[], size);
    renderer.trim_unused(&mut resident, &images);
    wait_completion_retired(&renderer);
    assert_eq!(renderer.surfaces.as_ref().unwrap().residency().allocated_bytes, 0);
}
