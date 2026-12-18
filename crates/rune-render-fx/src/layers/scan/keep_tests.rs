//! Unit tests for inline-only `layers_kept` reuse (`Renderer::try_keep_inline_only_layers`) and
//! fail-closed parity against full `Renderer::prepare_layers_inner`.

#![cfg(not(target_arch = "wasm32"))]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use bytemuck::Zeroable;

use super::LayersScanFxExt as _;
use crate::layers::Disposition;
use crate::{
    Blend, BlendMode, Instance, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT,
    Offscreen, Renderer,
};

fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph_inst(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 0.0],
        uv: [0.0, 0.0, 8.0, 12.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn inline_layer(bounds: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance::begin_layer(bounds, clip, LayerSpec::default())
}

fn assert_inline_plan_parity(got: &Renderer, reference: &Renderer, ctx: &str) {
    assert_eq!(got.layers_fx().plan.len(), reference.layers_fx().plan.len(), "{ctx}: plan len");
    assert_eq!(
        got.layers_fx().planner.dispositions, reference.layers_fx().planner.dispositions,
        "{ctx}: dispositions"
    );
    assert_eq!(got.layers.top_scopes, reference.layers.top_scopes, "{ctx}: top_scopes");
    assert_eq!(
        got.layers.hazards.entries, reference.layers.hazards.entries,
        "{ctx}: hazards.entries"
    );
    assert_eq!(
        got.layers.hazards.scopes, reference.layers.hazards.scopes,
        "{ctx}: hazards.scopes"
    );
    for (i, (a, b)) in got.layers_fx().plan.iter().zip(&reference.layers_fx().plan).enumerate() {
        assert_eq!(a.begin, b.begin, "{ctx}: plan[{i}].begin");
        assert_eq!(a.end, b.end, "{ctx}: plan[{i}].end");
        assert_eq!(a.parent, b.parent, "{ctx}: plan[{i}].parent");
        assert_eq!(a.clip.map(f32::to_bits), b.clip.map(f32::to_bits), "{ctx}: plan[{i}].clip");
        assert_eq!(
            a.limit.map(f32::to_bits),
            b.limit.map(f32::to_bits),
            "{ctx}: plan[{i}].limit"
        );
        assert_eq!(a.vis.map(f32::to_bits), b.vis.map(f32::to_bits), "{ctx}: plan[{i}].vis");
        assert_eq!(a.edges.map(f32::to_bits), b.edges.map(f32::to_bits), "{ctx}: plan[{i}].edges");
        assert_eq!(a.planned, b.planned, "{ctx}: plan[{i}].planned");
    }
}

#[test]
fn inline_only_scrollport_reuses_layer_plan_and_updates_moved_inline_scissor_clips() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let Ok(mut renderer) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let Ok(mut reference) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let mut atlas = rune_text::Atlas::new();
    let viewport = (800, 600);

    // Sidebar + inline scrollport (idx 2..=9) with a nested inline clip card (idx 4..=7).
    let mut scene = vec![
        rect_inst([0.0, 0.0, 180.0, 600.0], [0.1, 0.1, 0.12, 1.0]), // 0: sidebar bg
        glyph_inst(20.0, 20.0),                                     // 1: sidebar text
        inline_layer([200.0, 0.0, 600.0, 600.0], [200.0, 0.0, 800.0, 600.0]), // 2: scrollport
        glyph_inst(220.0, 40.0),                                    // 3: scrolled glyph
        inline_layer([220.0, 80.0, 500.0, 120.0], [220.0, 80.0, 720.0, 200.0]), // 4: inner clip
        rect_inst([230.0, 90.0, 40.0, 20.0], [0.2, 0.5, 0.8, 1.0]), // 5: card badge
        glyph_inst(240.0, 110.0),                                   // 6: card glyph
        Instance::end_layer(),                                      // 7
        glyph_inst(220.0, 260.0),                                   // 8: scrolled glyph
        Instance::end_layer(),                                      // 9
    ];

    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    reference.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().planner.dispositions, vec![Disposition::Inline, Disposition::Inline]);
    assert_inline_plan_parity(&renderer, &reference, "initial inline scene");

    // Frame 2: scroll glyphs inside the scrollport (with zero offscreen layers and zero occluders).
    let prepares_1 = renderer.layers_fx().prepares;
    let occ_rebuilds_1 = renderer.uploads.occlusion.rebuilds;
    scene[3].rect[1] -= 16.0;
    scene[5].rect[1] -= 16.0;
    scene[6].rect[1] -= 16.0;
    scene[8].rect[1] -= 16.0;
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    reference.layers_fx_mut().plan_guard = None;
    reference.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);

    assert_eq!(
        renderer.layers_fx().prepares, prepares_1,
        "scrolling inside pure inline scrollport must skip prepare_layers_inner"
    );
    assert_eq!(
        renderer.uploads.occlusion.rebuilds, occ_rebuilds_1,
        "scrolling without >=4096 px^2 opaque occluders inside inline scrollport must preserve keep_empty_occ"
    );
    assert_inline_plan_parity(&renderer, &reference, "scrolled content inside inline scrollport");

    // Frame 3: move the nested inline card's integer scissor clip along with the scroll.
    scene[4] = inline_layer([220.0, 64.0, 500.0, 120.0], [220.0, 64.0, 720.0, 184.0]);
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    reference.layers_fx_mut().plan_guard = None;
    reference.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);

    assert_eq!(
        renderer.layers_fx().prepares, prepares_1,
        "moving nested integer scissor clip in inline-only plan must reuse plan in O(#layers)"
    );
    assert_inline_plan_parity(&renderer, &reference, "moved nested inline scissor clip");

    // Frame 4: fail-closed when inner layer becomes translucent (opacity < 1.0).
    scene[4] = Instance::begin_layer(
        [220.0, 64.0, 500.0, 120.0],
        [220.0, 64.0, 720.0, 184.0],
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    reference.layers_fx_mut().plan_guard = None;
    reference.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares_1 + 1, "opacity < 1 must fail closed");
    assert_inline_plan_parity(&renderer, &reference, "fail closed on opacity < 1");

    // Reset back to inline-only, then verify fail-closed on blur, PlusLighter, BlendMode,
    // isolated, fractional clip, and scrolled-offscreen rect.
    let reset_and_check = |renderer: &mut Renderer,
                           reference: &mut Renderer,
                           atlas: &mut rune_text::Atlas,
                           scene: &mut Vec<Instance>,
                           paint: &mut u64,
                           mutated: Instance,
                           label: &str| {
        scene[4] = inline_layer([220.0, 64.0, 500.0, 120.0], [220.0, 64.0, 720.0, 184.0]);
        *paint += 1;
        renderer.next_instances(*paint, None, scene);
        renderer.prepare_ui(&device, &queue, atlas, scene, viewport);
        reference.layers_fx_mut().plan_guard = None;
        reference.prepare_ui(&device, &queue, atlas, scene, viewport);
        let p_before = renderer.layers_fx().prepares;
        scene[4] = mutated;
        *paint += 1;
        renderer.next_instances(*paint, None, scene);
        renderer.prepare_ui(&device, &queue, atlas, scene, viewport);
        reference.layers_fx_mut().plan_guard = None;
        reference.prepare_ui(&device, &queue, atlas, scene, viewport);
        assert_eq!(renderer.layers_fx().prepares, p_before + 1, "{label}: must fail closed");
        assert_inline_plan_parity(renderer, reference, label);
    };
    let mut paint = 5u64;
    let base_inner = inline_layer([220.0, 64.0, 500.0, 120.0], [220.0, 64.0, 720.0, 184.0]);
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        Instance::begin_layer(
            [220.0, 64.0, 500.0, 120.0],
            [220.0, 64.0, 720.0, 184.0],
            LayerSpec { blur: 4.0, ..LayerSpec::default() },
        ),
        "blur > 0",
    );
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        Instance::begin_layer(
            [220.0, 64.0, 500.0, 120.0],
            [220.0, 64.0, 720.0, 184.0],
            LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
        ),
        "PlusLighter",
    );
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        base_inner.with_blend_mode(BlendMode::Multiply),
        "non-normal blend_mode",
    );
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        base_inner.isolated(),
        "explicit isolated",
    );
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        inline_layer([220.0, 64.0, 500.0, 120.0], [220.5, 64.0, 720.0, 184.0]),
        "fractional non-scissor clip",
    );
    reset_and_check(
        &mut renderer,
        &mut reference,
        &mut atlas,
        &mut scene,
        &mut paint,
        inline_layer([220.0, 700.0, 500.0, 120.0], [220.0, 700.0, 720.0, 820.0]),
        "scrolled completely offscreen",
    );
}

#[test]
fn mixed_untouched_isolated_prefix_and_scrolled_inline_tail_reuses_layer_plan() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let Ok(mut renderer) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let mut atlas = rune_text::Atlas::new();
    let viewport = (800, 600);
    let target = Offscreen::new(&device, viewport.0, viewport.1);

    // Layer 0 (0..=2): isolated opacity layer before `first_changed`.
    // Layer 1 (3..=5): inline scrollport layer after Layer 0.
    let mut scene = vec![
        Instance::begin_layer(
            [10.0, 10.0, 80.0, 80.0],
            [10.0, 10.0, 90.0, 90.0],
            LayerSpec { opacity: 0.6, ..LayerSpec::default() },
        ),
        rect_inst([20.0, 20.0, 40.0, 40.0], [1.0, 0.2, 0.2, 1.0]),
        Instance::end_layer(),
        inline_layer([200.0, 0.0, 600.0, 600.0], [200.0, 0.0, 800.0, 600.0]),
        glyph_inst(220.0, 100.0),
        Instance::end_layer(),
    ];

    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).unwrap();

    let prepares_1 = renderer.layers_fx().prepares;
    scene[4].rect[1] += 24.0;
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    assert_eq!(
        renderer.layers_fx().prepares, prepares_1,
        "scrolling inside trailing inline layer must keep untouched prefix isolated layer plan"
    );

    // Mutating inside Layer 0 (isolated) MUST fail closed and re-run prepare_layers_inner.
    scene[1].rect[0] += 8.0;
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, viewport);
    assert_eq!(
        renderer.layers_fx().prepares,
        prepares_1 + 1,
        "mutating inside isolated layer must fail closed"
    );
}
#[test]
fn try_keep_inline_only_layers_across_viewport_resize_and_offscreen_fail_closed() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let Ok(mut renderer) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let Ok(mut reference) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let mut atlas = rune_text::Atlas::new();
    let mut scene = vec![
        rect_inst([0.0, 0.0, 800.0, 600.0], [0.1, 0.1, 0.12, 1.0]), // 0: root bg
        inline_layer([200.0, 0.0, 600.0, 700.0], [200.0, 0.0, 800.0, 700.0]), // 1: outer
        glyph_inst(220.0, 40.0),                                    // 2
        inline_layer([220.0, 420.0, 300.0, 80.0], [220.0, 420.0, 520.0, 500.0]), // 3: inner
        glyph_inst(240.0, 440.0),                                   // 4
        Instance::end_layer(),                                      // 5
        Instance::end_layer(),                                      // 6
    ];

    renderer.next_instances(1, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, (800, 600));
    reference.prepare_layers(&device, &queue, &scene, (800, 600));
    let prepares_1 = renderer.layers_fx().prepares;
    assert_eq!(renderer.layers_fx().plan[0].vis, [200.0, 0.0, 800.0, 600.0]);
    assert_inline_plan_parity(&renderer, &reference, "initial inline resize scene");

    // 1. Height shrink keeping both inline layers visible reuses plan and refreshes vis/edges/guard.
    scene[0].rect[3] = 560.0;
    scene[1] = inline_layer([200.0, 0.0, 600.0, 560.0], [200.0, 0.0, 800.0, 560.0]);
    renderer.next_instances(2, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, (800, 560));
    reference.prepare_layers(&device, &queue, &scene, (800, 560));
    assert_eq!(renderer.layers_fx().prepares, prepares_1, "inline-only resize must reuse layer plan");
    assert_eq!(renderer.layers.viewport, (800, 560));
    assert_eq!(renderer.layers_fx().plan[0].vis, [200.0, 0.0, 800.0, 560.0]);
    assert!(
        renderer.layers_fx().plan_guard == Some(renderer.layer_plan_guard(scene.len(), (800, 560))),
        "plan_guard must refresh to resized viewport"
    );
    assert_inline_plan_parity(&renderer, &reference, "inline-only viewport shrink");

    // 2. Pure viewport grow with untouched outer layer (`bounds == clip` extending to 700) updates
    //    `vis` and `edges` from 560 -> 700 without re-running `prepare_layers`.
    scene[1] = inline_layer([200.0, 0.0, 600.0, 700.0], [200.0, 0.0, 800.0, 700.0]);
    renderer.next_instances(3, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, (800, 560));
    assert_eq!(renderer.layers_fx().prepares, prepares_1);
    scene[0].rect[3] = 720.0;
    renderer.next_instances(4, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, (800, 720));
    reference.prepare_layers(&device, &queue, &scene, (800, 720));
    assert_eq!(renderer.layers_fx().prepares, prepares_1, "untouched inline-only grow must reuse plan");
    assert_eq!(renderer.layers.viewport, (800, 720));
    assert_eq!(renderer.layers_fx().plan[0].vis, [200.0, 0.0, 800.0, 700.0]);
    assert_inline_plan_parity(&renderer, &reference, "untouched inline-only viewport grow");

    // `can_keep_unchanged_layers` remains strict on viewport changes.
    let staging = renderer.uploads.staging(&device, &queue);
    assert!(!renderer.can_keep_unchanged_layers(scene.len(), (900, 720), &staging));

    // 3. Shrinking viewport so inner card [220, 420, 520, 500] falls off-screen must fail closed.
    scene[0].rect[3] = 400.0;
    renderer.next_instances(5, None, &scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &scene, (800, 400));
    reference.prepare_layers(&device, &queue, &scene, (800, 400));
    assert_eq!(renderer.layers_fx().prepares, prepares_1 + 1, "off-screen inline clip must fail closed");
    assert_eq!(renderer.layers.viewport, (800, 400));
    assert_inline_plan_parity(&renderer, &reference, "off-screen inline clip after resize");

    // 4. Child extending past `inst.rect` and clamped to old viewport bottom (560) must fail
    //    closed on grow (560 -> 720) so exact child-union `vis`/`edges` are rescanned.
    let mut overflow_scene = vec![
        rect_inst([0.0, 0.0, 800.0, 560.0], [0.1, 0.1, 0.12, 1.0]),
        inline_layer([200.0, 0.0, 300.0, 300.0], [200.0, 0.0, 800.0, 800.0]),
        glyph_inst(220.0, 650.0), // extends to y = 662, clamped to 560 initially
        Instance::end_layer(),
    ];
    renderer.next_instances(6, None, &overflow_scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &overflow_scene, (800, 560));
    let prepares_ov = renderer.layers_fx().prepares;
    overflow_scene[0].rect[3] = 720.0;
    renderer.next_instances(7, None, &overflow_scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &overflow_scene, (800, 720));
    reference.prepare_layers(&device, &queue, &overflow_scene, (800, 720));
    assert_eq!(
        renderer.layers_fx().prepares,
        prepares_ov + 1,
        "clamped overflow child must fail closed on viewport grow"
    );
    assert_inline_plan_parity(&renderer, &reference, "clamped overflow child after viewport grow");

    // 5. Child moving past `inst.rect` on a steady viewport/clip must fail closed immediately so
    //    `vis`/`edges` do not stay stale at `inst.rect` and mislead a subsequent viewport grow.
    let mut move_scene = vec![
        rect_inst([0.0, 0.0, 800.0, 560.0], [0.1, 0.1, 0.12, 1.0]),
        inline_layer([200.0, 0.0, 300.0, 300.0], [200.0, 0.0, 800.0, 800.0]),
        glyph_inst(220.0, 100.0), // inside marker rect initially -> vis bottom = 300
        Instance::end_layer(),
    ];
    renderer.next_instances(8, None, &move_scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &move_scene, (800, 560));
    let prepares_mv = renderer.layers_fx().prepares;
    assert_eq!(renderer.layers_fx().plan[0].vis, [200.0, 0.0, 500.0, 300.0]);

    move_scene[2] = glyph_inst(220.0, 650.0); // extends past marker rect & clamps to 560
    renderer.next_instances(9, None, &move_scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &move_scene, (800, 560));
    reference.prepare_layers(&device, &queue, &move_scene, (800, 560));
    assert_eq!(renderer.layers_fx().prepares, prepares_mv + 1, "child move past marker rect must fail closed");
    assert_inline_plan_parity(&renderer, &reference, "child move past marker rect");

    move_scene[0].rect[3] = 720.0;
    renderer.next_instances(10, None, &move_scene);
    renderer.prepare_ui(&device, &queue, &mut atlas, &move_scene, (800, 720));
    reference.prepare_layers(&device, &queue, &move_scene, (800, 720));
    assert_eq!(renderer.layers_fx().prepares, prepares_mv + 2, "grow after clamped child move must rescan");
    assert_eq!(renderer.layers_fx().plan[0].vis, [200.0, 0.0, 500.0, 662.0]);
    assert_inline_plan_parity(&renderer, &reference, "viewport grow after child move");
}

#[test]
fn translated_cached_layer_reuses_layer_plan_and_fails_closed_on_changes() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    crate::layers::register_layer_effects();
    let Ok(mut renderer) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    let Ok(mut reference) = Renderer::try_new(&device, OFFSCREEN_FORMAT) else {
        return;
    };
    renderer.set_cache_budget(16 * 1024 * 1024);
    reference.set_cache_budget(16 * 1024 * 1024);
    let mut atlas = rune_text::Atlas::new();
    let viewport = (800, 600);
    let stage_rect = [100.0, 100.0, 400.0, 152.0];
    let stage_clip = [100.0, 100.0, 500.0, 252.0];
    let key = (42u64, 7u64);
    let cached_marker = |rect: [f32; 4]| {
        let mut b = Instance::begin_layer(rect, stage_clip, LayerSpec::default());
        b.params[3] = 1.0;
        b.radii = crate::pack_u64_f32(key.0);
        b.uv = crate::pack_u64_f32(key.1);
        b
    };

    // Frame 1: seed and confirm cached layer via submitted offscreen draw.
    let seed = vec![
        rect_inst([0.0, 0.0, 800.0, 600.0], [0.1, 0.1, 0.12, 1.0]),
        inline_layer(stage_rect, stage_clip),
        cached_marker([100.0, 100.0, 100.0, 40.0]),
        rect_inst([104.0, 104.0, 20.0, 20.0], [0.2, 0.6, 0.9, 1.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let target = Offscreen::new(&device, viewport.0, viewport.1);
    renderer.next_instances(1, None, &seed);
    renderer.prepare_ui(&device, &queue, &mut atlas, &seed, viewport);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&queue, enc);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).unwrap();

    reference.prepare_ui(&device, &queue, &mut atlas, &seed, viewport);
    let mut ref_enc = device.create_command_encoder(&Default::default());
    reference.draw(&mut ref_enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
    reference.submit(&queue, ref_enc);
    rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).unwrap();

    // Frame 2: elided cache hit establishes `Disposition::Cached`.
    let mut elided = vec![
        rect_inst([0.0, 0.0, 800.0, 600.0], [0.1, 0.1, 0.12, 1.0]),
        inline_layer(stage_rect, stage_clip),
        cached_marker([100.0, 100.0, 100.0, 40.0]),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    renderer.next_instances(2, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(
        renderer.layers_fx().planner.dispositions[1],
        Disposition::Cached {
            rect: [100.0, 100.0, 100.0, 40.0],
            cache: Some(key),
        }
    );
    assert_inline_plan_parity(&renderer, &reference, "initial elided cached hit");
    let prepares0 = renderer.layers_fx().prepares;

    // Frame 3: fractional translation causing +1 px floor/ceil width jitter stays in same 64 px bucket.
    elided[2].rect[0] = 99.4;
    renderer.next_instances(3, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(
        renderer.layers_fx().prepares,
        prepares0,
        "fractional translation must skip full prepare"
    );
    assert_inline_plan_parity(&renderer, &reference, "fractional cached translation");

    // Frame 4: integral translation back to exact width 100 also skips full prepare.
    elided[2].rect[0] = 95.0;
    renderer.next_instances(4, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(
        renderer.layers_fx().prepares,
        prepares0,
        "integral translation must skip full prepare"
    );
    assert_inline_plan_parity(&renderer, &reference, "integral cached translation");

    // Frame 5: same-bucket resize (100 -> 120 px, both inside bucket 128) fails closed.
    elided[2].rect[2] = 120.0;
    renderer.next_instances(5, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 1);
    assert_inline_plan_parity(
        &renderer,
        &reference,
        "120px same-bucket resize fails closed",
    );

    // Frame 6: restore 100 px width (fails closed against 120 px prior rect) before +2 px check.
    elided[2].rect[2] = 100.0;
    renderer.next_instances(6, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 2);
    assert_eq!(
        renderer.layers_fx().planner.dispositions[1],
        Disposition::Cached {
            rect: [95.0, 100.0, 100.0, 40.0],
            cache: Some(key),
        }
    );

    // Frame 7: +2 px same-bucket resize (exceeding 1 px rounding tolerance) fails closed.
    elided[2].rect[2] = 102.0;
    renderer.next_instances(7, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 3);
    assert_inline_plan_parity(&renderer, &reference, "2px same-bucket resize fails closed");

    // Frame 8: opacity change fails closed to full prepare.
    elided[2].fill[3] = 0.5;
    renderer.next_instances(8, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 4);
    assert_inline_plan_parity(&renderer, &reference, "opacity change fails closed");

    // Frame 9: width change crossing the 64 px bucket boundary fails closed.
    elided[2].rect[2] = 140.0;
    renderer.next_instances(9, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 5);
    assert_inline_plan_parity(&renderer, &reference, "bucket crossing fails closed");

    // Frame 10: translation completely outside stage clip fails closed to `Disposition::Skip`.
    elided[2].rect[0] = 600.0;
    renderer.next_instances(10, None, &elided);
    renderer.prepare_ui(&device, &queue, &mut atlas, &elided, viewport);
    reference.prepare_layers(&device, &queue, &elided, viewport);
    assert_eq!(renderer.layers_fx().prepares, prepares0 + 6);
    assert_eq!(
        renderer.layers_fx().planner.dispositions[1],
        Disposition::Skip
    );
    assert_inline_plan_parity(&renderer, &reference, "offscreen translation fails closed");
}
